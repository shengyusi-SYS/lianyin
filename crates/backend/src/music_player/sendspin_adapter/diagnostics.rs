//! Low-frequency sync evidence. Formatting and log I/O stay off the audio thread.

use super::pcm::RendererInputSignal;
use crate::music_player::quality::progress::{ProgressWindow, SupplyAtUnderrun};
use crate::music_player::quality::{self, DeviceStreamFormat, OutputQuality, QualityEvent};
use crate::music_player::types::RendererOutputScope;
use lianyin_share::structs::transport_profile::TransportProfile;
use sendspin::audio::{
    AudioFormat, GainControl, PlayerScope, RendererHealthSnapshot, RendererOwner, SyncDiagnosticsReader,
    SyncDiagnosticsSnapshot, SyncedPlayer, sync_diagnostics::OutputUnderrun,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT_OUTPUT_ID: AtomicU64 = AtomicU64::new(1);
const REPORT_INTERVAL: Duration = Duration::from_secs(1);
const OUTPUT_TARGET: &str = "lianyin::sync_diagnostics::output";

pub(crate) struct SourceDiagnostics {
    pub(crate) transport: TransportProfile,
    pub(crate) decoded: Option<Arc<ProgressWindow<u64>>>,
}

impl SourceDiagnostics {
    fn kind(&self) -> &'static str {
        match (self.decoded.is_some(), self.transport) {
            (true, _) => "raw",
            (false, TransportProfile::Pcm) => "pcm",
            (false, TransportProfile::Opus) => "opus",
        }
    }
}

pub(crate) struct PlayerDiagnostics {
    reader: SyncDiagnosticsReader,
    renderer_format: AudioFormat,
    device_stream_format: Option<DeviceStreamFormat>,
    gain: GainControl,
    source: Option<SourceDiagnostics>,
}

impl PlayerDiagnostics {
    pub(crate) fn new(
        player: &SyncedPlayer,
        device_stream_format: Option<DeviceStreamFormat>,
        source: Option<SourceDiagnostics>,
    ) -> Self {
        Self {
            reader: player.sync_diagnostics(),
            renderer_format: player.format().clone(),
            device_stream_format,
            gain: player.gain_control().clone(),
            source,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportPhase {
    Opened,
    Window,
    Ended,
}

struct OutputChanges {
    underrun_frames: u64,
    clipped_samples: u64,
    window_peak: Option<f32>,
    device_xruns: Option<u32>,
    correction_reanchors: u64,
}

impl OutputChanges {
    fn has_anomaly(&self) -> bool {
        self.underrun_frames > 0
            || self.clipped_samples > 0
            || self.correction_reanchors > 0
            || self.device_xruns.is_some_and(|count| count > 0)
    }
}

pub(crate) struct SyncDiagnosticReporter {
    player: PlayerDiagnostics,
    binding: Option<RendererOutputScope>,
    renderer: RendererOwner,
    scope: PlayerScope,
    signal: Arc<RendererInputSignal>,
    output_id: u64,
    last_report: Instant,
    last_callback: SyncDiagnosticsSnapshot,
    awaiting_recovery: bool,
    input_peak: Option<f32>,
    ended: bool,
}

impl SyncDiagnosticReporter {
    pub(super) fn new(
        player: PlayerDiagnostics,
        binding: Option<RendererOutputScope>,
        signal: Arc<RendererInputSignal>,
        renderer: RendererOwner,
        scope: PlayerScope,
    ) -> Self {
        let mut reporter = Self {
            player,
            binding,
            renderer,
            scope,
            signal,
            output_id: NEXT_OUTPUT_ID.fetch_add(1, Ordering::Relaxed),
            last_report: Instant::now(),
            last_callback: SyncDiagnosticsSnapshot::default(),
            awaiting_recovery: false,
            input_peak: None,
            ended: false,
        };
        reporter.report(reporter.renderer.try_health(scope).ok().flatten(), ReportPhase::Opened);
        reporter
    }

    pub(super) fn observe(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_report) < REPORT_INTERVAL {
            return;
        }
        // Throttle attempts as well as successful reports, including contention.
        self.last_report = now;
        if let Ok(health) = self.renderer.try_health(self.scope) {
            self.report(health, ReportPhase::Window);
        }
    }

    pub(super) fn report_terminal(&mut self, health: RendererHealthSnapshot) {
        if let Some(fault) = health.fault() {
            tracing::warn!(
                target: "lianyin::sync_diagnostics",
                event = "sync_output_fault",
                diagnostic_output = self.output_id,
                ?fault,
                "Precise output stopped after a renderer fault"
            );
        }
        self.ended = true;
        self.report(Some(health), ReportPhase::Ended);
    }

    fn report(&mut self, health: Option<RendererHealthSnapshot>, phase: ReportPhase) {
        let terminal = phase == ReportPhase::Ended;
        let (callback, clock) = match self.player.reader.try_observation() {
            Some(observation) => observation,
            None if phase == ReportPhase::Window => return,
            None => (self.last_callback, None),
        };
        let window_peak = self.signal.take_peak();
        if let Some(peak) = window_peak {
            self.input_peak = Some(peak.max(self.input_peak.unwrap_or_default()));
        }
        let input_peak = self.input_peak;
        let target_gain = self.player.gain.gain();
        let target_muted = self.player.gain.is_muted();
        let previous = self.last_callback;
        let gap = callback.last_underrun.filter(|gap| gap.callback > previous.callbacks);
        let supply = gap.map(|gap| self.supply_at(gap.observed_at));
        let changes = OutputChanges {
            window_peak,
            underrun_frames: callback.underrun_frames.saturating_sub(previous.underrun_frames),
            clipped_samples: callback.clipped_samples.saturating_sub(previous.clipped_samples),
            correction_reanchors: callback
                .correction_reanchors
                .saturating_sub(previous.correction_reanchors),
            device_xruns: callback
                .output_xrun_count
                .zip(previous.output_xrun_count)
                .map(|(current, previous)| current.saturating_sub(previous)),
        };
        let kind = self.player.source.as_ref().map(SourceDiagnostics::kind);
        self.last_callback = callback;
        quality::record(
            QualityEvent::Output(OutputQuality {
                binding: self.binding.clone(),
                output_instance: self.output_id,
                renderer_format: self.player.renderer_format.clone(),
                device_stream_format: self.player.device_stream_format,
                target_gain,
                target_muted,
                callback,
                clock,
                health,
                input_peak,
                supply_at_underrun: supply,
                ended: terminal,
            }),
            terminal,
        );
        if let Some(supply) = supply {
            self.awaiting_recovery = !supply.input_finished;
        }
        let recovered = self.awaiting_recovery
            && callback.last_underrun.is_some_and(|gap| {
                gap.generation == callback.generation
                    && callback.callbacks > gap.callback
                    && callback.raw_error_us.is_some()
                    && health.is_some_and(|h| h.consumed_frames() > gap.consumed_frames)
            });
        self.awaiting_recovery &= !recovered;
        if phase != ReportPhase::Window || changes.has_anomaly() || recovered {
            self.log_status(phase, callback, gap.zip(supply), changes, recovered);
        }
        let Some(health) = health else { return };
        let timestamps = health.output_timestamps();
        tracing::trace!(
            target: OUTPUT_TARGET,
            event = "sync_output_diagnostics",
            diagnostic_output = self.output_id,
            supply = ?kind,
            terminal,
            input_peak = ?input_peak,
            total_clipped_samples = callback.clipped_samples,
            target_gain,
            target_muted,
            renderer_sample_rate = self.player.renderer_format.sample_rate,
            device_format = ?self.player.device_stream_format,
            sample_age_us = ?callback.captured_at.map(|at| at.elapsed().as_micros() as u64),
            callbacks = callback.callbacks,
            requested_frames = callback.requested_frames,
            silent_callbacks = callback.silent_callbacks,
            silent_frames = callback.silent_frames,
            renderer_access_misses = callback.renderer_access_misses,
            queue_lock_misses = callback.queue_lock_misses,
            access_silence_frames = callback.access_silence_frames,
            source_age_muted_frames = callback.source_age_muted_frames,
            last_access_miss_callback = callback.last_access_miss_callback,
            last_access_miss_phase = ?callback.last_access_miss_phase,
            output_xrun_count = ?callback.output_xrun_count,
            output_buffer_size_frames = ?callback.output_buffer_size_frames,
            generation = callback.generation,
            sample_rate = callback.sample_rate,
            callback_frames = callback.callback_frames,
            max_callback_gap_us = callback.max_callback_gap_us,
            playback_delay_us = callback.playback_delay_us,
            raw_error_us = ?callback.raw_error_us,
            filtered_error_us = ?callback.filtered_error_us,
            insert_every = callback.insert_every,
            drop_every = callback.drop_every,
            inserted_frames = callback.inserted_frames,
            dropped_frames = callback.dropped_frames,
            startup_reanchors = callback.startup_reanchors,
            correction_reanchors = callback.correction_reanchors,
            last_reanchor_error_us = ?callback.last_reanchor_error_us,
            sync_lock_misses = callback.sync_lock_misses,
            underrun_frames = callback.underrun_frames,
            renderer_underrun_frames = health.underrun_frames(),
            queued_frames = health.queued_frames(),
            consumed_frames = health.consumed_frames(),
            timestamp_callbacks = timestamps.provenance_callback_count(),
            device_timestamps = timestamps.device_presentation(),
            fallback_timestamps = timestamps.monotonic_fallback(),
            unspecified_timestamps = timestamps.unspecified(),
            timestamp_regressions = timestamps.monotonic_violations(),
            fallback_unavailable = callback.fallback_unavailable,
            fallback_unsupported = callback.fallback_unsupported,
            fallback_invalid = callback.fallback_invalid,
            fallback_non_monotonic = callback.fallback_non_monotonic,
            fallback_clock_domain_mismatch = callback.fallback_clock_domain_mismatch,
            last_timestamp_fallback_callback = callback.last_timestamp_fallback_callback,
            last_timestamp_fallback = ?callback.last_timestamp_fallback,
            clock_drift_ppm = ?clock.map(|clock| clock.estimated_drift_ppm),
            clock_applied_drift_ppm = ?clock.and_then(|clock| clock.applied_drift_ppm),
            clock_rtt_us = ?clock.and_then(|clock| clock.health.last_rtt_us),
            clock_sample_age = ?clock.map(|clock| clock.sampled_at.elapsed()),
            "Precise output sync sample"
        );
    }

    fn supply_at(&self, at: Instant) -> SupplyAtUnderrun {
        let decoded = self
            .player
            .source
            .as_ref()
            .and_then(|source| source.decoded.as_ref())
            .and_then(|decoded| decoded.at_or_before(at));
        let admission = self.signal.admission.at_or_before(at);
        SupplyAtUnderrun {
            decoded_frames: decoded.map(|point| point.value),
            decode_age: decoded.map(|point| at.duration_since(point.at)),
            admission: admission.map(|point| point.value),
            admission_age: admission.map(|point| at.duration_since(point.at)),
            input_finished: self.signal.input_finished_at.get().is_some_and(|end| *end <= at),
        }
    }

    fn log_status(
        &self,
        phase: ReportPhase,
        callback: SyncDiagnosticsSnapshot,
        incident: Option<(OutputUnderrun, SupplyAtUnderrun)>,
        changes: OutputChanges,
        recovered: bool,
    ) {
        if !tracing::enabled!(target: OUTPUT_TARGET, tracing::Level::DEBUG) {
            return;
        }
        let gap = incident.map(|(gap, _)| gap);
        let supply = incident.map(|(_, supply)| supply);
        let admission = supply.and_then(|supply| supply.admission);
        let gap_age = gap.map(|gap| gap.observed_at.elapsed());
        let gap_monotonic_us = gap_age.and_then(|age| {
            super::clock::diagnostic_os_clocks()
                .0
                .and_then(|now| now.checked_sub(i64::try_from(age.as_micros()).ok()?))
        });
        tracing::debug!(
            target: OUTPUT_TARGET,
            event = "sync_output_quality",
            diagnostic_output = self.output_id,
            ?phase,
            attempt = ?self.binding.as_ref().map(|binding| binding.attempt_id),
            supply = ?self.player.source.as_ref().map(SourceDiagnostics::kind),
            device_format = ?self.player.device_stream_format,
            underrun_frames = changes.underrun_frames,
            clipped_samples = changes.clipped_samples,
            total_clipped_samples = callback.clipped_samples,
            window_input_peak = changes.window_peak,
            window_input_over_db = changes.window_peak.filter(|peak| *peak > 1.0).map(|peak| 20.0 * peak.log10()),
            input_peak = self.input_peak,
            xruns = ?changes.device_xruns,
            device_xrun_count = ?callback.output_xrun_count,
            correction_reanchors = changes.correction_reanchors,
            total_underrun_frames = callback.underrun_frames,
            total_access_silence_frames = callback.access_silence_frames,
            total_source_age_muted_frames = callback.source_age_muted_frames,
            inserted_frames = callback.inserted_frames,
            dropped_frames = callback.dropped_frames,
            fallback_non_monotonic = callback.fallback_non_monotonic,
            ?gap_age,
            ?gap_monotonic_us,
            gap_callback = ?gap.map(|gap| gap.callback),
            gap_generation = ?gap.map(|gap| gap.generation),
            gap_requested = ?gap.map(|gap| gap.requested_frames),
            gap_missing = ?gap.map(|gap| gap.missing_frames),
            gap_ready_windows = ?gap.map(|gap| gap.ready_windows),
            gap_remaining_windows = ?gap.map(|gap| gap.remaining_windows),
            gap_consumed_frames = ?gap.map(|gap| gap.consumed_frames),
            gap_requested_source_us = ?gap.and_then(|gap| gap.estimated_source_us),
            gap_callback_interval = ?gap.and_then(|gap| gap.callback_gap),
            gap_applied_delay = ?gap.map(|gap| gap.applied_delay),
            gap_measured_timestamp = ?gap.map(|gap| gap.used_device_timestamp),
            gap_device_xruns = ?gap.and_then(|gap| gap.device_xruns),
            gap_decoded_frames = ?supply.and_then(|supply| supply.decoded_frames),
            gap_decode_age = ?supply.and_then(|supply| supply.decode_age),
            gap_admission_age = ?supply.and_then(|supply| supply.admission_age),
            gap_last_admission_media_us = ?admission.map(|point| point.media_us),
            gap_last_admission_queue_frames = ?admission.map(|point| point.queued_frames),
            gap_last_admission_full = ?admission.map(|point| point.accepted_end_us.is_none()),
            gap_last_admission_end_us = ?admission.and_then(|point| point.accepted_end_us),
            gap_after_input_finished = ?supply.map(|supply| supply.input_finished),
            recovered,
            current_sync_error_us = ?callback.raw_error_us,
            latest_gap_callback = callback.last_underrun.map(|gap| gap.callback),
            "Playback output quality"
        );
    }
}

impl Drop for SyncDiagnosticReporter {
    fn drop(&mut self) {
        if !self.ended {
            self.report(self.renderer.try_health(self.scope).ok().flatten(), ReportPhase::Ended);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::{
        quality::DeviceChannelConversion, sendspin_adapter::clock::CanonicalEndpointClock, types::StreamExecutionTuple,
    };
    use cpal::{SampleFormat, SupportedBufferSize, SupportedStreamConfig};
    use lianyin_share::structs::audio_format::ChannelLayout;
    use sendspin::audio::{Codec, RendererQueueLimits, synced_player::test_support::HeadlessPlayerHarness};

    #[test]
    fn output_quality_keeps_device_stream_format_on_the_original_binding() {
        let cases = [
            (1, 48_000, SampleFormat::I16, DeviceChannelConversion::MonoToStereo),
            (8, 44_100, SampleFormat::F32, DeviceChannelConversion::ChannelMapping),
        ];
        for (channels, device_rate, sample_format, channel_conversion) in cases {
            let source = AudioFormat {
                codec: Codec::Pcm,
                sample_rate: 48_000,
                channels,
                bit_depth: 32,
                codec_header: None,
            };
            let config = SupportedStreamConfig::new(2, device_rate, SupportedBufferSize::Unknown, sample_format);
            let layout = ChannelLayout::from_mono_or_stereo(config.channels());
            let device_stream_format = DeviceStreamFormat::selected(&config, &source, layout);
            let renderer_format = if device_rate == source.sample_rate {
                source
            } else {
                AudioFormat {
                    sample_rate: device_rate,
                    channels: 2,
                    ..source
                }
            };
            let renderer = RendererOwner::new(RendererQueueLimits::new(960, 4, 240).unwrap());
            let scope = renderer.mint_scope().unwrap();
            let clock = CanonicalEndpointClock::new_local_zone_session().clock_sync();
            let harness = HeadlessPlayerHarness::with_clock_and_renderer(
                renderer_format.clone(),
                clock,
                renderer.clone(),
                scope,
                Instant::now(),
            )
            .unwrap();
            let binding = RendererOutputScope::precise_for_test(
                "output-quality",
                "left-speaker",
                StreamExecutionTuple::new(uuid::Uuid::now_v7(), 1, 1),
            );
            let reporter = SyncDiagnosticReporter::new(
                PlayerDiagnostics::new(&harness.player(), Some(device_stream_format), None),
                Some(binding.clone()),
                Arc::new(RendererInputSignal::default()),
                renderer,
                scope,
            );
            let snapshot = quality::snapshot();
            let sample = snapshot
                .recent
                .iter()
                .find_map(|record| match &record.event {
                    QualityEvent::Output(sample) if sample.binding.as_ref() == Some(&binding) => Some(sample),
                    _ => None,
                })
                .expect("quality snapshot for this renderer binding");
            assert_eq!(sample.renderer_format.channels, renderer_format.channels);
            let device = sample.device_stream_format.unwrap();
            assert_eq!(
                (device.rate_hz, device.channels, device.sample_format),
                (device_rate, 2, sample_format)
            );
            assert_eq!(device.layout, ChannelLayout::from_mono_or_stereo(2));
            assert_eq!(device.channel_conversion, Some(channel_conversion));
            assert_eq!(device.resampled, device_rate == 44_100);
            drop(reporter);
            assert!(quality::snapshot().ended.iter().any(|record| matches!(&record.event,
                QualityEvent::Output(sample) if sample.binding.as_ref() == Some(&binding)
                    && sample.ended && sample.device_stream_format == Some(device_stream_format))));
        }
    }
}
