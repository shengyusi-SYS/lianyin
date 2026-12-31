//! Source preparation and playback admission for the unified timeline.
use super::broadcast_producer::ZoneBroadcastProducer;
use super::precise_source::{PreparedDelivery, PreparedPreciseSource, SourcePolicy};
use super::{Zone, ZoneState};
use crate::music_player::types::{LoadSource, PreciseCommitError, PreciseOperationGrant, PreciseOperationKind};
use lianyin_share::structs::{
    music::MusicId,
    player_state::{AudioPathSource, PlaybackState},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) enum QueueEntryRemoval {
    Unchanged,
    Updated,
    ReloadCurrent,
    Cleared,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PipelineAction {
    /// 加载后自动建立完整管线（Play handler、load_and_play_track）
    EstablishAndPlay,
    LoadAndPause,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackLoadOutcome {
    pub(super) loaded: bool,
    pub(super) final_publication_resolved: bool,
}
impl TrackLoadOutcome {
    pub(super) const LOADED: Self = Self {
        loaded: true,
        final_publication_resolved: false,
    };
    pub(super) const LOADED_RESOLVED: Self = Self {
        loaded: true,
        final_publication_resolved: true,
    };
}
impl PipelineAction {
    fn establishes_pipeline(self) -> bool {
        matches!(self, Self::EstablishAndPlay)
    }
}

impl ZoneState {
    /// A queue selection or external input can replace the source before
    /// the previous track is released. Only publish the matching file.
    pub(super) fn track_for(&self, id: uuid::Uuid) -> Option<&lianyin_share::structs::player_state::TrackInfo> {
        self.current_track.as_ref().filter(|track| track.id == id)
    }

    pub(super) fn source_format_for(&self, id: uuid::Uuid) -> Option<AudioPathSource> {
        self.track_for(id)?.source_format.clone()
    }

    pub(super) fn file_provider(&self) -> Option<lianyin_share::EndpointId> {
        match self.precise_source.as_ref()? {
            LoadSource::LocalFile { .. } => Some(self.endpoint_server.as_ref()?.id()),
            LoadSource::RemoteStream { source_endpoint, .. } => source_endpoint.parse().ok(),
            LoadSource::External { .. } | LoadSource::QueueAudio { .. } => None,
        }
    }
}

impl Zone {
    pub(super) fn reset_precise_producer(state: &mut ZoneState) {
        Self::cancel_precise_member_admissions(state);
        state.producer_stop_flag.store(true, Ordering::Release);
        state.producer_stop_flag = Arc::new(AtomicBool::new(false));
        state.producer_push_gate.store(false, Ordering::Release);
        state.zone_audio_hub.reset_producer_origin();
        state.zone_audio_hub.reset_producer_terminal_scope();
        if let Some(handle) = state.producer_handle.take() {
            state.source_preparation.tasks.register(handle);
        }
        state.audio_broadcaster = None;
        state.source_preparation.file = None;
        if let Some((_, cancellation)) = state.audio_inputs.restoring_overlay.take() {
            cancellation.cancel();
        }
        state.audio_inputs.commands = None;
        state.audio_inputs.producer_prefix = None;
        state.audio_inputs.format = None;
        state.audio_inputs.producer_id = None;
        state.audio_inputs.live_program = None;
        state.audio_inputs.latency = Default::default();
    }

    pub(super) fn clear_precise_source_runtime(state: &mut ZoneState) {
        Self::reset_precise_producer(state);
        state.zone_audio_hub.clear();
        state.precise_source = None;
        state.precise_source_candidate = None;
    }

    /// The pre-teardown worker owns selection and decoding. Only an entry
    /// that had no worker (e.g. restoration) needs to open a reader here.
    pub(super) async fn prepare_queue_track(
        state: &mut ZoneState,
        music_id: &MusicId,
        position_ms: u64,
        operation: PreciseOperationKind,
    ) -> Result<PreparedPreciseSource, PreciseCommitError> {
        let occurrence = Self::current_queue_candidate(state);
        if let Some(candidate) = state.pending_precise_source_candidate.take()
            && candidate.matches(music_id, position_ms, occurrence.as_ref())
        {
            return Ok(candidate.prepared);
        }
        let music = Self::lookup_source_music(music_id, occurrence.as_ref())?;
        let retained = matches!(operation, PreciseOperationKind::Resume | PreciseOperationKind::Seek)
            .then(|| Self::retained_precise_source_for_music(state, music_id))
            .flatten();
        let source = match retained {
            Some(source) => source,
            None => Self::resolve_load_source(state, music_id, &music).await?,
        };
        SourcePolicy::for_zone(state)
            .prepare(
                source,
                &music,
                Some(position_ms),
                tokio_util::sync::CancellationToken::new(),
                &state.source_preparation.tasks,
            )
            .await
            .map_err(|e| e.into_commit_error())
    }

    pub(super) fn install_prepared_precise_producer(state: &mut ZoneState, prepared: PreparedPreciseSource) {
        Self::reset_precise_producer(state);
        state.audio_inputs.clear_mixer_runtime();
        let PreparedPreciseSource {
            load_source,
            track_info,
            delivery,
            channel_layout,
            start_position_ms,
        } = prepared;
        match delivery {
            PreparedDelivery::Broadcast(input) => {
                state.audio_inputs.live_program = input.live_program();
                let (profile, _) = SourcePolicy::for_zone(state).master_format(input.format(), channel_layout);
                state.audio_inputs.format = Some(super::audio_inputs::ProducerFormat {
                    samples: input.format(),
                    layout: channel_layout,
                    profile,
                });
                let producer = ZoneBroadcastProducer::start_buffered(
                    input,
                    profile,
                    Arc::clone(&state.producer_stop_flag),
                    Arc::clone(&state.producer_push_gate),
                    state.zone_audio_hub.producer_origin_handle(),
                    state.myself.clone(),
                    state.zone_audio_hub.new_producer_terminal_scope_slot(),
                );
                state.audio_inputs.queue_input = producer.input_id;
                state.audio_inputs.queue_position_ms = start_position_ms;
                let _ = producer
                    .commands
                    .send(super::broadcast_producer::MixerCommand::Settings(
                        state.audio_inputs.settings,
                    ));
                state.audio_inputs.commands = Some(producer.commands);
                state.audio_inputs.timeline = Some(producer.timeline);
                state.audio_inputs.producer_prefix = Some(producer.prefix);
                Self::sync_producer_latency(state);
                state.audio_broadcaster = Some(producer.chunk_tx);
                state.producer_handle = Some(producer.handle);
            }
            PreparedDelivery::File { first_local } => {
                let format = lianyin_share::structs::sync_types::SyncSampleFormat::new(
                    track_info.sample_rate,
                    32,
                    u16::from(track_info.channels),
                );
                state.audio_inputs.format = Some(super::audio_inputs::ProducerFormat {
                    samples: format,
                    layout: channel_layout,
                    profile: lianyin_share::structs::transport_profile::TransportProfile::Pcm,
                });
                state.audio_inputs.file_overlays =
                    Some(crate::music_player::sync::file_overlay::FileOverlayBus::new(format));
                state.source_preparation.file = Some(Arc::new(super::precise_source::PreparedFileSupply::new(
                    load_source.clone(),
                    start_position_ms,
                    first_local,
                )));
            }
        }
        state.precise_source = Some(load_source);
        state.precise_source_candidate = Self::current_queue_candidate(state);
        state.position.total_ms = track_info.duration_ms;
        state.current_track = Some(track_info);
        Self::restore_overlay_for_background(state);
    }

    pub(super) async fn resume_precise_queue(
        state: &mut ZoneState,
        position_ms: u64,
        grant: Option<PreciseOperationGrant>,
    ) -> Result<(), PreciseCommitError> {
        // Pause clears the committed roster. Derive it again at admission.
        let (targets, _) = Self::partition_precise_targets(state, &state.device_ids);
        if targets.is_empty() {
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        Self::clear_precise_participants_for_targets(state, &targets).await?;
        let grant = grant.ok_or_else(|| Self::reject_ungated_precise_establishment(state))?;
        Self::reopen_queue_timeline(
            state,
            position_ms,
            grant,
            PreciseOperationKind::Resume,
            Default::default(),
        )
        .await
    }

    /// After the previous output has retired, a failed reopen must also
    /// retire its producer. Keep the file identity for an explicit retry.
    pub(super) async fn reopen_queue_timeline(
        state: &mut ZoneState,
        position_ms: u64,
        grant: PreciseOperationGrant,
        operation: PreciseOperationKind,
        seek_outputs: super::seek_output::SeekOutputs,
    ) -> Result<(), PreciseCommitError> {
        let Some(music_id) = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index))
        else {
            Self::clear_precise_source_runtime(state);
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::MissingProducer);
        };
        let prepared = Self::prepare_queue_track(state, &music_id, position_ms, operation)
            .await
            .inspect_err(|_| Self::freeze_precise_execution(state))?;
        if operation == PreciseOperationKind::Seek {
            state.zone_audio_hub.clear();
        }
        Self::install_prepared_precise_producer(state, prepared);
        let Some(metadata) = Self::producer_transport_metadata(state)
            .filter(|_| operation != PreciseOperationKind::Seek || !state.participants.is_empty())
        else {
            Self::clear_precise_source_runtime(state);
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::MissingProducer);
        };
        Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
        Self::begin_precise_playback_admission(state, grant, operation, position_ms, seek_outputs).await
    }

    pub(super) fn current_authority_revision_for_player_publication(state: &ZoneState) -> Option<u64> {
        crate::db::AppDb::get()
            .get_committed_authority_bundle()
            .ok()
            .flatten()
            .and_then(|bundle| {
                (bundle.snapshot.active_local_zone_id() == Some(&state.zone_id))
                    .then_some(bundle.snapshot.control_authority_revision)
            })
    }

    pub(super) async fn establish_precise_pipeline_for_loaded_track(
        state: &mut ZoneState,
        resume_position_ms: u64,
        precise_operation_grant: Option<PreciseOperationGrant>,
        expected_operation: PreciseOperationKind,
    ) -> Result<(), PreciseCommitError> {
        let (targets, _) = Self::partition_precise_targets(state, &state.device_ids);
        if targets.is_empty() {
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        Self::clear_precise_participants_for_targets(state, &targets).await?;
        state.zone_audio_hub.clear();

        // 重建 timeline
        // Initial establishment must not depend on the previous committed participant set.
        // The transaction below derives and freezes the current ready set from DeviceManager.
        let transport_metadata = Self::producer_transport_metadata(state);
        let started_at = Self::monotonic_ms();
        let Some(transport_metadata) = transport_metadata else {
            tracing::warn!(zone = %state.name, "PreciseSync play resume: missing runtime transport metadata");
            Self::clear_precise_source_runtime(state);
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::MissingProducer);
        };
        Self::rebuild_zone_audio_timeline(state, transport_metadata, started_at);

        // Attach + ScheduleStart consume the already prepared Zone producer.
        let grant = precise_operation_grant.ok_or_else(|| Self::reject_ungated_precise_establishment(state))?;
        let committed = Self::begin_precise_playback_admission(
            state,
            grant,
            expected_operation,
            resume_position_ms,
            Default::default(),
        )
        .await?;

        Ok(committed)
    }

    pub(super) async fn load_and_play_track(
        state: &mut ZoneState,
        music_id: MusicId,
        precise_operation_grant: Option<PreciseOperationGrant>,
    ) -> Result<TrackLoadOutcome, PreciseCommitError> {
        let paused = precise_operation_grant
            .as_ref()
            .and_then(|grant| grant.selection_guard())
            .is_some_and(|guard| !guard.activate);
        let result = Self::load_and_play_track_for_revision(
            state,
            music_id,
            Self::current_control_authority_revision(),
            Self::selected_request_position(state).unwrap_or(0),
            if paused {
                PipelineAction::LoadAndPause
            } else {
                PipelineAction::EstablishAndPlay
            },
            precise_operation_grant,
            PreciseOperationKind::TrackReplacement,
        )
        .await?;
        if paused {
            Self::stop_position_clock(state);
            state.playback_state = PlaybackState::Paused;
            state.playback_intent = PlaybackState::Paused;
            state.pause_reason = Some(super::PauseReason::User);
        }
        Ok(result)
    }

    /// Keep the selected origin and all its read constraints. Readers validate
    /// them on open. Only the file layer decides whether old bytes are reusable.
    pub(super) fn retained_precise_source_for_music(state: &ZoneState, music_id: &MusicId) -> Option<LoadSource> {
        let current = Self::current_queue_candidate(state);
        if state.precise_source_candidate != current {
            return None;
        }
        state
            .precise_source
            .as_ref()
            .filter(|source| {
                if current.is_some() {
                    return true;
                }
                let source_music_id = source.catalog_id();
                source_music_id.is_some()
                    && state
                        .current_track
                        .as_ref()
                        .map_or(source_music_id == Some(music_id), |track| {
                            track.id == music_id.as_uuid()
                        })
            })
            .cloned()
    }

    pub(super) async fn load_and_play_track_for_revision(
        state: &mut ZoneState,
        music_id: MusicId,
        _control_authority_revision: u64,
        resume_position_ms: u64,
        pipeline_action: PipelineAction,
        grant: Option<PreciseOperationGrant>,
        operation: PreciseOperationKind,
    ) -> Result<TrackLoadOutcome, PreciseCommitError> {
        if let Some(grant) = grant.as_ref() {
            Self::validate_precise_operation_grant(state, Some(grant), operation)?;
        } else if pipeline_action.establishes_pipeline() {
            return Err(Self::reject_ungated_precise_establishment(state));
        }

        let prepared = Self::prepare_queue_track(state, &music_id, resume_position_ms, operation).await?;
        if matches!(
            operation,
            PreciseOperationKind::Play | PreciseOperationKind::TrackReplacement
        ) {
            state.full_playback_eligible = resume_position_ms == 0;
        }
        if !pipeline_action.establishes_pipeline() {
            Self::reset_precise_producer(state);
            state.position.total_ms = prepared.track_info.duration_ms;
            Self::set_position_snapshot(state, resume_position_ms);
            state.current_track = Some(prepared.track_info);
            state.precise_source = None;
            state.precise_source_candidate = None;
            return Ok(TrackLoadOutcome::LOADED);
        }
        Self::install_prepared_precise_producer(state, prepared);
        Self::set_position_snapshot(state, resume_position_ms);
        Self::establish_precise_pipeline_for_loaded_track(state, resume_position_ms, grant, operation).await?;
        Ok(TrackLoadOutcome::LOADED_RESOLVED)
    }
}
