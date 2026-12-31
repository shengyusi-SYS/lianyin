//! Bounded PCM handoff. An empty channel is starvation, never successful EOF.

use std::sync::Arc;

use lianyin_share::structs::{
    audio_format::ChannelLayout,
    request::{
        PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceOutcome, PlaybackSourceScope, PlaybackSourceStage,
    },
    sync_types::SyncSampleFormat,
};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::fanout::SourceReader;
use super::format::PcmConverter;
use super::{AudioInput, SampleReader};
use crate::music_player::{
    http_range_reader::{DirectReadReaderCancelReason, SourceWorkerTasks},
    quality::{
        self, LiveFact, QualityEvent,
        progress::ProgressWindow,
        source_buffer::{SourceBufferIdentity, SourceBufferObservation},
    },
    sync::queue_depth::precise_producer_chunk_frames,
};

pub(super) const BUFFERED_BLOCKS: usize = 4;

pub(crate) use super::timed::InputTime;

#[derive(Clone, Debug)]
pub(crate) struct PcmBlock {
    pub(crate) samples: Arc<[f32]>,
    pub(crate) time: InputTime,
}

#[derive(Clone, Debug)]
pub(super) enum FeedMessage {
    Pcm(PcmBlock),
    Discontinuity,
    End(PlaybackSourceOutcome),
}

#[derive(Clone)]
pub(crate) struct InputCancellation(CancellationToken);

impl InputCancellation {
    pub(super) fn new() -> Self {
        Self(CancellationToken::new())
    }

    pub(super) fn with_token(token: CancellationToken) -> Self {
        Self(token)
    }

    pub(crate) fn cancel(&self) {
        self.0.cancel();
    }

    pub(super) fn child(&self) -> Self {
        Self(self.0.child_token())
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub(super) fn token(&self) -> &CancellationToken {
        &self.0
    }

    pub(crate) async fn cancelled(&self) {
        self.0.cancelled().await;
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum InputFeedError {
    #[error("unsupported PCM format")]
    Format,
    #[error("PCM block must contain complete frames within the input block size")]
    FrameAlignment,
    #[error("audio input has stopped")]
    Closed,
}

pub(crate) struct PcmFeed {
    sender: mpsc::Sender<FeedMessage>,
    channels: usize,
    max_samples: usize,
    cancellation: InputCancellation,
}

impl PcmFeed {
    fn message(&self, samples: Vec<f32>, time: InputTime) -> Result<FeedMessage, InputFeedError> {
        if samples.is_empty() || samples.len() > self.max_samples || !samples.len().is_multiple_of(self.channels) {
            return Err(InputFeedError::FrameAlignment);
        }
        Ok(FeedMessage::Pcm(PcmBlock {
            samples: samples.into(),
            time,
        }))
    }

    pub(crate) async fn push(&self, samples: Vec<f32>, time: InputTime) -> Result<(), InputFeedError> {
        self.send(self.message(samples, time)?).await
    }

    pub(super) async fn discontinuity(&self) -> Result<(), InputFeedError> {
        self.send(FeedMessage::Discontinuity).await
    }

    async fn send(&self, message: FeedMessage) -> Result<(), InputFeedError> {
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(InputFeedError::Closed),
            result = self.sender.send(message) => result.map_err(|_| InputFeedError::Closed),
        }
    }

    fn push_blocking(&self, samples: Vec<f32>) -> Result<(), InputFeedError> {
        if self.cancellation.is_cancelled() {
            return Err(InputFeedError::Closed);
        }
        tokio::runtime::Handle::current().block_on(self.push(samples, InputTime::Paced))
    }

    pub(crate) async fn finish(self, outcome: PlaybackSourceOutcome) -> Result<(), InputFeedError> {
        self.send(FeedMessage::End(outcome)).await
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum InputRead {
    Frame(InputTime),
    Pending,
    Discontinuity,
    End(PlaybackSourceOutcome),
}

pub(super) type LiveTerminal = watch::Receiver<Option<PlaybackSourceOutcome>>;

enum InputReceiver {
    Buffered(mpsc::Receiver<FeedMessage>),
    Live {
        receiver: SourceReader,
        terminal: LiveTerminal,
    },
}

impl InputReceiver {
    fn try_recv(&mut self) -> Option<FeedMessage> {
        match self {
            Self::Buffered(receiver) => match receiver.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::error::TryRecvError::Empty) => None,
                Err(mpsc::error::TryRecvError::Disconnected) => Some(FeedMessage::End(unobserved_failure())),
            },
            Self::Live { receiver, terminal } => match receiver.try_recv() {
                Ok(message) => Some(message),
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    if terminal.borrow().is_none() {
                        receiver.join_current();
                    }
                    Some(FeedMessage::Discontinuity)
                }
                Err(broadcast::error::TryRecvError::Empty) => terminal.borrow().map(FeedMessage::End),
                Err(broadcast::error::TryRecvError::Closed) => {
                    Some(FeedMessage::End(terminal.borrow().unwrap_or_else(unobserved_failure)))
                }
            },
        }
    }

    async fn recv(&mut self) -> FeedMessage {
        loop {
            if let Some(message) = self.try_recv() {
                return message;
            }
            match self {
                Self::Buffered(receiver) => {
                    return receiver
                        .recv()
                        .await
                        .unwrap_or_else(|| FeedMessage::End(unobserved_failure()));
                }
                Self::Live { receiver, terminal } => {
                    tokio::select! {
                        biased;
                        result = receiver.recv() => match result {
                            Ok(message) => return message,
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                if terminal.borrow().is_none() { receiver.join_current(); }
                                return FeedMessage::Discontinuity;
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                return FeedMessage::End(terminal.borrow().unwrap_or_else(unobserved_failure));
                            }
                        },
                        _ = terminal.changed() => {}
                    }
                }
            }
        }
    }
}

/// Single consumer. Dropping it both interrupts the reader and releases blocked sends.
pub(crate) struct BufferedInput {
    format: SyncSampleFormat,
    pub(super) channel_layout: Option<ChannelLayout>,
    pub(crate) clock: super::timed::SourceClock,
    /// A file decoder can supply future frames without advancing a live source clock.
    pub(crate) can_read_ahead: bool,
    receiver: InputReceiver,
    current: Option<PcmBlock>,
    offset: usize,
    terminal: Option<PlaybackSourceOutcome>,
    cancellation: InputCancellation,
    conversion_observation: Option<Arc<LiveFact>>,
    source_buffer: Option<SourceBufferObservation>,
    pub(super) live_origin: Option<Arc<super::live::LiveInput>>,
}

impl BufferedInput {
    pub(crate) fn channel(format: SyncSampleFormat) -> Result<(PcmFeed, Self), InputFeedError> {
        Self::channel_with_cancellation(format, InputCancellation::new())
    }

    fn channel_with_cancellation(
        format: SyncSampleFormat,
        cancellation: InputCancellation,
    ) -> Result<(PcmFeed, Self), InputFeedError> {
        let channels = usize::from(format.channels);
        let frames = precise_producer_chunk_frames(format.rate_hz())
            .filter(|_| channels > 0 && format.bits_per_sample == 32)
            .ok_or(InputFeedError::Format)?;
        let max_samples = frames.checked_mul(channels).ok_or(InputFeedError::Format)?;
        let (sender, receiver) = mpsc::channel(BUFFERED_BLOCKS);
        Ok((
            PcmFeed {
                sender,
                channels,
                max_samples,
                cancellation: cancellation.clone(),
            },
            Self {
                format,
                channel_layout: ChannelLayout::from_mono_or_stereo(format.channels),
                clock: super::timed::SourceClock::Local,
                can_read_ahead: false,
                receiver: InputReceiver::Buffered(receiver),
                current: None,
                offset: 0,
                terminal: None,
                cancellation,
                conversion_observation: None,
                source_buffer: None,
                live_origin: None,
            },
        ))
    }

    pub(super) fn live(
        format: SyncSampleFormat,
        channel_layout: Option<ChannelLayout>,
        receiver: SourceReader,
        terminal: LiveTerminal,
        cancellation: InputCancellation,
        clock: super::timed::SourceClock,
    ) -> Self {
        Self {
            format,
            channel_layout,
            clock,
            can_read_ahead: false,
            receiver: InputReceiver::Live { receiver, terminal },
            current: None,
            offset: 0,
            terminal: None,
            cancellation,
            conversion_observation: None,
            source_buffer: None,
            live_origin: None,
        }
    }

    pub(crate) fn with_live_origin(mut self, origin: Arc<super::live::LiveInput>) -> Self {
        self.live_origin = Some(origin);
        self
    }

    pub(crate) fn live_program(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<Option<lianyin_share::structs::player_state::LiveProgram>>> {
        self.live_origin.as_ref()?.program()
    }

    pub(crate) fn decoded(
        input: AudioInput,
        output_format: SyncSampleFormat,
        tasks: &SourceWorkerTasks,
    ) -> Result<Self, InputFeedError> {
        let cancellation = InputCancellation::new();
        Self::decode(input, output_format, tasks, cancellation, None)
    }

    pub(crate) fn decoded_with_progress(
        input: AudioInput,
        output_format: SyncSampleFormat,
        tasks: &SourceWorkerTasks,
        progress: Arc<ProgressWindow<u64>>,
    ) -> Result<Self, InputFeedError> {
        Self::decode(input, output_format, tasks, InputCancellation::new(), Some(progress))
    }

    pub(super) fn decode(
        input: AudioInput,
        output_format: SyncSampleFormat,
        tasks: &SourceWorkerTasks,
        cancellation: InputCancellation,
        progress: Option<Arc<ProgressWindow<u64>>>,
    ) -> Result<Self, InputFeedError> {
        let (feed, mut buffered) = Self::channel_with_cancellation(output_format, cancellation)?;
        buffered.can_read_ahead = true;
        let input_format = input.format();
        if input_format.channels == output_format.channels {
            buffered.channel_layout = input.channel_layout();
        }
        let mut converter = (input_format != output_format)
            .then(|| PcmConverter::new(input_format, output_format, input.layout))
            .transpose()
            .map_err(|_| InputFeedError::Format)?;
        if let Some(QualityEvent::FilePrepared(file)) = input.file_observation.as_deref().map(LiveFact::event) {
            buffered.observe_supply(SourceBufferIdentity::File {
                file_id: file.file_id,
                reader_id: file.reader_id,
            });
            if converter.is_some() {
                buffered.conversion_observation = Some(quality::retain(QualityEvent::FileConversion {
                    file_id: file.file_id,
                    reader_id: file.reader_id,
                    decoded: input_format,
                    target: output_format,
                }));
            }
        }
        let input_samples = precise_producer_chunk_frames(input_format.rate_hz()).ok_or(InputFeedError::Format)?
            * usize::from(input_format.channels);
        // A blocking decoder Range read needs a wakeup when the consumer stops.
        let direct_finished = match &input.reader {
            SampleReader::Direct(file) => file.reader_cancel().map(|reader_cancel| {
                let finished = CancellationToken::new();
                let guard = finished.clone().drop_guard();
                let cancellation = feed.cancellation.clone();
                tasks.register(tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = finished.cancelled() => (),
                        _ = cancellation.cancelled() => reader_cancel.cancel(DirectReadReaderCancelReason::Stop),
                    }
                }));
                guard
            }),
            _ => None,
        };
        let worker = tokio::task::spawn_blocking(move || {
            let mut source = input;
            let mut decoded_frames = 0u64;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if feed.cancellation.is_cancelled() {
                    return PlaybackSourceOutcome::Cancelled;
                }
                if let Err(outcome) = source.start_reading() {
                    return outcome;
                }
                loop {
                    if feed.cancellation.is_cancelled() {
                        return PlaybackSourceOutcome::Cancelled;
                    }
                    let (samples, outcome) = match source.read_block(input_samples, &feed.cancellation) {
                        Ok(samples) => (samples, None),
                        Err(PlaybackSourceOutcome::Cancelled) => return PlaybackSourceOutcome::Cancelled,
                        Err(outcome) => (Vec::new(), Some(outcome)),
                    };
                    let converted = if let Some(converter) = &mut converter {
                        match converter.process(&samples, outcome.is_some()) {
                            Ok(converted) => converted,
                            Err(error) => {
                                tracing::warn!(%error, "audio input conversion failed");
                                return unobserved_failure();
                            }
                        }
                    } else {
                        samples
                    };
                    let blocks = if converted.len() <= feed.max_samples {
                        vec![converted]
                    } else {
                        converted.chunks(feed.max_samples).map(<[f32]>::to_vec).collect()
                    };
                    for block in blocks.into_iter().filter(|block| !block.is_empty()) {
                        if let Some(progress) = &progress {
                            decoded_frames += (block.len() / usize::from(output_format.channels)) as u64;
                            progress.record(decoded_frames);
                        }
                        match feed.push_blocking(block) {
                            Ok(()) => {}
                            Err(InputFeedError::Closed) => return PlaybackSourceOutcome::Cancelled,
                            Err(_) => return unobserved_failure(),
                        }
                    }
                    if let Some(outcome) = outcome {
                        return outcome;
                    }
                }
            }));
            drop(direct_finished);
            let outcome = result.unwrap_or_else(|_| unobserved_failure());
            if !feed.cancellation.is_cancelled() {
                let _ = tokio::runtime::Handle::current().block_on(feed.finish(outcome));
            }
            // Source still owns the read guard until after the terminal snapshot/send.
            drop(source);
        });
        tasks.register(worker);
        Ok(buffered)
    }

    fn retain_block(&mut self, block: PcmBlock) {
        // A file pushed by a member is paced by this Zone. Live samples
        // carry their original timestamps and keep the peer clock.
        if block.time == InputTime::Paced && matches!(self.clock, super::timed::SourceClock::Peer(_)) {
            self.clock = super::timed::SourceClock::Local;
            self.can_read_ahead = true;
        }
        self.current = Some(block);
    }

    /// Preflight retains the first block; it never consumes a sample.
    pub(crate) async fn prepare(&mut self) -> Result<(), PlaybackSourceOutcome> {
        if let Some(outcome) = self.terminal {
            return Err(outcome);
        }
        if self.current.is_some() {
            return Ok(());
        }
        loop {
            match self.next_message().await {
                FeedMessage::Discontinuity => continue,
                FeedMessage::Pcm(block) => {
                    self.retain_block(block);
                    return Ok(());
                }
                FeedMessage::End(outcome) => {
                    self.terminal = Some(outcome);
                    return Err(outcome);
                }
            }
        }
    }

    pub(super) async fn next_message(&mut self) -> FeedMessage {
        let cancellation = &self.cancellation;
        let receiver = &mut self.receiver;
        let receive = async {
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => FeedMessage::End(PlaybackSourceOutcome::Cancelled),
                message = receiver.recv() => message,
            }
        };
        let message = if let Some(observation) = &mut self.source_buffer {
            let mut receive = std::pin::pin!(receive);
            std::future::poll_fn(|cx| {
                let result = receive.as_mut().poll(cx);
                if result.is_pending() {
                    observation.wait();
                }
                result
            })
            .await
        } else {
            receive.await
        };
        self.observe_received(Some(&message));
        message
    }

    pub(crate) fn format(&self) -> SyncSampleFormat {
        self.format
    }

    pub(crate) fn channel_layout(&self) -> Option<ChannelLayout> {
        self.channel_layout
    }

    pub(crate) fn observe_supply(&mut self, source: SourceBufferIdentity) {
        match (&self.source_buffer, source) {
            (Some(buffer), SourceBufferIdentity::Input { request_id }) => buffer.bind_input(request_id),
            (None, _) => self.source_buffer = Some(SourceBufferObservation::new(source, self.format.rate_hz())),
            _ => {}
        }
    }

    pub(crate) fn observe_output_binding(&self, output: crate::music_player::types::RendererOutputScope) {
        if let Some(observation) = &self.source_buffer {
            observation.bind_output(output);
        }
    }

    fn observe_received(&mut self, message: Option<&FeedMessage>) {
        let Some(observation) = &mut self.source_buffer else {
            return;
        };
        match message {
            Some(FeedMessage::Pcm(block)) => observation.block(block.samples.len() / usize::from(self.format.channels)),
            Some(FeedMessage::End(outcome)) => observation.finish(Some(*outcome)),
            Some(FeedMessage::Discontinuity) => (),
            None => observation.wait(),
        }
    }

    /// Hand a prepared file block to a paced renderer without copying its samples.
    /// If a frame consumer already used the prefix, return only the unplayed suffix.
    pub(crate) async fn next_block(&mut self) -> Result<PcmBlock, PlaybackSourceOutcome> {
        loop {
            match self.next_block_message().await {
                FeedMessage::Pcm(block) => return Ok(block),
                FeedMessage::Discontinuity => continue,
                FeedMessage::End(outcome) => return Err(outcome),
            }
        }
    }

    /// The first prepared block and subsequent discontinuities keep their original order.
    pub(super) async fn next_block_message(&mut self) -> FeedMessage {
        if self.cancellation.is_cancelled() {
            return FeedMessage::End(PlaybackSourceOutcome::Cancelled);
        }
        if let Some(outcome) = self.terminal {
            return FeedMessage::End(outcome);
        }
        if let Some(block) = self.current.take() {
            let offset = std::mem::take(&mut self.offset);
            if offset == 0 {
                return FeedMessage::Pcm(block);
            }
            if offset < block.samples.len() {
                return FeedMessage::Pcm(PcmBlock {
                    samples: Arc::from(&block.samples[offset..]),
                    time: block
                        .time
                        .advanced(offset / usize::from(self.format.channels), self.format.rate_hz()),
                });
            }
        }
        let next = self.next_message().await;
        if let FeedMessage::End(outcome) = next {
            self.terminal = Some(outcome);
        }
        next
    }

    pub(crate) fn prepared_time(&self) -> InputTime {
        self.current.as_ref().map_or(InputTime::Unobserved, |block| block.time)
    }

    pub(crate) fn cancellation(&self) -> InputCancellation {
        self.cancellation.clone()
    }

    pub(crate) fn set_presenting(&mut self, playing: bool) {
        if !playing && let Some(observation) = &mut self.source_buffer {
            observation.suspend();
        }
        if let InputReceiver::Live { receiver, .. } = &mut self.receiver {
            receiver.set_presenting(playing);
        }
    }

    /// Poll without consuming a frame, retaining the original shared block.
    pub(crate) fn poll_frame(&mut self) -> InputRead {
        if self.cancellation.is_cancelled() {
            return InputRead::End(PlaybackSourceOutcome::Cancelled);
        }
        if let Some(outcome) = self.terminal {
            return InputRead::End(outcome);
        }
        if matches!(&self.receiver, InputReceiver::Live { receiver, terminal } if terminal.borrow().is_none() && receiver.len() > BUFFERED_BLOCKS)
        {
            self.current = None;
            self.offset = 0;
        }
        if self
            .current
            .as_ref()
            .is_none_or(|block| self.offset == block.samples.len())
        {
            self.current = None;
            self.offset = 0;
            let message = self.receiver.try_recv();
            self.observe_received(message.as_ref());
            match message {
                Some(FeedMessage::Pcm(block)) => self.retain_block(block),
                Some(FeedMessage::Discontinuity) => return InputRead::Discontinuity,
                Some(FeedMessage::End(outcome)) => {
                    self.terminal = Some(outcome);
                    return InputRead::End(outcome);
                }
                None => return InputRead::Pending,
            }
        }
        let block = self.current.as_ref().expect("a PCM block was received");
        InputRead::Frame(
            block
                .time
                .advanced(self.offset / usize::from(self.format.channels), self.format.rate_hz()),
        )
    }

    pub(crate) fn available_frames(&self) -> usize {
        self.current.as_ref().map_or(0, |block| {
            (block.samples.len() - self.offset) / usize::from(self.format.channels)
        })
    }

    /// Consume at most one ready block. Whole blocks retain their sample owner.
    pub(crate) fn take_ready_block(&mut self, max_frames: usize) -> Option<PcmBlock> {
        let frames = self.available_frames().min(max_frames);
        if frames == 0 {
            return None;
        }
        let block = self.current.as_ref()?;
        let end = self.offset + frames * usize::from(self.format.channels);
        let time = block
            .time
            .advanced(self.offset / usize::from(self.format.channels), self.format.rate_hz());
        let samples = if self.offset == 0 && end == block.samples.len() {
            block.samples.clone()
        } else {
            Arc::from(&block.samples[self.offset..end])
        };
        self.offset = end;
        Some(PcmBlock { samples, time })
    }

    pub(crate) fn read_frame(&mut self, output: &mut [f32]) -> InputRead {
        assert_eq!(output.len(), usize::from(self.format.channels));
        let status = self.poll_frame();
        if let InputRead::Frame(_) = status {
            let block = self.current.as_ref().expect("a PCM block was received");
            output.copy_from_slice(&block.samples[self.offset..self.offset + output.len()]);
            self.offset += output.len();
        }
        status
    }
}

impl Drop for BufferedInput {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub(crate) fn unobserved_failure() -> PlaybackSourceOutcome {
    PlaybackSourceOutcome::Failed(PlaybackSourceFailure {
        stage: PlaybackSourceStage::Unknown,
        scope: PlaybackSourceScope::Decode,
        cause: PlaybackSourceCause::Unknown,
    })
}
