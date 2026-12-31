//! Zone 级 Broadcast Producer
//!
//! 将解码和原生 PCM 块分发从 per-device 提升到 Zone 级：
//! - 消费区域唯一的已准备音频输入（N 设备 → 1 路输入）
//! - broadcast::channel 分发 SyncPcmChunk 到所有设备
//! - 主控混音后按区域格式发布，设备输出适配由 Sendspin `SyncedPlayer` 完成

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{broadcast, watch};

use lianyin_share::structs::{
    request::{PlaybackSourceFailure, PlaybackSourceOutcome},
    sync_types::SyncTimeval,
    transport_profile::TransportProfile,
};

#[cfg(test)]
use crate::music_player::audio_input::AudioInput;
use crate::music_player::audio_input::buffered::{BufferedInput, unobserved_failure};
#[cfg(test)]
use crate::music_player::http_range_reader::SourceWorkerTasks;
use crate::music_player::sendspin_adapter::capacity::{BODY_HARD_BYTES, PREFIX_SPAN_LIMIT, prepared_frame_limit};
use crate::music_player::sync::file_overlay::FILE_RENDER_LEAD_US;
use crate::music_player::sync::monotonic_clock::monotonic_usec;
use crate::music_player::sync::opus::ZoneOpusEncoder;
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;
use crate::music_player::sync::pcm_pacing::{FilePacing, PcmPacer};
use crate::music_player::sync::queue_depth::{PRECISE_PRODUCER_CHUNK_US, precise_producer_chunk_frames};
use crate::music_player::zone_audio::{InputEvent, InputLane, ZoneAudioMixer, timeline::InputTimeline};
#[cfg(test)]
use lianyin_share::structs::sync_types::SyncSampleFormat;

fn producer_input_buffer_samples(sample_rate_hz: u32, channels: usize) -> Option<usize> {
    precise_producer_chunk_frames(sample_rate_hz)?.checked_mul(channels)
}

/// Split only at source-time boundaries. Output timing belongs to the publisher,
/// after any encoder buffering and trimming.
pub(super) fn send_pcm_chunk(
    mut pcm: SyncPcmChunk,
    timeline: &std::sync::Mutex<InputTimeline>,
    first_frame: u64,
    mut publish: impl FnMut(SyncPcmChunk),
) {
    let frame_bytes = usize::from(pcm.format().frame_size_bytes());
    let frames = pcm.data.len() / frame_bytes;
    let intervals =
        timeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chunk_source_times(first_frame, frames, monotonic_usec());
    if intervals.len() <= 1 {
        pcm.source_time = intervals.first().and_then(|(_, time)| *time);
        publish(pcm);
    } else {
        for (range, time) in intervals {
            let offset_us = range.start as i64 * 1_000_000 / i64::from(pcm.format().rate_hz());
            let mut part = SyncPcmChunk::with_bytes(
                SyncTimeval::from_usec(pcm.start_usec().saturating_add(offset_us)),
                pcm.data.slice(range.start * frame_bytes..range.end * frame_bytes),
                pcm.format(),
            );
            part.source_time = time;
            part.overlay_gain = pcm.overlay_gain;
            publish(part);
        }
    }
}

/// Zone 级音频广播 producer。
///
/// # 生命周期
///
/// - `start_zone_producer()` 创建 broadcast channel 并启动 producer task
/// - 返回的 `broadcast::Sender` 供 per-device consumer subscribe
/// - `stop_flag` 设为 true 后 producer 退出，broadcast channel 关闭
pub(super) enum MixerCommand {
    Install(InputLane, uuid::Uuid, BufferedInput),
    RestoreOverlay(uuid::Uuid, BufferedInput, tokio_util::sync::CancellationToken),
    Finish,
    Remove(InputLane, uuid::Uuid),
    Settings(lianyin_share::structs::audio_input::ZoneMixingSettings),
}

#[derive(Default)]
pub(super) struct PreparedBroadcastPrefix {
    /// Typed media starting at offset zero, including any codec trim and source observations.
    pub(super) chunks: Vec<SyncPcmChunk>,
    pub(super) frames: u64,
    pub(super) end_offset_us: i64,
    /// The source completed normally with this prefix as its entire remaining media.
    pub(super) eof: bool,
}

impl PreparedBroadcastPrefix {
    /// The live subscription follows the staged prefix and receives any
    /// remaining chunks from this batch when the Zone opens its gate.
    pub(super) fn staged(&self, remote: bool) -> anyhow::Result<(&[SyncPcmChunk], bool, i64)> {
        use lianyin_share::structs::sync_types::{
            SYNC_WIRE_CHUNK_HEADER_LEN, SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN, SYNC_WIRE_SOURCE_TIME_MAX_LEN,
        };

        let mut spans = 0;
        let mut frames = 0_u64;
        let framing = 4 + SYNC_WIRE_CHUNK_HEADER_LEN;
        let mut wire_bytes = usize::from(self.eof) * framing;
        let mut count = 0;
        let mut duration_us = 0;
        for chunk in &self.chunks {
            let semantics = chunk.validate_semantics()?;
            frames += u64::from(semantics.frame_count);
            spans += chunk.decoded_span_count();
            if spans > PREFIX_SPAN_LIMIT || frames > prepared_frame_limit(chunk.format(), chunk.is_opus()) as u64 {
                break;
            }
            if remote {
                let payload = if chunk.is_opus() {
                    chunk.to_opus_wire(count == 0)?.len()
                } else {
                    chunk.data.len()
                };
                let trailer = usize::from(chunk.source_time.is_some()) * SYNC_WIRE_SOURCE_TIME_MAX_LEN;
                wire_bytes += framing + payload + trailer;
                if payload > SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN || wire_bytes > BODY_HARD_BYTES {
                    break;
                }
            }
            count += 1;
            duration_us = chunk
                .opus_presented_end_us()
                .unwrap_or_else(|| chunk.start_usec() + semantics.duration_usec);
        }
        anyhow::ensure!(
            count > 0 || self.chunks.is_empty(),
            "the first audio packet exceeds output preparation capacity"
        );
        Ok((
            &self.chunks[..count],
            self.eof && count == self.chunks.len(),
            duration_us,
        ))
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
pub(super) enum BroadcastPrefixError {
    #[error("the requested prefix window must contain audio")]
    InvalidWindow,
    #[error("the Zone producer has already started broadcasting")]
    Unavailable,
    #[error("the Zone producer was cancelled")]
    Cancelled,
    /// The existing gate can still commit the zero-frame natural terminal at its origin.
    #[error("the source completed without any media to prepare")]
    Empty,
    #[error(transparent)]
    Source(PlaybackSourceFailure),
}

pub(super) type BroadcastPrefixResult = Result<Arc<PreparedBroadcastPrefix>, BroadcastPrefixError>;

#[derive(Default)]
struct BroadcastProgress {
    minimum_frames: AtomicUsize,
    published_end_us: AtomicI64,
}

#[derive(Clone)]
pub(super) struct BroadcastPrefixHandle {
    progress: Arc<BroadcastProgress>,
    maximum_frames: usize,
    result: watch::Receiver<Option<BroadcastPrefixResult>>,
}

impl BroadcastPrefixHandle {
    pub(super) fn published_end_us(&self) -> Option<i64> {
        let end = self.progress.published_end_us.load(Ordering::Relaxed);
        (end > 0).then_some(end)
    }

    /// Prepare one bounded prefix before release. A retried admission reuses its actual range.
    pub(super) async fn prepare(&self, minimum_frames: usize) -> BroadcastPrefixResult {
        let minimum_frames = minimum_frames.min(self.maximum_frames);
        if minimum_frames == 0 {
            return Err(BroadcastPrefixError::InvalidWindow);
        }
        let _ = self
            .progress
            .minimum_frames
            .compare_exchange(0, minimum_frames, Ordering::AcqRel, Ordering::Acquire);
        let mut result = self.result.clone();
        let prepared = result
            .wait_for(Option::is_some)
            .await
            .map_err(|_| BroadcastPrefixError::Cancelled)?;
        prepared.clone().unwrap_or(Err(BroadcastPrefixError::Cancelled))
    }
}

struct BroadcastPublication<'a> {
    timeline: &'a std::sync::Mutex<InputTimeline>,
    queue_input: Option<uuid::Uuid>,
    progress: &'a BroadcastProgress,
    tx: &'a broadcast::Sender<SyncPcmChunk>,
    stop: &'a AtomicBool,
    offset_us: Option<i64>,
    prepared: PreparedBroadcastPrefix,
    /// Only unpublished media moves. The prepared origin and issued packets stay fixed.
    file_delay_us: i64,
    final_boundary_us: i64,
    pacing: PcmPacer,
    file_pacing: FilePacing,
}

impl<'a> BroadcastPublication<'a> {
    fn new(
        timeline: &'a std::sync::Mutex<InputTimeline>,
        queue_input: Option<uuid::Uuid>,
        progress: &'a BroadcastProgress,
        tx: &'a broadcast::Sender<SyncPcmChunk>,
        stop: &'a AtomicBool,
        committed_origin: Option<i64>,
    ) -> Self {
        Self {
            timeline,
            queue_input,
            progress,
            tx,
            stop,
            offset_us: committed_origin.map(|_| 0),
            prepared: PreparedBroadcastPrefix::default(),
            file_delay_us: 0,
            final_boundary_us: committed_origin.unwrap_or_default(),
            pacing: PcmPacer::default(),
            file_pacing: FilePacing::default(),
        }
    }

    fn presentation_origin_us(&self) -> Option<i64> {
        self.offset_us.map(|offset| offset.saturating_add(self.file_delay_us))
    }

    fn emit(&mut self, chunk: SyncPcmChunk) {
        let semantics = chunk
            .validate_semantics()
            .expect("the mixer and encoder emit whole Zone frames");
        let encoded_end = chunk.opus_presented_end_us();
        if self.offset_us.is_some()
            && let Some(end_us) = encoded_end
        {
            self.pace(chunk.start_usec()..end_us);
        }
        let now = monotonic_usec();
        let mut timeline = self.timeline.lock().unwrap_or_else(|e| e.into_inner());
        if timeline.file_pending
            && let Some(origin) = self.presentation_origin_us()
        {
            let at = chunk.start_usec().saturating_add(origin);
            let delay = timeline.timing.file_resume_delay_us(at, now);
            if delay > 0 {
                self.file_delay_us = self.file_delay_us.saturating_add(delay);
                self.pacing = PcmPacer::starting_at(chunk.start_usec(), now);
            }
        }
        let start = chunk.start_usec().saturating_add(self.file_delay_us);
        let end = encoded_end.map_or_else(
            || start.saturating_add(semantics.duration_usec),
            |end| end.saturating_add(self.file_delay_us),
        );
        timeline.record_chunk(start, u64::from(semantics.frame_count), now);
        if let Some(id) = self.queue_input {
            if let Some(boundary) = timeline.last_chunk_input_end_us(id, end) {
                self.final_boundary_us = boundary;
            }
        } else {
            self.final_boundary_us = end;
        }
        drop(timeline);
        if let Some(offset) = self.presentation_origin_us() {
            self.send(chunk, offset);
        } else {
            self.prepared.frames += u64::from(semantics.frame_count);
            self.prepared.end_offset_us = end;
            self.prepared.chunks.push(chunk);
        }
    }

    fn release(&mut self, prefix: &PreparedBroadcastPrefix, origin_us: i64, lead_us: i64) {
        self.offset_us = Some(origin_us);
        // Keep the prepared lead when a warm output starts on its next callback.
        // A player needs every frame in that callback before any of it sounds.
        self.pacing = if lead_us > 0 {
            PcmPacer::starting_at(lead_us, monotonic_usec().min(origin_us))
        } else {
            PcmPacer::default()
        };
        for chunk in &prefix.chunks {
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            // Prepared outputs already have these frames. Publish the same
            // batch to other subscribers before pacing the first new frame.
            self.send(chunk.clone(), origin_us);
        }
    }

    fn pace(&mut self, media: std::ops::Range<i64>) {
        // Follow media timestamps. The first Opus packet may be shorter than
        // the input block after trimming codec lookahead.
        let now = monotonic_usec();
        let origin = self.presentation_origin_us();
        let deadline = self.pacing.deadline(media, now, origin, self.file_pacing);
        if now < deadline {
            std::thread::sleep(Duration::from_micros((deadline - now) as u64));
        }
    }

    // Wait for Install or Finish at most one block. Use the absolute
    // deadline so wake-up delays do not accumulate between two inputs.
    fn command_timeout(fill_at: Option<i64>) -> Duration {
        let block = PRECISE_PRODUCER_CHUNK_US as i64;
        let wait = fill_at.map_or(block, |due| {
            due.saturating_add(block)
                .saturating_sub(monotonic_usec())
                .clamp(0, block)
        });
        Duration::from_micros(wait as u64)
    }

    fn send(&self, mut chunk: SyncPcmChunk, offset_us: i64) {
        if !self.stop.load(Ordering::Acquire) {
            chunk.offset_presentation(offset_us);
            // Use the same timestamp and final fragment as the receiver. A
            // prepared prefix does not count until released to the broadcast.
            // EOF has no media time. Keep the last data boundary for
            // outputs still draining, including a receiver blocked at EOF.
            let end = (!chunk.data.is_empty()).then(|| {
                chunk
                    .opus_presented_end_us()
                    .unwrap_or_else(|| chunk.start_usec().saturating_add(chunk.duration_usec()))
            });
            if self.tx.send(chunk).is_ok()
                && let Some(end) = end
            {
                self.progress.published_end_us.store(end, Ordering::Relaxed);
            }
        }
    }
}

pub(super) struct ZoneBroadcastProducer {
    pub(super) input_id: Option<uuid::Uuid>,
    pub(super) commands: std::sync::mpsc::Sender<MixerCommand>,
    pub(super) timeline: Arc<std::sync::Mutex<InputTimeline>>,
    /// broadcast sender（Zone 级持有，供设备 subscribe）
    pub chunk_tx: broadcast::Sender<SyncPcmChunk>,
    pub(super) prefix: BroadcastPrefixHandle,
    /// producer task handle
    pub(super) handle: tokio::task::JoinHandle<()>,
}

impl ZoneBroadcastProducer {
    /// 启动 Zone 级 producer。
    ///
    /// Producer 消费输入的原生采样率并分块，不经 SRC。
    /// 返回 broadcast::Sender 供 per-device consumer subscribe +
    /// HTTP ingress 保持已冻结的 runtime transport 格式；
    /// 设备输出格式适配仍只由 canonical Sendspin `SyncedPlayer` 持有。
    #[cfg(test)]
    pub(super) fn start(
        input: AudioInput,
        tasks: &SourceWorkerTasks,
        stop_flag: Arc<AtomicBool>,
        push_gate: Arc<AtomicBool>,
        origin_zone_us: Arc<std::sync::atomic::AtomicI64>,
        zone: ractor::ActorRef<crate::music_player::types::ZoneMessage>,
        terminal_scope: Arc<std::sync::OnceLock<crate::music_player::zone_audio_hub::PreciseSourceTerminalScope>>,
    ) -> Self {
        let format = input.format();
        let input = BufferedInput::decoded(input, format, tasks).expect("fixture PCM format");
        Self::start_buffered(
            input,
            TransportProfile::Pcm,
            stop_flag,
            push_gate,
            origin_zone_us,
            zone,
            terminal_scope,
        )
    }

    pub(super) fn start_buffered(
        input: BufferedInput,
        profile: TransportProfile,
        stop_flag: Arc<AtomicBool>,
        push_gate: Arc<AtomicBool>,
        origin_zone_us: Arc<std::sync::atomic::AtomicI64>,
        zone: ractor::ActorRef<crate::music_player::types::ZoneMessage>,
        terminal_scope: Arc<std::sync::OnceLock<crate::music_player::zone_audio_hub::PreciseSourceTerminalScope>>,
    ) -> Self {
        let mut mixer = ZoneAudioMixer::new(input.format());
        let input_id = uuid::Uuid::now_v7();
        mixer.install(InputLane::Background, input_id, input);
        Self::start_mixer(
            mixer,
            profile,
            Some(input_id),
            stop_flag,
            push_gate,
            origin_zone_us,
            zone,
            terminal_scope,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_mixer(
        mut mixer: ZoneAudioMixer,
        profile: TransportProfile,
        queue_input: Option<uuid::Uuid>,
        stop_flag: Arc<AtomicBool>,
        push_gate: Arc<AtomicBool>,
        origin_zone_us: Arc<std::sync::atomic::AtomicI64>,
        zone: ractor::ActorRef<crate::music_player::types::ZoneMessage>,
        terminal_scope: Arc<std::sync::OnceLock<crate::music_player::zone_audio_hub::PreciseSourceTerminalScope>>,
    ) -> Self {
        let stream_format = mixer.format();
        let (chunk_tx, _) = broadcast::channel::<SyncPcmChunk>(256);
        let tx_for_producer = chunk_tx.clone();
        crate::music_player::sync::stop_registry::register_stop_flag(&stop_flag);
        let stop_flag_clone = stop_flag;
        let push_gate_clone = push_gate;
        let (commands, receiver) = std::sync::mpsc::channel();
        let progress = Arc::new(BroadcastProgress::default());
        let (prepared_result, result) = watch::channel(None);
        let prefix = BroadcastPrefixHandle {
            progress: Arc::clone(&progress),
            maximum_frames: prepared_frame_limit(stream_format, false),
            result,
        };
        let mut input_timeline = InputTimeline::new(stream_format.rate_hz());
        input_timeline.prepared_origins = mixer.prepared_origins();
        let timeline = Arc::new(std::sync::Mutex::new(input_timeline));
        let producer_timeline = timeline.clone();
        let handle = tokio::task::spawn_blocking(move || {
            let mut mix_quality =
                crate::music_player::quality::mixing::MixReporter::producer(Arc::clone(&terminal_scope));
            let mut pcm = crate::music_player::pcm_processing::PcmMixer::new(
                stream_format,
                Some(Arc::clone(&mix_quality.signal)),
            );
            use std::panic::{AssertUnwindSafe, catch_unwind};

            let mut outcome = unobserved_failure();
            let mut final_boundary_us = origin_zone_us.load(Ordering::Acquire).max(0);
            let mut presentation_offset_us = 0;
            let result = catch_unwind(AssertUnwindSafe(|| {
                let preparation_target = loop {
                    if stop_flag_clone.load(Ordering::Acquire) {
                        outcome = PlaybackSourceOutcome::Cancelled;
                        tracing::debug!("ZoneBroadcastProducer: gate 前停止");
                        return;
                    }
                    if push_gate_clone.load(Ordering::Acquire) {
                        break None;
                    }
                    let frames = progress.minimum_frames.load(Ordering::Acquire);
                    if frames > 0 {
                        break Some(frames);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };

                let track_rate = stream_format.rate_hz();
                let channels = stream_format.channels;

                let initially_committed = preparation_target.is_none();
                let render_origin_us = if initially_committed {
                    prepared_result.send_replace(Some(Err(BroadcastPrefixError::Unavailable)));
                    let origin = origin_zone_us.load(Ordering::Acquire);
                    if origin < 0 {
                        tracing::error!("ZoneBroadcastProducer: committed origin was not armed before gate open");
                        return;
                    }
                    origin
                } else {
                    producer_timeline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_presentation_origin(None);
                    0
                };
                final_boundary_us = render_origin_us;
                let Some(chunk_samples) = producer_input_buffer_samples(track_rate, channels as usize) else {
                    tracing::error!(
                        track_rate,
                        channels,
                        "ZoneBroadcastProducer: canonical input buffer size overflow"
                    );
                    return;
                };
                let chunk_frames = chunk_samples / usize::from(channels);
                let mut encoder = match profile {
                    TransportProfile::Pcm => None,
                    TransportProfile::Opus => match ZoneOpusEncoder::new(channels) {
                        Ok(encoder) => Some(encoder),
                        Err(error) => {
                            tracing::error!(%error, "cannot start zone Opus encoder");
                            return;
                        }
                    },
                };
                let mut publication = BroadcastPublication::new(
                    &producer_timeline,
                    queue_input,
                    &progress,
                    &tx_for_producer,
                    &stop_flag_clone,
                    initially_committed.then_some(render_origin_us),
                );
                let notify_input = |event| {
                    let _ = zone.cast(crate::music_player::types::ZoneMessage::AudioInputEvent(
                        stop_flag_clone.clone(),
                        event,
                    ));
                };
                let release_prefix = |publication: &mut BroadcastPublication<'_>,
                                      mixer: &mut ZoneAudioMixer,
                                      events: &mut Vec<InputEvent>,
                                      eof| {
                    let mut prepared = std::mem::take(&mut publication.prepared);
                    prepared.eof = eof;
                    let prepared = Arc::new(prepared);
                    let result = if prepared.frames == 0 {
                        Err(BroadcastPrefixError::Empty)
                    } else {
                        Ok(prepared.clone())
                    };
                    prepared_result.send_replace(Some(result));

                    while !push_gate_clone.load(Ordering::Acquire) && !stop_flag_clone.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if stop_flag_clone.load(Ordering::Acquire) {
                        return None;
                    }
                    let origin_us = origin_zone_us.load(Ordering::Acquire);
                    if origin_us < 0 {
                        tracing::error!("ZoneBroadcastProducer: committed origin was not armed before gate open");
                        return None;
                    }
                    prepared_result.send_replace(Some(Err(BroadcastPrefixError::Unavailable)));
                    let timing = {
                        let mut timeline = producer_timeline.lock().unwrap_or_else(|e| e.into_inner());
                        timeline.set_presentation_origin(Some(origin_us));
                        timeline.timing
                    };
                    mixer.set_presenting(timing.presenting);
                    let lead_us = if timing.read_ahead(mixer.file_mix()).is_some() {
                        prepared.end_offset_us
                    } else {
                        0
                    };
                    publication.release(&prepared, origin_us, lead_us);
                    if stop_flag_clone.load(Ordering::Acquire) {
                        return None;
                    }
                    for event in events.drain(..) {
                        notify_input(event);
                    }
                    Some(origin_us)
                };
                let mut prepared_events = Vec::new();
                // Throttle source reads before there is a committed presentation origin.
                let mut produced_frames = 0_u64;
                'produce: loop {
                    if stop_flag_clone.load(Ordering::Acquire) {
                        outcome = PlaybackSourceOutcome::Cancelled;
                        return;
                    }
                    let preparing = publication.offset_us.is_none();
                    if !preparing && !push_gate_clone.load(Ordering::Acquire) {
                        mixer.set_presenting(false);
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    let mut deliver_input_event = |event| {
                        if preparing {
                            prepared_events.push(event);
                        } else {
                            notify_input(event);
                        }
                    };
                    let (timing, file_pending) = {
                        let timeline = producer_timeline.lock().unwrap_or_else(|err| err.into_inner());
                        (timeline.timing, timeline.file_pending)
                    };
                    let start_us =
                        render_origin_us.saturating_add((produced_frames * 1_000_000 / u64::from(track_rate)) as i64);
                    let presentation_us = publication
                        .presentation_origin_us()
                        .map(|origin| start_us.saturating_add(origin));
                    let fill_at = presentation_us
                        .filter(|_| produced_frames > 0)
                        .map(|at| FilePacing::deadline(at, timing.file.mix_lead_us.max(FILE_RENDER_LEAD_US)));
                    // The Zone finishes an idle stream unless its next input is preparing.
                    let first = if mixer.has_inputs() {
                        None
                    } else {
                        match receiver.recv_timeout(BroadcastPublication::command_timeout(fill_at)) {
                            Ok(command) => Some(command),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if fill_at.is_some() => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                outcome = PlaybackSourceOutcome::Cancelled;
                                return;
                            }
                        }
                    };
                    for command in first.into_iter().chain(receiver.try_iter()) {
                        let event = match command {
                            MixerCommand::Finish => {
                                outcome = if preparing {
                                    PlaybackSourceOutcome::Cancelled
                                } else {
                                    PlaybackSourceOutcome::Completed
                                };
                                break 'produce;
                            }
                            MixerCommand::Install(lane, id, input) => mixer.install(lane, id, input),
                            MixerCommand::RestoreOverlay(id, input, cancellation) => {
                                if cancellation.is_cancelled() {
                                    continue;
                                }
                                mixer.install(InputLane::Overlay, id, input)
                            }
                            MixerCommand::Remove(lane, id) => mixer.remove(lane, id),
                            MixerCommand::Settings(settings) => {
                                mixer.set_duck_gain(f32::from(settings.background_percent) / 100.0);
                                None
                            }
                        };
                        if let Some(event) = event {
                            deliver_input_event(event);
                        }
                    }
                    let file_mix = mixer.file_mix();
                    let read_ahead = timing.read_ahead(file_mix);
                    publication.file_pacing = read_ahead.unwrap_or_default();
                    mixer.set_presenting(timing.presenting && !preparing);
                    if let Some(limit) = timing.limit
                        && let Some(presentation) = presentation_us
                    {
                        let lead = crate::music_player::zone_audio::latency::producer_lead_ms(limit) as i64 * 1_000;
                        let wait_us = presentation.saturating_sub(lead).saturating_sub(monotonic_usec());
                        if wait_us > 0 {
                            // Read live sources close to playout. Revisit commands each chunk while waiting.
                            std::thread::sleep(Duration::from_micros((wait_us as u64).min(PRECISE_PRODUCER_CHUNK_US)));
                            continue;
                        }
                    }
                    let render_frames = if let Some(target) = preparation_target
                        && preparing
                        && encoder.is_none()
                    {
                        chunk_frames.min(target.saturating_sub(produced_frames as usize))
                    } else {
                        chunk_frames
                    };
                    let waiting_for_lane = !mixer.has_inputs() && fill_at.is_some();
                    let block = mixer.render_block(&mut pcm, render_frames).and_then(|mut block| {
                        if queue_input.is_some() || !(block.pending || waiting_for_lane) {
                            return Ok(block);
                        }
                        // Keep live uploads and the idle output between requests
                        // continuous. All finite sources can wait without padding.
                        let live_gap = block.pending && file_mix.is_none();
                        let due = waiting_for_lane && fill_at.is_some_and(|deadline| deadline <= monotonic_usec());
                        if live_gap || due {
                            block.samples = mixer.bridge_gap(&mut pcm, render_frames)?;
                            block.pending = false;
                        }
                        Ok(block)
                    });
                    let mut rendered = match block {
                        Ok(rendered) => rendered,
                        Err(error) => {
                            tracing::warn!(%error, "cannot prepare the zone PCM mixer");
                            return;
                        }
                    };
                    mix_quality.report(false);
                    let background_terminal = rendered.events.iter().find_map(|event| match event {
                        InputEvent::Finished {
                            id,
                            outcome,
                            last_frame,
                            ..
                        } if Some(*id) == queue_input => Some((*outcome, last_frame.unwrap_or(0))),
                        _ => None,
                    });
                    // A render can observe EOS after consuming valid frames in
                    // this same block. Submit that prefix before reporting EOF;
                    // any following overlay-only frames belong to no background.
                    let rendered_frames = rendered.samples.len() / usize::from(channels);
                    let frames = background_terminal.map_or(rendered_frames, |(_, end)| {
                        rendered_frames.min(end.saturating_sub(produced_frames) as usize)
                    });
                    if rendered.pending
                        && file_mix.is_some()
                        && !file_pending
                        && fill_at.is_some()
                        && background_terminal.is_none()
                    {
                        producer_timeline.lock().unwrap_or_else(|e| e.into_inner()).file_pending = true;
                    }
                    if frames > 0 {
                        let end_frame = produced_frames + frames as u64;
                        producer_timeline
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_inputs(rendered.source_times.into_iter().filter_map(|mut span| {
                                span.frames = span.frames.min(end_frame.saturating_sub(span.frame));
                                (span.frames > 0).then_some(span)
                            }));
                        if frames < rendered_frames {
                            rendered.samples = Arc::from(&rendered.samples[..frames * usize::from(channels)]);
                        }
                        if (preparing && read_ahead.is_none()) || (!preparing && encoder.is_none()) {
                            let duration_us = frames as i64 * 1_000_000 / i64::from(track_rate);
                            publication.pace(start_us..start_us.saturating_add(duration_us));
                        }
                        let mut encode_error = None;
                        send_pcm_chunk(
                            SyncPcmChunk::from_samples(
                                SyncTimeval::from_usec(start_us),
                                rendered.samples,
                                stream_format,
                            ),
                            &producer_timeline,
                            produced_frames,
                            |chunk| match encoder.as_mut() {
                                Some(encoder) if encode_error.is_none() => {
                                    encode_error = encoder.push(chunk, |packet| publication.emit(packet)).err();
                                }
                                Some(_) => {}
                                None => publication.emit(chunk),
                            },
                        );
                        if let Some(error) = encode_error {
                            tracing::error!(%error, "zone Opus encoding failed");
                            break;
                        }
                        produced_frames += frames as u64;
                        final_boundary_us = publication.final_boundary_us;
                    }
                    for event in rendered.events {
                        let is_queue = matches!(&event, InputEvent::Started { id, .. } | InputEvent::Finished { id, .. }
                            | InputEvent::Interrupted { id, .. } if Some(*id) == queue_input);
                        if !is_queue {
                            deliver_input_event(event);
                        }
                    }
                    if let Some((terminal, _)) = background_terminal {
                        outcome = terminal;
                        break;
                    }
                    // During preparation input events are held until commit.
                    // Flush a short final prefix instead of waiting for the Zone.
                    if preparing && !mixer.has_inputs() {
                        outcome = PlaybackSourceOutcome::Completed;
                        break;
                    }
                    if preparing
                        && preparation_target.is_some_and(|frames| {
                            publication.prepared.frames >= frames as u64
                                || publication.prepared.chunks.len() >= PREFIX_SPAN_LIMIT
                        })
                    {
                        let Some(origin_us) = release_prefix(&mut publication, &mut mixer, &mut prepared_events, false)
                        else {
                            return;
                        };
                        presentation_offset_us = origin_us;
                    }
                    if rendered.pending || (preparing && frames == 0) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }

                if outcome == PlaybackSourceOutcome::Cancelled || stop_flag_clone.load(Ordering::Acquire) {
                    return;
                }
                if let Some(encoder) = &mut encoder {
                    if let Err(error) = encoder.finish(|packet| publication.emit(packet)) {
                        tracing::error!(%error, "flushing zone Opus tail failed");
                        if outcome == PlaybackSourceOutcome::Completed {
                            outcome = unobserved_failure();
                        }
                    }
                    final_boundary_us = publication.final_boundary_us;
                }
                producer_timeline.lock().unwrap_or_else(|e| e.into_inner()).file_pending = false;
                if publication.offset_us.is_none() {
                    if outcome != PlaybackSourceOutcome::Completed {
                        return;
                    }
                    let Some(origin_us) = release_prefix(&mut publication, &mut mixer, &mut prepared_events, true)
                    else {
                        outcome = unobserved_failure();
                        return;
                    };
                    presentation_offset_us = origin_us;
                }
                publication.send(
                    SyncPcmChunk::new(SyncTimeval::from_usec(0), Vec::new(), stream_format),
                    0,
                );

                tracing::info!(
                    terminal_scope_present = terminal_scope.get().is_some(),
                    "ZoneBroadcastProducer: 曲目解码完成"
                );
            }));

            if let Err(panic_err) = result {
                tracing::error!(?panic_err, "ZoneBroadcastProducer panic");
            }
            if stop_flag_clone.load(Ordering::Acquire) {
                outcome = PlaybackSourceOutcome::Cancelled;
            }
            prepared_result.send_if_modified(|result| {
                if result.is_some() && outcome != PlaybackSourceOutcome::Cancelled {
                    return false;
                }
                let error = match outcome {
                    PlaybackSourceOutcome::Completed => BroadcastPrefixError::Empty,
                    PlaybackSourceOutcome::Failed(failure) => BroadcastPrefixError::Source(failure),
                    PlaybackSourceOutcome::Cancelled => BroadcastPrefixError::Cancelled,
                };
                *result = Some(Err(error));
                true
            });
            if let Some(scope) = terminal_scope.get().copied() {
                use crate::music_player::types::{PreciseExecutionEvent, ZoneMessage};
                let final_boundary_zone_us = final_boundary_us.saturating_add(presentation_offset_us);
                let event = match outcome {
                    PlaybackSourceOutcome::Completed => Some(PreciseExecutionEvent::SourceFinished {
                        execution_id: scope.execution_id,
                        track_id: scope.track_id,
                        authority_revision: scope.authority_revision,
                        final_boundary_zone_us,
                    }),
                    PlaybackSourceOutcome::Failed(failure) => Some(PreciseExecutionEvent::SourceFailed {
                        execution_id: scope.execution_id,
                        track_id: scope.track_id,
                        authority_revision: scope.authority_revision,
                        final_boundary_zone_us,
                        failure,
                    }),
                    PlaybackSourceOutcome::Cancelled => None,
                };
                if let Some(event) = event {
                    let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(event));
                }
            }
            // EOF: drop sender 通知所有 consumer
            drop(tx_for_producer);
        });

        Self {
            input_id: queue_input,
            commands,
            timeline,
            chunk_tx,
            prefix,
            handle,
        }
    }
}

#[cfg(test)]
mod source_outcome_tests {
    use ractor::Actor;

    use super::*;
    use crate::music_player::types::{PreciseExecutionEvent, ZoneMessage};
    struct Events;
    #[ractor::async_trait]
    impl ractor::Actor for Events {
        type Msg = ZoneMessage;
        type State = tokio::sync::mpsc::UnboundedSender<PreciseExecutionEvent>;
        type Arguments = Self::State;
        async fn pre_start(
            &self,
            _: ractor::ActorRef<Self::Msg>,
            state: Self::Arguments,
        ) -> Result<Self::State, ractor::ActorProcessingErr> {
            Ok(state)
        }
        async fn handle(
            &self,
            _: ractor::ActorRef<Self::Msg>,
            message: Self::Msg,
            state: &mut Self::State,
        ) -> Result<(), ractor::ActorProcessingErr> {
            if let ZoneMessage::PreciseExecutionEvent(event) = message {
                let _ = state.send(event);
            }
            Ok(())
        }
    }
    // T1: use the production publication boundary and inspect the actual
    // broadcast fragments, including their independently rounded timestamps.
    #[test]
    fn submitted_background_tail_uses_source_time_fragments() {
        use crate::music_player::audio_input::timed::{InputTime, SourceClock};
        use crate::music_player::zone_audio::{InputSpan, timeline::InputTimeline};
        for (background_frames, expected_tail) in [(220, 1_019_953), (110, 1_009_976)] {
            let format = SyncSampleFormat::new(11_025, 32, 1);
            let mut timeline = InputTimeline::new(format.rate_hz());
            timeline.timing.carry_source_time = true;
            timeline.record_inputs([
                InputSpan {
                    id: uuid::Uuid::from_u128(1),
                    frame: 0,
                    input_frame: 0,
                    frames: background_frames,
                    time: InputTime::Paced,
                    clock: SourceClock::Local,
                },
                InputSpan {
                    id: uuid::Uuid::from_u128(2),
                    frame: 1,
                    input_frame: 0,
                    frames: 219,
                    time: InputTime::Received {
                        first_frame_us: 500_000,
                    },
                    clock: SourceClock::Local,
                },
            ]);
            let timeline = std::sync::Mutex::new(timeline);
            let samples: Arc<[f32]> = (0..220).map(|frame| frame as f32 / 256.0).collect();
            let expected = samples.clone();
            let (tx, mut rx) = broadcast::channel(4);
            let mut pcm = SyncPcmChunk::from_samples(SyncTimeval::from_usec(1_000_000), samples, format);
            pcm.overlay_gain = Some(37);
            let progress = BroadcastProgress::default();
            let stop = AtomicBool::new(false);
            let mut publication = BroadcastPublication::new(
                &timeline,
                Some(uuid::Uuid::from_u128(1)),
                &progress,
                &tx,
                &stop,
                Some(1_000_000),
            );
            send_pcm_chunk(pcm, &timeline, 0, |chunk| publication.emit(chunk));
            let mut chunks = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                chunks.push(chunk);
            }
            let actual: Vec<_> = chunks
                .iter()
                .flat_map(|chunk| {
                    chunk
                        .data
                        .chunks_exact(4)
                        .map(|sample| f32::from_le_bytes(sample.try_into().unwrap()))
                })
                .collect();
            assert_eq!(
                actual.as_slice(),
                expected.as_ref(),
                "publication retains every sample in order"
            );
            assert_eq!(chunks.len(), if background_frames == 220 { 2 } else { 3 });
            assert!(
                chunks.iter().all(|chunk| chunk.overlay_gain == Some(37)),
                "every timed fragment preserves its overlay gain"
            );
            let last_background = &chunks[1];
            let actual_tail = last_background.start_usec() + last_background.duration_usec();
            assert_eq!(actual_tail, expected_tail, "independent 11,025 Hz fragment endpoint");
            assert_eq!(publication.final_boundary_us, actual_tail);
            let last = chunks.last().unwrap();
            let published_end_us = progress.published_end_us.load(Ordering::Relaxed);
            assert_eq!(published_end_us, last.start_usec() + last.duration_usec());
            if background_frames == 110 {
                assert!(
                    published_end_us > actual_tail,
                    "later overlay-only frames do not extend background EOF"
                );
            }
        }
    }

    #[test]
    fn file_broadcast_honors_the_output_callback_lead() {
        let origin = Some(1_000_000);
        let now = 1_050_000;
        let mut pacing = PcmPacer::starting_at(0, 920_000);
        use crate::music_player::zone_audio::{FileMix, latency::ProducerTiming};
        let mut file = FilePacing {
            mix_lead_us: 40_000,
            refill_until_us: None,
        };
        let next = 300_000..320_000;
        assert_eq!(pacing.deadline(next.clone(), now, origin, file), 1_220_000);
        file.mix_lead_us = 230_000;
        assert_eq!(pacing.deadline(next.clone(), now, origin, file), 1_070_000);
        file.refill_until_us = Some(1_320_000);
        let timing = ProducerTiming {
            file,
            ..Default::default()
        };
        assert_eq!(timing.file_resume_delay_us(1_300_000, now), 0, "still renderable");
        let background = Some(FileMix::Background);
        let overlay = timing.read_ahead(Some(FileMix::WithOverlay)).unwrap();
        let manual = ProducerTiming {
            limit: std::num::NonZeroU32::new(200),
            ..timing
        };
        assert!(manual.read_ahead(background).is_none());
        assert_eq!(pacing.deadline(next.clone(), now, origin, overlay), 1_070_000);
        assert_eq!(
            pacing.deadline(next.clone(), now, origin, timing.read_ahead(None).unwrap_or_default()),
            1_220_000
        );
        let file = timing.read_ahead(background).unwrap();
        assert_eq!(pacing.deadline(300_000..320_001, now, origin, file), 1_070_000);
        assert_eq!(pacing.deadline(next, now, origin, file), now);
        assert_eq!(pacing.deadline(320_000..340_000, now, origin, file), now + 20_000);
    }

    #[test]
    fn prepared_audio_is_published_as_a_batch() {
        let format = SyncSampleFormat::new(8_000, 32, 1);
        let samples: Arc<[f32]> = vec![0.25; 160].into();
        let prefix = PreparedBroadcastPrefix {
            chunks: (0..20)
                .map(|index| {
                    SyncPcmChunk::from_samples(SyncTimeval::from_usec(index * 20_000), samples.clone(), format)
                })
                .collect(),
            frames: 3_200,
            end_offset_us: 400_000,
            eof: false,
        };
        let (tx, mut receiver) = broadcast::channel(prefix.chunks.len());
        let progress = BroadcastProgress::default();
        let timeline = std::sync::Mutex::new(InputTimeline::new(format.rate_hz()));
        let stop = AtomicBool::new(false);
        let mut publication = BroadcastPublication::new(&timeline, None, &progress, &tx, &stop, None);

        let released_at = monotonic_usec();
        let origin_us = released_at + 1_000_000;
        publication.release(&prefix, origin_us, 0);
        publication.send(SyncPcmChunk::new(SyncTimeval::from_usec(0), Vec::new(), format), 0);
        assert_eq!(
            progress.published_end_us.load(Ordering::Relaxed),
            origin_us + prefix.end_offset_us
        );

        assert!(
            monotonic_usec() - released_at < prefix.end_offset_us / 2,
            "replaying a ready prefix delayed the next unsent audio"
        );
        for index in 0..20 {
            assert_eq!(receiver.try_recv().unwrap().start_usec(), origin_us + index * 20_000);
        }
    }

    #[tokio::test]
    async fn prefix_follows_source_pace_from_queue_and_direct_input() {
        use crate::music_player::audio_input::timed::InputTime;

        let format = SyncSampleFormat::new(8_000, 32, 1);
        let tasks = SourceWorkerTasks::default();
        let (events, _received) = tokio::sync::mpsc::unbounded_channel();
        let (zone, actor) = Events::spawn(None, Events, events).await.unwrap();
        for (queued, file) in [(true, true), (false, true), (true, false), (false, false)] {
            let mut input = if file {
                BufferedInput::decoded(AudioInput::samples(vec![0.25; 4_000], format), format, &tasks).unwrap()
            } else {
                let (feed, input) = BufferedInput::channel(format).unwrap();
                tasks.register(tokio::spawn(async move {
                    for _ in 0..25 {
                        if feed.push(vec![0.25; 160], InputTime::Paced).await.is_err() {
                            return;
                        }
                    }
                    let _ = feed.finish(PlaybackSourceOutcome::Completed).await;
                }));
                input
            };
            input.prepare().await.unwrap();
            let id = uuid::Uuid::now_v7();
            let mut mixer = ZoneAudioMixer::new(format);
            mixer.install(InputLane::Background, id, input);
            let stop = Arc::new(AtomicBool::new(false));
            let producer = ZoneBroadcastProducer::start_mixer(
                mixer,
                TransportProfile::Pcm,
                queued.then_some(id),
                stop.clone(),
                Arc::new(AtomicBool::new(false)),
                Arc::new(std::sync::atomic::AtomicI64::new(0)),
                zone.clone(),
                Default::default(),
            );
            let start = std::time::Instant::now();
            let prefix = tokio::time::timeout(Duration::from_secs(2), producer.prefix.prepare(3_200)).await;
            let elapsed = start.elapsed();
            stop.store(true, Ordering::Release);
            producer.handle.await.unwrap();
            let prefix = prefix.unwrap().unwrap();
            assert_eq!(prefix.frames, 3_200);
            assert!(
                prefix
                    .chunks
                    .iter()
                    .flat_map(|c| c.data.chunks_exact(4))
                    .all(|s| f32::from_le_bytes(s.try_into().unwrap()) == 0.25)
            );
            if file {
                assert!(
                    elapsed < Duration::from_millis(300),
                    "400 ms of ready file audio took {elapsed:?}, queued={queued}"
                );
            } else {
                assert!(
                    elapsed >= Duration::from_millis(350),
                    "a buffered live burst ran ahead in {elapsed:?}, queued={queued}"
                );
            }
        }
        tasks.join(true).await;
        zone.stop(None);
        actor.await.unwrap();
    }

    // T2: a complete short tail can prepare before release and the legacy
    // broadcast receives those same blocks on the committed timeline.
    #[tokio::test]
    async fn native_producer_preserves_short_ready_blocks_and_media_tail() {
        for lane in [InputLane::Background, InputLane::Overlay] {
            assert_short_prefix(lane).await;
        }
    }

    async fn assert_short_prefix(lane: InputLane) {
        use crate::music_player::audio_input::timed::InputTime;
        use lianyin_share::structs::sync_types::PcmSourceTime;

        const RECEIVED_US: i64 = 500_000;
        let format = SyncSampleFormat::new(8_000, 32, 1);
        let (feed, mut input) = BufferedInput::channel(format).unwrap();
        feed.push(
            vec![0.25; 80],
            InputTime::Received {
                first_frame_us: RECEIVED_US,
            },
        )
        .await
        .unwrap();
        feed.push(vec![0.5; 40], InputTime::Paced).await.unwrap();
        feed.finish(PlaybackSourceOutcome::Completed).await.unwrap();
        input.prepare().await.unwrap();
        let (events, _received) = tokio::sync::mpsc::unbounded_channel();
        let (zone, actor) = Events::spawn(None, Events, events).await.unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(AtomicBool::new(false));
        let prepare_start_us = monotonic_usec();
        let origin_us = prepare_start_us + 60_000_000;
        let mut mixer = ZoneAudioMixer::new(format);
        let id = uuid::Uuid::now_v7();
        mixer.install(lane, id, input);
        let mut producer = ZoneBroadcastProducer::start_mixer(
            mixer,
            TransportProfile::Pcm,
            (lane == InputLane::Background).then_some(id),
            stop.clone(),
            gate.clone(),
            Arc::new(std::sync::atomic::AtomicI64::new(origin_us)),
            zone.clone(),
            Arc::new(std::sync::OnceLock::new()),
        );
        producer.timeline.lock().unwrap().timing.carry_source_time = true;
        let mut chunks = producer.chunk_tx.subscribe();
        let prefix = tokio::time::timeout(Duration::from_secs(2), producer.prefix.prepare(160)).await;
        let prepare_end_us = monotonic_usec();
        let before_release = chunks.try_recv();
        gate.store(true, Ordering::Release);
        let finished = tokio::time::timeout(Duration::from_secs(2), &mut producer.handle).await;
        if finished.is_err() {
            stop.store(true, Ordering::Release);
            let _ = (&mut producer.handle).await;
        }
        zone.stop(None);
        actor.await.unwrap();

        let prefix = prefix
            .expect("producer prepared before release")
            .expect("clean short tail");
        assert!(matches!(before_release, Err(broadcast::error::TryRecvError::Empty)));
        assert!(prefix.eof, "{lane:?} must end at the last source frame");
        assert_eq!(prefix.frames, 120);
        assert_eq!(prefix.end_offset_us, 15_000);
        assert_eq!(prefix.chunks.len(), 2);
        assert_eq!(prefix.chunks[0].start_usec(), 0);
        assert_eq!(prefix.chunks[1].start_usec(), 10_000);
        assert_eq!(
            prefix.chunks[0].source_time,
            Some(PcmSourceTime::Advancing(RECEIVED_US))
        );
        assert!(matches!(
            prefix.chunks[1].source_time,
            Some(PcmSourceTime::Advancing(time)) if (prepare_start_us..=prepare_end_us).contains(&time)
        ));
        assert!(finished.is_ok(), "finite native input exits its producer");
        let mut audio = Vec::new();
        while let Ok(chunk) = chunks.try_recv() {
            if !chunk.data.is_empty() {
                audio.push(chunk);
            }
        }
        assert_eq!(audio.len(), 2, "each short ready source block is delivered");
        assert_eq!(audio[0].data.len(), 80 * 4);
        assert_eq!(audio[1].data.len(), 40 * 4);
        assert_eq!(audio[0].start_usec(), origin_us);
        assert_eq!(audio[1].start_usec(), origin_us + 10_000);
        assert_eq!(audio[1].start_usec() + audio[1].duration_usec(), origin_us + 15_000);
        for (published, prepared) in audio.iter().zip(&prefix.chunks) {
            assert_eq!(published.data, prepared.data);
            assert_eq!(published.source_time, prepared.source_time);
        }
        assert!(
            audio[0]
                .data
                .chunks_exact(4)
                .all(|sample| f32::from_le_bytes(sample.try_into().unwrap()) == 0.25)
        );
        assert!(
            audio[1]
                .data
                .chunks_exact(4)
                .all(|sample| f32::from_le_bytes(sample.try_into().unwrap()) == 0.5)
        );
    }

    // T2: an input terminal may arrive after an overlay-only starvation gap.
    // The rendered overlay must never become evidence of the background's tail.
    #[tokio::test]
    async fn native_producer_background_tail_excludes_overlay_only_frames() {
        use crate::music_player::audio_input::timed::InputTime;
        use lianyin_share::structs::request::PlaybackSourceOutcome;
        let format = SyncSampleFormat::new(8_000, 32, 1);
        let (background, mut input) = BufferedInput::channel(format).unwrap();
        background.push(vec![0.25; 160], InputTime::Paced).await.unwrap();
        input.prepare().await.unwrap();
        let (overlay, mut extra) = BufferedInput::channel(format).unwrap();
        for _ in 0..3 {
            overlay.push(vec![0.5; 160], InputTime::Paced).await.unwrap();
        }
        extra.prepare().await.unwrap();
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let (zone, actor) = Events::spawn(None, Events, events).await.unwrap();
        let scope = Arc::new(std::sync::OnceLock::new());
        scope
            .set(crate::music_player::zone_audio_hub::PreciseSourceTerminalScope {
                execution_id: uuid::Uuid::now_v7(),
                track_id: uuid::Uuid::now_v7(),
                authority_revision: 1,
            })
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(AtomicBool::new(false));
        let mut producer = ZoneBroadcastProducer::start_buffered(
            input,
            TransportProfile::Pcm,
            stop.clone(),
            gate.clone(),
            Arc::new(std::sync::atomic::AtomicI64::new(1_000_000)),
            zone.clone(),
            scope,
        );
        assert!(
            producer
                .commands
                .send(MixerCommand::Install(InputLane::Overlay, uuid::Uuid::now_v7(), extra,))
                .is_ok()
        );
        let mut chunks = producer.chunk_tx.subscribe();
        gate.store(true, Ordering::Release);
        let first = tokio::time::timeout(Duration::from_secs(2), chunks.recv()).await;
        let gap = tokio::time::timeout(Duration::from_secs(2), chunks.recv()).await;
        background.finish(PlaybackSourceOutcome::Completed).await.unwrap();
        let finished = tokio::time::timeout(Duration::from_secs(2), &mut producer.handle).await;
        if finished.is_err() {
            stop.store(true, Ordering::Release);
            let _ = (&mut producer.handle).await;
        }
        let terminal = tokio::time::timeout(Duration::from_secs(1), received.recv()).await;
        zone.stop(None);
        actor.await.unwrap();
        assert!(first.is_ok() && gap.is_ok() && finished.is_ok());
        assert!(
            matches!(
                terminal,
                Ok(Some(PreciseExecutionEvent::SourceFinished {
                    final_boundary_zone_us: 1_020_000,
                    ..
                }))
            ),
            "the sole 160-frame background block ends at 20 ms, independently of overlay output"
        );
        drop(overlay);
    }

    // Supply complete PCM frames and a typed input failure from the source boundary.
    #[tokio::test]
    async fn source_outcome_precise_producer_failure_keeps_pcm_without_natural_finish() {
        use lianyin_share::structs::request::{
            PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceIo, PlaybackSourceOutcome, PlaybackSourceScope,
            PlaybackSourceStage,
        };
        const VALID_FRAMES_BEFORE_FAULT: usize = 3_456;
        let track_id = uuid::Uuid::now_v7();
        let input = AudioInput::samples_with_outcome(
            vec![257.0 / 32768.0; VALID_FRAMES_BEFORE_FAULT],
            SyncSampleFormat::new(8_000, 32, 1),
            PlaybackSourceOutcome::Failed(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Read,
                scope: PlaybackSourceScope::LocalFileRead,
                cause: PlaybackSourceCause::Io(PlaybackSourceIo::PermissionDenied),
            }),
        );
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let (zone, actor) = Events::spawn(None, Events, events).await.unwrap();
        let scope = Arc::new(std::sync::OnceLock::new());
        scope
            .set(crate::music_player::zone_audio_hub::PreciseSourceTerminalScope {
                execution_id: uuid::Uuid::now_v7(),
                track_id,
                authority_revision: 1,
            })
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(AtomicBool::new(false));
        let source_tasks = SourceWorkerTasks::default();
        let mut producer = ZoneBroadcastProducer::start(
            input,
            &source_tasks,
            stop.clone(),
            gate.clone(),
            Arc::new(std::sync::atomic::AtomicI64::new(0)),
            zone.clone(),
            scope,
        );
        let mut chunks = producer.chunk_tx.subscribe();
        gate.store(true, Ordering::Release);
        let finished = tokio::time::timeout(Duration::from_secs(3), &mut producer.handle).await;
        if finished.is_err() {
            stop.store(true, Ordering::Release);
            let _ = (&mut producer.handle).await;
        }
        source_tasks.join(true).await;
        let mut frames = 0;
        let mut last_chunk_frames = 0;
        while let Ok(chunk) = chunks.try_recv() {
            assert_eq!(chunk.data.len() % 4, 0, "mono f32 frame alignment");
            if !chunk.data.is_empty() {
                last_chunk_frames = chunk.data.len() / 4;
                frames += last_chunk_frames;
                assert!(
                    chunk
                        .data
                        .chunks_exact(4)
                        .all(|bytes| f32::from_ne_bytes(bytes.try_into().unwrap()) == 257.0 / 32768.0),
                    "all output frames retain the independent PCM16 fixture value"
                );
            }
        }
        let event = tokio::time::timeout(Duration::from_secs(1), received.recv()).await;
        zone.stop(None);
        actor.await.unwrap();
        let event = event
            .expect("terminal event arrives")
            .expect("event owner remains live");
        assert!(finished.is_ok(), "finite reader and producer must exit");
        assert_eq!(
            frames, VALID_FRAMES_BEFORE_FAULT,
            "every valid input frame, including the short tail, remains output"
        );
        assert_eq!(last_chunk_frames, 96, "the final short source block is submitted");
        let expected_boundary = VALID_FRAMES_BEFORE_FAULT as i64 * 1_000_000 / 8000;
        assert!(
            matches!(event, PreciseExecutionEvent::SourceFailed { failure, final_boundary_zone_us, .. }
            if failure.cause == lianyin_share::structs::request::PlaybackSourceCause::Io(lianyin_share::structs::request::PlaybackSourceIo::PermissionDenied)
                && final_boundary_zone_us == expected_boundary),
            "failed input preserves cause and emitted tail boundary"
        );
    }
}
