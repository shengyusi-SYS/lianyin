pub(super) use crate::music_player::audio_input::decode::{
    AudioSourceError as PreciseSourceError, PreparedAudioSource, SourceMetadata, prepare_audio_source,
};
use crate::music_player::audio_input::decode::{FileSessionReuse, PlaybackFileSession};
use crate::music_player::http_range_reader::SourceWorkerTasks;
use crate::music_player::source_outcome::failure_from_error;
use crate::music_player::types::LoadSource;
use lianyin_share::structs::music::Music;
use lianyin_share::structs::player_state::AudioPathSource;
use lianyin_share::structs::request::{
    PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
};

use crate::music_player::{
    audio_input::{AudioInput, FileSource, buffered::BufferedInput},
    types::TrackInfo,
};
use lianyin_share::structs::{
    audio_format::ChannelLayout, player_state::ZoneTransportPreference, sync_types::SyncSampleFormat,
    transport_profile::TransportProfile,
};

pub(super) struct PreparedFileSupply {
    pub(super) source: LoadSource,
    position_ms: u64,
    first_local: parking_lot::Mutex<Option<AudioInput>>,
}

impl PreparedFileSupply {
    pub(super) fn new(source: LoadSource, position_ms: u64, first_local: Option<AudioInput>) -> Self {
        Self {
            source,
            position_ms,
            first_local: parking_lot::Mutex::new(first_local),
        }
    }

    pub(super) fn take_local(&self, position_ms: u64) -> Option<AudioInput> {
        (position_ms == self.position_ms)
            .then(|| self.first_local.lock().take())
            .flatten()
    }
}

/// A prepared producer has exactly one owner of sample delivery.
pub(super) enum PreparedDelivery {
    Broadcast(BufferedInput),
    /// Outputs read independently. A local-only preflight already opened
    /// one decoder, which the first matching output can take once.
    File {
        first_local: Option<AudioInput>,
    },
}

pub(super) struct PreparedPreciseSource {
    pub(super) load_source: LoadSource,
    pub(super) track_info: TrackInfo,
    pub(super) delivery: PreparedDelivery,
    pub(super) channel_layout: Option<ChannelLayout>,
    pub(super) start_position_ms: u64,
}

impl PreparedPreciseSource {
    pub(super) async fn decoded(
        prepared: PreparedAudioSource,
        preference: ZoneTransportPreference,
        tasks: &SourceWorkerTasks,
    ) -> Result<Self, PreciseSourceError> {
        use lianyin_share::structs::request::PlaybackSourceOutcome;
        let channel_layout = prepared.input.channel_layout();
        let (_, format) = TransportProfile::for_source(preference, prepared.input.format(), channel_layout);
        let mut input =
            BufferedInput::decoded(prepared.input, format, tasks).map_err(|_| PreciseSourceError::UnsupportedFormat)?;
        match input.prepare().await {
            Ok(()) | Err(PlaybackSourceOutcome::Completed) => Ok(Self {
                load_source: prepared.load_source,
                track_info: prepared.track_info,
                delivery: PreparedDelivery::Broadcast(input),
                channel_layout,
                start_position_ms: prepared.start_position_ms,
            }),
            Err(PlaybackSourceOutcome::Failed(failure)) => Err(PreciseSourceError::SourceFailure(failure)),
            Err(PlaybackSourceOutcome::Cancelled) => Err(PreciseSourceError::Join),
        }
    }
}

pub(super) struct SourcePolicy {
    preference: ZoneTransportPreference,
    has_remote: bool,
    file_session: Option<PlaybackFileSession>,
    preparing_while_active: bool,
}

impl SourcePolicy {
    pub(super) fn for_zone(state: &super::ZoneState) -> Self {
        Self {
            preference: state.transport_preference,
            has_remote: state.device_ids.iter().any(|id| !super::device::is_local_device(id)),
            file_session: Some(state.source_preparation.file_session.clone()),
            // Both a broadcast producer and a local RAW output can hold the
            // decoder until the replacement is ready to retire the old sound.
            preparing_while_active: state.producer_handle.is_some() || state.source_preparation.file.is_some(),
        }
    }

    pub(super) fn master_format(
        &self,
        native: SyncSampleFormat,
        layout: Option<ChannelLayout>,
    ) -> (TransportProfile, SyncSampleFormat) {
        TransportProfile::for_source(self.preference, native, layout)
    }

    pub(super) async fn prepare(
        &self,
        source: LoadSource,
        music: &Music,
        position_ms: Option<u64>,
        cancel: tokio_util::sync::CancellationToken,
        tasks: &SourceWorkerTasks,
    ) -> Result<PreparedPreciseSource, PreciseSourceError> {
        let mut prepared = self.prepare_input(source, music, position_ms, cancel, tasks).await?;
        // The file reader can report the original bitstream independently of
        // the decoded PCM clock. Only fill missing facts from the catalog.
        if prepared.track_info.source_format.is_some() {
            return Ok(prepared);
        }
        // The opened file can differ from the requested catalog item. Prefer
        // its scan, never the bit depth of the decoded Float32 stream.
        let track = &mut prepared.track_info;
        let (rate, codec, bits) = if let LoadSource::LocalFile {
            resource: Some(file), ..
        } = &prepared.load_source
            && let Some(audio) = &file.origin.audio
        {
            (audio.sample_rate, audio.codec.as_str(), audio.bits_per_sample)
        } else if prepared.load_source.catalog_id() == Some(&music.meta.id)
            && !matches!(prepared.load_source, LoadSource::QueueAudio { .. })
        {
            let detail = &music.detail;
            (detail.sample_rate, detail.codec.as_str(), detail.bits_per_sample)
        } else {
            (0, "", 0)
        };
        let matched = rate == 0 || rate == track.sample_rate;
        track.source_format = Some(AudioPathSource {
            rate_hz: track.sample_rate,
            channels: track.channels,
            codec: (matched && !codec.is_empty()).then(|| codec.to_owned()),
            bits_per_sample: (matched && bits > 0).then_some(bits),
        });
        Ok(prepared)
    }

    async fn prepare_input(
        &self,
        source: LoadSource,
        music: &Music,
        position_ms: Option<u64>,
        cancel: tokio_util::sync::CancellationToken,
        tasks: &SourceWorkerTasks,
    ) -> Result<PreparedPreciseSource, PreciseSourceError> {
        if let LoadSource::QueueAudio {
            source: audio,
            endpoint,
            ..
        } = &source
        {
            let prepared = crate::music_player::audio_input::queue::prepare(
                audio,
                endpoint.as_ref(),
                position_ms.unwrap_or(0),
                tasks,
                &cancel,
            )
            .await?;
            let input = prepared.reader;
            let channel_layout = input.channel_layout();
            let native = input.format();
            let track_info =
                SourceMetadata::from(music).track(native.rate_hz(), native.channels as u8, prepared.duration_ms);
            let (_, format) = self.master_format(native, channel_layout);
            let input = input
                .adapted(format, channel_layout, tasks)
                .map_err(|_| PreciseSourceError::UnsupportedFormat)?;
            return Ok(PreparedPreciseSource {
                load_source: source,
                track_info,
                delivery: PreparedDelivery::Broadcast(input),
                channel_layout,
                start_position_ms: prepared.position_ms,
            });
        }
        let prefer_file = self.preference == ZoneTransportPreference::Raw;
        // Resolve once. If the file cannot be distributed, the host decoder
        // uses the very same selection, length and read constraints.
        let file = FileSource::resolve(source, &cancel).await?;
        if prefer_file
            && self.has_remote
            && file.source.can_offer_file_to_peer()
            && let Some((track_info, channel_layout)) =
                file.inspect(music, &cancel, tasks, self.file_session.as_ref()).await?
        {
            return Ok(PreparedPreciseSource {
                load_source: file.source,
                track_info,
                delivery: PreparedDelivery::File { first_local: None },
                channel_layout,
                start_position_ms: position_ms.unwrap_or(0),
            });
        }
        let reuse = self.file_session.as_ref().map(|session| {
            if self.preparing_while_active {
                FileSessionReuse::Preflight(session)
            } else {
                FileSessionReuse::AfterRetirement(session)
            }
        });
        let prepared = file.decode(music.into(), position_ms, cancel, tasks, reuse).await?;
        if prefer_file && !self.has_remote && prepared.seekable && prepared.track_info.duration_ms > 0 {
            let channel_layout = prepared.input.channel_layout();
            return Ok(PreparedPreciseSource {
                load_source: prepared.load_source,
                track_info: prepared.track_info,
                delivery: PreparedDelivery::File {
                    first_local: Some(prepared.input),
                },
                channel_layout,
                start_position_ms: prepared.start_position_ms,
            });
        }
        PreparedPreciseSource::decoded(prepared, self.preference, tasks).await
    }
}

// A single test-selected result may wait at the real worker-to-owner boundary.
// Preparation and ownership/drop paths remain the production implementation.
#[cfg(test)]
type HeldSourceResult = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
);
#[cfg(test)]
static HELD_SOURCE_RESULTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<lianyin_share::structs::music::MusicId, HeldSourceResult>>,
> = std::sync::LazyLock::new(Default::default);
#[cfg(test)]
pub(crate) fn hold_source_result(
    music: lianyin_share::structs::music::MusicId,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    let (completed_tx, completed) = tokio::sync::oneshot::channel();
    assert!(
        HELD_SOURCE_RESULTS
            .lock()
            .unwrap()
            .insert(music, (entered_tx, release_rx, completed_tx))
            .is_none()
    );
    (entered, release, completed)
}

#[cfg(test)]
pub(super) async fn await_held_source_result(
    music: &lianyin_share::structs::music::MusicId,
) -> Option<tokio::sync::oneshot::Sender<()>> {
    let held = HELD_SOURCE_RESULTS.lock().unwrap().remove(music);
    if let Some((entered, release, completed)) = held {
        let _ = entered.send(());
        let _ = release.await;
        Some(completed)
    } else {
        None
    }
}

impl PreciseSourceError {
    pub(super) fn into_commit_error(self) -> crate::music_player::types::PreciseCommitError {
        use crate::music_player::types::PreciseCommitError;
        use lianyin_share::structs::invoke::PlaybackActionFailure;
        match self {
            Self::SourceFailure(failure) => return PreciseCommitError::SourceFailure(failure),
            Self::RemoteLengthZero(scope) => {
                return PreciseCommitError::SourceFailure(PlaybackSourceFailure {
                    stage: PlaybackSourceStage::Preparation,
                    scope,
                    cause: lianyin_share::structs::request::PlaybackSourceCause::Unknown,
                });
            }
            Self::UnsupportedFormat | Self::MissingDecoder => {
                return PreciseCommitError::SourceFailure(PlaybackSourceFailure {
                    stage: PlaybackSourceStage::Preparation,
                    scope: PlaybackSourceScope::Decode,
                    cause: lianyin_share::structs::request::PlaybackSourceCause::Unsupported,
                });
            }
            Self::RemoteHead(error) => {
                if let Some(failure) = failure_from_error(&error) {
                    return PreciseCommitError::SourceFailure(failure);
                }
                if let Some(failure) = error.downcast_ref::<PlaybackActionFailure>() {
                    return PreciseCommitError::PlaybackSource(*failure);
                }
            }
            _ => {}
        }

        PreciseCommitError::MissingProducer
    }
}

pub(super) async fn prepare_precise_source(
    source: LoadSource,
    fallback_music: &Music,
    resume_position_ms: Option<u64>,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, PreciseSourceError> {
    prepare_audio_source(
        source,
        fallback_music.into(),
        resume_position_ms,
        tokio_util::sync::CancellationToken::new(),
        tasks,
    )
    .await
}

pub(super) struct SourceReadyContext {
    pub(super) reason: crate::music_player::types::PreciseTeardownReason,
    pub(super) cursor: crate::music_player::types::FrozenPreciseCursor,
    pub(super) permit: Option<crate::music_player::types::PreciseContinuationPermit>,
    pub(super) candidate: Option<super::state::PendingPreciseSourceCandidate>,
    pub(super) seek_outputs: super::seek_output::SeekOutputs,
}

// The worker prepares software only. Its command owns any existing continuation
// and temporary right to claim a retired output.
pub(super) struct SourcePreparation {
    pub(super) queue_candidate: Option<super::queue_deletion::QueueCandidateIdentity>,
    pub(super) id: uuid::Uuid,
    pub(super) message: crate::music_player::types::ZoneMessage,
    pub(super) ready: Option<SourceReadyContext>,
    pub(super) cancellation: tokio_util::sync::CancellationToken,
    pub(super) result: tokio::sync::oneshot::Receiver<
        Result<super::state::PendingPreciseSourceCandidate, crate::music_player::types::PreciseCommitError>,
    >,
    pub(super) worker: tokio::task::JoinHandle<()>,
    pub(super) replacement_execution: Option<uuid::Uuid>,
}

#[derive(Default)]
pub(super) struct SourcePreparationOwner {
    pub(super) replacement: Option<super::supply::SupplyReplacement>,
    pub(super) file: Option<std::sync::Arc<PreparedFileSupply>>,
    pub(super) selection: Option<super::selection::SelectedTrackRequest>,
    pub(super) latest_selection_id: u64,
    pub(super) latest_input_id: u64,
    pub(super) entry_revision: u64,
    seek_target: Option<SeekTarget>,
    /// Original Seek whose device cleanup must settle the latest Pause or Stop.
    pub(super) pending_seek_quiet: Option<super::seek_output::PendingSeekQuiet>,
    pub(super) current: Option<SourcePreparation>,
    pub(super) tasks: SourceWorkerTasks,
    pub(super) file_session: PlaybackFileSession,
}

struct SeekTarget {
    position_ms: u64,
    execution_id: Option<uuid::Uuid>,
}

impl SourcePreparationOwner {
    pub(super) fn select_entry(&mut self, revision: u64) {
        self.entry_revision = revision;
        self.clear_seek();
    }

    pub(super) fn remember_seek(&mut self, position_ms: u64) {
        self.seek_target = Some(SeekTarget {
            position_ms,
            execution_id: None,
        });
    }

    pub(super) fn seek_target(&self) -> Option<u64> {
        self.seek_target.as_ref().map(|target| target.position_ms)
    }

    pub(super) fn clear_seek(&mut self) {
        self.seek_target = None;
    }

    pub(super) fn bind_seek_execution(&mut self, execution_id: uuid::Uuid, position_ms: u64) {
        if let Some(target) = self.seek_target.as_mut()
            && target.position_ms == position_ms
        {
            target.execution_id = Some(execution_id);
        }
    }

    pub(super) fn finish_presented_seek(&mut self, execution_id: uuid::Uuid) -> bool {
        if self
            .seek_target
            .as_ref()
            .is_some_and(|target| target.execution_id == Some(execution_id))
        {
            self.clear_seek();
            true
        } else {
            false
        }
    }
}

impl super::Zone {
    pub(super) fn cancel_source_preparation(state: &mut super::ZoneState) {
        if let Some(mut pending) = state.source_preparation.current.take() {
            pending.cancellation.cancel();
            if matches!(
                &pending.message,
                crate::music_player::types::ZoneMessage::AutoNext { .. }
            ) {
                state.is_transitioning = false;
            }
            if let Ok(Ok(candidate)) = pending.result.try_recv() {
                drop(candidate);
            }
            drop(pending.ready.take());
            Self::reply_precise_replacement_failure(
                state,
                pending.message,
                crate::music_player::types::PreciseCommitError::StaleExecution,
            );
            state.source_preparation.tasks.register(pending.worker);
        }
    }

    pub(super) fn start_source_preparation(
        state: &mut super::ZoneState,
        message: crate::music_player::types::ZoneMessage,
        ready: Option<SourceReadyContext>,
        music_id: lianyin_share::structs::music::MusicId,
        position_ms: u64,
    ) {
        Self::cancel_source_preparation(state);
        let queue_candidate = Self::message_queue_candidate(state, &message);
        let source_queue_candidate = queue_candidate.clone();
        use crate::music_player::types::ZoneMessage;
        let retain = match &message {
            ZoneMessage::Seek { .. }
            | ZoneMessage::SeekAuthorized { .. }
            | ZoneMessage::AddDevice { .. }
            | ZoneMessage::DevicesUpdated { .. } => true,
            ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. } => {
                Self::precise_play_operation(state) == crate::music_player::types::PreciseOperationKind::Resume
                    || state.playback_state == super::PlaybackState::Playing
            }
            _ => false,
        };
        let retained = retain
            .then(|| Self::retained_precise_source_for_music(state, &music_id))
            .flatten();
        let id = uuid::Uuid::now_v7();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let cancel = cancellation.clone();
        let endpoint = state.endpoint_server.clone();
        let preference = state.source_preference;
        let zone = state.myself.clone();
        let tasks = state.source_preparation.tasks.clone();
        let (sender, result) = tokio::sync::oneshot::channel();
        let policy = SourcePolicy::for_zone(state);
        let prepares_retained_seek = ready.as_ref().is_some_and(|ready| !ready.seek_outputs.is_empty());
        let worker = tokio::spawn(async move {
            let source_preparing = prepares_retained_seek.then(std::time::Instant::now);
            #[cfg(test)]
            let held_music = music_id.clone();
            let prepare = async {
                let music = Self::lookup_source_music(&music_id, source_queue_candidate.as_ref())?;
                let prepared = if let Some(selected) = retained {
                    tokio::time::timeout(
                        super::source_resolution::SOURCE_PREPARATION_TIMEOUT,
                        policy.prepare(selected, &music, Some(position_ms), cancel.clone(), &tasks),
                    )
                    .await
                    .map_err(|_| Self::source_resolution_error(PlaybackSourceCause::TransportTimeout))?
                    .map_err(PreciseSourceError::into_commit_error)?
                } else {
                    let mut candidates = super::source_resolution::SourceCandidates::new(
                        endpoint,
                        music_id.clone(),
                        &music,
                        cancel.clone(),
                        preference,
                        source_queue_candidate.as_ref(),
                    )?;
                    loop {
                        let source = candidates.next().await?;
                        let attempt_cancel = cancel.child_token();
                        let result = tokio::time::timeout_at(
                            candidates.deadline,
                            policy.prepare(source, &music, Some(position_ms), attempt_cancel.clone(), &tasks),
                        )
                        .await;
                        match result {
                            Ok(Ok(prepared)) => break prepared,
                            Ok(Err(error)) => {
                                attempt_cancel.cancel();
                                candidates.failed(error.into_commit_error());
                            }
                            Err(_) => {
                                attempt_cancel.cancel();
                                return Err(Self::source_resolution_error(PlaybackSourceCause::TransportTimeout));
                            }
                        }
                    }
                };
                if cancel.is_cancelled() {
                    drop(prepared);
                    return Err(crate::music_player::types::PreciseCommitError::StaleExecution);
                }
                Ok(super::state::PendingPreciseSourceCandidate {
                    music_id,
                    queue_candidate: source_queue_candidate,
                    resume_position_ms: Some(position_ms),
                    prepared,
                })
            };
            let result = prepare.await;
            if let Some(started) = source_preparing {
                tracing::debug!(
                    event = "precise_seek_source_prepared",
                    position_ms,
                    preparation_us = started.elapsed().as_micros() as u64,
                    ready = result.is_ok(),
                    "Finished preparing the Seek source"
                );
            }
            #[cfg(test)]
            let completion = await_held_source_result(&held_music).await;
            if let Err(Ok(candidate)) = sender.send(result) {
                drop(candidate);
            }
            let _ = zone.cast(crate::music_player::types::ZoneMessage::SourcePreparationResolved { id });
            #[cfg(test)]
            if let Some(completed) = completion {
                let _ = completed.send(());
            }
        });
        state.source_preparation.current = Some(SourcePreparation {
            queue_candidate,
            id,
            message,
            ready,
            cancellation,
            result,
            worker,
            replacement_execution: None,
        });
    }
}

#[cfg(test)]
mod failure_tests {
    use super::PreciseSourceError;
    use crate::music_player::types::PreciseCommitError;
    use lianyin_share::structs::invoke::PlaybackActionFailure;

    #[test]
    fn precise_source_classified_causes_survive_commit_and_invoke_error_wrapping() {
        for cause in [
            PlaybackActionFailure::RemoteSourceConnection,
            PlaybackActionFailure::RemoteSourceAccessDenied,
            PlaybackActionFailure::RemoteSourceUnavailable,
            PlaybackActionFailure::RemoteSourceServiceUnavailable,
        ] {
            let error = PreciseSourceError::RemoteHead(anyhow::Error::new(cause).context("HEAD request failed"))
                .into_commit_error();
            let error = anyhow::Error::new(error).context("play failed");
            assert!(
                error
                    .chain()
                    .any(|error| error.downcast_ref::<PlaybackActionFailure>() == Some(&cause))
            );
        }
    }

    #[test]
    fn precise_source_decode_and_unclassified_head_errors_remain_generic() {
        for error in [
            PreciseSourceError::Join,
            PreciseSourceError::RemoteHead(anyhow::anyhow!("remote HTTP 403")),
            PreciseSourceError::RemoteHead(anyhow::anyhow!("remote HTTP 404")),
        ] {
            assert_eq!(error.into_commit_error(), PreciseCommitError::MissingProducer);
        }
    }
}

#[cfg(test)]
mod source_outcome_tests {
    use super::*;
    use lianyin_share::structs::request::PlaybackSourceOutcome;

    #[tokio::test]
    async fn unified_opus_source_preserves_media_duration_and_channels() {
        use crate::music_player::audio_input::test_wav_mono;
        let native_rate = 11_025;
        let frames = 11_251_u32;
        let path = tempfile::NamedTempFile::new().unwrap();
        let wav = test_wav_mono(
            native_rate,
            (0..frames).map(|i| if i % 96 < 48 { 8_000 } else { -8_000 }),
        );
        std::fs::write(path.path(), wav).unwrap();
        let policy = SourcePolicy {
            preference: ZoneTransportPreference::Opus,
            has_remote: false,
            file_session: None,
            preparing_while_active: false,
        };
        let tasks = SourceWorkerTasks::default();
        let source = LoadSource::LocalFile {
            path: path.path().to_string_lossy().into_owned(),
            music_id: None,
            resource: None,
            acquisition: None,
        };
        let prepared = policy
            .prepare(source, &Music::default(), None, Default::default(), &tasks)
            .await
            .unwrap();
        assert_eq!(prepared.track_info.sample_rate, native_rate);
        let source = prepared.track_info.source_format.unwrap();
        assert_eq!(source.rate_hz, native_rate);
        assert_eq!(source.bits_per_sample, None);
        let PreparedDelivery::Broadcast(mut input) = prepared.delivery else {
            panic!("expected host-decoded audio");
        };
        assert_eq!(input.format(), SyncSampleFormat::new(48_000, 32, 1));
        let mut actual = 0;
        loop {
            match input.next_block().await {
                Ok(block) => actual += block.samples.len() as u64,
                Err(PlaybackSourceOutcome::Completed) => break,
                Err(outcome) => panic!("unexpected source outcome {outcome:?}"),
            }
        }
        assert_eq!(actual, (u64::from(frames) * 48_000).div_ceil(u64::from(native_rate)));
        let surround = SyncSampleFormat::new(44_100, 32, 6);
        assert_eq!(policy.master_format(surround, None), (TransportProfile::Pcm, surround));
        assert_eq!(
            policy.master_format(surround, Some(ChannelLayout::Surround51Side)),
            (TransportProfile::Opus, SyncSampleFormat::new(48_000, 32, 6)),
        );
        drop(input);
        tasks.join(true).await;
    }

    #[tokio::test]
    async fn unified_supply_host_only_file_prepares_pcm_for_the_whole_zone() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("local.wav");
        std::fs::write(&path, crate::music_player::audio_input::test_signal()).unwrap();
        let music = lianyin_media::scrape_music_metadata(&path).unwrap();
        let tasks = SourceWorkerTasks::default();
        let source = LoadSource::LocalFile {
            path: path.to_string_lossy().into_owned(),
            music_id: Some(music.meta.id.clone()),
            resource: None,
            acquisition: None,
        };
        let prepared = SourcePolicy {
            preference: ZoneTransportPreference::Raw,
            has_remote: true,
            file_session: None,
            preparing_while_active: false,
        }
        .prepare(source, &music, None, Default::default(), &tasks)
        .await
        .unwrap();
        let format = prepared.track_info.source_format.unwrap();
        assert_eq!(format.bits_per_sample, Some(16));
        assert!(format.codec.is_some_and(|codec| codec.starts_with("pcm")));
        let PreparedDelivery::Broadcast(mut pcm) = prepared.delivery else {
            panic!("expected samples for the remote output");
        };
        assert!(
            pcm.next_block()
                .await
                .unwrap()
                .samples
                .iter()
                .any(|sample| *sample != 0.0)
        );
        drop(pcm);
        tasks.join(true).await;
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn catalog_resource_precise_decode_uses_audio_parameters_before_metadata_is_scraped() {
        struct DbGuard(Option<crate::db::AppDb>);
        impl Drop for DbGuard {
            fn drop(&mut self) {
                *crate::db::APP_DB.lock().unwrap() = self.0.take();
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
        let _guard = DbGuard(crate::db::APP_DB.lock().unwrap().replace(db.clone()));
        let path = directory.path().join("no-tags.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 1600).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&1600u32.to_le_bytes());
        for frame in 0..800 {
            let sample: i16 = if frame < 400 { 0 } else { 8192 };
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, wav).unwrap();
        let mut placeholder = Music::default();
        placeholder.meta.id = lianyin_share::structs::music::MusicId::new();
        placeholder.private.local_path = lianyin_share::normalize_path(&path);
        db.batch_insert_music(vec![placeholder.clone()]).unwrap();
        let source = crate::music_player::local_resource::resolve_local_source(
            db,
            placeholder.meta.id.clone(),
            Default::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(&source, LoadSource::LocalFile { resource: Some(_), .. }));
        let tasks = SourceWorkerTasks::default();
        let mut prepared = prepare_precise_source(source.clone(), &placeholder, None, &tasks)
            .await
            .unwrap();
        assert_eq!(prepared.track_info.id, placeholder.meta.id.as_uuid());
        assert_eq!(prepared.track_info.sample_rate, 8000);
        assert_eq!(prepared.track_info.channels, 1);
        assert_eq!(prepared.track_info.duration_ms, 100);
        assert_eq!(prepared.input.first_decoded_sample(), Some(0.0));
        drop(prepared);
        // Precise retains the selected descriptor for resume; the same instance
        // is opened again and the actual demuxer performs the seek.
        let mut resumed = prepare_precise_source(source, &placeholder, Some(50), &tasks)
            .await
            .unwrap();
        assert_eq!(resumed.track_info.sample_rate, 8000);
        assert_eq!(
            resumed.input.first_decoded_sample(),
            Some(0.25),
            "50ms resumes in the distinct second half"
        );
        drop(resumed);
        tasks.join(false).await;
    }

    #[tokio::test]
    async fn source_outcome_precise_prepare_preserves_local_open_failure() {
        use lianyin_share::structs::request::{
            PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceIo, PlaybackSourceScope, PlaybackSourceStage,
        };
        let directory = tempfile::tempdir().expect("isolated file-open parent");
        let path = directory.path().join("absent.wav");
        let tasks = SourceWorkerTasks::default();
        let result = prepare_precise_source(
            LoadSource::LocalFile {
                path: path.to_string_lossy().into_owned(),
                music_id: None,
                acquisition: None,
                resource: None,
            },
            &Music::default(),
            None,
            &tasks,
        )
        .await;
        let error = match result {
            Ok(_) => panic!("absent source prepared"),
            Err(error) => anyhow::Error::new(error.into_commit_error()),
        };
        tasks.join(true).await;
        let failure = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<PlaybackSourceFailure>());
        assert_eq!(
            failure,
            Some(&PlaybackSourceFailure {
                stage: PlaybackSourceStage::Preparation,
                scope: PlaybackSourceScope::LocalFileOpen,
                cause: PlaybackSourceCause::Io(PlaybackSourceIo::NotFound)
            })
        );
    }
}

#[cfg(test)]
mod external_tests {
    use super::*;

    // T2: protocol catalog and selected original bytes feed the real Precise
    // decoder/resume boundary, with synthetic PCM and an isolated DB.
    // decoder.next() may block awaiting bytes; the second runtime worker serves
    // loopback HTTP. Serial protects only the process-local APP_DB override.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial]
    async fn external_source_precise_decoder_retains_selection_on_resume() {
        use lianyin_share::structs::external_source::ExternalSourceKind;
        struct DbGuard(Option<crate::db::AppDb>);
        impl Drop for DbGuard {
            fn drop(&mut self) {
                *crate::db::APP_DB.lock().unwrap() = self.0.take();
            }
        }
        for kind in [ExternalSourceKind::Navidrome, ExternalSourceKind::WebDav] {
            let fixture = crate::external_source::tests::ProtocolFixture::new(kind).await;
            let directory = tempfile::tempdir().unwrap();
            let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
            let _guard = DbGuard(crate::db::APP_DB.lock().unwrap().replace(db.clone()));
            let mut publication = crate::resource_publication::PublicationWork::new(&db);
            let resource = fixture.admit(&db, "precise-source").await;
            let music = db.get_music_file_detail(&resource.music_id).unwrap().unwrap();
            let source = super::super::Zone::resolve_load_source_with_endpoint(
                None,
                &resource.music_id,
                &music,
                Default::default(),
                None,
            )
            .await
            .unwrap();
            let tasks = SourceWorkerTasks::default();
            let mut prepared = prepare_precise_source(source.clone(), &music, None, &tasks)
                .await
                .unwrap();
            assert_eq!(prepared.track_info.sample_rate, 8000);
            assert_eq!(prepared.input.first_decoded_sample(), Some(0.0));
            // Decoding is not presentation. Supply the output report's
            // grant explicitly on the acquisition selected by the host.
            let LoadSource::External {
                acquisition: Some(file),
                ..
            } = &prepared.load_source
            else {
                panic!("host did not bind the external file");
            };
            let lease = std::sync::Arc::new(());
            let policy = db.complete_copy_sender().policy_for(file.root()).unwrap();
            file.presented(&lease, &policy);
            drop(prepared);
            let mut resumed = prepare_precise_source(source, &music, Some(50), &tasks).await.unwrap();
            assert_eq!(resumed.input.first_decoded_sample(), Some(0.25));
            assert!(
                matches!(&resumed.load_source,LoadSource::External{target, ..} if target.instance_id==resource.instance_id)
            );
            drop(resumed);
            tasks.join(true).await;
            publication.drain().await;
            let digest = blake3::hash(&fixture.bytes).to_hex();
            let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(digest.as_str()).unwrap();
            let copies = db.local_resources_for_content_key(&key).unwrap();
            assert_eq!(copies.len(), 1);
            let lianyin_share::structs::resource::ResourceLocator::LocalFile { path } = &copies[0].locator else {
                panic!("downloaded source published a local file");
            };
            assert_eq!(std::fs::read(path).unwrap(), fixture.bytes);
            publication.shutdown().await;
        }
    }
}
