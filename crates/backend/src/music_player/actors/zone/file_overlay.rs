//! One Zone-owned overlay publisher for every reader of a RAW execution.
use super::super::broadcast_producer::send_pcm_chunk;
use super::*;
use crate::music_player::sync::{
    file_overlay::FileOverlayBus, monotonic_clock::monotonic_usec, pcm_chunk::SyncPcmChunk,
    queue_depth::precise_producer_chunk_frames,
};
use lianyin_share::structs::sync_types::SyncTimeval;
use std::sync::atomic::Ordering;

/// Sparse presentation frames are separate from frames consumed from the input.
#[derive(Default)]
struct OverlayCursor {
    frame: u64,
    mixer_frame: u64,
    starved: bool,
}

impl OverlayCursor {
    fn boundary_us(&self, origin_us: i64, rate: u32) -> i64 {
        origin_us.saturating_add((self.frame * 1_000_000 / u64::from(rate)) as i64)
    }

    fn start_at(&mut self, start_us: i64, origin_us: i64, rate: u32) {
        self.frame =
            ((start_us.saturating_sub(origin_us).max(0) as u128 * u128::from(rate)).div_ceil(1_000_000)) as u64;
        self.starved = false;
    }

    fn publish(
        &mut self,
        rendered: &mut crate::music_player::zone_audio::RenderedBlock,
        now_us: i64,
        origin_us: i64,
        gain: u8,
        bus: &FileOverlayBus,
        timeline: &std::sync::Mutex<crate::music_player::zone_audio::timeline::InputTimeline>,
    ) -> usize {
        let format = bus.format();
        let count = rendered.samples.len() / usize::from(format.channels);
        if count == 0 {
            // Pending followed directly by EOF must retain the last submitted
            // boundary. Only actual resumed PCM can establish a later interval.
            self.starved |= rendered.pending;
            return 0;
        }
        if self.starved
            && self.boundary_us(origin_us, format.rate_hz()) <= now_us.saturating_add(bus.mixed_ahead_us(now_us))
        {
            let start_us = bus
                .start_boundary_us(now_us, origin_us)
                .max(self.boundary_us(origin_us, format.rate_hz()));
            self.start_at(start_us, origin_us, format.rate_hz());
        }
        self.starved = false;
        for span in &mut rendered.source_times {
            span.frame = self.frame + span.frame.saturating_sub(self.mixer_frame);
        }
        let at = self.boundary_us(origin_us, format.rate_hz());
        let mut inputs = timeline.lock().unwrap_or_else(|e| e.into_inner());
        inputs.advance_to_frame(self.frame);
        inputs.record_inputs(std::mem::take(&mut rendered.source_times));
        drop(inputs);
        let mut chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(at), rendered.samples.clone(), format);
        chunk.overlay_gain = Some(gain);
        send_pcm_chunk(chunk, timeline, self.frame, |part| {
            timeline.lock().unwrap_or_else(|e| e.into_inner()).record_chunk(
                part.start_usec(),
                (part.data.len() / usize::from(format.frame_size_bytes())) as u64,
                now_us,
            );
            bus.publish(part, Some(now_us));
        });
        self.frame += count as u64;
        self.mixer_frame += count as u64;
        count
    }
}

impl Zone {
    pub(super) fn start_file_overlay_producer(state: &mut ZoneState) {
        let Some(bus) = state.audio_inputs.file_overlays.clone() else {
            return;
        };
        let format = bus.format();
        let mut mixer = ZoneAudioMixer::new(format);
        let origin = state.zone_audio_hub.producer_origin_handle();
        let stop = state.producer_stop_flag.clone();
        let gate = state.producer_push_gate.clone();
        let zone = state.myself.clone();
        let timeline = Arc::new(std::sync::Mutex::new(
            crate::music_player::zone_audio::timeline::InputTimeline::new(format.rate_hz()),
        ));
        let producer_timeline = timeline.clone();
        let (commands, receiver) = std::sync::mpsc::channel();
        let settings = state.audio_inputs.settings;
        let worker = tokio::task::spawn_blocking(move || {
            let frames = precise_producer_chunk_frames(format.rate_hz()).expect("prepared file format");
            let mut pcm = crate::music_player::pcm_processing::PcmMixer::new(format, None);
            let mut gain = settings.background_percent;
            let mut cursor = OverlayCursor::default();
            let mut active = false;
            let mut pending = None;
            let release = |at: i64| {
                let mut chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(at), Arc::from([]), format);
                chunk.overlay_gain = Some(100);
                bus.publish(chunk, Some(monotonic_usec()));
            };
            while !stop.load(Ordering::Acquire) {
                // Admission arms the shared origin before opening this gate.
                // A retained lane may have prepared while the new outputs did.
                if !gate.load(Ordering::Acquire) || origin.load(Ordering::Acquire) < 0 {
                    mixer.set_presenting(false);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                if !active && pending.is_none() {
                    match receiver.recv_timeout(std::time::Duration::from_millis(50)) {
                        Ok(command) => pending = Some(command),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                while let Some(command) = pending.take().or_else(|| receiver.try_recv().ok()) {
                    let command = match command {
                        MixerCommand::RestoreOverlay(id, input, cancellation) => {
                            if cancellation.is_cancelled() {
                                continue;
                            }
                            MixerCommand::Install(InputLane::Overlay, id, input)
                        }
                        command => command,
                    };
                    let event = match command {
                        MixerCommand::Install(InputLane::Overlay, id, input) => {
                            let origin_us = origin.load(Ordering::Acquire);
                            let start_us = bus
                                .start_boundary_us(monotonic_usec(), origin_us)
                                .max(cursor.boundary_us(origin_us, format.rate_hz()));
                            if active {
                                release(start_us);
                            }
                            cursor.start_at(start_us, origin_us, format.rate_hz());
                            active = true;
                            let event = mixer.install(InputLane::Overlay, id, input);
                            // Outputs apply the single persistent gain/limiter.
                            // This source publishes the overlay's original PCM.
                            mixer.set_enabled(false);
                            event
                        }
                        MixerCommand::Remove(lane, id) => {
                            let event = mixer.remove(lane, id);
                            if event.is_some() && active {
                                release(cursor.boundary_us(origin.load(Ordering::Acquire), format.rate_hz()));
                                active = false;
                            }
                            event
                        }
                        MixerCommand::Settings(settings) => {
                            gain = settings.background_percent;
                            None
                        }
                        MixerCommand::Finish => return,
                        MixerCommand::Install(InputLane::Background, ..) | MixerCommand::RestoreOverlay(..) => continue,
                    };
                    if let Some(event) = event {
                        let _ = zone.cast(ZoneMessage::AudioInputEvent(stop.clone(), event));
                    }
                }
                if !active {
                    mixer.set_presenting(false);
                    continue;
                }
                // Publish beyond the immutable background with time to deliver it to each reader.
                let now = monotonic_usec();
                let wait = cursor
                    .boundary_us(origin.load(Ordering::Acquire), format.rate_hz())
                    .saturating_sub(now)
                    .saturating_sub(bus.send_lead_us(now));
                if wait > 0 {
                    match receiver.recv_timeout(std::time::Duration::from_micros(wait.min(20_000) as u64)) {
                        Ok(command) => pending = Some(command),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                    continue;
                }
                let presenting = producer_timeline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .timing
                    .presenting;
                mixer.set_presenting(presenting);
                let mut rendered = match mixer.render_block(&mut pcm, frames) {
                    Ok(rendered) => rendered,
                    Err(error) => {
                        tracing::warn!(%error, "cannot render the file overlay");
                        return;
                    }
                };
                let count = cursor.publish(
                    &mut rendered,
                    monotonic_usec(),
                    origin.load(Ordering::Acquire),
                    gain,
                    &bus,
                    &producer_timeline,
                );
                for event in rendered.events {
                    let _ = zone.cast(ZoneMessage::AudioInputEvent(stop.clone(), event));
                }
                if !mixer.has_inputs() {
                    release(cursor.boundary_us(origin.load(Ordering::Acquire), format.rate_hz()));
                    active = false;
                }
                if rendered.pending || count == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        });
        state.source_preparation.tasks.register(worker);
        state.audio_inputs.commands = Some(commands);
        state.audio_inputs.timeline = Some(timeline);
        Self::sync_producer_latency(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::{
        audio_input::{buffered::InputTime, live::LiveInput},
        sync::file_overlay::FileOutputMixer,
        types::{AttachedPcmStreamRuntime, StreamExecutionTuple},
        zone_audio::timeline::InputTimeline,
    };
    use lianyin_share::structs::{
        request::PlaybackSourceOutcome, sync_types::SyncSampleFormat, transport_profile::TransportProfileMetadata,
    };
    use sendspin::audio::{
        AudioFormat, Codec, RendererQueueLimits, ScheduledArmOutcome,
        synced_player::test_support::HeadlessPlayerHarness,
    };

    // Default hermetic T2: exercise the production sparse publisher, source
    // timeline, file mixer, runtime and real Sendspin f32 callback together.
    // The explicit publication/callback times replace waits and worker threads.
    #[tokio::test]
    async fn unified_mix_raw_sparse_live_gap_preserves_background_and_presents_resumed_marker() {
        const RATE: u32 = 48_000;
        const BLOCK: usize = 960;
        const CALLBACK: usize = 240;
        const ORIGIN: i64 = 1_000_000;
        const LATENCY: u64 = 5_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let bus = FileOverlayBus::new(format);
        let timeline = std::sync::Mutex::new(InputTimeline::new(RATE));
        timeline.lock().unwrap().timing.carry_source_time = true;
        let mut cursor = OverlayCursor::default();
        cursor.start_at(1_080_000, ORIGIN, RATE);
        let (feed, source) = LiveInput::clocked(format).unwrap();
        let input_id = Uuid::now_v7();
        let mut mixer = ZoneAudioMixer::new(format);
        mixer.install(InputLane::Overlay, input_id, source.subscribe().await.unwrap());
        mixer.set_enabled(false);
        let mut pcm = crate::music_player::pcm_processing::PcmMixer::new(format, None);
        let mut publish = |mixer: &mut ZoneAudioMixer, cursor: &mut OverlayCursor, now_us| {
            let mut rendered = mixer.render_block(&mut pcm, BLOCK).unwrap();
            let count = cursor.publish(&mut rendered, now_us, ORIGIN, 100, &bus, &timeline);
            (count, rendered)
        };
        feed.push(vec![0.1; BLOCK], InputTime::Received { first_frame_us: ORIGIN })
            .await
            .unwrap();
        let (count, initial) = publish(&mut mixer, &mut cursor, ORIGIN);
        assert_eq!(count, BLOCK);
        let first = initial.events.first().unwrap();
        assert_eq!(
            timeline.lock().unwrap().scheduled_input_boundary_us(first),
            Some(1_080_000)
        );
        let (count, empty) = publish(&mut mixer, &mut cursor, 1_020_000);
        assert_eq!(count, 0);
        assert!(empty.pending);
        assert_eq!(cursor.boundary_us(ORIGIN, RATE), 1_100_000);
        feed.push(
            vec![0.1; BLOCK],
            InputTime::Received {
                first_frame_us: 1_025_000,
            },
        )
        .await
        .unwrap();
        assert_eq!(publish(&mut mixer, &mut cursor, 1_025_000).0, BLOCK);
        assert_eq!(
            cursor.boundary_us(ORIGIN, RATE),
            1_120_000,
            "a short gap inside the remaining delivery window does not postpone ready audio"
        );
        assert_eq!(publish(&mut mixer, &mut cursor, 1_040_000).0, 0);

        let mut output = HeadlessPlayerHarness::new(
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
        assert_eq!(output.player().arm_scheduled_start(ORIGIN), ScheduledArmOutcome::Armed);
        let runtime = AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(Uuid::now_v7(), 1, 0),
            TransportProfileMetadata::pcm_f32le(RATE, 1),
            0,
            format,
            None,
        )
        .with_canonical_test_player(output.player());
        let mut file_mixer = FileOutputMixer::new(bus.clone(), None);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut delivery = runtime.output_delivery(Some(&stop)).unwrap();
        let background_marker = |frame: usize| 0.15 + frame as f32 / 1_000_000.0;
        for block in 0..35 {
            let stamp = ORIGIN + block as i64 * 20_000;
            if block == 25 {
                // Live PCM resumes at 500 ms after a gap longer than both
                // forward windows. The stale 120 ms presentation cursor cannot
                // be caught by sending subsequent live blocks at normal speed.
                feed.push(vec![0.25; BLOCK], InputTime::Received { first_frame_us: stamp })
                    .await
                    .unwrap();
                assert_eq!(publish(&mut mixer, &mut cursor, stamp).0, BLOCK);
                assert_eq!(cursor.boundary_us(ORIGIN, RATE), 1_600_000);
                assert_eq!(mixer.input_position_frames(InputLane::Overlay), Some(2_880));
                let inputs = timeline.lock().unwrap();
                assert_eq!(inputs.position_frames(input_id, 1_579_999), 1_920);
                assert_eq!(inputs.position_frames(input_id, 1_600_000), 2_880);
                assert_eq!(inputs.earliest_source_us(1_400_000), None);
                assert_eq!(inputs.earliest_source_us(1_580_000), Some(1_500_000));
                drop(inputs);
                assert_eq!(publish(&mut mixer, &mut cursor, 1_520_000).0, 0);
            }
            let background: Arc<[f32]> = (block * BLOCK..(block + 1) * BLOCK).map(background_marker).collect();
            let mut offset = 0;
            while offset < BLOCK {
                let at = stamp + offset as i64 * 1_000_000 / i64::from(RATE);
                let (segment, count) = file_mixer.next_segment(at, at, &background, offset..BLOCK).unwrap();
                assert!(delivery.submit(segment).await.unwrap());
                offset += count;
            }
            if block == 0 {
                assert!(
                    output
                        .render_at(ORIGIN as u64 - LATENCY - 5_000, LATENCY, CALLBACK)
                        .iter()
                        .all(|sample| *sample == 0.0)
                );
            }
            let extra = match block {
                4 | 5 => 0.1,
                29 => 0.25,
                _ => 0.0,
            };
            for offset in (0..BLOCK).step_by(CALLBACK) {
                let at = stamp as u64 + offset as u64 * 1_000_000 / u64::from(RATE);
                let samples = output.render_at(at - LATENCY, LATENCY, CALLBACK);
                for (index, sample) in samples.iter().enumerate() {
                    let expected = background_marker(block * BLOCK + offset + index) + extra;
                    assert!(
                        (*sample - expected).abs() < 0.000_01,
                        "block {block}, frame {}: {sample} != {expected}; background continues through the sparse gap \
                         and the resumed marker is audible in its current interval",
                        offset + index
                    );
                }
            }
            assert_eq!(runtime.media_boundary_us().unwrap(), Some(stamp + 20_000));
        }
        // A file decoder or live feed may finish while its next block is still
        // pending. Empty polls and the terminal must not invent a later tail.
        assert_eq!(publish(&mut mixer, &mut cursor, 1_800_000).0, 0);
        feed.finish(PlaybackSourceOutcome::Completed);
        let (count, terminal) = publish(&mut mixer, &mut cursor, 1_900_000);
        assert_eq!(count, 0);
        assert!(!terminal.pending);
        assert!(!mixer.has_inputs());
        assert_eq!(cursor.boundary_us(ORIGIN, RATE), 1_600_000);
        // The 60 ms of submitted audio occupy a 520 ms interval in the Zone.
        let end = terminal.events.last().unwrap();
        assert_eq!(
            timeline.lock().unwrap().scheduled_input_boundary_us(end),
            Some(1_600_000)
        );
    }
}
