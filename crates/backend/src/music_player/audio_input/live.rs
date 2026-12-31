//! One live input instance, independent of its current Zone consumers.

use lianyin_share::structs::{
    audio_format::ChannelLayout, player_state::LiveProgram, request::PlaybackSourceOutcome,
    sync_types::SyncSampleFormat,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

use super::buffered::{
    BufferedInput, FeedMessage, InputCancellation, InputFeedError, InputTime, LiveTerminal, PcmBlock,
    unobserved_failure,
};
use super::fanout::{SourceReader, SourceRing};
use crate::music_player::sync::queue_depth::precise_producer_chunk_frames;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LiveFormat {
    pub(super) samples: SyncSampleFormat,
    pub(super) layout: Option<ChannelLayout>,
}

pub(crate) struct LiveInput {
    format: watch::Receiver<Option<LiveFormat>>,
    program: Option<watch::Receiver<Option<LiveProgram>>>,
    clock: super::timed::SourceClock,
    ring: Arc<SourceRing>,
    terminal: LiveTerminal,
    first: Mutex<Option<SourceReader>>,
    cancellation: InputCancellation,
}

pub(crate) struct LiveFeed {
    ring: Arc<SourceRing>,
    format: watch::Sender<Option<LiveFormat>>,
    program: Option<watch::Sender<Option<LiveProgram>>>,
    terminal: watch::Sender<Option<PlaybackSourceOutcome>>,
    cancellation: InputCancellation,
    max_samples: usize,
    channels: usize,
}

impl LiveInput {
    pub(crate) fn channel(format: SyncSampleFormat) -> Result<(LiveFeed, Self), InputFeedError> {
        Self::pcm(format, None)
    }

    pub(crate) fn pcm(
        format: SyncSampleFormat,
        layout: Option<ChannelLayout>,
    ) -> Result<(LiveFeed, Self), InputFeedError> {
        let (mut feed, input) = Self::allocate(false);
        feed.publish_pcm_format(format, layout)?;
        Ok((feed, input))
    }

    /// A capture device runs on its own clock, including while no Zone is listening.
    pub(crate) fn clocked(format: SyncSampleFormat) -> Result<(LiveFeed, Self), InputFeedError> {
        let (mut feed, input) = Self::allocate(true);
        feed.publish_pcm_format(format, None)?;
        Ok((feed, input))
    }

    /// Create the shared source immediately; each consumer can wait for native audio independently.
    pub(crate) fn pending() -> (LiveFeed, Self) {
        let (mut feed, mut input) = Self::allocate(false);
        let (sender, receiver) = watch::channel(None);
        feed.program = Some(sender);
        input.program = Some(receiver);
        (feed, input)
    }

    fn allocate(clocked: bool) -> (LiveFeed, Self) {
        let ring = SourceRing::new(clocked);
        let first = (!clocked).then(|| ring.subscribe());
        let (terminal, terminal_rx) = watch::channel(None);
        let (format, format_rx) = watch::channel(None);
        let cancellation = InputCancellation::new();
        (
            LiveFeed {
                ring: ring.clone(),
                format,
                program: None,
                terminal,
                cancellation: cancellation.clone(),
                max_samples: 0,
                channels: 0,
            },
            Self {
                format: format_rx,
                program: None,
                clock: super::timed::SourceClock::Local,
                ring,
                terminal: terminal_rx,
                first: Mutex::new(first),
                cancellation,
            },
        )
    }

    #[cfg(not(feature = "local-preview"))]
    pub(super) fn presentation(&self) -> Option<super::fanout::SourcePresentation> {
        self.ring.presentation()
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.cancellation.is_cancelled() && self.terminal.borrow().is_none()
    }

    pub(crate) fn program(&self) -> Option<watch::Receiver<Option<LiveProgram>>> {
        self.program.clone()
    }

    pub(crate) async fn subscribe(&self) -> Result<BufferedInput, PlaybackSourceOutcome> {
        let mut format_rx = self.format.clone();
        let mut terminal = self.terminal.clone();
        let format = tokio::select! {
            biased;
            result = format_rx.wait_for(Option::is_some) => {
                result.ok().and_then(|value| *value)
            }
            _ = self.cancellation.cancelled() => return Err(PlaybackSourceOutcome::Cancelled),
            _ = terminal.wait_for(Option::is_some) => None,
        }
        .ok_or_else(|| terminal.borrow().unwrap_or_else(unobserved_failure))?;
        let reader = self
            .first
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_else(|| self.ring.subscribe());
        Ok(BufferedInput::live(
            format.samples,
            format.layout,
            reader,
            self.terminal.clone(),
            self.cancellation.child(),
            self.clock.clone(),
        ))
    }

    #[cfg(not(feature = "local-preview"))]
    pub(super) fn with_peer_clock(mut self, clock: Option<crate::music_player::actors::AudioSourceClock>) -> Self {
        self.clock = super::timed::SourceClock::Peer(clock);
        self
    }

    pub(crate) fn cancellation(&self) -> InputCancellation {
        self.cancellation.clone()
    }
}

impl Drop for LiveInput {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl LiveFeed {
    pub(super) fn has_readers(&self) -> bool {
        self.ring.has_readers()
    }

    pub(crate) fn set_program(&self, program: Option<LiveProgram>) {
        use lianyin_share::user_text::{SEARCH_MAX_CHARACTERS, is_allowed_single_line_character};

        let Some(sender) = &self.program else { return };
        let clean = |text: &str| {
            text.trim()
                .chars()
                .filter(|value| is_allowed_single_line_character(*value))
                .take(SEARCH_MAX_CHARACTERS)
                .collect::<String>()
        };
        let program = program.and_then(|program| {
            let title = clean(&program.title);
            let artist = program.artist.as_deref().map(clean).filter(|value| !value.is_empty());
            (!title.is_empty()).then_some(LiveProgram {
                track_id: None,
                title,
                artist,
            })
        });
        sender.send_if_modified(|current| {
            if *current == program {
                return false;
            }
            *current = program;
            true
        });
    }

    pub(crate) fn publish_pcm_format(
        &mut self,
        samples: SyncSampleFormat,
        layout: Option<ChannelLayout>,
    ) -> Result<(), InputFeedError> {
        if layout.is_some_and(|l| u16::from(l.channel_count()) != samples.channels) {
            return Err(InputFeedError::Format);
        }
        self.publish_format(LiveFormat {
            samples,
            layout: layout.or_else(|| ChannelLayout::from_mono_or_stereo(samples.channels)),
        })
    }

    pub(super) fn publish_format(&mut self, format: LiveFormat) -> Result<(), InputFeedError> {
        if self.format.borrow().is_some() {
            return Err(InputFeedError::Format);
        }
        let channels = usize::from(format.samples.channels);
        let frames = precise_producer_chunk_frames(format.samples.rate_hz())
            .filter(|_| channels > 0 && format.samples.bits_per_sample == 32)
            .ok_or(InputFeedError::Format)?;
        self.max_samples = frames.checked_mul(channels).ok_or(InputFeedError::Format)?;
        self.channels = channels;
        self.format.send_replace(Some(format));
        Ok(())
    }

    pub(crate) fn observe_presentation(&self) -> watch::Receiver<usize> {
        self.ring.observe_presentation()
    }

    pub(crate) async fn push(&self, samples: Vec<f32>, time: InputTime) -> Result<(), InputFeedError> {
        if self.cancellation.is_cancelled() {
            return Err(InputFeedError::Closed);
        }
        if samples.is_empty() || samples.len() > self.max_samples || !samples.len().is_multiple_of(self.channels) {
            return Err(InputFeedError::FrameAlignment);
        }
        let message = FeedMessage::Pcm(PcmBlock {
            samples: Arc::from(samples),
            time,
        });
        self.send(message).await
    }

    pub(crate) async fn discontinuity(&self) -> Result<(), InputFeedError> {
        self.send(FeedMessage::Discontinuity).await
    }

    async fn send(&self, message: FeedMessage) -> Result<(), InputFeedError> {
        self.ring.publish(message, &self.cancellation).await
    }

    pub(crate) fn finish(self, outcome: PlaybackSourceOutcome) {
        self.terminal.send_replace(Some(outcome));
    }
}

impl Drop for LiveFeed {
    fn drop(&mut self) {
        self.terminal.send_if_modified(|terminal| {
            if terminal.is_some() {
                return false;
            }
            *terminal = Some(if self.cancellation.is_cancelled() {
                PlaybackSourceOutcome::Cancelled
            } else {
                unobserved_failure()
            });
            true
        });
    }
}
