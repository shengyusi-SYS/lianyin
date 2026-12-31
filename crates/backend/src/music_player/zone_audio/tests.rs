use super::*;
use crate::music_player::audio_input::buffered::PcmFeed;
use crate::music_player::audio_input::live::LiveInput;

fn mono() -> SyncSampleFormat {
    SyncSampleFormat::new(1000, 32, 1)
}

#[tokio::test]
async fn zone_audio_input_sustained_overlay_starvation_restores_background() {
    use crate::music_player::quality::{self, QualityEvent, source_buffer::SourceBufferIdentity};

    let (background, input) = BufferedInput::channel(mono()).unwrap();
    let (overlay, mut added) = BufferedInput::channel(mono()).unwrap();
    let overlay_id = Uuid::now_v7();
    added.observe_supply(SourceBufferIdentity::Input { request_id: overlay_id });
    let source_window = || {
        quality::snapshot()
            .active
            .iter()
            .find_map(|row| match &row.event {
                QualityEvent::SourceBuffer(window)
                    if matches!(window.source, SourceBufferIdentity::Input { request_id } if request_id == overlay_id) =>
                {
                    Some(window.clone())
                }
                _ => None,
            })
            .expect("the active overlay has a supply window")
    };
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Background, Uuid::now_v7(), input);
    mixer.install(InputLane::Overlay, overlay_id, added);
    fill(&overlay, &[0.1, 0.1, 0.1]).await;
    for _ in 0..3 {
        fill(&background, &[0.4]).await;
        mixer.render(&mut pcm, 20).unwrap();
    }
    // 500 ms comfortably exceeds the 200 ms gap hold plus the 50 ms gain ramp.
    let mut stalled = Vec::new();
    for _ in 0..25 {
        fill(&background, &[0.4]).await;
        stalled.extend(mixer.render(&mut pcm, 20).unwrap().samples);
    }
    assert!((stalled[0] - 0.1).abs() < 0.001, "short gaps retain the ducked level");
    assert!(
        (stalled[499] - 0.4).abs() < 0.001,
        "long gaps must release the background"
    );
    let stalled_source = source_window();
    let waiting_since = stalled_source
        .pending_since
        .expect("the overlay actually ran out of source data");
    assert!(stalled_source.first_block_at.unwrap() <= waiting_since);
    assert_eq!(stalled_source.ready_frames, 0);
    assert_eq!(stalled_source.delivered_frames, 60);
    assert_eq!(stalled_source.stalls_after_first_block, 1);
    let mut resumed = Vec::new();
    for _ in 0..3 {
        fill(&background, &[0.4]).await;
        fill(&overlay, &[0.1]).await;
        resumed.extend(mixer.render(&mut pcm, 20).unwrap().samples);
    }
    assert!(
        (resumed[59] - 0.2).abs() < 0.001,
        "returning input ducks the continuing background"
    );
    let resumed_source = source_window();
    assert_eq!(resumed_source.acquisition, stalled_source.acquisition);
    assert_eq!(resumed_source.delivered_frames, 120);
    assert_eq!(resumed_source.longest_resumed_wait, resumed_source.resumed_wait);
    assert_eq!((resumed_source.ready_frames, resumed_source.rate_hz), (20, 1_000));
    assert!(resumed_source.pending_since.is_none());
    assert!(resumed_source.last_resumed_at.unwrap() >= waiting_since);
}

#[tokio::test]
async fn zone_audio_input_conversion_preserves_right_channel_and_duration() {
    use crate::music_player::{audio_input::AudioInput, http_range_reader::SourceWorkerTasks};
    let tasks = SourceWorkerTasks::default();
    let mut input = BufferedInput::decoded(
        AudioInput::samples([0.0, 0.6].repeat(160), SyncSampleFormat::new(16_000, 32, 2)),
        SyncSampleFormat::new(48_000, 32, 1),
        &tasks,
    )
    .unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut samples = Vec::new();
        let mut frame = [0.0];
        loop {
            match input.read_frame(&mut frame) {
                InputRead::Frame(_) => samples.push(frame[0]),
                InputRead::Pending => tokio::task::yield_now().await,
                InputRead::End(_) => return samples,
                InputRead::Discontinuity => panic!("finite decoder cannot skip frames"),
            }
        }
    })
    .await;
    drop(input);
    tasks.join(true).await;
    let samples = result.expect("bounded decoder completed");
    assert_eq!(
        samples.len(),
        480,
        "conversion retains the source duration, including its tail"
    );
    assert!(
        samples[64..416].iter().all(|sample| (*sample - 0.3).abs() < 0.02),
        "mono must include both input channels"
    );
}

async fn fill(feed: &PcmFeed, blocks: &[f32]) {
    for &value in blocks {
        feed.push(vec![value; 20], InputTime::Paced).await.unwrap();
    }
}

#[tokio::test]
async fn zone_audio_input_overlay_ducks_while_background_continues() {
    let (background, input) = BufferedInput::channel(mono()).unwrap();
    let (overlay, spoken) = BufferedInput::channel(mono()).unwrap();
    fill(&background, &[0.2, 0.25, 0.3]).await;
    fill(&overlay, &[0.1, 0.1, 0.1]).await;
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Background, Uuid::now_v7(), input);
    mixer.install(InputLane::Overlay, Uuid::now_v7(), spoken);
    let output = mixer.render(&mut pcm, 60).unwrap();
    assert_eq!(output.samples.len(), 60);
    assert!(
        (output.samples[0] - 0.3).abs() < 0.001,
        "overlay must be mixed with the continuing background"
    );
    assert!(
        (output.samples[59] - 0.175).abs() < 0.001,
        "after the gain ramp the third background block must still advance at quarter gain"
    );
    assert_eq!(mixer.input_position_frames(InputLane::Background), Some(60));
    assert_eq!(mixer.input_position_frames(InputLane::Overlay), Some(60));
}

#[tokio::test]
async fn zone_audio_input_starved_background_does_not_block_overlay_or_claim_eof() {
    let (_background, input) = BufferedInput::channel(mono()).unwrap();
    let (overlay, spoken) = BufferedInput::channel(mono()).unwrap();
    overlay
        .push(
            vec![0.25; 12],
            InputTime::Received {
                first_frame_us: 100_000,
            },
        )
        .await
        .unwrap();
    overlay.finish(PlaybackSourceOutcome::Completed).await.unwrap();
    let id = Uuid::now_v7();
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Background, Uuid::now_v7(), input);
    mixer.install(InputLane::Overlay, id, spoken);
    let output = mixer.render(&mut pcm, 20).unwrap();
    assert_eq!(
        &output.samples[..12],
        &[0.25; 12],
        "starved background must not stall the other lane"
    );
    assert_eq!(&output.samples[12..], &[0.0; 8]);
    assert!(mixer.has_inputs(), "temporary starvation is not background EOF");
    assert!(output.events.contains(&InputEvent::Finished {
        id,
        lane: InputLane::Overlay,
        last_frame: Some(12),
        input_frames: 12,
        outcome: PlaybackSourceOutcome::Completed
    }));
    let last_span = output.source_times.last().unwrap();
    assert_eq!(last_span.frames, 12);
    assert_eq!(
        last_span.time,
        InputTime::Received {
            first_frame_us: 100_000
        }
    );
}

#[tokio::test]
async fn zone_audio_input_closed_feed_without_terminal_is_failure() {
    let (feed, mut input) = BufferedInput::channel(mono()).unwrap();
    let mut sample = [0.0];
    assert_eq!(input.read_frame(&mut sample), InputRead::Pending);
    feed.push(vec![0.375], InputTime::Paced).await.unwrap();
    drop(feed);
    assert_eq!(input.read_frame(&mut sample), InputRead::Frame(InputTime::Paced));
    assert_eq!(sample, [0.375]);
    assert!(matches!(
        input.read_frame(&mut sample),
        InputRead::End(PlaybackSourceOutcome::Failed(_))
    ));
}

#[tokio::test]
async fn zone_audio_input_live_resume_reads_current_sound_and_retains_terminal() {
    use crate::music_player::audio_input::live::LiveInput;
    let (feed, source) = LiveInput::channel(mono()).unwrap();
    let mut first = source.subscribe().await.unwrap();
    let mut sample = [0.0];
    feed.push(vec![0.1], InputTime::Received { first_frame_us: 10 })
        .await
        .unwrap();
    assert!(matches!(first.read_frame(&mut sample), InputRead::Frame(_)));
    assert_eq!(sample, [0.1]);
    first.cancellation().cancel();
    assert_eq!(
        first.read_frame(&mut sample),
        InputRead::End(PlaybackSourceOutcome::Cancelled)
    );
    drop(first);
    feed.push(vec![0.2], InputTime::Received { first_frame_us: 20 })
        .await
        .unwrap();
    let mut resumed = source.subscribe().await.unwrap();
    assert_eq!(resumed.read_frame(&mut sample), InputRead::Pending);
    feed.push(vec![0.3, 0.35], InputTime::Received { first_frame_us: 30 })
        .await
        .unwrap();
    assert_eq!(
        resumed.read_frame(&mut sample),
        InputRead::Frame(InputTime::Received { first_frame_us: 30 })
    );
    assert_eq!(sample, [0.3]);
    assert_eq!(
        resumed.read_frame(&mut sample),
        InputRead::Frame(InputTime::Received { first_frame_us: 1030 })
    );
    assert_eq!(sample, [0.35]);
    drop(resumed);
    feed.finish(PlaybackSourceOutcome::Completed);
    assert_eq!(
        source.subscribe().await.unwrap().read_frame(&mut sample),
        InputRead::End(PlaybackSourceOutcome::Completed)
    );
}

#[tokio::test]
async fn shared_audio_source_fast_reader_continues_while_first_is_idle() {
    let (feed, source) = LiveInput::channel(mono()).unwrap();
    let mut first = source.subscribe().await.unwrap();
    let mut active = source.subscribe().await.unwrap();
    let mut sample = [0.0];
    for index in 0..10 {
        let time = InputTime::Received {
            first_frame_us: index * 1_000,
        };
        feed.push(vec![index as f32], time).await.unwrap();
        assert_eq!(active.read_frame(&mut sample), InputRead::Frame(time));
        assert_eq!(sample, [index as f32]);
    }
    assert_eq!(first.read_frame(&mut sample), InputRead::Discontinuity);
    drop(first);
    feed.push(vec![0.5], InputTime::Paced).await.unwrap();
    assert_eq!(active.read_frame(&mut sample), InputRead::Frame(InputTime::Paced));
    assert_eq!(sample, [0.5]);
}

#[tokio::test]
async fn zone_audio_input_capture_tracks_presenting_zones_across_pause_and_removal() {
    let (feed, source) = LiveInput::clocked(mono()).unwrap();
    let presenting = feed.observe_presentation();
    let mut first = ZoneAudioMixer::new(mono());
    let mut second = ZoneAudioMixer::new(mono());
    let id = Uuid::now_v7();
    first.install(InputLane::Background, id, source.subscribe().await.unwrap());
    second.install(InputLane::Overlay, id, source.subscribe().await.unwrap());
    assert_eq!(*presenting.borrow(), 0);
    first.set_presenting(true);
    second.set_presenting(true);
    assert_eq!(*presenting.borrow(), 2);
    first.set_presenting(false);
    assert_eq!(*presenting.borrow(), 1);
    second.remove(InputLane::Overlay, id);
    assert_eq!(*presenting.borrow(), 0);
}

#[tokio::test]
async fn zone_audio_input_live_lag_discards_cached_sound_and_reports_interruption() {
    let (feed, source) = LiveInput::clocked(mono()).unwrap();
    let mut input = source.subscribe().await.unwrap();
    let mut sample = [0.0];
    feed.push(vec![0.1; 20], InputTime::Paced).await.unwrap();
    assert!(matches!(input.read_frame(&mut sample), InputRead::Frame(_)));
    for _ in 0..6 {
        feed.push(vec![0.2; 20], InputTime::Paced).await.unwrap();
    }
    assert_eq!(input.read_frame(&mut sample), InputRead::Discontinuity);
    feed.push(
        vec![0.7],
        InputTime::Received {
            first_frame_us: 700_000,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        input.read_frame(&mut sample),
        InputRead::Frame(InputTime::Received {
            first_frame_us: 700_000
        })
    ));
    assert_eq!(sample, [0.7]);
    drop(feed);
    assert!(matches!(
        input.read_frame(&mut sample),
        InputRead::End(PlaybackSourceOutcome::Failed(_))
    ));
}

#[tokio::test]
async fn zone_audio_input_gain_restores_smoothly_after_overlay_across_blocks() {
    let (background, input) = BufferedInput::channel(mono()).unwrap();
    let (overlay, spoken) = BufferedInput::channel(mono()).unwrap();
    fill(&background, &[0.4, 0.4, 0.4, 0.4]).await;
    fill(&overlay, &[0.1]).await;
    overlay.finish(PlaybackSourceOutcome::Completed).await.unwrap();
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Background, Uuid::now_v7(), input);
    mixer.install(InputLane::Overlay, Uuid::now_v7(), spoken);
    mixer.render(&mut pcm, 20).unwrap();
    let restored = mixer.render(&mut pcm, 60).unwrap();
    // Gain has moved 20/50 of the way from 1 to .25: .4 * .7 = .28.
    assert!((restored.samples[0] - 0.28).abs() < 0.001);
    assert!((restored.samples[59] - 0.4).abs() < 0.001);
    assert!(
        restored
            .samples
            .windows(2)
            .all(|samples| (samples[1] - samples[0]).abs() < 0.01)
    );
    assert_eq!(mixer.input_position_frames(InputLane::Background), Some(80));
}

#[test]
fn zone_audio_input_presented_positions_preserve_gaps_and_last_fractional_frame() {
    use super::timeline::InputTimeline;
    let background = Uuid::now_v7();
    let overlay = Uuid::now_v7();
    let mut timeline = InputTimeline::new(44_117);
    timeline.record_inputs([
        InputSpan {
            id: background,
            frame: 0,
            input_frame: 0,
            frames: 441,
            time: InputTime::Paced,
            clock: Default::default(),
        },
        InputSpan {
            id: overlay,
            frame: 441,
            input_frame: 0,
            frames: 456,
            time: InputTime::Paced,
            clock: Default::default(),
        },
        InputSpan {
            id: background,
            frame: 882,
            input_frame: 441,
            frames: 15,
            time: InputTime::Paced,
            clock: Default::default(),
        },
    ]);
    timeline.record_chunk(1_000_000, 882, 900_000);
    timeline.record_chunk(1_019_992, 15, 919_992);
    assert_eq!(
        timeline.position_frames(background, 1_015_000),
        441,
        "silence does not advance background position"
    );
    assert_eq!(timeline.position_frames(overlay, 1_015_000), 220);
    assert_eq!(
        timeline.position_frames(background, 1_020_332),
        456,
        "presented short tail retains its last frame"
    );
    assert_eq!(timeline.position_frames(background, 1_020_331), 455);
    assert_eq!(timeline.position_frames(overlay, 1_020_332), 456);
    timeline.retain_from(timeline.presentation_at(1_020_332));
    assert_eq!(timeline.position_frames(background, 1_020_332), 456);
    assert_eq!(timeline.position_frames(overlay, 1_020_332), 456);
    timeline.forget(overlay);
    assert_eq!(timeline.position_frames(overlay, 1_020_332), 0);
}

#[tokio::test]
async fn shared_audio_source_completed_station_keeps_its_remaining_tail_for_a_lagged_reader() {
    let (feed, source) = LiveInput::channel(mono()).unwrap();
    let mut delayed = source.subscribe().await.unwrap();
    let mut current = source.subscribe().await.unwrap();
    let mut sample = [0.0];
    for n in 1..=8 {
        feed.push(vec![n as f32], InputTime::Paced).await.unwrap();
        assert!(matches!(current.read_frame(&mut sample), InputRead::Frame(_)));
    }
    feed.finish(PlaybackSourceOutcome::Completed);
    assert_eq!(delayed.read_frame(&mut sample), InputRead::Discontinuity);
    let mut tail = Vec::new();
    while let InputRead::Frame(_) = delayed.read_frame(&mut sample) {
        tail.push(sample[0]);
    }
    assert_eq!(tail, [5.0, 6.0, 7.0, 8.0]);
    assert_eq!(
        delayed.read_frame(&mut sample),
        InputRead::End(PlaybackSourceOutcome::Completed)
    );
}

#[tokio::test]
async fn unified_mix_single_short_block_retains_owner_and_source_time() {
    use std::sync::Arc;

    let (feed, source) = LiveInput::channel(mono()).unwrap();
    let mut reference = source.subscribe().await.unwrap();
    let input = source.subscribe().await.unwrap();
    let time = InputTime::Received { first_frame_us: 42_000 };
    feed.push(vec![0.2; 3], time).await.unwrap();
    let original = reference.next_block().await.unwrap();
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    let id = Uuid::now_v7();
    mixer.install(InputLane::Background, id, input);
    mixer.set_enabled(true);
    let block = mixer.render_block(&mut pcm, 20).unwrap();
    assert!(Arc::ptr_eq(&original.samples, &block.samples));
    assert_eq!(
        block.samples.len(),
        3,
        "ready short blocks do not wait for a full quantum"
    );
    assert_eq!(block.source_times[0].time, time);
    assert_eq!(block.source_times[0].frames, 3);
    assert_eq!(mixer.input_position_frames(InputLane::Background), Some(3));
    assert_eq!(
        block.events,
        [InputEvent::Started {
            id,
            lane: InputLane::Background,
            frame: 0
        }]
    );
    let pending = mixer.render_block(&mut pcm, 20).unwrap();
    assert!(pending.samples.is_empty());
    assert!(pending.pending);

    let (overlay, source) = LiveInput::channel(mono()).unwrap();
    let mut reference = source.subscribe().await.unwrap();
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Overlay, Uuid::now_v7(), source.subscribe().await.unwrap());
    for (value, first_frame_us) in [(0.96, 42_000), (-0.94, 62_000)] {
        overlay
            .push(vec![value; 20], InputTime::Received { first_frame_us })
            .await
            .unwrap();
    }
    for value in [0.96, -0.94] {
        let original = reference.next_block().await.unwrap();
        let block = mixer.render_block(&mut pcm, 20).unwrap();
        assert!(
            Arc::ptr_eq(&original.samples, &block.samples),
            "consecutive overlay-only blocks retain their original owner"
        );
        assert_eq!(
            &*block.samples, &[value; 20],
            "unity overlay must not enter the limiter"
        );
    }
    assert_eq!(mixer.input_position_frames(InputLane::Overlay), Some(40));

    // A background returning after overlay-only playback must still enter the
    // normal ducking ramp, rather than inherit a permanent dry bypass.
    let (background, input) = BufferedInput::channel(mono()).unwrap();
    let background_id = Uuid::now_v7();
    mixer.install(InputLane::Background, background_id, input);
    fill(&background, &[0.2, 0.2, 0.2]).await;
    for _ in 0..3 {
        overlay.push(vec![0.1; 20], InputTime::Paced).await.unwrap();
    }
    let mut mixed = Vec::new();
    for _ in 0..3 {
        mixed.extend_from_slice(&mixer.render_block(&mut pcm, 20).unwrap().samples);
        reference.next_block().await.unwrap();
    }
    assert!((mixed[0] - 0.3).abs() < 0.001);
    assert!((mixed[59] - 0.15).abs() < 0.001);
    assert_eq!(mixer.input_position_frames(InputLane::Background), Some(60));

    // Removing that background must finish the real DSP recovery before the
    // continuing overlay can retain its sample owner again.
    mixer.remove(InputLane::Background, background_id).unwrap();
    for block in 0..4 {
        overlay.push(vec![0.1; 20], InputTime::Paced).await.unwrap();
        let original = reference.next_block().await.unwrap();
        let rendered = mixer.render_block(&mut pcm, 20).unwrap();
        assert!(rendered.samples.iter().all(|sample| (*sample - 0.1).abs() < 0.001));
        if block == 0 {
            assert!(
                !Arc::ptr_eq(&original.samples, &rendered.samples),
                "active gain recovery still runs"
            );
        }
        if block == 3 {
            assert!(
                Arc::ptr_eq(&original.samples, &rendered.samples),
                "recovered overlay resumes bypass"
            );
        }
    }
}

#[tokio::test]
async fn unified_mix_overlay_exit_restores_background_then_shared_blocks() {
    let (background, input) = BufferedInput::channel(mono()).unwrap();
    let (overlay, spoken) = BufferedInput::channel(mono()).unwrap();
    let mut mixer = ZoneAudioMixer::new(mono());
    let mut pcm = PcmMixer::new(mono(), None);
    mixer.install(InputLane::Background, Uuid::now_v7(), input);
    mixer.install(InputLane::Overlay, Uuid::now_v7(), spoken);
    fill(&background, &[0.4, 0.4, 0.4, 0.4]).await;
    fill(&overlay, &[0.1]).await;
    overlay.finish(PlaybackSourceOutcome::Completed).await.unwrap();
    mixer.render_block(&mut pcm, 20).unwrap();
    let mut restored = Vec::new();
    for _ in 0..3 {
        restored.extend_from_slice(&mixer.render_block(&mut pcm, 20).unwrap().samples);
    }
    assert!((restored[0] - 0.28).abs() < 0.001);
    assert!((restored[59] - 0.4).abs() < 0.001);
    assert!(restored.windows(2).all(|pair| (pair[1] - pair[0]).abs() < 0.01));
}
