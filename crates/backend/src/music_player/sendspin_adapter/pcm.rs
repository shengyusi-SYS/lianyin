#[cfg(any(test, feature = "sync-gate0-probe"))]
use super::capacity::ConversionScratchCapacitySnapshot;
use super::capacity::{CapacityAccounting, CapacityRejection, SCRATCH_HARD_BYTES, SCRATCH_HARD_OBJECTS};
use super::device_format::{adapt_output_pcm, prepare_device_format};
#[cfg(feature = "sync-gate0-probe")]
use super::output::ProbeFinalizationError;
use super::output::{
    DeviceDelayApplyError, LeasedSyncedOutput, OutputOpenFailure, PreparedOutputLease, classify_output_teardown_error,
};
use super::synthetic_ingress::SyntheticIngressOwner;
use crate::music_player::actors::local_device::output_slot::SharedOutputRoute;
use crate::music_player::quality::progress::{AdmissionProgress, ProgressWindow};
use crate::music_player::sync::file_overlay::MixedFilePcm;
use crate::music_player::sync::queue_depth::{
    PRECISE_MAX_PRODUCER_CATCH_UP_MS, PRECISE_MAX_RENDERER_CHUNK_FRAMES, PRECISE_MAX_START_LEAD_MS,
    precise_producer_chunk_frames,
};
use crate::music_player::sync::{
    opus::OpusOutputDecoder,
    pcm_chunk::{PcmF32Le, SyncPcmChunk},
};
use crate::music_player::types::{OutputRouteFailureReason, PreciseDeviceDelayUs, PreciseOutputSettings};
use lianyin_share::structs::audio_format::{ChannelLayout, OutputChannelMap};
use lianyin_share::structs::request::OutputPlaybackBudget;
use lianyin_share::structs::{sync_types::SyncSampleFormat, transport_profile::TransportProfile};
use parking_lot::Mutex;
#[cfg(any(feature = "sync-gate0-probe", target_os = "ios"))]
use sendspin::audio::OutputBackendError;
use sendspin::audio::{
    AudioBuffer, AudioFormat, CallbackWindow, Codec, EnqueueOutcome, OpenError, ReanchorRequired,
    RendererOperationOutcome, RendererQueueLimits, RendererQueueLimitsError, SourceFrameTime, SyncedPlayer,
};
use sendspin::sync::ClockSync;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

mod retirement;
pub(crate) use retirement::RetainedDeviceAudio;

pub(crate) struct LocalStartWindowReader {
    renderer: sendspin::audio::RendererOwner,
    scope: sendspin::audio::PlayerScope,
    clock: Arc<Mutex<ClockSync>>,
    device_delay: PreciseDeviceDelayUs,
}

impl std::fmt::Debug for LocalStartWindowReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStartWindowReader")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl LocalStartWindowReader {
    #[cfg(test)]
    pub(crate) fn for_software_callback(
        renderer: sendspin::audio::RendererOwner,
        scope: sendspin::audio::PlayerScope,
        clock: Arc<Mutex<ClockSync>>,
        device_delay: PreciseDeviceDelayUs,
    ) -> Self {
        Self {
            renderer,
            scope,
            clock,
            device_delay,
        }
    }

    pub(crate) fn callback_observation(&self) -> Option<sendspin::audio::CallbackObservation> {
        self.renderer.callback_observation(self.scope).ok().flatten()
    }

    pub(crate) fn reused_output_timing(
        &self,
        previous_callback: Option<CallbackWindow>,
    ) -> Option<lianyin_share::structs::request::ReusedOutputTiming> {
        let callback = match self.callback_observation() {
            Some(observation) => observation.window(),
            None => previous_callback,
        }?;
        if callback.timestamp_source() == cpal::OutputTimestampSource::MonotonicFallback {
            return None;
        }
        let clock = self.clock.lock();
        let health = clock.health();
        if !health.synchronized || !health.settled || health.stale {
            return None;
        }
        let observed_zone_us = clock.client_to_server_micros(clock.instant_to_client_micros(callback.observed_at()))?;
        let lead_us = crate::music_player::sync::file_overlay::render_lead_us(
            Some(callback),
            callback.period(),
            self.device_delay.get() as i64,
        );
        Some(lianyin_share::structs::request::ReusedOutputTiming {
            observed_zone_us,
            callback_period_us: u32::try_from(callback.period().as_micros()).ok()?,
            lead_us: u32::try_from(lead_us).ok()?,
        })
    }
}

#[cfg(feature = "sync-gate0-probe")]
pub(crate) fn probe_route_for_device(device: &cpal::Device) -> Result<SharedOutputRoute, OpenError> {
    use crate::music_player::actors::local_device::output_slot::OutputRouteOwner;
    use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
    use cpal::traits::DeviceTrait;

    let device_id = device
        .id()
        .map_err(|error| OpenError::Backend(OutputBackendError::new(error.to_string())))?;
    Ok(OutputRouteOwner::shared(
        CanonicalOutputIdentity::from_authoritative_ids(device_id.host().to_string(), device_id.to_string()),
    ))
}

#[cfg(feature = "sync-gate0-probe")]
pub(crate) fn probe_route_generation(route: &SharedOutputRoute) -> Result<u64, OpenError> {
    route
        .lock()
        .map(|owner| owner.generation().get())
        .map_err(|_| OpenError::Backend(OutputBackendError::new("output route authority poisoned")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PcmConversionFault {
    NonFiniteSample,
    FrameChannelMismatch,
    DurationOverflow,
    Capacity(CapacityRejection),
}

#[derive(Debug, thiserror::Error)]
#[error("canonical PCM enqueue rejected: {0:?}")]
pub(crate) struct CanonicalPcmEnqueueError(pub(crate) Gate0PcmEnqueueOutcome);

#[derive(Debug)]
pub(crate) enum Gate0PcmEnqueueOutcome {
    AlreadyPrepared,
    Decode(#[expect(dead_code, reason = "保留解码失败的原始错误供诊断")] anyhow::Error),
    Enqueue(EnqueueOutcome),
    Rejected(
        #[expect(dead_code, reason = "Preserve the conversion fault in the typed enqueue outcome")] PcmConversionFault,
    ),
}

impl Gate0PcmEnqueueOutcome {
    pub(crate) fn into_result(self) -> anyhow::Result<()> {
        match self {
            Self::AlreadyPrepared | Self::Enqueue(EnqueueOutcome::Accepted { .. }) => Ok(()),
            rejected => Err(CanonicalPcmEnqueueError(rejected).into()),
        }
    }
}

/// Admission belongs to this renderer binding. Sampling diagnostics may miss a block.
#[derive(Default)]
pub(crate) struct RendererInputSignal {
    peak_bits_plus_one: AtomicU32,
    accepted_end_us: AtomicI64,
    pub(super) admission: ProgressWindow<AdmissionProgress>,
    pub(super) input_finished_at: OnceLock<Instant>,
}

impl RendererInputSignal {
    pub(super) fn take_peak(&self) -> Option<f32> {
        self.peak_bits_plus_one
            .swap(0, Ordering::Relaxed)
            .checked_sub(1)
            .map(f32::from_bits)
    }

    fn observe_input(&self, samples: impl Iterator<Item = f32>) -> Result<(), PcmConversionFault> {
        let mut peak = 0.0_f32;
        for sample in samples {
            if !sample.is_finite() {
                return Err(PcmConversionFault::NonFiniteSample);
            }
            peak = peak.max(sample.abs());
        }
        self.peak_bits_plus_one.fetch_max(peak.to_bits() + 1, Ordering::Relaxed);
        Ok(())
    }

    fn record_admission(&self, media_us: i64, duration_us: i64, outcome: EnqueueOutcome) -> EnqueueOutcome {
        let (queued_frames, accepted_end_us) = match outcome {
            EnqueueOutcome::Accepted { queued_frames, .. } => {
                let end_us = media_us.saturating_add(duration_us);
                self.accepted_end_us.store(end_us, Ordering::Relaxed);
                (queued_frames, Some(end_us))
            }
            EnqueueOutcome::Full { queued_frames, .. } => (queued_frames, None),
            _ => return outcome,
        };
        self.admission.record(AdmissionProgress {
            media_us,
            queued_frames,
            accepted_end_us,
        });
        outcome
    }

    fn finish_input(&self, player: &SyncedPlayer) -> EnqueueOutcome {
        let outcome = player.finish_input();
        if matches!(outcome, EnqueueOutcome::Accepted { .. }) {
            self.input_finished_at.get_or_init(Instant::now);
        }
        outcome
    }
}

fn renderer_format(sample_rate: u32, channels: u8) -> AudioFormat {
    AudioFormat {
        codec: Codec::Pcm,
        sample_rate,
        channels,
        bit_depth: 32,
        codec_header: None,
    }
}

fn validate_pcm_shape(
    sample_count: usize,
    channels: NonZeroU16,
    sample_rate: u32,
    timestamp_zone_us: i64,
) -> Result<usize, PcmConversionFault> {
    let channels = usize::from(channels.get());
    if sample_count % channels != 0 {
        return Err(PcmConversionFault::FrameChannelMismatch);
    }
    if sample_rate == 0 {
        return Err(PcmConversionFault::DurationOverflow);
    }
    let frames = sample_count / channels;
    let byte_len = sample_count
        .checked_mul(std::mem::size_of::<f32>())
        .ok_or(PcmConversionFault::DurationOverflow)?;
    let frames_i64 = i64::try_from(frames).map_err(|_| PcmConversionFault::DurationOverflow)?;
    let rate = i64::from(sample_rate);
    let duration_numerator = frames_i64
        .checked_mul(1_000_000)
        .and_then(|value| value.checked_add(rate / 2))
        .ok_or(PcmConversionFault::DurationOverflow)?;
    let duration_us = duration_numerator / rate;
    timestamp_zone_us
        .checked_add(duration_us)
        .ok_or(PcmConversionFault::DurationOverflow)?;
    Ok(byte_len)
}

#[cfg(feature = "sync-gate0-probe")]
pub(crate) fn probe_validate_pcm_shape(
    sample_count: usize,
    channels: NonZeroU16,
    sample_rate: u32,
    timestamp_zone_us: i64,
) -> Result<usize, PcmConversionFault> {
    validate_pcm_shape(sample_count, channels, sample_rate, timestamp_zone_us)
}

fn checked_ceil_div(value: usize, divisor: usize) -> Option<usize> {
    let quotient = value.checked_div(divisor)?;
    quotient.checked_add(usize::from(value % divisor != 0))
}

fn checked_ceil_div_u64(value: u64, divisor: u64) -> Option<u64> {
    let quotient = value.checked_div(divisor)?;
    quotient.checked_add(u64::from(value % divisor != 0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreciseRendererEstablishment {
    duration_frames: usize,
    envelope_chunks: usize,
    establishment_frames: usize,
}

fn precise_renderer_establishment(
    sample_rate: u32,
    producer_chunk_frames: usize,
) -> Option<PreciseRendererEstablishment> {
    const MILLIS_PER_SECOND: u64 = 1_000;

    if producer_chunk_frames == 0 {
        return None;
    }
    let rate = u64::from(sample_rate);
    let lead_ms = PRECISE_MAX_START_LEAD_MS;
    let catch_up_ms = PRECISE_MAX_PRODUCER_CATCH_UP_MS;
    let establishment_ms = lead_ms.checked_add(catch_up_ms)?;
    let producer_chunk_frames = u64::try_from(producer_chunk_frames).ok()?;
    let duration_frames = checked_ceil_div_u64(rate.checked_mul(establishment_ms)?, MILLIS_PER_SECOND)?;
    let envelope_chunks = checked_ceil_div_u64(duration_frames, producer_chunk_frames)?;
    let establishment_frames = envelope_chunks.checked_mul(producer_chunk_frames)?;
    Some(PreciseRendererEstablishment {
        duration_frames: usize::try_from(duration_frames).ok()?,
        envelope_chunks: usize::try_from(envelope_chunks).ok()?,
        establishment_frames: usize::try_from(establishment_frames).ok()?,
    })
}

fn precise_renderer_queue_limits(sample_rate: u32) -> Result<RendererQueueLimits, RendererQueueLimitsError> {
    let producer_chunk_frames = precise_producer_chunk_frames(sample_rate).ok_or(RendererQueueLimitsError::Invalid)?;
    let establishment =
        precise_renderer_establishment(sample_rate, producer_chunk_frames).ok_or(RendererQueueLimitsError::Invalid)?;
    let hard_frames = establishment
        .establishment_frames
        .checked_add(producer_chunk_frames)
        .ok_or(RendererQueueLimitsError::Invalid)?
        .max(PRECISE_MAX_RENDERER_CHUNK_FRAMES);
    // Source-time boundaries can split a producer block. In particular, the
    // Opus encoder's lookahead makes each packet straddle two input blocks.
    // Allow both spans without increasing the amount of audio the queue holds.
    let hard_buffers = checked_ceil_div(hard_frames, producer_chunk_frames)
        .and_then(|blocks| blocks.checked_mul(2))
        .ok_or(RendererQueueLimitsError::Invalid)?;
    let rate = usize::try_from(sample_rate).map_err(|_| RendererQueueLimitsError::Invalid)?;
    let max_chunk_frames = rate.min(PRECISE_MAX_RENDERER_CHUNK_FRAMES);
    if producer_chunk_frames == 0 || producer_chunk_frames > max_chunk_frames {
        return Err(RendererQueueLimitsError::Invalid);
    }

    RendererQueueLimits::new(hard_frames, hard_buffers, max_chunk_frames)
}

pub(crate) struct Gate0AudioPath {
    pub(crate) media_output: Arc<super::media_output::MediaOutputLog>,
    pcm: Gate0PcmPreparer,
    output: LeasedSyncedOutput,
    device_stream_format: crate::music_player::quality::DeviceStreamFormat,
    clock: Arc<Mutex<ClockSync>>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Gate0OutputEstablishmentFailure {
    #[error(transparent)]
    Open(#[from] OutputOpenFailure),
    #[error("device delay apply failed: {primary}; cleanup failed: {cleanup:?}")]
    Delay {
        primary: DeviceDelayApplyError,
        cleanup: Option<sendspin::audio::OpenError>,
    },
}

impl Gate0OutputEstablishmentFailure {
    pub(crate) fn reason(&self) -> OutputRouteFailureReason {
        match self {
            Self::Open(error) => error.reason(),
            Self::Delay {
                cleanup: Some(error), ..
            } => classify_output_teardown_error(error),
            Self::Delay {
                primary: DeviceDelayApplyError::Route(error),
                cleanup: None,
            } => super::output::classify_output_open_error(error),
            Self::Delay { cleanup: None, .. } => OutputRouteFailureReason::OutputOpenFailed,
        }
    }
}

fn apply_establishment_delay<T, U>(
    mut candidate: T,
    device_delay: PreciseDeviceDelayUs,
    apply: impl FnOnce(&T, f64) -> Result<(), DeviceDelayApplyError>,
    teardown: impl FnOnce(&mut T) -> Result<U, sendspin::audio::OpenError>,
) -> Result<T, Gate0OutputEstablishmentFailure> {
    if let Err(primary) = apply(&candidate, device_delay.as_millis_f64()) {
        let cleanup = teardown(&mut candidate).err();
        return Err(Gate0OutputEstablishmentFailure::Delay { primary, cleanup });
    }
    Ok(candidate)
}

pub(crate) struct Gate0PcmPreparer {
    stream: Mutex<PcmStreamState>,
    ingress: SyntheticIngressOwner,
    scratch: CapacityAccounting,
    signal: Arc<RendererInputSignal>,
}

impl Default for Gate0PcmPreparer {
    fn default() -> Self {
        Self {
            stream: Mutex::default(),
            ingress: SyntheticIngressOwner::default(),
            scratch: CapacityAccounting::new(SCRATCH_HARD_BYTES, SCRATCH_HARD_OBJECTS),
            signal: Arc::default(),
        }
    }
}

#[derive(Default)]
struct PcmStreamState {
    opus: Option<OpusOutputDecoder>,
    prefix: Option<PcmPrefix>,
}

enum PcmPrefix {
    Prepared {
        spans: Vec<PcmSpan>,
        last_chunk_us: Option<i64>,
        eof: bool,
    },
    Scheduled {
        origin_us: i64,
        last_chunk_us: Option<i64>,
        eof: bool,
    },
    ScheduleFailed,
}

pub(crate) struct PcmSpan {
    audio: AudioBuffer,
    source_time: SourceFrameTime,
}

impl PcmSpan {
    fn enqueue(self, player: &SyncedPlayer, signal: &RendererInputSignal) -> EnqueueOutcome {
        let stamp = self.audio.timestamp;
        let duration = self.audio.duration_us();
        let outcome = player.enqueue_source_pcm(self.audio, self.source_time);
        signal.record_admission(stamp, duration, outcome)
    }

    fn enqueue_ref(&self, player: &SyncedPlayer, signal: &RendererInputSignal) -> Gate0PcmEnqueueOutcome {
        let audio = AudioBuffer {
            timestamp: self.audio.timestamp,
            format: self.audio.format.clone(),
            samples: Arc::clone(&self.audio.samples),
        };
        let span = Self {
            audio,
            source_time: self.source_time,
        };
        Gate0PcmEnqueueOutcome::Enqueue(span.enqueue(player, signal))
    }
}

fn source_frame_time(time: Option<lianyin_share::structs::sync_types::PcmSourceTime>) -> SourceFrameTime {
    time.map_or(SourceFrameTime::Unknown, |time| {
        let (linear_start_us, fixed_oldest_us) = time.origins();
        SourceFrameTime::Known {
            linear_start_us,
            fixed_oldest_us,
        }
    })
}

pub(crate) fn set_player_output_budget(player: &SyncedPlayer, budget: OutputPlaybackBudget) {
    use sendspin::audio::SourceAgePolicy;
    player.set_source_age_policy(match budget {
        OutputPlaybackBudget::Automatic => SourceAgePolicy::Automatic,
        OutputPlaybackBudget::Hold => SourceAgePolicy::Hold,
        OutputPlaybackBudget::Milliseconds(limit) => SourceAgePolicy::Milliseconds(limit),
    });
}

impl Gate0PcmPreparer {
    pub(crate) fn accepted_end_us(&self) -> Option<i64> {
        let end = self.signal.accepted_end_us.load(Ordering::Relaxed);
        (end > 0).then_some(end)
    }

    pub(crate) fn input_signal(&self) -> Arc<RendererInputSignal> {
        Arc::clone(&self.signal)
    }

    pub(crate) fn enqueue_span(&self, player: &SyncedPlayer, span: &PcmSpan) -> Gate0PcmEnqueueOutcome {
        span.enqueue_ref(player, &self.signal)
    }

    pub(crate) fn prepare_file_pcm(&self, pcm: MixedFilePcm) -> anyhow::Result<PcmSpan> {
        let format = self
            .validate_input(
                pcm.stamp,
                pcm.format.rate_hz(),
                pcm.format.channels,
                pcm.samples.iter().copied(),
            )
            .map_err(|error| CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Rejected(error)))?;
        Ok(PcmSpan {
            audio: AudioBuffer {
                timestamp: pcm.stamp,
                samples: pcm.samples,
                format,
            },
            source_time: source_frame_time(pcm.source_time),
        })
    }

    fn validate_input(
        &self,
        stamp: i64,
        rate: u32,
        channels: u16,
        samples: impl ExactSizeIterator<Item = f32>,
    ) -> Result<AudioFormat, PcmConversionFault> {
        let channels = NonZeroU16::new(channels).ok_or(PcmConversionFault::FrameChannelMismatch)?;
        validate_pcm_shape(samples.len(), channels, rate, stamp)?;
        let channels = u8::try_from(channels.get()).map_err(|_| PcmConversionFault::FrameChannelMismatch)?;
        self.signal.observe_input(samples)?;
        Ok(renderer_format(rate, channels))
    }

    /// Decode once. No stream lock or borrowed packet is kept while the
    /// output waits for capacity, including between spans of one Opus packet.
    pub(crate) fn prepare_stream_chunk(
        &self,
        chunk: &SyncPcmChunk,
    ) -> anyhow::Result<Option<impl Iterator<Item = PcmSpan> + use<>>> {
        let mut stream = self.stream.lock();
        match stream.prefix.as_ref() {
            Some(PcmPrefix::Scheduled {
                origin_us,
                last_chunk_us,
                eof,
            }) => {
                let stamp = chunk.start_usec();
                if last_chunk_us.is_some_and(|last| (*origin_us..=last).contains(&stamp)) {
                    return Ok(None);
                }
                if stamp < *origin_us || *eof {
                    return Err(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(
                        EnqueueOutcome::InvalidBuffer,
                    ))
                    .into());
                }
            }
            Some(PcmPrefix::Prepared { .. } | PcmPrefix::ScheduleFailed) => {
                return Err(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Closed)).into());
            }
            None => {}
        }
        Ok(Some(
            self.prepare_chunk(&mut stream.opus, chunk)
                .map_err(CanonicalPcmEnqueueError)?,
        ))
    }

    /// Prepare one bounded relative prefix. Keep the same Opus decoder for
    /// the suffix, and leave the renderer queue untouched until scheduling.
    pub(crate) fn prepare_prefix(
        &self,
        player: &SyncedPlayer,
        chunks: Vec<SyncPcmChunk>,
        eof: bool,
        format: SyncSampleFormat,
        profile: TransportProfile,
    ) -> anyhow::Result<()> {
        use anyhow::ensure;

        let mut stream = self.stream.lock();
        ensure!(
            stream.prefix.is_none() && stream.opus.is_none(),
            "output already owns media"
        );
        let health = player
            .renderer_health()
            .map_err(|error| anyhow::anyhow!("prepared renderer health unavailable: {error:?}"))?;
        ensure!(
            health.terminal().is_none() && health.fault().is_none() && health.queued_frames() == 0,
            "output renderer is unavailable for preparation"
        );
        let max_spans = health.limits().hard_buffers().saturating_sub(usize::from(eof));
        ensure!(eof || !chunks.is_empty(), "prepared audio has no media or EOF");
        ensure!(
            chunks.len() <= max_spans,
            "too many chunks in the prepared audio prefix"
        );

        let opus = profile == TransportProfile::Opus;
        let rate = u64::from(format.rate_hz());
        let max_frames = super::capacity::prepared_frame_limit(format, opus) as u64;
        let channels = usize::from(format.channels);
        ensure!(rate > 0 && channels > 0, "invalid prepared audio format");
        let mut offered_frames = 0_u64;
        for chunk in &chunks {
            let semantics = chunk.validate_semantics()?;
            ensure!(
                chunk.format() == format
                    && chunk.is_opus() == opus
                    && chunk.timestamp.is_normalized()
                    && chunk.overlay_gain.is_none()
                    && semantics.frame_count > 0,
                "prepared audio differs from the attached transport"
            );
            offered_frames += u64::from(semantics.frame_count);
            ensure!(
                offered_frames <= max_frames,
                "prepared audio exceeds the bounded prefix"
            );
        }
        let last_chunk_us = chunks.last().map(SyncPcmChunk::start_usec);

        let mut decoder = None;
        let mut spans = Vec::new();
        let mut frames = 0_u64;
        for chunk in chunks {
            let prepared = self
                .prepare_chunk(&mut decoder, &chunk)
                .map_err(CanonicalPcmEnqueueError)?;
            for mut span in prepared {
                let offset_us = (frames * 1_000_000 / rate) as i64;
                // PCM source splits and Opus packet splits round their offsets independently.
                let rounding_us = if frames == 0 {
                    0
                } else if opus {
                    2
                } else {
                    1
                };
                ensure!(
                    span.audio.timestamp.abs_diff(offset_us) <= rounding_us,
                    "prepared audio is discontinuous at frame {frames}"
                );
                ensure!(
                    spans.len() < max_spans,
                    "too many decoded spans in the prepared audio prefix"
                );
                span.audio.timestamp = offset_us;
                frames += (span.audio.samples.len() / channels) as u64;
                spans.push(span);
            }
        }
        ensure!(
            frames == offered_frames,
            "prepared audio frame count changed during decode"
        );
        stream.opus = decoder;
        stream.prefix = Some(PcmPrefix::Prepared {
            spans,
            last_chunk_us,
            eof,
        });
        Ok(())
    }

    pub(crate) fn schedule_prefix(&self, player: &SyncedPlayer, origin_us: i64) -> anyhow::Result<()> {
        use anyhow::{Context, ensure};

        let mut stream = self.stream.lock();
        if let Some(PcmPrefix::Scheduled {
            origin_us: scheduled, ..
        }) = stream.prefix.as_ref()
        {
            ensure!(*scheduled == origin_us, "prepared audio has a different origin");
            return Ok(());
        }
        let Some(PcmPrefix::Prepared {
            spans,
            last_chunk_us,
            eof,
        }) = stream.prefix.replace(PcmPrefix::ScheduleFailed)
        else {
            anyhow::bail!("output has no prepared audio prefix");
        };
        let last_chunk_us = last_chunk_us
            .map(|stamp| origin_us.checked_add(stamp).context("prepared audio time overflow"))
            .transpose()?;
        let has_media = !spans.is_empty();
        for mut span in spans {
            span.audio.timestamp = origin_us
                .checked_add(span.audio.timestamp)
                .context("prepared audio time overflow")?;
            Gate0PcmEnqueueOutcome::Enqueue(span.enqueue(player, &self.signal)).into_result()?;
        }
        if eof {
            // Flush the normal device adapter before release, including very short sources.
            Gate0PcmEnqueueOutcome::Enqueue(self.signal.finish_input(player)).into_result()?;
        }
        ensure!(
            !has_media || player.renderer_health().is_ok_and(|health| health.queued_frames() > 0),
            "prepared audio did not supply the device renderer"
        );
        stream.prefix = Some(PcmPrefix::Scheduled {
            origin_us,
            last_chunk_us,
            eof,
        });
        Ok(())
    }

    pub(crate) fn finish_input(&self, player: &SyncedPlayer) -> Gate0PcmEnqueueOutcome {
        let stream = self.stream.lock();
        match stream.prefix.as_ref() {
            Some(PcmPrefix::Scheduled { eof: true, .. }) => Gate0PcmEnqueueOutcome::AlreadyPrepared,
            Some(PcmPrefix::Prepared { .. } | PcmPrefix::ScheduleFailed) => {
                Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Closed)
            }
            _ => Gate0PcmEnqueueOutcome::Enqueue(self.signal.finish_input(player)),
        }
    }

    fn prepare_chunk(
        &self,
        decoder: &mut Option<OpusOutputDecoder>,
        chunk: &SyncPcmChunk,
    ) -> Result<impl Iterator<Item = PcmSpan> + use<>, Gate0PcmEnqueueOutcome> {
        let (pcm, opus) = if chunk.is_opus() {
            (None, Some(self.decode_opus(decoder, chunk)?))
        } else {
            (Some(self.unpack_pcm(chunk)?), None)
        };
        Ok(pcm.into_iter().chain(opus.into_iter().flatten()))
    }

    fn unpack_pcm(&self, chunk: &SyncPcmChunk) -> Result<PcmSpan, Gate0PcmEnqueueOutcome> {
        let format = chunk.format();
        let audio = self
            .prepare_pcm_bytes(chunk.start_usec(), format.rate_hz(), format.channels, &chunk.data)
            .map_err(Gate0PcmEnqueueOutcome::Rejected)?;
        Ok(PcmSpan {
            audio,
            source_time: source_frame_time(chunk.source_time),
        })
    }

    fn decode_opus(
        &self,
        slot: &mut Option<OpusOutputDecoder>,
        chunk: &SyncPcmChunk,
    ) -> Result<impl Iterator<Item = PcmSpan> + use<>, Gate0PcmEnqueueOutcome> {
        let format = chunk.format();
        let decoder = match slot {
            Some(decoder) => decoder,
            None => slot.insert(OpusOutputDecoder::new(format.channels).map_err(Gate0PcmEnqueueOutcome::Decode)?),
        };
        let spans = decoder.decode(chunk).map_err(Gate0PcmEnqueueOutcome::Decode)?;
        self.signal
            .observe_input(spans.iter().flat_map(|span| span.samples.iter().copied()))
            .map_err(Gate0PcmEnqueueOutcome::Rejected)?;
        Ok(spans.into_iter().map(move |span| PcmSpan {
            audio: AudioBuffer {
                timestamp: span.timestamp_zone_us,
                samples: span.samples,
                format: renderer_format(format.rate_hz(), format.channels as u8),
            },
            source_time: source_frame_time(span.source_time),
        }))
    }

    fn prepare_pcm_bytes(
        &self,
        timestamp: i64,
        sample_rate: u32,
        channels: u16,
        bytes: &[u8],
    ) -> Result<AudioBuffer, PcmConversionFault> {
        let _transport = self
            .ingress
            .reserve_transport(bytes.len())
            .map_err(PcmConversionFault::Capacity)?;
        let _body = self
            .ingress
            .reserve_body(bytes.len())
            .map_err(PcmConversionFault::Capacity)?;
        let pcm = PcmF32Le::new(bytes, channels).ok_or(PcmConversionFault::FrameChannelMismatch)?;
        let format = self.validate_input(timestamp, sample_rate, channels, pcm.samples())?;
        let _scratch = self
            .scratch
            .try_reserve(bytes.len())
            .map_err(PcmConversionFault::Capacity)?;
        Ok(AudioBuffer {
            timestamp,
            samples: pcm.samples().collect(),
            format,
        })
    }

    #[cfg(any(test, feature = "sync-gate0-probe"))]
    fn scratch_snapshot(&self) -> ConversionScratchCapacitySnapshot {
        ConversionScratchCapacitySnapshot::from_owner(&self.scratch)
    }
}

impl Gate0AudioPath {
    pub(crate) fn device_format(&self) -> lianyin_share::structs::request::OutputDeviceFormat {
        let format = self.device_stream_format;
        lianyin_share::structs::request::OutputDeviceFormat {
            rate_hz: format.rate_hz,
            channels: format.channels,
            sample_format: format.sample_format.to_string(),
            resampled: format.resampled,
            channel_conversion: format.channel_conversion.is_some(),
        }
    }

    pub(crate) fn local_start_window_reader(&self, device_delay: PreciseDeviceDelayUs) -> LocalStartWindowReader {
        LocalStartWindowReader {
            renderer: self.output.renderer().clone(),
            scope: self.output.player().scope(),
            clock: Arc::clone(&self.clock),
            device_delay,
        }
    }

    pub(crate) fn renderer_fault(&self) -> Option<sendspin::audio::RendererFault> {
        self.output.renderer_fault()
    }

    pub(crate) fn install_terminal_watch(
        &mut self,
        source: super::diagnostics::SourceDiagnostics,
        on_terminal: Arc<dyn Fn(super::output::RendererTerminalObservation) + Send + Sync>,
    ) {
        self.output
            .install_terminal_watch(self.device_stream_format, self.pcm.input_signal(), source, on_terminal);
    }

    pub(crate) fn open(
        route: SharedOutputRoute,
        device: cpal::Device,
        output_scope: crate::music_player::types::RendererOutputScope,
        format: AudioFormat,
        source_layout: Option<ChannelLayout>,
        mapping: Option<&OutputChannelMap>,
        clock_sync: Arc<Mutex<ClockSync>>,
    ) -> Result<Self, OutputOpenFailure> {
        let generation = PreparedOutputLease::route_generation(&route).map_err(OutputOpenFailure::open)?;
        #[cfg(target_os = "ios")]
        lianyin_media::ios::activate_playback()
            .map_err(|error| OutputOpenFailure::open(OpenError::Backend(OutputBackendError::new(error.to_string()))))?;
        let formats = prepare_device_format(&device, &format, mapping.is_some()).map_err(OutputOpenFailure::open)?;
        let mut selected = formats.primary;
        let mut fallback = formats.fallback;
        // Both candidates have the same rate and channel layout. Keep the original
        // route generation across attempts so a replacement cannot inherit this open.
        let limits = precise_renderer_queue_limits(selected.config().sample_rate())
            .map_err(|_| OutputOpenFailure::open(OpenError::UnsupportedFormat))?;
        loop {
            let (adapter, device_stream_format) =
                adapt_output_pcm(&format, source_layout, selected.config(), formats.layout, mapping)
                    .map_err(OutputOpenFailure::open)?;
            let config =
                sendspin::audio::SyncedPlayerConfig::new(device.clone()).with_negotiated_output(selected, adapter);
            let prepared = PreparedOutputLease::prepare_scoped_with_limits(
                route.clone(),
                device.clone(),
                limits,
                output_scope.clone(),
                generation,
            )
            .map_err(OutputOpenFailure::open)?;
            let media_output = Arc::new(super::media_output::MediaOutputLog::new());
            let player = match SyncedPlayer::new_with_renderer(
                format.clone(),
                Arc::clone(&clock_sync),
                config.with_media_output_callback(media_output.callback()),
                prepared.renderer().clone(),
                prepared.scope(),
            ) {
                Ok(player) => player,
                Err(error) => {
                    if let Err(cleanup) = prepared.cleanup_failed_player_open() {
                        return Err(OutputOpenFailure::cleanup(error, cleanup));
                    }
                    if let Some(original) = fallback.take()
                        && matches!(error, OpenError::Backend(_) | OpenError::UnsupportedFormat)
                    {
                        tracing::debug!(%error, "Retrying output with the original device format");
                        selected = original;
                        continue;
                    }
                    return Err(OutputOpenFailure::open(error));
                }
            };
            let output = prepared.bind_synced_player(player)?;
            return Ok(Self {
                pcm: Gate0PcmPreparer::default(),
                output,
                device_stream_format,
                clock: clock_sync,
                media_output,
            });
        }
    }

    pub(crate) fn open_with_delay(
        route: SharedOutputRoute,
        device: cpal::Device,
        output_scope: crate::music_player::types::RendererOutputScope,
        format: AudioFormat,
        source_layout: Option<ChannelLayout>,
        clock_sync: Arc<Mutex<ClockSync>>,
        settings: &PreciseOutputSettings,
    ) -> Result<Self, Gate0OutputEstablishmentFailure> {
        let path = Self::open(
            route,
            device,
            output_scope,
            format,
            source_layout,
            settings.channel_map.as_ref(),
            clock_sync,
        )?;
        apply_establishment_delay(
            path,
            settings.device_delay,
            |candidate, delay_ms| candidate.set_device_delay(delay_ms).map(|_| ()),
            Gate0AudioPath::teardown,
        )
    }

    pub(crate) fn pcm_preparer(&self) -> &Gate0PcmPreparer {
        &self.pcm
    }

    pub(crate) fn prepare_prefix(
        &self,
        chunks: Vec<SyncPcmChunk>,
        eof: bool,
        format: SyncSampleFormat,
        profile: TransportProfile,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.output.with_active_binding(|| ()).is_some(),
            "prepared audio binding is inactive"
        );
        self.pcm
            .prepare_prefix(self.output.player(), chunks, eof, format, profile)
    }

    pub(crate) fn schedule_prefix(&self, origin_us: i64) -> anyhow::Result<()> {
        use anyhow::Context;
        self.with_active_player(|player| self.pcm.schedule_prefix(player, origin_us))
            .context("prepared audio binding is inactive")?
    }

    pub(crate) fn finish_input(&self) -> Gate0PcmEnqueueOutcome {
        self.pcm.finish_input(self.output.player())
    }

    pub(crate) fn with_active_player<T>(&self, action: impl FnOnce(&SyncedPlayer) -> T) -> Option<T> {
        self.output.with_active_binding(|| action(self.output.player()))
    }

    pub(crate) fn set_device_delay(&self, delay_ms: f64) -> Result<ReanchorRequired, DeviceDelayApplyError> {
        self.output.set_device_delay(delay_ms)
    }

    pub(crate) fn gain_control(&self) -> &sendspin::audio::GainControl {
        self.output.player().gain_control()
    }

    pub(crate) fn arm_scheduled_start(&self, start_at_zone_us: i64) -> sendspin::audio::ScheduledArmOutcome {
        self.output.arm_scheduled_start(start_at_zone_us)
    }

    pub(crate) fn media_boundary_us(&self) -> Result<Option<i64>, RendererOperationOutcome> {
        self.output.player().media_boundary_us()
    }

    pub(crate) fn frame_presentation(
        &self,
        device_delay: PreciseDeviceDelayUs,
    ) -> Option<lianyin_share::structs::request::OutputFramePresentation> {
        use cpal::OutputTimestampSource;
        use lianyin_share::structs::request::{OutputFramePresentation, PresentationTimeQuality};

        let frame = self.output.player().frame_presentation().ok()??;
        let quality = match frame.timestamp_source() {
            OutputTimestampSource::DevicePresentation => PresentationTimeQuality::Device,
            OutputTimestampSource::Unspecified => PresentationTimeQuality::HostEstimate,
            OutputTimestampSource::MonotonicFallback => return None,
        };
        let clock = self.clock.lock();
        let health = clock.health();
        if !health.synchronized || !health.settled || health.stale {
            return None;
        }
        let zone_us = |instant| clock.client_to_server_micros(clock.instant_to_client_micros(instant));
        // CPAL reports the output endpoint. Calibration accounts for the speaker or amplifier after it.
        let audible_at = frame
            .presented_at()
            .checked_add(std::time::Duration::from_micros(device_delay.get()))?;
        Some(OutputFramePresentation {
            media_zone_us: frame.media_timestamp_us(),
            presented_zone_us: zone_us(audible_at)?,
            observed_zone_us: zone_us(frame.observed_at())?,
            quality,
        })
    }

    pub(crate) fn abort_before_start(&self) -> sendspin::audio::PreStartAbortOutcome {
        self.output.player().abort_before_start()
    }

    pub(crate) fn teardown(&mut self) -> Result<sendspin::audio::TerminalOutcome, OpenError> {
        self.output.teardown()
    }

    pub(crate) fn player(&self) -> &SyncedPlayer {
        self.output.player()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_binding(&self) -> crate::music_player::actors::local_device::renderer_binding::RendererBinding {
        self.output.probe_binding()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_apply_delay_with_binding(
        &self,
        binding: &crate::music_player::actors::local_device::renderer_binding::RendererBinding,
        delay_ms: f64,
    ) -> Result<ReanchorRequired, DeviceDelayApplyError> {
        self.output.probe_apply_delay_with_binding(binding, delay_ms)
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_invalidate(&mut self) -> Result<(), ProbeFinalizationError> {
        self.output.probe_invalidate()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_teardown_to_final_ack(
        &mut self,
    ) -> Result<sendspin::audio::TerminalOutcome, ProbeFinalizationError> {
        self.output.probe_teardown_to_final_ack()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_capture_final_provenance(
        &mut self,
    ) -> Result<sendspin::audio::OutputTimestampEvidenceSnapshot, ProbeFinalizationError> {
        self.output.probe_capture_final_provenance()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_release_lease(&mut self) -> Result<(), ProbeFinalizationError> {
        self.output.probe_release_lease()
    }

    #[cfg(feature = "sync-gate0-probe")]
    pub(crate) fn probe_rotate_generation(
        &mut self,
    ) -> Result<crate::music_player::actors::local_device::renderer_binding::RouteGeneration, ProbeFinalizationError>
    {
        self.output.probe_rotate_generation()
    }
}

#[cfg(test)]
mod device_delay_establishment_tests {
    use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use sendspin::audio::RendererOwner;

    use super::*;
    use crate::music_player::actors::local_device::output_slot::{
        InjectedOutputRouteLease, OutputRouteError, OutputRouteOwner,
    };
    use crate::music_player::types::{RendererOutputScope, ZoneLifetimeId};

    fn delay() -> PreciseDeviceDelayUs {
        PreciseDeviceDelayUs::new(20_000).expect("valid delay")
    }

    fn injected_route() -> SharedOutputRoute {
        OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids(
            "test-host",
            "test-device",
        ))
    }

    fn output_scope(participant: &str, seed: u128) -> RendererOutputScope {
        RendererOutputScope::local_precise(
            "zone-delay-establishment".into(),
            ZoneLifetimeId::new(),
            participant.into(),
            "test-device".into(),
            crate::music_player::types::StreamExecutionTuple::new(uuid::Uuid::from_u128(seed), 1, 1),
        )
    }

    fn player_scope() -> sendspin::audio::PlayerScope {
        RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap())
            .mint_scope()
            .unwrap()
    }

    fn teardown_candidate(candidate: &mut InjectedOutputRouteLease) -> Result<(), OpenError> {
        candidate
            .teardown()
            .map_err(|error| OpenError::Backend(sendspin::audio::OutputBackendError::new(error.to_string())))
    }

    #[test]
    fn precise_attach_applies_device_delay_once_before_runtime_publication() {
        let route = injected_route();
        let candidate =
            InjectedOutputRouteLease::acquire_scoped(route.clone(), output_scope("candidate", 1), player_scope())
                .unwrap();
        let candidate_binding = candidate.binding().clone();
        let apply_calls = AtomicUsize::new(0);
        let published = AtomicBool::new(false);
        let candidate = apply_establishment_delay(
            candidate,
            delay(),
            |candidate, delay_ms| {
                super::super::output::apply_device_delay(&route, candidate.binding(), delay_ms, |_, applied_delay| {
                    assert!(!published.load(Ordering::SeqCst));
                    assert_eq!(applied_delay.get(), 20.0);
                    apply_calls.fetch_add(1, Ordering::SeqCst);
                    ReanchorRequired
                })
                .map(|_| ())
            },
            |_| -> Result<(), OpenError> { panic!("successful delay apply must not tear down the candidate") },
        )
        .expect("candidate is published only after delay succeeds");
        published.store(true, Ordering::SeqCst);

        assert_eq!(apply_calls.load(Ordering::SeqCst), 1);
        assert!(published.load(Ordering::SeqCst));
        assert_eq!(candidate.binding(), &candidate_binding);
        assert!(route.lock().unwrap().binding_is_active(&candidate_binding));
        assert!(!route.lock().unwrap().callback_is_current(&candidate_binding));
    }

    #[test]
    fn precise_attach_delay_apply_failure_cleans_candidate_and_preserves_current_peer() {
        let route = injected_route();
        let peer =
            InjectedOutputRouteLease::acquire_scoped(route.clone(), output_scope("peer", 2), player_scope()).unwrap();
        peer.publish_callback_current().unwrap();
        let peer_binding = peer.binding().clone();
        let candidate =
            InjectedOutputRouteLease::acquire_scoped(route.clone(), output_scope("candidate", 3), player_scope())
                .unwrap();
        let candidate_binding = candidate.binding().clone();
        let apply_calls = AtomicUsize::new(0);
        let published = AtomicBool::new(false);
        let result = apply_establishment_delay(
            candidate,
            delay(),
            |candidate, delay_ms| {
                super::super::output::apply_device_delay(&route, candidate.binding(), delay_ms, |_, _| {
                    apply_calls.fetch_add(1, Ordering::SeqCst);
                    ReanchorRequired
                })?;
                Err(DeviceDelayApplyError::Route(OpenError::Backend(
                    sendspin::audio::OutputBackendError::new("injected actuator rejection after delay apply"),
                )))
            },
            teardown_candidate,
        );
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("delay rejection must reject the candidate"),
        };

        assert_eq!(apply_calls.load(Ordering::SeqCst), 1);
        assert!(!published.load(Ordering::SeqCst));
        assert!(matches!(
            error,
            Gate0OutputEstablishmentFailure::Delay { cleanup: None, .. }
        ));
        let owner = route.lock().unwrap();
        assert_eq!(
            owner.validate_binding(&candidate_binding),
            Err(OutputRouteError::StaleLease)
        );
        assert_eq!(owner.validate_binding(&peer_binding), Ok(()));
        assert!(owner.callback_is_current(&peer_binding));
    }

    #[test]
    fn precise_attach_delay_cleanup_proof_gap_quarantines_candidate_and_preserves_peer() {
        let route = injected_route();
        let peer_scope = output_scope("peer", 4);
        let peer = InjectedOutputRouteLease::acquire_scoped(route.clone(), peer_scope, player_scope()).unwrap();
        peer.publish_callback_current().unwrap();
        let peer_binding = peer.binding().clone();
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let candidate_scope = renderer.mint_scope().unwrap();
        let candidate =
            InjectedOutputRouteLease::acquire_scoped(route.clone(), output_scope("candidate", 5), candidate_scope)
                .unwrap();
        let generation = candidate.binding().generation();
        let candidate_binding = candidate.binding().clone();
        let apply_calls = AtomicUsize::new(0);
        let published = AtomicBool::new(false);
        let result = apply_establishment_delay(
            candidate,
            delay(),
            |candidate, delay_ms| {
                super::super::output::apply_device_delay(&route, candidate.binding(), delay_ms, |_, _| {
                    apply_calls.fetch_add(1, Ordering::SeqCst);
                    ReanchorRequired
                })?;
                Err(DeviceDelayApplyError::Route(OpenError::Backend(
                    sendspin::audio::OutputBackendError::new("injected actuator rejection after delay apply"),
                )))
            },
            |_| {
                let outcome = renderer.teardown(candidate_scope);
                super::super::output::finalize_terminal_outcome_for_test(
                    route.clone(),
                    candidate_binding.clone(),
                    &outcome,
                )
            },
        );
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("cleanup proof gap must remain typed"),
        };

        assert_eq!(apply_calls.load(Ordering::SeqCst), 1);
        assert!(!published.load(Ordering::SeqCst));
        assert_eq!(error.reason(), OutputRouteFailureReason::TeardownUnproven);
        let mut owner = route.lock().unwrap();
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.validate_binding(&peer_binding), Ok(()));
        assert!(owner.callback_is_current(&peer_binding));
        assert_eq!(owner.validate_binding(&candidate_binding), Ok(()));
        assert!(!owner.binding_is_active(&candidate_binding));
        let failures = owner.teardown_unproven_notifications();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].lease_id, candidate_binding.lease_id().get());
        assert!(
            owner
                .try_acquire_scoped(output_scope("replacement", 6), player_scope())
                .is_ok()
        );
        drop(owner);

        let route = injected_route();
        let peer =
            InjectedOutputRouteLease::acquire_scoped(route.clone(), output_scope("stale-peer", 7), player_scope())
                .unwrap();
        peer.publish_callback_current().unwrap();
        let peer_binding = peer.binding().clone();
        let renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let candidate_scope = renderer.mint_scope().unwrap();
        let candidate = InjectedOutputRouteLease::acquire_scoped(
            route.clone(),
            output_scope("stale-candidate", 8),
            candidate_scope,
        )
        .unwrap();
        let candidate_binding = candidate.binding().clone();
        let generation = candidate_binding.generation();
        let stale_renderer = RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap());
        let stale_outcome = stale_renderer.teardown(candidate_scope);
        assert!(stale_outcome.finalization().is_none());

        let result = apply_establishment_delay(
            candidate,
            delay(),
            |candidate, delay_ms| {
                super::super::output::apply_device_delay(&route, candidate.binding(), delay_ms, |_, _| {
                    ReanchorRequired
                })?;
                Err(DeviceDelayApplyError::Route(OpenError::Backend(
                    sendspin::audio::OutputBackendError::new("injected stale-scope actuator rejection"),
                )))
            },
            |_| {
                super::super::output::finalize_terminal_outcome_for_test(
                    route.clone(),
                    candidate_binding.clone(),
                    &stale_outcome,
                )
            },
        );
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("StaleScope cleanup proof gap must remain typed"),
        };
        assert_eq!(error.reason(), OutputRouteFailureReason::TeardownUnproven);
        assert!(
            error.to_string().contains("output route generation is stale"),
            "cleanup error must preserve the missing-finalization primary: {error}"
        );
        let mut owner = route.lock().unwrap();
        assert_eq!(owner.generation(), generation);
        assert_eq!(owner.validate_binding(&peer_binding), Ok(()));
        assert!(owner.callback_is_current(&peer_binding));
        assert_eq!(owner.validate_binding(&candidate_binding), Ok(()));
        assert!(!owner.binding_is_active(&candidate_binding));
        let failures = owner.teardown_unproven_notifications();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].lease_id, candidate_binding.lease_id().get());
        assert!(
            owner
                .try_acquire_scoped(output_scope("stale-replacement", 9), player_scope())
                .is_ok()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_gate0_integration_pcm_rejects_invalid_batch_before_capacity_mutation() {
        let preparer = Gate0PcmPreparer::default();
        assert!(matches!(
            preparer.prepare_pcm_bytes(123_456, 48_000, 1, bytemuck::cast_slice(&[0.0_f32, f32::NAN])),
            Err(PcmConversionFault::NonFiniteSample)
        ));
        assert!(matches!(
            preparer.prepare_pcm_bytes(123_456, 48_000, 2, bytemuck::cast_slice(&[0.0_f32, 0.5, 1.0])),
            Err(PcmConversionFault::FrameChannelMismatch)
        ));
        assert!(matches!(
            preparer.prepare_pcm_bytes(123_456, 0, 2, bytemuck::cast_slice(&[0.0_f32, 0.0])),
            Err(PcmConversionFault::DurationOverflow)
        ));
        assert!(matches!(
            preparer.prepare_pcm_bytes(i64::MAX, 1, 1, bytemuck::cast_slice(&[0.0_f32])),
            Err(PcmConversionFault::DurationOverflow)
        ));
        assert_eq!(
            validate_pcm_shape(usize::MAX, NonZeroU16::new(1).unwrap(), 48_000, 0),
            Err(PcmConversionFault::DurationOverflow)
        );
        let snapshot = preparer.scratch_snapshot().layer();
        assert_eq!(snapshot.current_bytes(), 0);
        assert_eq!(snapshot.high_water_bytes(), 0);
        assert_eq!(preparer.ingress.transport_snapshot().layer().current_bytes(), 0);
        assert_eq!(preparer.ingress.body_snapshot().layer().current_bytes(), 0);
    }

    #[test]
    fn sync_gate0_integration_pcm_preserves_headroom_and_timeline_shape() {
        let preparer = Gate0PcmPreparer::default();
        let samples = [
            -2.0,
            -1.0,
            f32::from_bits(0xbf7f_ffff),
            -0.5,
            0.0,
            0.5,
            f32::from_bits(0x3f7f_ffff),
            1.0,
            2.0,
            0.25,
        ];
        // Wire payloads can start at a non-aligned offset in a larger packet.
        let mut packet = [0_u32; 11];
        let payload = &mut bytemuck::cast_slice_mut::<_, u8>(&mut packet)[1..=samples.len() * 4];
        for (bytes, sample) in payload.chunks_exact_mut(4).zip(samples) {
            bytes.copy_from_slice(&sample.to_le_bytes());
        }
        let accepted = match preparer.prepare_pcm_bytes(123_456, 48_000, 2, payload) {
            Ok(value) => value,
            Err(error) => panic!("unexpected rejection: {error:?}"),
        };
        assert_eq!(accepted.timestamp, 123_456);
        assert_eq!(accepted.format.sample_rate, 48_000);
        assert_eq!(accepted.format.channels, 2);
        assert_eq!(accepted.samples.len(), samples.len());
        assert_eq!(accepted.duration_us(), 104);
        assert_eq!(preparer.signal.take_peak(), Some(2.0));
        assert_eq!(preparer.signal.take_peak(), None);
        assert_eq!(&*accepted.samples, &samples);
        let raw = preparer
            .prepare_file_pcm(MixedFilePcm {
                stamp: accepted.timestamp,
                samples: accepted.samples.clone(),
                format: SyncSampleFormat::new(48_000, 32, 2),
                source_time: None,
            })
            .unwrap();
        assert!(Arc::ptr_eq(&raw.audio.samples, &accepted.samples));
        assert_eq!(preparer.signal.take_peak(), Some(2.0));
        let snapshot = preparer.scratch_snapshot().layer();
        assert_eq!(snapshot.current_bytes(), 0);
        assert_eq!(snapshot.high_water_bytes(), samples.len() * 4);
        drop(accepted);
    }

    #[test]
    fn sync_gate0_integration_capacity_prestart_buffers_release_transient_layers_after_conversion() {
        let preparer = Gate0PcmPreparer::default();
        let samples = vec![0.0_f32; 882 * 2];
        let byte_len = std::mem::size_of_val(samples.as_slice());
        let mut accepted = Vec::with_capacity(64);

        for index in 0..64_i64 {
            let buffer = match preparer.prepare_pcm_bytes(index * 20_000, 44_100, 2, bytemuck::cast_slice(&samples)) {
                Ok(value) => value,
                Err(error) => {
                    panic!("pre-start buffer {index} was rejected by transient capacity: {error:?}")
                }
            };
            accepted.push(buffer);
        }

        let transport = preparer.ingress.transport_snapshot().layer();
        let body = preparer.ingress.body_snapshot().layer();
        let scratch = preparer.scratch_snapshot().layer();
        assert_eq!(accepted.len(), 64);
        assert_eq!(transport.current_bytes(), 0);
        assert_eq!(body.current_bytes(), 0);
        assert_eq!(scratch.current_bytes(), 0);
        assert_eq!(transport.current_objects(), 0);
        assert_eq!(body.current_objects(), 0);
        assert_eq!(scratch.current_objects(), 0);
        assert_eq!(transport.high_water_bytes(), byte_len);
        assert_eq!(body.high_water_bytes(), byte_len);
        assert_eq!(scratch.high_water_bytes(), byte_len);
        assert_eq!(transport.high_water_objects(), 1);
        assert_eq!(body.high_water_objects(), 1);
        assert_eq!(scratch.high_water_objects(), 1);
    }

    #[test]
    fn precise_renderer_queue_accepts_establishment_envelope_before_either_hard_limit() {
        use crate::music_player::sync::queue_depth::{
            PRECISE_MAX_RENDERER_CHUNK_FRAMES, PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ, PRECISE_MIN_RENDERER_SAMPLE_RATE_HZ,
        };
        use sendspin::audio::RendererOwner;

        for invalid_rate in [
            0,
            PRECISE_MIN_RENDERER_SAMPLE_RATE_HZ - 1,
            PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ + 1,
        ] {
            assert_eq!(
                precise_renderer_queue_limits(invalid_rate),
                Err(RendererQueueLimitsError::Invalid)
            );
        }
        let upper_limits = precise_renderer_queue_limits(PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ)
            .expect("renderer domain upper bound must remain computable");
        let upper_establishment = precise_renderer_establishment(
            PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ,
            precise_producer_chunk_frames(PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ).unwrap(),
        )
        .expect("renderer domain upper-bound duration must remain computable above the u32 multiplication range");
        assert!(u64::from(PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ) * 1_750 > u64::from(u32::MAX));
        assert_eq!(upper_establishment.duration_frames, 8_400_000);
        assert_eq!(upper_establishment.envelope_chunks, 88);
        assert_eq!(upper_establishment.establishment_frames, 8_448_000);
        assert!(
            precise_producer_chunk_frames(PRECISE_MAX_RENDERER_SAMPLE_RATE_HZ).unwrap()
                <= upper_limits.max_chunk_frames()
        );
        assert_eq!(upper_limits.max_chunk_frames(), PRECISE_MAX_RENDERER_CHUNK_FRAMES);
        let zero_owner = RendererOwner::new(precise_renderer_queue_limits(48_000).unwrap());
        let zero_scope = zero_owner.mint_scope().unwrap();
        let before = zero_owner.capacity(zero_scope).unwrap();
        assert!(matches!(zero_owner.enqueue(zero_scope, 0), EnqueueOutcome::Full { .. }));
        assert_eq!(zero_owner.capacity(zero_scope).unwrap(), before);

        let non_divisible_chunk = precise_producer_chunk_frames(44_117).unwrap();
        let non_divisible_establishment = precise_renderer_establishment(44_117, non_divisible_chunk).unwrap();
        assert_eq!(non_divisible_chunk, 882);
        assert_eq!(non_divisible_establishment.duration_frames, 77_205);
        assert_eq!(non_divisible_establishment.envelope_chunks, 88);
        assert_eq!(non_divisible_establishment.establishment_frames, 77_616);
        let non_divisible_limits = precise_renderer_queue_limits(44_117).unwrap();
        assert_eq!(non_divisible_limits.hard_frames(), 96_000);
        assert_eq!(non_divisible_limits.hard_buffers(), 218);
        assert_eq!(non_divisible_limits.max_chunk_frames(), 44_117);

        for sample_rate in [44_100_u32, 48_000, 96_000, 44_117] {
            let chunk_frames = precise_producer_chunk_frames(sample_rate).expect("canonical floor chunk");
            let limits = precise_renderer_queue_limits(sample_rate).expect("valid renderer limits");
            match sample_rate {
                44_100 => {
                    assert_eq!(limits.hard_frames(), 96_000);
                    assert_eq!(limits.hard_buffers(), 218);
                }
                96_000 => {
                    assert_eq!(limits.hard_frames(), 170_880);
                    assert_eq!(limits.hard_buffers(), 178);
                }
                _ => {}
            }
            let owner = RendererOwner::new(limits);
            let scope = owner.mint_scope().expect("renderer scope");
            let establishment_chunks = precise_renderer_establishment(sample_rate, chunk_frames)
                .and_then(|establishment| establishment.envelope_chunks.checked_add(1))
                .expect("bounded establishment chunks plus boundary");
            for _ in 0..establishment_chunks {
                assert!(matches!(
                    owner.enqueue(scope, chunk_frames),
                    EnqueueOutcome::Accepted { .. }
                ));
            }
            if sample_rate == 96_000 {
                assert_eq!(chunk_frames, 1_920);
                assert_eq!(establishment_chunks, 89);
                let capacity = owner.capacity(scope).expect("current renderer scope");
                assert_eq!(capacity.current_frames(), 170_880);
                assert_eq!(capacity.current_buffers(), 89);
            }
        }

        let chunk_frames = precise_producer_chunk_frames(44_100).unwrap();
        assert_eq!(chunk_frames, 882);
        let limits = precise_renderer_queue_limits(44_100).unwrap();
        let owner = RendererOwner::new(limits);
        let scope = owner.mint_scope().unwrap();
        for _ in 0..108 {
            assert!(matches!(
                owner.enqueue(scope, chunk_frames),
                EnqueueOutcome::Accepted { .. }
            ));
        }
        let before = owner.capacity(scope).unwrap();
        assert_eq!(before.current_frames(), 95_256);
        assert_eq!(before.current_buffers(), 108);
        assert!(before.current_buffers() < limits.hard_buffers());
        assert!(matches!(
            owner.enqueue(scope, chunk_frames),
            EnqueueOutcome::Full { .. }
        ));
        assert_eq!(owner.capacity(scope).unwrap(), before);
        assert!(matches!(owner.enqueue(scope, 0), EnqueueOutcome::Full { .. }));

        let tiny_owner = RendererOwner::new(limits);
        let tiny_scope = tiny_owner.mint_scope().unwrap();
        for _ in 0..limits.hard_buffers() {
            assert!(matches!(
                tiny_owner.enqueue(tiny_scope, 1),
                EnqueueOutcome::Accepted { .. }
            ));
        }
        let before = tiny_owner.capacity(tiny_scope).unwrap();
        assert!(before.current_frames() < limits.hard_frames());
        assert!(matches!(tiny_owner.enqueue(tiny_scope, 1), EnqueueOutcome::Full { .. }));
        assert_eq!(tiny_owner.capacity(tiny_scope).unwrap(), before);
    }

    #[test]
    fn precise_renderer_keeps_room_for_opus_packets_with_two_source_times() {
        use crate::music_player::sync::opus::{OPUS_PACKET_FRAMES, OPUS_RATE, ZoneOpusEncoder};
        use lianyin_share::structs::sync_types::{PcmSourceTime, SyncTimeval};
        use sendspin::audio::synced_player::test_support::HeadlessPlayerHarness;

        let limits = precise_renderer_queue_limits(OPUS_RATE).unwrap();
        let harness = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: OPUS_RATE,
                channels: 2,
                bit_depth: 32,
                codec_header: None,
            },
            limits,
        )
        .unwrap();
        let player = harness.player();
        let format = SyncSampleFormat::new(OPUS_RATE, 32, 2);
        let samples: Arc<[f32]> = vec![0.1; OPUS_PACKET_FRAMES * 2].into();
        let mut encoder = ZoneOpusEncoder::new(2).unwrap();
        let preparer = Gate0PcmPreparer::default();
        // Model read-ahead before the device consumes it. Each submitted block
        // keeps its actual source time, independent of the presentation time.
        for index in 0..80 {
            let mut chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(index * 20_000), samples.clone(), format);
            chunk.source_time = Some(PcmSourceTime::Advancing(index * 12_000));
            encoder
                .push(chunk, |packet| {
                    for span in preparer.prepare_stream_chunk(&packet).unwrap().unwrap() {
                        preparer.enqueue_span(&player, &span).into_result().unwrap();
                    }
                })
                .unwrap();
        }
        assert!(preparer.signal.take_peak().is_some_and(|peak| peak > 0.0));
        let queued = player.renderer_capacity().unwrap();
        assert!(queued.current_buffers() > 100, "the codec emitted separate timed spans");
        assert!(queued.current_frames() > 48_000);
        assert!(queued.current_frames() <= limits.hard_frames());
    }

    #[test]
    fn sync_gate0_integration_capacity_pcm_byte_prepare_rejects_before_pcm_allocation() {
        let preparer = Gate0PcmPreparer::default();
        let before = preparer.scratch_snapshot();
        let bytes = vec![0; super::super::capacity::TRANSPORT_HARD_BYTES + 1];
        assert!(matches!(
            preparer.prepare_pcm_bytes(0, 48_000, 2, &bytes),
            Err(PcmConversionFault::Capacity(CapacityRejection::HardLimit))
        ));
        assert_eq!(preparer.scratch_snapshot(), before);
        assert_eq!(preparer.ingress.transport_snapshot().layer().current_bytes(), 0);
        assert_eq!(preparer.ingress.body_snapshot().layer().current_bytes(), 0);
    }
}
