//! Timed additions to an independently decoded file. The renderer consumes one mixed stream.
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
#[cfg(test)]
use lianyin_share::structs::sync_types::SyncTimeval;
use lianyin_share::structs::sync_types::{PcmSourceTime, SyncSampleFormat};
use parking_lot::Mutex;
#[cfg(not(feature = "local-preview"))]
use tokio::sync::broadcast;

#[cfg(not(feature = "local-preview"))]
mod remote;
#[cfg(not(feature = "local-preview"))]
pub(crate) use remote::AudioChunkReceiver;

use super::{
    pcm_chunk::{PcmF32Le, SyncPcmChunk},
    queue_depth::PRECISE_PRODUCER_CHUNKS_PER_SECOND,
};
use crate::music_player::{pcm_processing::PcmMixer, quality::mixing::LimiterSignal};

const BLOCK_US: i64 = 1_000_000 / PRECISE_PRODUCER_CHUNKS_PER_SECOND as i64;
pub(crate) const FILE_RENDER_LEAD_US: i64 = 2 * BLOCK_US;
const OVERLAY_SEND_LEAD_US: i64 = 4 * BLOCK_US;
const OVERLAY_BUFFER_CHUNKS: usize = 256;

/// Give the next file interval two blocks beyond the render window for delivery.
pub(crate) fn file_send_lead_us(mix_lead_us: i64) -> i64 {
    mix_lead_us.saturating_add(2 * BLOCK_US).max(OVERLAY_SEND_LEAD_US)
}

pub(crate) fn render_lead_us(
    callback: Option<sendspin::audio::CallbackWindow>,
    period: std::time::Duration,
    device_delay_us: i64,
) -> i64 {
    let offset = callback.map_or(0, |window| {
        window
            .next_presentation_at()
            .saturating_duration_since(window.next_callback_at())
            .as_micros() as i64
    });
    let preparation = 2 * period.as_micros() as i64 + FILE_RENDER_LEAD_US / 4;
    FILE_RENDER_LEAD_US.max(offset + device_delay_us + preparation)
}

#[derive(Clone, Debug)]
pub struct FileOverlayBus(Arc<OverlayHistory>);

#[derive(Debug)]
struct OverlayHistory {
    format: SyncSampleFormat,
    recent: Mutex<VecDeque<SyncPcmChunk>>,
    #[cfg(not(feature = "local-preview"))]
    published: broadcast::Sender<SyncPcmChunk>,
    mixed_until_us: AtomicI64,
    participant_mix_lead_us: AtomicI64,
}

impl FileOverlayBus {
    pub(crate) fn new(format: SyncSampleFormat) -> Self {
        Self(Arc::new(OverlayHistory {
            format,
            recent: Mutex::default(),
            #[cfg(not(feature = "local-preview"))]
            published: broadcast::channel(OVERLAY_BUFFER_CHUNKS).0,
            mixed_until_us: AtomicI64::new(i64::MIN),
            participant_mix_lead_us: AtomicI64::new(0),
        }))
    }

    pub(crate) fn format(&self) -> SyncSampleFormat {
        self.0.format
    }

    pub(crate) fn start_boundary_us(&self, now_us: i64, execution_origin_us: i64) -> i64 {
        let start_us = now_us.saturating_add(self.send_lead_us(now_us));
        let lead = start_us.saturating_sub(execution_origin_us).max(0);
        execution_origin_us.saturating_add(((lead + BLOCK_US - 1) / BLOCK_US) * BLOCK_US)
    }

    pub(crate) fn send_lead_us(&self, now_us: i64) -> i64 {
        file_send_lead_us(self.mixed_ahead_us(now_us))
    }

    pub(crate) fn mixed_ahead_us(&self, now_us: i64) -> i64 {
        self.locally_mixed_ahead_us(now_us)
            .max(self.0.participant_mix_lead_us.load(Ordering::Acquire))
            .max(FILE_RENDER_LEAD_US)
    }

    pub(crate) fn locally_mixed_ahead_us(&self, now_us: i64) -> i64 {
        self.0
            .mixed_until_us
            .load(Ordering::Acquire)
            .saturating_sub(now_us)
            .max(0)
    }

    pub(crate) fn update_participant_mix_lead(&self, lead_us: i64) {
        self.0.participant_mix_lead_us.store(lead_us, Ordering::Release);
    }

    pub(crate) fn record_mixed_until(&self, until_us: i64) {
        self.0.mixed_until_us.fetch_max(until_us, Ordering::Release);
    }

    pub(crate) fn publish(&self, chunk: SyncPcmChunk, zone_now_us: Option<i64>) {
        let start = chunk.start_usec();
        let mut history = self.0.recent.lock();
        // A replacement or stop supersedes queued sound at its own boundary.
        while history.back().is_some_and(|old| old.start_usec() >= start) {
            history.pop_back();
        }
        if let Some(last) = history.back_mut() {
            let rate = i64::from(last.format().rate_hz());
            let frames = (start
                .saturating_sub(last.start_usec())
                .saturating_mul(rate)
                .saturating_add(500_000)
                / 1_000_000) as usize;
            let keep = frames.saturating_mul(usize::from(last.format().frame_size_bytes()));
            if keep < last.data.len() {
                last.data.truncate(keep);
            }
        }
        if let Some(now) = zone_now_us {
            // Future chunks may still be needed by a reader with a shorter callback lead.
            let expired_before = now.saturating_sub(2 * OVERLAY_SEND_LEAD_US);
            while history
                .front()
                .is_some_and(|old| old.start_usec().saturating_add(old.duration_usec()) < expired_before)
            {
                history.pop_front();
            }
        }
        if history.len() == OVERLAY_BUFFER_CHUNKS {
            history.pop_front();
        }
        history.push_back(chunk.clone());
        #[cfg(not(feature = "local-preview"))]
        let _ = self.0.published.send(chunk);
    }

    fn first_overlap(&self, stamp: i64, limit: usize) -> Option<(SyncPcmChunk, i64)> {
        let rate = i64::from(self.format().rate_hz());
        let frame_size = usize::from(self.format().frame_size_bytes());
        let history = self.0.recent.lock();
        for chunk in &*history {
            let start = chunk
                .start_usec()
                .saturating_sub(stamp)
                .saturating_mul(rate)
                .saturating_add(500_000)
                .div_euclid(1_000_000);
            if start >= limit as i64 {
                break;
            }
            let count = (chunk.data.len() / frame_size) as i64;
            if count != 0 && start.saturating_add(count) > 0 {
                return Some((chunk.clone(), start));
            }
        }
        None
    }
}

pub(crate) struct FileOutputMixer {
    bus: FileOverlayBus,
    processing: PcmMixer,
}

pub(crate) struct MixedFilePcm {
    pub(crate) stamp: i64,
    pub(crate) samples: Arc<[f32]>,
    pub(crate) format: SyncSampleFormat,
    pub(crate) source_time: Option<PcmSourceTime>,
}

#[cfg(test)]
impl MixedFilePcm {
    pub(crate) fn into_chunk(self) -> SyncPcmChunk {
        let mut chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(self.stamp), self.samples, self.format);
        chunk.source_time = self.source_time;
        chunk
    }
}

impl FileOutputMixer {
    pub(crate) fn new(bus: FileOverlayBus, signal: Option<Arc<LimiterSignal>>) -> Self {
        Self {
            processing: PcmMixer::new(bus.format(), signal),
            bus,
        }
    }

    /// Mix the next independently deliverable segment on the shared timeline.
    pub(crate) fn next_segment(
        &mut self,
        stamp: i64,
        paced_us: i64,
        background: &Arc<[f32]>,
        frames: Range<usize>,
    ) -> Result<(MixedFilePcm, usize)> {
        let format = self.bus.format();
        let channels = usize::from(format.channels);
        let rate = i64::from(format.rate_hz());
        let at = |count: usize| count as i64 * 1_000_000 / rate;
        let mut count = frames.len();
        debug_assert!(count > 0);
        let mut overlay = None;
        let overlap = self.bus.first_overlap(stamp, count);
        if let Some((ref chunk, start)) = overlap {
            ensure!(chunk.format() == format, "overlay format differs from its background");
            if start > 0 {
                count = start as usize;
            } else {
                let skip = start.unsigned_abs() as usize;
                let pcm = PcmF32Le::new(&chunk.data, format.channels)
                    .and_then(|pcm| pcm.window(skip, count))
                    .context("invalid overlay PCM interval")?;
                count = pcm.frames();
                overlay = Some((chunk, skip, pcm));
            }
        }
        let end = (frames.start + count) * channels;
        let dry = if frames.start == 0 && end == background.len() {
            Arc::clone(background)
        } else {
            Arc::from(&background[frames.start * channels..end])
        };
        let (samples, source) = if let Some((chunk, skip, pcm)) = overlay {
            let gain = chunk
                .overlay_gain
                .ok_or_else(|| anyhow::anyhow!("overlay gain missing"))?;
            let samples = pcm.contiguous();
            let mixed = self
                .processing
                .mix_shared(dry, Some(&samples), f32::from(gain) / 100.0)?;
            let source = chunk.source_time.and_then(|time| {
                let (linear, fixed) = time.origins();
                PcmSourceTime::from_origins(
                    Some(linear.map_or(paced_us, |time| time.saturating_add(at(skip)).min(paced_us))),
                    fixed,
                )
            });
            (mixed, source)
        } else {
            (
                self.processing.mix_shared(dry, None, 1.0)?,
                Some(PcmSourceTime::Advancing(paced_us)),
            )
        };
        self.bus.record_mixed_until(stamp.saturating_add(at(count)));
        Ok((
            MixedFilePcm {
                stamp,
                samples,
                format,
                source_time: source,
            },
            count,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::{
        types::{AttachedPcmStreamRuntime, StreamExecutionTuple},
        zone_audio::latency::ZoneOutputLatency,
    };
    use lianyin_share::structs::transport_profile::TransportProfileMetadata;
    use sendspin::audio::{
        AudioFormat, Codec, RendererQueueLimits, ScheduledArmOutcome,
        synced_player::test_support::HeadlessPlayerHarness,
    };
    use std::num::NonZeroU32;
    use uuid::Uuid;

    #[test]
    fn file_overlay_starts_after_the_remote_mix_during_timestamp_fallback() {
        use crate::music_player::sync::monotonic_clock::monotonic_usec;

        const RATE: u32 = 48_000;
        const FRAMES: usize = 960;
        const DEVICE_DELAY_US: u64 = 620_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let mut output = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: RATE,
                channels: 1,
                bit_depth: 32,
                codec_header: None,
            },
            RendererQueueLimits::new(4 * FRAMES, 8, FRAMES).unwrap(),
        )
        .unwrap();
        let player = output.player();
        output.render_at(0, DEVICE_DELAY_US, FRAMES);
        assert!(player.callback_observation().unwrap().unwrap().window().is_some());
        output.render_at(20_000, DEVICE_DELAY_US - 20_000, FRAMES);
        assert!(player.callback_observation().unwrap().unwrap().window().is_none());

        let receiver_bus = FileOverlayBus::new(format);
        let runtime = AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(Uuid::new_v4(), 1, 0),
            TransportProfileMetadata::pcm_f32le(RATE, 1),
            0,
            format,
            None,
        )
        .with_canonical_test_player(player);
        runtime.file_overlays.set(receiver_bus.clone()).unwrap();
        let mut receiver_mix = FileOutputMixer::new(receiver_bus.clone(), None);
        let background: Arc<[f32]> = vec![0.125; FRAMES].into();
        let now = monotonic_usec();
        let start = now + DEVICE_DELAY_US as i64;
        receiver_mix.next_segment(start, now, &background, 0..FRAMES).unwrap();

        let (feedback, _) = runtime.observe_output(None);
        let participants = ["peer-output".to_owned()];
        let mut latency = ZoneOutputLatency::default();
        let attempt = Uuid::new_v4();
        latency.bind(Uuid::new_v4(), &participants, None, |_| Some(attempt));
        latency.acknowledge(&participants[0], Some(feedback), now, |_| None);
        let host_bus = FileOverlayBus::new(format);
        host_bus.update_participant_mix_lead(latency.producer_timing(&participants, None, now).file.mix_lead_us);
        let overlay_start = host_bus.start_boundary_us(now, now);
        assert!(
            overlay_start >= start + BLOCK_US,
            "host scheduled an overlay at {overlay_start} before the remote mix ended at {}",
            start + BLOCK_US,
        );
        for at in [overlay_start, overlay_start + BLOCK_US] {
            let mut overlay = SyncPcmChunk::from_samples(SyncTimeval::from_usec(at), vec![0.25; FRAMES].into(), format);
            overlay.overlay_gain = Some(100);
            receiver_bus.publish(overlay, Some(now));
            let (mixed, count) = receiver_mix.next_segment(at, now, &background, 0..FRAMES).unwrap();
            assert_eq!(count, FRAMES);
            assert!(
                mixed.samples.iter().all(|&sample| sample == 0.375),
                "the overlay marker is mixed throughout the delivered block at {at}"
            );
        }
    }

    #[test]
    fn file_overlay_keeps_future_samples_for_readers_with_different_leads() {
        const RATE: u32 = 48_000;
        const FRAMES: usize = 960;
        const START_US: i64 = 1_000_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let bus = FileOverlayBus::new(format);
        let background: Arc<[f32]> = vec![0.25; FRAMES].into();
        let mut readers = [40_000, 260_000].map(|lead| (lead, FileOutputMixer::new(bus.clone(), None)));
        bus.update_participant_mix_lead(260_000);
        let first_overlay = bus.start_boundary_us(START_US, START_US);
        assert_eq!(first_overlay, START_US + 300_000);

        for block in 0..30 {
            let now = START_US + block * BLOCK_US;
            let at = first_overlay + block * BLOCK_US;
            let fill = if block % 2 == 0 { 0.125 } else { 0.25 };
            let mut overlay = SyncPcmChunk::from_samples(SyncTimeval::from_usec(at), vec![fill; FRAMES].into(), format);
            overlay.overlay_gain = Some(100);
            bus.publish(overlay, Some(now));
            for (lead, reader) in &mut readers {
                let stamp = now + *lead;
                let (mixed, count) = reader.next_segment(stamp, stamp, &background, 0..FRAMES).unwrap();
                assert_eq!(count, FRAMES);
                let expected: f32 = if stamp < first_overlay {
                    0.25
                } else if (stamp - first_overlay) / BLOCK_US % 2 == 0 {
                    0.375
                } else {
                    0.5
                };
                assert!(
                    mixed.samples.iter().all(|sample| (sample - expected).abs() < 0.0001),
                    "reader lead {lead} at {stamp}"
                );
            }
        }
    }

    // Default T2: the file mixer's provenance must reach the real Sendspin
    // callback. Testing a source-time field alone cannot prove audible gating.
    // Both configured outputs have an effective manual budget; no real device,
    // worker thread, network, wall-clock wait or process-global clock is used.
    #[test]
    fn unified_mix_raw_callbacks_mute_expired_overlay_and_restore_current_background() {
        const RATE: u32 = 48_000;
        const BLOCK: usize = 960;
        const CALLBACK: usize = 240;
        const ORIGIN_US: i64 = 1_000_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let stamp = |block: usize| ORIGIN_US + block as i64 * 20_000;
        let marker = |frame: usize| 0.2 + frame as f32 / 100_000.0;
        let bus = FileOverlayBus::new(format);
        let ids = ["first".to_string(), "second".to_string()];
        let mut budgets = ZoneOutputLatency::default();
        budgets.bind(Uuid::new_v4(), &ids, NonZeroU32::new(100), |_| Some(Uuid::new_v4()));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut outputs = Vec::new();
        for (id, latency_us) in ids.iter().zip([5_000_u64, 10_000]) {
            let harness = HeadlessPlayerHarness::new(
                AudioFormat {
                    codec: Codec::Pcm,
                    sample_rate: RATE,
                    channels: 1,
                    bit_depth: 32,
                    codec_header: None,
                },
                RendererQueueLimits::new(4 * BLOCK, 8, BLOCK).unwrap(),
            )
            .unwrap();
            assert_eq!(
                harness.player().arm_scheduled_start(ORIGIN_US),
                ScheduledArmOutcome::Armed
            );
            let runtime = AttachedPcmStreamRuntime::new(
                StreamExecutionTuple::new(Uuid::new_v4(), 1, 0),
                TransportProfileMetadata::pcm_f32le(RATE, 1),
                0,
                format,
                None,
            )
            .with_canonical_test_player(harness.player());
            let policy = budgets
                .budget_request(id)
                .expect("configured output has a manual budget");
            assert_eq!(
                policy,
                lianyin_share::structs::request::OutputPlaybackBudget::Milliseconds(NonZeroU32::new(100).unwrap())
            );
            runtime.apply_output_budget(policy);
            outputs.push((harness, runtime, FileOutputMixer::new(bus.clone(), None), latency_us));
        }
        let publish = |at: i64, samples: Vec<f32>, source_us: i64| {
            let mut chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(at), samples.into(), format);
            chunk.overlay_gain = Some(100);
            chunk.source_time = Some(PcmSourceTime::Fixed(source_us));
            bus.publish(chunk, Some(at));
        };
        for block in 0..7 {
            if block == 3 {
                // Background remains fresh, but the contributing overlay was
                // received 300 ms ago: the 100 ms whole-mix budget must mute it.
                publish(stamp(block), vec![0.1; BLOCK], stamp(block) - 300_000);
            }
            if block == 4 {
                for part in 0..4 {
                    let at = stamp(block) - 10_000 + part * 20_000;
                    publish(at, vec![0.1; BLOCK], at - 5_000);
                }
            }
            if block == 6 {
                // Arrives after earlier background has already been consumed.
                // Its negative prefix is in the past and must never be replayed;
                // only the .15 suffix belongs to the continuing background.
                let at = stamp(block) - 10_000;
                let mut late = vec![-0.2; BLOCK / 2];
                late.extend(vec![0.15; BLOCK / 2]);
                publish(at, late, at - 5_000);
                publish(at + 20_000, vec![0.15; BLOCK], at + 15_000);
            }
            let background: Arc<[f32]> = (block * BLOCK..(block + 1) * BLOCK).map(marker).collect();
            for (output, runtime, mixer, latency_us) in &mut outputs {
                let mut delivery = runtime.output_delivery(Some(&stop)).unwrap();
                let mut offset = 0;
                while offset < BLOCK {
                    let at = stamp(block) + offset as i64 * 1_000_000 / i64::from(RATE);
                    let (segment, count) = mixer.next_segment(at, at - 15_000, &background, offset..BLOCK).unwrap();
                    assert!(
                        futures_util::FutureExt::now_or_never(delivery.submit(segment))
                            .unwrap()
                            .unwrap()
                    );
                    offset += count;
                }
                if block == 0 {
                    assert!(
                        output
                            .render_at(ORIGIN_US as u64 - *latency_us - 5_000, *latency_us, CALLBACK)
                            .iter()
                            .all(|sample| *sample == 0.0)
                    );
                }
                let mut actual = Vec::with_capacity(BLOCK);
                for offset in (0..BLOCK).step_by(CALLBACK) {
                    let presentation = stamp(block) as u64 + offset as u64 * 1_000_000 / u64::from(RATE);
                    actual.extend(output.render_at(presentation - *latency_us, *latency_us, CALLBACK));
                }
                match block {
                    2 | 6 => {
                        let added = if block == 6 { 0.15 } else { 0.0 };
                        for (offset, sample) in actual.iter().enumerate() {
                            let expected = marker(block * BLOCK + offset) + added;
                            assert!(
                                (*sample - expected).abs() < 0.000_01,
                                "block {block}, frame {offset}, latency {latency_us}: {sample} != {expected}; \
                                 fresh mixed PCM must resume at the current background frame"
                            );
                        }
                    }
                    3 | 4 => assert!(
                        actual.iter().all(|sample| *sample == 0.0),
                        "expired overlay mutes the mix immediately; one fresh block cannot bypass recovery"
                    ),
                    _ => {}
                }
                assert_eq!(
                    runtime.media_boundary_us().unwrap(),
                    Some(stamp(block + 1)),
                    "muted and audible callbacks both consume the continuing background timeline"
                );
            }
        }
    }
}
