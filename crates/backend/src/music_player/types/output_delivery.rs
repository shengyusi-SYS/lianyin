//! One feeder per output. File mixing, broadcast PCM and Opus use the same
//! progress cursor and capacity wait. Never keep an output lock across a wait.
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Context;
use lianyin_share::structs::request::{
    OutputDeliveryFeedback, OutputLatencyFeedback, OutputPlaybackBudget, PlaybackOutputFailure,
};
use sendspin::audio::{
    CallbackObservation, EnqueueOutcome, PreparedOutputProgress, RendererHealthSnapshot, SyncedPlayer,
};
use tokio::sync::watch;

use super::{
    AttachedPcmStreamRuntime, ExecutionLivenessGrant, Gate0PcmEnqueueOutcome, OutputStart, set_player_output_budget,
};
use crate::music_player::sendspin_adapter::pcm::{CanonicalPcmEnqueueError, Gate0PcmPreparer, PcmSpan};
use crate::music_player::sync::file_overlay::{FILE_RENDER_LEAD_US, MixedFilePcm};
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;
use lianyin_share::structs::transport_profile::TransportProfile;

pub(crate) struct OutputDelivery<'a> {
    runtime: &'a AttachedPcmStreamRuntime,
    stop: Option<&'a AtomicBool>,
    progress: Option<watch::Receiver<PreparedOutputProgress>>,
}

impl OutputDelivery<'_> {
    pub(crate) fn running(&self) -> bool {
        self.runtime.is_active() && !self.stop.is_some_and(|stop| stop.load(Ordering::Acquire))
    }

    /// Return Zone time and the writable source frames before consuming any overlay.
    pub(crate) async fn writable(
        &mut self,
        stamp: i64,
        rate: u64,
        remaining: usize,
        first_block: bool,
    ) -> anyhow::Result<Option<(i64, usize)>> {
        let mut deadline = None;
        while self.running() {
            let Some(now) = self.runtime.output_zone_now_us() else {
                self.runtime
                    .record_stream_failure(PlaybackOutputFailure::ClockInvalidated);
                return Ok(None);
            };
            let Some(progress) = &mut self.progress else {
                // A hardwareless test output has no renderer progress.
                let wait = stamp.saturating_sub(FILE_RENDER_LEAD_US).saturating_sub(now);
                if first_block || wait <= 0 {
                    return Ok(Some((now, remaining)));
                }
                tokio::time::sleep(Duration::from_micros(wait as u64).min(MAX_TIME_CHECK)).await;
                continue;
            };
            // Observe before reading capacity: a concurrent consumption must wake this wait.
            let observed = *progress.borrow_and_update();
            let window = self.runtime.output_window()?.context("file output closed")?;
            let count = remaining.min(window.available_source_frames(rate));
            if !first_block {
                let delay = window.early_file_delivery_wait(stamp, now);
                if !delay.is_zero() {
                    tokio::select! {
                        result = progress.changed() => result?,
                        () = tokio::time::sleep(delay.min(MAX_TIME_CHECK)) => {}
                    }
                    continue;
                }
            }
            if count == 0 {
                self.wait_for_capacity(&mut deadline).await?;
                continue;
            }
            if !first_block && !window.needs_file_audio(stamp, observed) {
                drop(
                    progress
                        .wait_for(|latest| {
                            latest.peak_callback_frames() != observed.peak_callback_frames()
                                || window.needs_file_audio(stamp, *latest)
                        })
                        .await?,
                );
                continue;
            }
            return Ok(Some((now, count)));
        }
        Ok(None)
    }

    pub(crate) async fn chunk(&mut self, chunk: &SyncPcmChunk) -> anyhow::Result<bool> {
        let prepared = self.runtime.requires_pcm_prefix();
        anyhow::ensure!(
            !prepared || self.runtime.installed_execution().is_some(),
            "stream audio arrived before the prepared output was scheduled"
        );
        chunk.validate_semantics()?;
        anyhow::ensure!(
            chunk.is_opus() == (self.runtime.transport_metadata.profile == TransportProfile::Opus)
                && (!prepared || chunk.format() == self.runtime.stream_format),
            "audio payload differs from the attached transport"
        );
        let spans = self.runtime.with_output(|_, pcm| pcm.prepare_stream_chunk(chunk))?;
        #[cfg(test)]
        if spans.is_none() {
            self.runtime.enqueue_hardwareless(chunk)?;
            return Ok(true);
        }
        let Some(spans) = spans.flatten() else {
            // Already admitted as part of the scheduled prefix.
            return Ok(true);
        };
        for span in spans {
            if !self.send(Some(span)).await? {
                return Ok(false);
            }
        }
        #[cfg(test)]
        self.runtime.record_test_audio_ingress(chunk);
        Ok(true)
    }

    pub(crate) async fn submit(&mut self, segment: MixedFilePcm) -> anyhow::Result<bool> {
        #[cfg(test)]
        if self.progress.is_none() {
            self.runtime.enqueue_hardwareless(&segment.into_chunk())?;
            return Ok(true);
        }
        let span = self
            .runtime
            .with_output(|_, pcm| pcm.prepare_file_pcm(segment))?
            .context("file output has no renderer")?;
        self.send(Some(span)).await
    }

    pub(crate) async fn finish(&mut self) -> anyhow::Result<bool> {
        self.send(None).await
    }

    // Start a single budget only on actual backpressure. Notifications without
    // space for this span cannot extend it. Normal lead-time pacing is separate.
    async fn wait_for_capacity(&mut self, deadline: &mut Option<tokio::time::Instant>) -> anyhow::Result<()> {
        let deadline = *deadline
            .get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_millis(ExecutionLivenessGrant::TTL_MS));
        let progress = self
            .progress
            .as_mut()
            .context("renderer has no progress subscription")?;
        if tokio::time::Instant::now() < deadline
            && let Ok(result) = tokio::time::timeout_at(deadline, progress.changed()).await
        {
            if result.is_err() && self.running() {
                self.runtime
                    .record_stream_failure(PlaybackOutputFailure::RendererTerminal);
            }
            return result.context("renderer progress closed");
        }
        if self.running() {
            self.runtime
                .record_stream_failure(PlaybackOutputFailure::StreamInterrupted);
        }
        anyhow::bail!("output did not free renderer capacity")
    }

    async fn send(&mut self, span: Option<PcmSpan>) -> anyhow::Result<bool> {
        let mut deadline = None;
        while self.running() {
            if let Some(progress) = &mut self.progress {
                drop(progress.borrow_and_update());
            }
            let outcome = match &span {
                Some(span) => self
                    .runtime
                    .with_output(|player, pcm| Ok(pcm.enqueue_span(player, span)))?
                    .context("output has no renderer")?,
                None => self.runtime.try_finish_pcm_input()?,
            };
            match outcome {
                Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Full {
                    queued_frames,
                    queued_buffers,
                }) if queued_frames != 0 || queued_buffers != 0 => self.wait_for_capacity(&mut deadline).await?,
                outcome => return outcome.into_result().map(|()| true),
            }
        }
        Ok(false)
    }
}

// Only the startup / manual budget deadline needs a clock recheck.
const MAX_TIME_CHECK: Duration = Duration::from_micros((FILE_RENDER_LEAD_US / 4) as u64);

pub(crate) struct OutputWindow {
    pub(crate) health: RendererHealthSnapshot,
    callback: Option<CallbackObservation>,
    device_rate: u32,
    device_delay_us: i64,
    callback_peak_us: u64,
    manual_budget: bool,
}

impl OutputWindow {
    fn free_device_frames(&self) -> usize {
        let limits = self.health.limits();
        if self.health.queued_buffers() >= limits.hard_buffers() {
            return 0;
        }
        limits.hard_frames().saturating_sub(self.health.queued_frames())
    }

    fn available_source_frames(&self, source_rate: u64) -> usize {
        let available = self.free_device_frames().min(self.health.limits().max_chunk_frames());
        (available as u64 * source_rate / u64::from(self.device_rate)) as usize
    }

    fn delivery(
        &self,
        player: &SyncedPlayer,
        input: &Gate0PcmPreparer,
        observed_zone_us: i64,
    ) -> Option<OutputDeliveryFeedback> {
        let accepted_end_us = input.accepted_end_us()?;
        // The delivery loop already keeps this watch active. A callback
        // can have advanced since the worker's last publication.
        let progress = *player.subscribe_prepared_output().borrow();
        let consumed = self.health.consumed_frames().saturating_sub(progress.consumed_frames());
        let ready = progress.contiguous_prepared_frames().saturating_sub(consumed);
        let micros = |frames: u64| u32::try_from(frames * 1_000_000 / u64::from(self.device_rate)).unwrap_or(u32::MAX);
        let queued = self.health.queued_frames() as u64;
        // A converter may retain the end of an accepted block before its
        // next output. Reserve only the part outside the renderer queue.
        // Never turn a timestamp gap into occupied capacity.
        let held_us = progress
            .media_boundary_us()
            .filter(|_| progress.contiguous_queued_frames() >= progress.queued_frames() as u64)
            .map_or(0, |through| {
                let accounted = micros(queued + consumed);
                accepted_end_us
                    .saturating_sub(through)
                    .saturating_sub(i64::from(accounted))
                    .max(0)
            });
        Some(OutputDeliveryFeedback {
            observed_zone_us,
            accepted_end_us,
            playable_us: micros(ready.min(queued)),
            available_us: micros(self.free_device_frames() as u64)
                .saturating_sub(u32::try_from(held_us).unwrap_or(u32::MAX)),
        })
    }

    fn preparation_us(&self) -> u64 {
        // A small request can immediately precede a larger one. The renderer
        // reports the peak for this binding, even when it publishes events in a batch.
        let callback_us = if self.manual_budget {
            self.callback.map_or(0, |callback| callback.period().as_micros() as u64)
        } else {
            self.callback_peak_us
        };
        if callback_us == 0 {
            return FILE_RENDER_LEAD_US as u64;
        }
        let preparation = callback_us.saturating_mul(2) + (FILE_RENDER_LEAD_US / 4) as u64;
        let floor = if self.manual_budget {
            FILE_RENDER_LEAD_US
        } else {
            FILE_RENDER_LEAD_US / 2
        };
        preparation.max(floor as u64)
    }

    fn needs_file_audio(&self, stamp_us: i64, progress: PreparedOutputProgress) -> bool {
        let rate = u64::from(self.device_rate);
        let admitted_us = progress.media_boundary_us().map_or_else(
            || self.health.queued_frames().max(progress.queued_frames()) as u64 * 1_000_000 / rate,
            |boundary| stamp_us.saturating_sub(boundary).max(0) as u64,
        );
        let prepared_us = progress.prepared_frames() * 1_000_000 / rate;
        // Audio still in preparation counts against how far ahead the feeder can mix.
        admitted_us.max(prepared_us) <= self.preparation_us()
    }

    fn early_file_delivery_wait(&self, stamp_us: i64, now_us: i64) -> Duration {
        // Explicit budgets and startup constrain how early source PCM is mixed.
        let constrain_early_delivery = (self.manual_budget || self.health.consumed_frames() == 0)
            && self.callback.and_then(CallbackObservation::window).is_some();
        let early_wait_us = if constrain_early_delivery {
            stamp_us
                .saturating_sub(self.estimated_mix_lead_us())
                .saturating_sub(now_us)
                .max(0) as u64
        } else {
            0
        };
        Duration::from_micros(early_wait_us)
    }

    fn estimated_mix_lead_us(&self) -> i64 {
        let device_lead = self.callback.and_then(CallbackObservation::window).map_or(0, |window| {
            window
                .next_presentation_at()
                .saturating_duration_since(window.next_callback_at())
                .as_micros() as i64
                + self.device_delay_us
        });
        if self.manual_budget {
            return self.callback.map_or(self.preparation_us() as i64, |observation| {
                crate::music_player::sync::file_overlay::render_lead_us(
                    observation.window(),
                    observation.period(),
                    self.device_delay_us,
                )
            });
        }
        device_lead.saturating_add(self.preparation_us() as i64)
    }
}

impl AttachedPcmStreamRuntime {
    pub(crate) fn record_stream_failure(&self, fallback: PlaybackOutputFailure) -> PlaybackOutputFailure {
        let _ = self.output_failure();
        *self.facts.failure.get_or_init(|| fallback)
    }

    pub(crate) fn record_pcm_rejection(&self, error: &anyhow::Error) -> PlaybackOutputFailure {
        let failure = match error.downcast_ref::<CanonicalPcmEnqueueError>() {
            Some(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(
                EnqueueOutcome::Closed | EnqueueOutcome::StaleScope,
            ))) => PlaybackOutputFailure::RendererTerminal,
            Some(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Full { .. }))) => {
                PlaybackOutputFailure::StreamInterrupted
            }
            _ => PlaybackOutputFailure::InvalidAudio,
        };
        self.record_stream_failure(failure)
    }

    pub(crate) fn output_window(&self) -> anyhow::Result<Option<OutputWindow>> {
        self.with_output(|player, _| self.sample_window(player))
    }

    fn sample_window(&self, player: &SyncedPlayer) -> anyhow::Result<OutputWindow> {
        let health = player
            .renderer_health()
            .map_err(|error| anyhow::anyhow!("file output capacity unavailable: {error:?}"))?;
        anyhow::ensure!(
            health.terminal().is_none() && health.fault().is_none(),
            "file output closed"
        );
        let callback = player.callback_observation().ok().flatten();
        let device_rate = player.format().sample_rate;
        let callback_peak_us = callback.map_or(0, |callback| {
            callback.peak_frames() as u64 * 1_000_000 / u64::from(device_rate)
        });
        Ok(OutputWindow {
            health,
            callback,
            device_rate,
            device_delay_us: (player.device_delay_ms() * 1_000.0).round() as i64,
            callback_peak_us,
            manual_budget: self.file_manual_budget.load(Ordering::Relaxed),
        })
    }

    pub(crate) fn output_delivery<'a>(&'a self, stop: Option<&'a AtomicBool>) -> anyhow::Result<OutputDelivery<'a>> {
        let progress = self.with_output(|player, _| Ok(player.subscribe_prepared_output()))?;
        Ok(OutputDelivery {
            runtime: self,
            stop,
            progress,
        })
    }

    fn with_output<T>(
        &self,
        read: impl FnOnce(&SyncedPlayer, &Gate0PcmPreparer) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        #[cfg(test)]
        if let Some((player, pcm)) = &self.test_canonical_player {
            return read(player, pcm).map(Some);
        }
        let path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        match path.as_ref() {
            Some(path) => read(path.player(), path.pcm_preparer()).map(Some),
            #[cfg(test)]
            None => Ok(None),
            #[cfg(not(test))]
            None => anyhow::bail!("output has no renderer"),
        }
    }

    pub(crate) fn apply_output_budget(&self, budget: OutputPlaybackBudget) -> OutputLatencyFeedback {
        self.observe_output(Some(budget)).0
    }

    pub(super) fn record_file_budget(&self, budget: OutputPlaybackBudget) {
        if self.file_overlays.get().is_some() {
            self.file_manual_budget.store(
                matches!(budget, OutputPlaybackBudget::Milliseconds(_)),
                Ordering::Relaxed,
            );
        }
    }

    /// A renewal samples one renderer for the queue, callback and playback
    /// budget. Read the release gate first, as release takes it before the path.
    pub(crate) fn observe_output(&self, budget: Option<OutputPlaybackBudget>) -> (OutputLatencyFeedback, Option<u64>) {
        if let Some(budget) = budget {
            self.record_file_budget(budget);
            if budget != OutputPlaybackBudget::Hold && self.endpoint_clock_capability.is_some() {
                self.facts.release_legacy_file();
            }
        }
        let running = budget != Some(OutputPlaybackBudget::Hold)
            && !matches!(&self.facts.start, OutputStart::Deferred(released) if !*released.lock());
        let observe = |player: &SyncedPlayer, input: &Gate0PcmPreparer| {
            let window = self.sample_window(player).ok();
            let pending = window
                .as_ref()
                .filter(|window| running && window.health.queued_frames() > 0)
                .map(|window| window.health.consumed_frames());
            if let Some(budget) = budget {
                set_player_output_budget(player, budget);
            }
            let delivery = window
                .as_ref()
                .filter(|_| self.file_overlays.get().is_none())
                .and_then(|window| window.delivery(player, input, self.output_zone_now_us()?));
            (
                OutputLatencyFeedback {
                    delivery,
                    muted: player.source_age_muted(),
                    frame: None,
                    file_mix_lead_us: self.file_mix_lead_us(window.as_ref()),
                },
                pending,
            )
        };

        #[cfg(test)]
        if let Some((player, input)) = &self.test_canonical_player {
            return observe(player, input);
        }
        let path = self.audio_path.lock().unwrap_or_else(|error| error.into_inner());
        let Some(path) = path.as_ref() else {
            return (
                OutputLatencyFeedback {
                    muted: budget.is_some_and(|budget| budget != OutputPlaybackBudget::Automatic),
                    frame: None,
                    delivery: None,
                    file_mix_lead_us: None,
                },
                None,
            );
        };
        let (mut feedback, pending) = observe(path.player(), path.pcm_preparer());
        if self
            .endpoint_clock_capability
            .as_ref()
            .is_none_or(|clock| clock.is_ready_for_precise_sync())
        {
            feedback.frame = path.frame_presentation(self.settings.device_delay);
        }
        (feedback, pending)
    }

    fn file_mix_lead_us(&self, window: Option<&OutputWindow>) -> Option<u32> {
        window.and_then(|window| {
            let lead_us = if let Some(overlays) = self.file_overlays.get() {
                let mixed = self
                    .output_zone_now_us()
                    .map_or(0, |now_us| overlays.locally_mixed_ahead_us(now_us));
                window.estimated_mix_lead_us().max(mixed)
            } else {
                // Broadcast PCM and Opus also use this feedback to time their file publication.
                let observation = window.callback?;
                crate::music_player::sync::file_overlay::render_lead_us(
                    observation.window(),
                    observation.period(),
                    window.device_delay_us,
                )
            };
            u32::try_from(lead_us.saturating_add(FILE_RENDER_LEAD_US / 2)).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::sync::file_overlay::FileOverlayBus;
    use lianyin_share::structs::{
        sync_types::{StreamExecutionTuple, SyncSampleFormat},
        transport_profile::TransportProfileMetadata,
    };
    use sendspin::audio::{
        AudioFormat, Codec, RendererQueueLimits, synced_player::test_support::HeadlessPlayerHarness,
    };

    #[test]
    fn file_delivery_preserves_the_lead_under_a_manual_latency_budget() {
        const RATE: u32 = 48_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let mut output = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: RATE,
                channels: 1,
                bit_depth: 32,
                codec_header: None,
            },
            RendererQueueLimits::new(4_800, 8, 960).unwrap(),
        )
        .unwrap();
        let runtime = AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 0),
            TransportProfileMetadata::pcm_f32le(RATE, 1),
            0,
            format,
            None,
        )
        .with_canonical_test_player(output.player());
        runtime.file_overlays.set(FileOverlayBus::new(format)).unwrap();
        let wait = |runtime: &AttachedPcmStreamRuntime| {
            runtime
                .output_window()
                .unwrap()
                .unwrap()
                .early_file_delivery_wait(70_000, 0)
        };
        output.render_at(0, 30_000, 960);
        assert_eq!(wait(&runtime), Duration::ZERO);
        output.render_at(20_000, 30_000, 240);
        assert_eq!(wait(&runtime), Duration::ZERO);
        runtime.apply_output_budget(lianyin_share::structs::request::OutputPlaybackBudget::Milliseconds(
            std::num::NonZeroU32::new(50).unwrap(),
        ));
        assert_eq!(wait(&runtime), Duration::from_millis(20));
    }
}
