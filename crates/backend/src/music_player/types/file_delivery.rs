//! One file feeder per output. Keep the renderer progress cursor across capacity waits,
//! segment submissions and EOF. Never hold the output lock across a wait.
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Context;
use lianyin_share::structs::request::PlaybackOutputFailure;
use sendspin::audio::{
    CallbackObservation, EnqueueOutcome, PreparedOutputProgress, RendererHealthSnapshot, SyncedPlayer,
};
use tokio::sync::watch;

use super::{AttachedPcmStreamRuntime, Gate0PcmEnqueueOutcome};
use crate::music_player::sendspin_adapter::pcm::PcmSpan;
use crate::music_player::sync::file_overlay::{FILE_RENDER_LEAD_US, MixedFilePcm};
#[cfg(test)]
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;

pub(crate) struct FileDelivery<'a> {
    runtime: &'a AttachedPcmStreamRuntime,
    stop: &'a AtomicBool,
    progress: Option<watch::Receiver<PreparedOutputProgress>>,
}

impl FileDelivery<'_> {
    pub(crate) fn running(&self) -> bool {
        self.runtime.is_active() && !self.stop.load(Ordering::Acquire)
    }

    /// Return Zone time and the writable source frames before consuming any overlay.
    pub(crate) async fn writable(
        &mut self,
        stamp: i64,
        rate: u64,
        remaining: usize,
        first_block: bool,
    ) -> anyhow::Result<Option<(i64, usize)>> {
        while self.running() {
            let Some(now) = self.runtime.output_zone_now_us() else {
                self.runtime
                    .record_output_failure(PlaybackOutputFailure::RouteInvalidated);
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
            let window = self.runtime.file_output_window()?.context("file output closed")?;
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
                progress.changed().await?;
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

    pub(crate) async fn submit(&mut self, segment: MixedFilePcm) -> anyhow::Result<bool> {
        let prepared = self.runtime.prepare_file_pcm(segment)?;
        self.send(prepared).await
    }

    pub(crate) async fn finish(&mut self) -> anyhow::Result<bool> {
        self.send(FilePcmSubmission::End).await
    }

    async fn send(&mut self, pending: FilePcmSubmission) -> anyhow::Result<bool> {
        while self.running() {
            if let Some(progress) = &mut self.progress {
                drop(progress.borrow_and_update());
            }
            match self.runtime.try_submit(&pending)? {
                Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Full {
                    queued_frames,
                    queued_buffers,
                }) if queued_frames != 0 || queued_buffers != 0 => {
                    // LocalDevice aborts the feeder on teardown. Resend the same prepared span.
                    self.progress
                        .as_mut()
                        .context("file renderer has no progress subscription")?
                        .changed()
                        .await?;
                }
                outcome => return outcome.into_result().map(|()| true),
            }
        }
        Ok(false)
    }
}

// Only the startup / manual budget deadline needs a clock recheck.
const MAX_TIME_CHECK: Duration = Duration::from_micros((FILE_RENDER_LEAD_US / 4) as u64);

pub(crate) struct FileOutputWindow {
    pub(crate) health: RendererHealthSnapshot,
    callback: Option<CallbackObservation>,
    device_rate: u32,
    device_delay_us: i64,
    callback_peak_us: u64,
    manual_budget: bool,
}

enum FilePcmSubmission {
    Renderer(PcmSpan),
    End,
    #[cfg(test)]
    Hardwareless(SyncPcmChunk),
}

impl FileOutputWindow {
    fn available_source_frames(&self, source_rate: u64) -> usize {
        let limits = self.health.limits();
        if self.health.queued_buffers() >= limits.hard_buffers() {
            return 0;
        }
        let available = limits
            .hard_frames()
            .saturating_sub(self.health.queued_frames())
            .min(limits.max_chunk_frames());
        (available as u64 * source_rate / u64::from(self.device_rate)) as usize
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
    fn prepare_file_pcm(&self, pcm: MixedFilePcm) -> anyhow::Result<FilePcmSubmission> {
        #[cfg(test)]
        if let Some((_, converter)) = &self.test_canonical_player {
            return converter.prepare_file_pcm(pcm).map(FilePcmSubmission::Renderer);
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        match audio_path.as_ref() {
            Some(path) => path.prepare_file_pcm(pcm).map(FilePcmSubmission::Renderer),
            #[cfg(test)]
            None => Ok(FilePcmSubmission::Hardwareless(pcm.into_chunk())),
            #[cfg(not(test))]
            None => anyhow::bail!("file output has no renderer"),
        }
    }

    fn try_submit(&self, pcm: &FilePcmSubmission) -> anyhow::Result<Gate0PcmEnqueueOutcome> {
        let span = match pcm {
            FilePcmSubmission::Renderer(span) => span,
            FilePcmSubmission::End => return self.try_finish_pcm_input(),
            #[cfg(test)]
            FilePcmSubmission::Hardwareless(chunk) => {
                self.enqueue_pcm_ref(chunk)?;
                return Ok(Gate0PcmEnqueueOutcome::AlreadyPrepared);
            }
        };
        anyhow::ensure!(self.is_active(), "retired receiver cannot consume PCM");
        #[cfg(test)]
        if let Some((player, converter)) = &self.test_canonical_player {
            return Ok(converter.enqueue_file_pcm(player, span));
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        let path = audio_path.as_ref().context("file output has no renderer")?;
        Ok(path.enqueue_file_pcm(span))
    }

    pub(crate) fn file_output_window(&self) -> anyhow::Result<Option<FileOutputWindow>> {
        self.with_file_player(|player| {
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
            Ok(FileOutputWindow {
                health,
                callback,
                device_rate,
                device_delay_us: (player.device_delay_ms() * 1_000.0).round() as i64,
                callback_peak_us,
                manual_budget: self.file_manual_budget.load(Ordering::Relaxed),
            })
        })
    }

    pub(crate) fn file_delivery<'a>(&'a self, stop: &'a AtomicBool) -> anyhow::Result<FileDelivery<'a>> {
        let progress = self.with_file_player(|player| Ok(player.subscribe_prepared_output()))?;
        Ok(FileDelivery {
            runtime: self,
            stop,
            progress,
        })
    }

    fn with_file_player<T>(&self, read: impl FnOnce(&SyncedPlayer) -> anyhow::Result<T>) -> anyhow::Result<Option<T>> {
        #[cfg(test)]
        if let Some((player, _)) = &self.test_canonical_player {
            return read(player).map(Some);
        }
        let path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        match path.as_ref() {
            Some(path) => read(path.player()).map(Some),
            #[cfg(test)]
            None => Ok(None),
            #[cfg(not(test))]
            None => anyhow::bail!("file output has no renderer"),
        }
    }

    pub(super) fn file_mix_lead_us(&self) -> Option<u32> {
        self.file_output_window().ok().flatten().and_then(|window| {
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
                .file_output_window()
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
