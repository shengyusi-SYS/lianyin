//! Software source preparation runs outside the Zone mailbox. The existing Zone
//! remains the only owner allowed to install a producer and establish execution.
use super::*;
use crate::music_player::types::DeviceEligibilityResult;

pub(super) struct SupplySourcePreparation {
    music_id: Option<MusicId>,
    input_id: Option<uuid::Uuid>,
    resume_position_ms: u64,
    result: tokio::sync::oneshot::Receiver<Result<SupplySourceReady, PreciseCommitError>>,
    _worker: SourceWorkerAbort,
}

struct SupplySourceReady {
    prepared: Option<super::super::precise_source::PreparedPreciseSource>,
    bound: Option<super::super::audio_inputs::PreparedInput>,
    eligibility: Vec<DeviceEligibilityResult>,
}

struct SourceWorkerAbort(tokio::task::AbortHandle);

impl Drop for SourceWorkerAbort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Zone {
    pub(super) fn supply_queue_music_id(state: &ZoneState) -> Option<MusicId> {
        (!state.audio_inputs.has_held_background())
            .then(|| Self::playing_queue_music_id(state))
            .flatten()
    }

    pub(super) async fn start_supply_source_preparation(
        state: &mut ZoneState,
        grant: Option<PreciseOperationGrant>,
        reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
        resume_position_ms: u64,
    ) {
        let music_id = Self::supply_queue_music_id(state);
        let (binding, overlay) = match state.audio_inputs.bound_lanes_for_rebuild() {
            Some((binding, overlay)) if music_id.is_none() => (Some(binding.clone()), overlay.cloned()),
            _ => (None, None),
        };
        if binding.is_none() && music_id.is_none() {
            state.playback_state = PlaybackState::Error;
            state.sync_state = ZoneSyncState::Frozen;
            let replacement = Self::publish_supply_replacement(state, Some(PreciseCommitError::MissingProducer)).await;
            if let Some(reply) = reply {
                let _ = reply.send(Ok(replacement));
            }
            return;
        }
        let input_id = binding.as_ref().map(|binding| binding.id);
        let id = uuid::Uuid::new_v4();
        let zone_lifetime_id = state.zone_lifetime_id;
        let zone_id = state.zone_id.clone();
        let zone = state.myself.clone();
        let endpoint = state.endpoint_server.clone();
        let retained = music_id
            .as_ref()
            .and_then(|id| Self::retained_precise_source_for_music(state, id));
        let preference = state.source_preference;
        let device_manager = state.device_manager.clone();
        let device_ids = state.device_ids.clone();
        let source_music_id = music_id.clone();
        let source_queue_candidate = Self::current_queue_candidate(state);
        let clock = state.zone_audio_hub.lifecycle_clock();
        let deadline = clock
            .now()
            .saturating_add(super::super::source_resolution::SOURCE_PREPARATION_TIMEOUT);
        let tasks = state.source_preparation.tasks.clone();
        let (sender, result) = tokio::sync::oneshot::channel();
        let policy = super::super::precise_source::SourcePolicy::for_zone(state);
        let worker = tokio::spawn(async move {
            let prepare = async {
                let mut ready = if let Some(binding) = binding {
                    SupplySourceReady {
                        prepared: None,
                        bound: Some(Self::prepare_bound_audio_rebuild(binding, overlay, None, &tasks).await?),
                        eligibility: Vec::new(),
                    }
                } else {
                    let source_music_id = source_music_id.expect("queue background checked before spawning");
                    let music = Self::lookup_source_music(&source_music_id, source_queue_candidate.as_ref())?;
                    let source = match retained {
                        Some(selected) => selected,
                        None => {
                            Self::resolve_load_source_with_endpoint(
                                endpoint.as_ref(),
                                &source_music_id,
                                &music,
                                preference,
                                source_queue_candidate.as_ref(),
                            )
                            .await?
                        }
                    };
                    let prepared = policy
                        .prepare(
                            source,
                            &music,
                            Some(resume_position_ms),
                            tokio_util::sync::CancellationToken::new(),
                            &tasks,
                        )
                        .await
                        .map_err(super::super::precise_source::PreciseSourceError::into_commit_error)?;
                    SupplySourceReady {
                        prepared: Some(prepared),
                        bound: None,
                        eligibility: Vec::new(),
                    }
                };
                let manager = device_manager.ok_or(PreciseCommitError::NoReadyParticipants)?;
                ready.eligibility = call!(manager, |reply| DeviceManagerMessage::GetDeviceEligibility {
                    zone_id,
                    device_ids,

                    reply,
                })
                .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
                Ok(ready)
            };
            let ready = tokio::select! {
                ready = prepare => ready,
                _ = clock.wait_until(deadline) => Err(PreciseCommitError::MissingProducer),
            };
            // A closed receiver drops the prepared source through its actual
            // reader owner. The wake contains no captured user command.
            let _ = sender.send(ready);
            let _ = zone.cast(ZoneMessage::DriveSupplyReplacement {
                id,
                zone_lifetime_id,
                expired: false,
            });
        });
        let worker_abort = SourceWorkerAbort(worker.abort_handle());
        state.source_preparation.tasks.register(worker);
        state.source_preparation.replacement = Some(SupplyReplacement {
            id,
            grant,
            reply,
            previous_playback_state: PlaybackState::Playing,
            expired: false,
            deadline: None,
            retiring_precise: false,
            needs_precise_boundary: false,
            stage: SupplyStage::Source(SupplySourcePreparation {
                music_id,
                input_id,
                resume_position_ms,
                result,
                _worker: worker_abort,
            }),
        });
        state.playback_state = PlaybackState::Buffering;
        state.sync_state = ZoneSyncState::Degraded;
    }

    // true means this wake belongs to the source stage; false lets the original
    // retirement decision handle a newer terminal intent or transport preference.
    pub(super) async fn drive_supply_source_preparation(
        state: &mut ZoneState,
        id: uuid::Uuid,
        lifetime: crate::music_player::types::ZoneLifetimeId,
    ) -> bool {
        let Some(pending) = state.source_preparation.replacement.as_mut() else {
            return false;
        };
        if pending.id != id || state.zone_lifetime_id != lifetime {
            return false;
        }
        let SupplyStage::Source(preparation) = &mut pending.stage else {
            return false;
        };
        if state.playback_intent != PlaybackState::Playing {
            pending.stage = SupplyStage::Retiring;
            return false;
        }
        let result = match preparation.result.try_recv() {
            Ok(result) => result,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => return true,
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => Err(PreciseCommitError::MissingProducer),
        };
        let mut pending = state.source_preparation.replacement.take().expect("source stage owned");
        let SupplyStage::Source(preparation) = std::mem::replace(&mut pending.stage, SupplyStage::Retiring) else {
            unreachable!("source stage was checked before taking the same pending request")
        };
        let current_music = Self::supply_queue_music_id(state);
        let source_current = if let Some(id) = preparation.input_id {
            current_music.is_none()
                && state
                    .audio_inputs
                    .bound_lanes_for_rebuild()
                    .is_some_and(|(binding, _)| binding.id == id)
        } else {
            current_music == preparation.music_id
        };
        let current = source_current
            && state.zone_audio_hub.owned_execution().is_none()
            && pending.grant.as_ref().is_some_and(|grant| {
                Self::precise_operation_grant_is_current(
                    grant,
                    &state.zone_id,
                    state.zone_lifetime_id,
                    PreciseOperationKind::ModeReplacement,
                )
                .unwrap_or(false)
            });
        let result = if current {
            result
        } else {
            Err(PreciseCommitError::StaleExecution)
        };
        let error = match result {
            Err(error) => error,
            Ok(mut ready) => {
                if let Some(bound) = ready.bound.take() {
                    let grant = pending.grant.clone().expect("current grant checked");
                    state.source_preparation.replacement = Some(pending);
                    Self::install_bound_supply_inputs(state, bound, ready.eligibility, grant).await;
                    return true;
                }
                Self::apply_supply_sync_eligibility(state, std::mem::take(&mut ready.eligibility));

                let target_ids = state.participants.clone();
                if let Err(error) = Self::clear_precise_participants_for_targets(state, &target_ids).await {
                    error
                } else {
                    let prepared = ready.prepared.take().expect("unconsumed source result");
                    Self::install_prepared_precise_producer(state, prepared);
                    match Self::producer_transport_metadata(state).filter(|_| !state.participants.is_empty()) {
                        None => PreciseCommitError::MissingProducer,
                        Some(metadata) => {
                            Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
                            let grant = pending.grant.clone().expect("current grant checked");
                            state.source_preparation.replacement = Some(pending);
                            if let Err(error) = Self::start_supply_output_admission(
                                state,
                                grant,
                                PreciseOperationKind::ModeReplacement,
                                preparation.resume_position_ms,
                            ) {
                                Self::fail_audio_supply_preparation(state, error).await;
                            }
                            return true;
                        }
                    }
                }
            }
        };
        Self::finish_failed_supply_request(state, error, pending.reply.take()).await;
        true
    }
}
