//! A seekable file is one input to the same timed renderer used by streamed PCM.
use super::*;

mod executor;
use crate::music_player::audio_input::{AudioInput, buffered::BufferedInput, decode::PlaybackFileSession};
use crate::music_player::quality::progress::ProgressWindow;
use crate::music_player::sync::file_overlay::FileOutputMixer;
use crate::music_player::types::{FileSupplyInput, PreciseExecutionMapping};
pub(crate) use executor::FileFeedExecutor;
use lianyin_share::structs::request::{
    FileSourceEnd, PlaybackOutputFailure, PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceOutcome,
    PlaybackSourceScope, PlaybackSourceStage,
};
use lianyin_share::structs::sync_types::SyncSampleFormat;

#[derive(Default)]
pub(super) struct FileOutputSession {
    cache: PlaybackFileSession,
    preparation: Option<(StreamExecutionTuple, CancellationToken)>,
}

impl FileOutputSession {
    pub(super) fn begin(
        &mut self,
        execution: StreamExecutionTuple,
        tasks: SourceWorkerTasks,
    ) -> Result<FileOutputPreparation, PreciseAttachError> {
        if let Some((current, cancel)) = &self.preparation {
            if (current.generation, current.participant_epoch) > (execution.generation, execution.participant_epoch) {
                return Err(PreciseAttachError::LeaseExpired);
            }
            cancel.cancel();
        }
        let cancel = CancellationToken::new();
        self.preparation = Some((execution, cancel.clone()));
        Ok(FileOutputPreparation {
            cache: self.cache.clone(),
            cancel_on_drop: cancel.clone().drop_guard(),
            cancel,
            tasks,
        })
    }

    pub(super) fn cancel_preparation(&mut self, execution: StreamExecutionTuple) {
        if self
            .preparation
            .as_ref()
            .is_some_and(|(current, _)| *current == execution)
            && let Some((_, cancel)) = self.preparation.take()
        {
            cancel.cancel();
        }
    }
}

impl Drop for FileOutputSession {
    fn drop(&mut self) {
        if let Some((_, cancel)) = self.preparation.take() {
            cancel.cancel();
        }
        self.cache.close();
    }
}

/// Work borrowed from the device; reading and decoding run on the caller's task.
pub struct FileOutputPreparation {
    cache: PlaybackFileSession,
    cancel: CancellationToken,
    cancel_on_drop: tokio_util::sync::DropGuard,
    tasks: SourceWorkerTasks,
}

pub struct OutputFile {
    _observation: Arc<crate::music_player::quality::LiveFact>,
    pub(super) identity: FileSupplyInput,
    pub(super) input: Option<BufferedInput>,
    pub(super) binding: RendererOutputScope,
    pub(super) decoded_progress: Arc<ProgressWindow<u64>>,
    preparation: CancellationToken,
}

impl OutputFile {
    #[cfg(test)]
    pub(crate) fn hold_preparation(
        track: uuid::Uuid,
        position_ms: u64,
    ) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (entered, seen) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        assert!(
            HELD_FILE_PREPARATION
                .lock()
                .insert((track, position_ms), (entered, wait))
                .is_none()
        );
        (seen, release)
    }

    pub(crate) async fn prepare_for(
        device: &ActorRef<LocalDeviceMessage>,
        binding: &RendererOutputScope,
        execution: StreamExecutionTuple,
        identity: FileSupplyInput,
        metadata: &TransportProfileMetadata,
        reuse_output_from: Option<uuid::Uuid>,
        preopened: Option<AudioInput>,
    ) -> Result<Option<Box<Self>>, PreciseAttachError> {
        let Some((rate, channels)) = metadata.sample_rate_hz.zip(metadata.channels) else {
            return Err(PreciseAttachError::CapabilityMismatch);
        };
        let preparation = ractor::call_t!(
            device,
            |reply| LocalDeviceMessage::BeginFileOutputPreparation {
                binding: binding.clone(),
                execution,
                reuse_output_from,
                reply,
            },
            crate::music_player::sync::queue_depth::PRECISE_PREPARE_BUDGET_MS
        )
        .map_err(|_| PreciseAttachError::LeaseExpired)??;
        let Some(preparation) = preparation else {
            // Attach still checks the source and format of this already attached execution.
            return Ok(None);
        };
        let file = tokio::select! {
            biased;
            _ = preparation.cancel.cancelled() => return Err(PreciseAttachError::LeaseExpired),
            result = tokio::time::timeout(
                crate::music_player::selection::SOURCE_PREPARATION_TIMEOUT,
                Self::prepare(identity, rate, channels, binding, &preparation, preopened),
            ) => result.map_err(|_| PreciseAttachError::Source(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Preparation,
                scope: PlaybackSourceScope::Decode,
                cause: PlaybackSourceCause::TransportTimeout,
            }))??,
        };
        preparation.cancel_on_drop.disarm();
        Ok(Some(Box::new(file)))
    }

    pub(super) fn is_prepared_for(
        &self,
        binding: &RendererOutputScope,
        identity: &FileSupplyInput,
        format: SyncSampleFormat,
    ) -> bool {
        !self.preparation.is_cancelled()
            && &self.binding == binding
            && self.identity.same_reader(identity)
            && self.input.as_ref().is_some_and(|input| input.format() == format)
    }

    pub(super) fn channel_layout(&self) -> Option<lianyin_share::structs::audio_format::ChannelLayout> {
        self.input.as_ref().and_then(BufferedInput::channel_layout)
    }

    async fn prepare(
        identity: FileSupplyInput,
        rate: u32,
        channels: u16,
        binding: &RendererOutputScope,
        preparation: &FileOutputPreparation,
        preopened: Option<AudioInput>,
    ) -> Result<Self, PreciseAttachError> {
        #[cfg(test)]
        if binding.is_local() {
            let held = HELD_FILE_PREPARATION
                .lock()
                .remove(&(identity.track_id, identity.position_ms));
            if let Some((entered, wait)) = held {
                let _ = entered.send(());
                let _ = wait.await;
            }
        }
        let unknown = PlaybackSourceFailure {
            stage: PlaybackSourceStage::Preparation,
            scope: PlaybackSourceScope::Decode,
            cause: PlaybackSourceCause::Unknown,
        };
        let input = match preopened {
            Some(input) => input,
            None => {
                identity
                    .decode(preparation.cancel.clone(), &preparation.tasks, &preparation.cache)
                    .await
                    .map_err(|error| {
                        use crate::music_player::audio_input::decode::AudioSourceError;
                        let failure = match error {
                            AudioSourceError::SourceFailure(failure) => failure,
                            AudioSourceError::RemoteHead(error) => {
                                crate::music_player::source_outcome::failure_from_error(&error).unwrap_or(unknown)
                            }
                            AudioSourceError::UnsupportedFormat | AudioSourceError::MissingDecoder => {
                                PlaybackSourceFailure {
                                    cause: PlaybackSourceCause::Unsupported,
                                    ..unknown
                                }
                            }
                            _ => unknown,
                        };
                        PreciseAttachError::Source(failure)
                    })?
                    .input
            }
        };
        let format = SyncSampleFormat::new(rate, 32, channels);
        if input.format() != format {
            return Err(PreciseAttachError::Source(PlaybackSourceFailure {
                cause: PlaybackSourceCause::Unsupported,
                ..unknown
            }));
        }
        let reader_id = input.reader_id();
        let decoded_progress = Arc::new(ProgressWindow::default());
        let mut input =
            BufferedInput::decoded_with_progress(input, format, &preparation.tasks, Arc::clone(&decoded_progress))
                .map_err(|_| PreciseAttachError::Source(unknown))?;
        input.observe_output_binding(binding.clone());
        match input.prepare().await {
            Ok(()) | Err(PlaybackSourceOutcome::Completed) => {
                use crate::music_player::quality::{self, QualityEvent};
                let observation = quality::retain(QualityEvent::FileOutput {
                    binding: binding.clone(),
                    file_id: identity.track_id,
                    reader_id,
                });
                Ok(Self {
                    _observation: observation,
                    identity,
                    input: Some(input),
                    binding: binding.clone(),
                    decoded_progress,
                    preparation: preparation.cancel.clone(),
                })
            }
            Err(PlaybackSourceOutcome::Failed(failure)) => Err(PreciseAttachError::Source(failure)),
            Err(PlaybackSourceOutcome::Cancelled) => Err(PreciseAttachError::LeaseExpired),
        }
    }
}

#[cfg(test)]
type FilePreparationGate = (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>);
#[cfg(test)]
static HELD_FILE_PREPARATION: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<(uuid::Uuid, u64), FilePreparationGate>>,
> = std::sync::LazyLock::new(Default::default);

/// Frame coordinates use the complete file, including when a member joins halfway.
pub(super) async fn feed(
    mut input: BufferedInput,
    identity: FileSupplyInput,
    binding: RendererOutputScope,
    mapping: PreciseExecutionMapping,
    runtime: Arc<AttachedPcmStreamRuntime>,
    stop: Arc<AtomicBool>,
) {
    let format = input.format();
    let rate = u64::from(format.rate_hz());
    let frame_at_ms = |ms: u64| ms.saturating_mul(rate) / 1000;
    let mut frame = frame_at_ms(identity.position_ms);
    let mut last_chunk_end_us = None;
    // With explicit release the mapped input can be fed while Sendspin holds presentation.
    runtime.wait_file_start().await;
    let mut mix_quality = crate::music_player::quality::mixing::MixReporter::output(binding, runtime.execution());
    let mut mix = FileOutputMixer::new(
        runtime
            .file_overlays
            .get()
            .expect("file output owns its overlay input")
            .clone(),
        Some(Arc::clone(&mix_quality.signal)),
    );
    let result: anyhow::Result<()> = async {
        let mut delivery = runtime.output_delivery(Some(&stop))?;
        let channels = usize::from(format.channels);
        while delivery.running() {
            let block = match input.next_block().await {
                Ok(block) => block,
                Err(PlaybackSourceOutcome::Completed) => {
                    if delivery.finish().await? {
                        runtime.record_file_end(
                            FileSourceEnd {
                                track_id: identity.track_id,
                                final_frame: frame,
                            },
                            last_chunk_end_us,
                        );
                    }
                    break;
                }
                Err(PlaybackSourceOutcome::Failed(failure)) => {
                    runtime.record_output_failure(PlaybackOutputFailure::Source(failure));
                    break;
                }
                Err(PlaybackSourceOutcome::Cancelled) => break,
            };
            let frames = block.samples.len() / channels;
            let first_block = last_chunk_end_us.is_none();
            let mut offset = 0;
            // A late join keeps its original reader. Leave only the live
            // part for mixing and Sendspin's sample-accurate start alignment.
            if first_block
                && let Some(now) = runtime.output_zone_now_us()
                && let Some(position) = mapping.position_ms(now, u64::MAX)
            {
                let elapsed = frame_at_ms(position).saturating_sub(frame);
                if elapsed >= frames as u64 {
                    // Only the renderer may retire the final PCM. Peek through
                    // the decoder's existing retained block before skipping it.
                    if !matches!(input.prepare().await, Err(PlaybackSourceOutcome::Completed)) {
                        frame += frames as u64;
                        continue;
                    }
                } else {
                    frame += elapsed;
                    offset = elapsed as usize;
                }
            }
            let mut paced_start = None;
            while offset < frames {
                let stamp = mapping
                    .file_frame_time_us(frame)
                    .context("file frame outside timeline")?;
                let Some((now, available)) = delivery.writable(stamp, rate, frames - offset, first_block).await? else {
                    return Ok(());
                };
                let (start, first) = *paced_start.get_or_insert((now, offset));
                let paced = start + ((offset - first) as u64 * 1_000_000 / rate) as i64;
                let (segment, count) = mix.next_segment(stamp, paced, &block.samples, offset..offset + available)?;
                if !delivery.submit(segment).await? {
                    return Ok(());
                }
                // Advance the file and its end marker only after admission.
                last_chunk_end_us = Some(stamp.saturating_add((count as u64 * 1_000_000 / rate) as i64));
                offset += count;
                frame += count as u64;
            }
            mix_quality.report(false);
        }
        Ok(())
    }
    .await;
    if let Err(error) = result
        && runtime.is_active()
        && !stop.load(Ordering::Acquire)
    {
        tracing::debug!(%error, "file output delivery stopped");
        runtime.record_stream_failure(PlaybackOutputFailure::RendererTerminal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::sync::{file_overlay::FileOverlayBus, pcm_chunk::SyncPcmChunk};
    use lianyin_share::structs::{sync_types::SyncTimeval, transport_profile::TransportProfileMetadata};
    use sendspin::audio::{
        AudioFormat, Codec, RendererQueueLimits, ScheduledArmOutcome,
        synced_player::test_support::HeadlessPlayerHarness,
    };

    fn file_output(
        start: u64,
        input: BufferedInput,
    ) -> (
        HeadlessPlayerHarness,
        Arc<AttachedPcmStreamRuntime>,
        impl Future<Output = ()>,
    ) {
        let format = input.format();
        let rate = format.rate_hz();
        let execution = StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 0);
        let output = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: rate,
                channels: 1,
                bit_depth: 32,
                codec_header: None,
            },
            RendererQueueLimits::new(4_800, 8, 960).unwrap(),
        )
        .unwrap();
        let runtime = Arc::new(
            AttachedPcmStreamRuntime::new(execution, TransportProfileMetadata::pcm_f32le(rate, 1), 0, format, None)
                .with_canonical_test_player(output.player()),
        );
        runtime.file_overlays.set(FileOverlayBus::new(format)).unwrap();
        runtime.attach_receipt().release_file();
        assert_eq!(
            output.player().arm_scheduled_start(start as i64),
            ScheduledArmOutcome::Armed
        );
        let feeder = feed(
            input,
            FileSupplyInput::new(
                crate::music_player::types::LoadSource::LocalFile {
                    path: "in-memory.wav".into(),
                    music_id: None,
                    acquisition: None,
                    resource: None,
                },
                uuid::Uuid::new_v4(),
                0,
            ),
            RendererOutputScope::precise_for_test("raw-refill", "local", execution),
            PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: start as i64,
                transport_sample_rate_hz: rate,
            },
            Arc::clone(&runtime),
            Arc::new(AtomicBool::new(false)),
        );
        (output, runtime, feeder)
    }

    #[tokio::test]
    async fn file_delivery_late_join_retires_expired_tail_at_the_renderer() {
        use crate::music_player::audio_input::buffered::InputTime;
        let now = crate::music_player::sync::monotonic_clock::monotonic_usec() as u64;
        let start = now - 1_000_000;
        let (source, input) = BufferedInput::channel(SyncSampleFormat::new(48_000, 32, 1)).unwrap();
        for frames in [960, 240] {
            source.push(vec![0.25; frames], InputTime::Paced).await.unwrap();
        }
        source.finish(PlaybackSourceOutcome::Completed).await.unwrap();
        let (mut output, runtime, feeder) = file_output(start, input);
        feeder.await;
        assert_eq!(runtime.file_end().unwrap().final_frame, 1_200);
        assert_eq!(
            runtime.media_boundary_us().unwrap(),
            None,
            "EOF alone cannot advance the renderer"
        );
        for callback in 0..2 {
            let samples = output.render_at(now + callback * 10_000, 3_000, 480);
            assert!(
                samples.iter().all(|&sample| sample == 0.0),
                "an expired tail stays silent"
            );
        }
        assert_eq!(runtime.media_boundary_us().unwrap(), Some(start as i64 + 25_000));
    }

    #[tokio::test(start_paused = true)]
    async fn file_delivery_refills_on_device_progress_while_the_timer_is_delayed() {
        use crate::music_player::audio_input::buffered::InputTime;

        const FRAMES: usize = 192;
        const LATENCY: u64 = 30_000;
        let start = crate::music_player::sync::monotonic_clock::monotonic_usec() as u64 + 1_000_000;
        let (source, input) = BufferedInput::channel(SyncSampleFormat::new(48_000, 32, 1)).unwrap();
        let samples = [0.125, 0.25, 0.375, 0.5];
        for sample in samples {
            source.push(vec![sample; 960], InputTime::Unobserved).await.unwrap();
        }
        let (mut output, _, feeder) = file_output(start, input);
        let mut feeder = std::pin::pin!(feeder);
        assert!(futures_util::poll!(feeder.as_mut()).is_pending());
        assert_ne!(output.player().renderer_health().unwrap().queued_frames(), 0);
        output.render_at(start - LATENCY - 4_000, LATENCY, FRAMES);
        // The software device follows its own clock while the application timer
        // stays paused. A refill request can still arrive through its consumer.
        for callback in 0..20 {
            let rendered = output.render_at(start - LATENCY + callback * 4_000, LATENCY, FRAMES);
            let expected = samples[callback as usize / 5];
            assert!(
                rendered.iter().all(|&sample| sample == expected),
                "callback {callback}, first sample {}",
                rendered[0]
            );
            assert!(futures_util::poll!(feeder.as_mut()).is_pending());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn file_delivery_resumes_at_the_mixed_segment_when_renderer_is_full() {
        const RATE: u32 = 48_000;
        const SEGMENT: usize = 240;
        const START: u64 = 1_000_000;
        const LATENCY: u64 = 3_000;
        let format = SyncSampleFormat::new(RATE, 32, 1);
        let bus = FileOverlayBus::new(format);
        let background: Arc<[f32]> = (0..3 * SEGMENT).map(|index| 0.125 + index as f32 / 32_768.0).collect();
        let mut overlay = SyncPcmChunk::from_samples(
            SyncTimeval::from_usec(START as i64 + 5_000),
            Arc::from(vec![0.25; SEGMENT]),
            format,
        );
        overlay.overlay_gain = Some(50);
        bus.publish(overlay, Some(START as i64));
        let mut mix = FileOutputMixer::new(bus, None);
        let mut output = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: RATE,
                channels: 1,
                bit_depth: 32,
                codec_header: None,
            },
            RendererQueueLimits::new(SEGMENT, 1, SEGMENT).unwrap(),
        )
        .unwrap();
        assert_eq!(
            output.player().arm_scheduled_start(START as i64),
            ScheduledArmOutcome::Armed
        );
        let runtime = AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 0),
            TransportProfileMetadata::pcm_f32le(RATE, 1),
            0,
            format,
            None,
        )
        .with_canonical_test_player(output.player());
        let (dry, dry_count) = mix
            .next_segment(START as i64, START as i64 - 10_000, &background, 0..3 * SEGMENT)
            .unwrap();
        assert_eq!(dry_count, SEGMENT);
        let stop = AtomicBool::new(false);
        let mut delivery = runtime.output_delivery(Some(&stop)).unwrap();
        assert!(delivery.submit(dry).await.unwrap());
        assert!(
            output
                .render_at(START - LATENCY - 5_000, LATENCY, SEGMENT)
                .iter()
                .all(|sample| *sample == 0.0)
        );
        let (mixed, count) = mix
            .next_segment(
                START as i64 + 5_000,
                START as i64 - 5_000,
                &background,
                dry_count..3 * SEGMENT,
            )
            .unwrap();
        assert_eq!(count, SEGMENT);
        let dry_samples = {
            let mut pending = std::pin::pin!(delivery.submit(mixed));
            assert!(futures_util::poll!(pending.as_mut()).is_pending());
            let dry_samples = output.render_at(START - LATENCY, LATENCY, SEGMENT);
            assert!(matches!(
                futures_util::poll!(pending.as_mut()),
                std::task::Poll::Ready(Ok(true))
            ));
            dry_samples
        };
        assert_eq!(dry_samples, &background[..SEGMENT]);
        let mixed_samples = output.render_at(START + 5_000 - LATENCY, LATENCY, SEGMENT);
        // At 48 kHz a 50 ms transition spans 2400 frames. Retrying the mix
        // itself would advance this envelope before the first audible frame.
        for (index, (actual, dry)) in mixed_samples.iter().zip(&background[SEGMENT..]).enumerate() {
            let gain = 1.0 - 0.5 * (index as f32 / 2_400.0);
            assert!(
                (*actual - (*dry * gain + 0.25)).abs() < 0.000_001,
                "wrong mixed frame {index}"
            );
        }
        let (recovering, count) = mix
            .next_segment(
                START as i64 + 10_000,
                START as i64,
                &background,
                2 * SEGMENT..3 * SEGMENT,
            )
            .unwrap();
        assert_eq!(count, SEGMENT);
        assert!(delivery.submit(recovering).await.unwrap());
        let tail = output.render_at(START + 10_000 - LATENCY, LATENCY, SEGMENT);
        for (index, (actual, dry)) in tail.iter().zip(&background[2 * SEGMENT..]).enumerate() {
            let gain = 0.95 + 0.05 * (index as f32 / 2_400.0);
            assert!(
                (*actual - (*dry * gain)).abs() < 0.000_001,
                "wrong recovery frame {index}"
            );
        }
        assert_eq!(output.player().consumed_frames().unwrap(), (3 * SEGMENT) as u64);
    }
}
