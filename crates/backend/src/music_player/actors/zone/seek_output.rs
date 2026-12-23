//! A Seek can claim an output retired by its own predecessor.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) type SeekOutputs = HashMap<DeviceId, Arc<SeekOutputOffer>>;

pub(super) struct SeekOutputOffer {
    zone: ActorRef<ZoneMessage>,
    teardown_id: uuid::Uuid,
    binding: PreciseOutputBinding,
    previous: ExecutionLivenessScope,
    track_id: uuid::Uuid,
    settled: AtomicBool,
}

impl SeekOutputOffer {
    pub(super) fn new(
        zone: ActorRef<ZoneMessage>,
        teardown_id: uuid::Uuid,
        binding: PreciseOutputBinding,
        previous: ExecutionLivenessScope,
        track_id: uuid::Uuid,
    ) -> Self {
        Self {
            zone,
            teardown_id,
            binding,
            previous,
            track_id,
            settled: AtomicBool::new(false),
        }
    }

    pub(super) fn belongs_to(&self, track_id: uuid::Uuid) -> bool {
        self.track_id == track_id
    }

    pub(super) fn previous_execution(&self) -> uuid::Uuid {
        self.previous.execution_id
    }

    pub(super) fn permits(&self, binding: &PreciseOutputBinding, actor: Option<ractor::ActorId>) -> bool {
        self.binding == *binding && actor == Some(binding.actor.get_id()) && !self.settled.load(Ordering::Acquire)
    }

    pub(super) fn execution_for(
        &self,
        device: &ActorRef<LocalDeviceMessage>,
        successor: &RendererOutputScope,
    ) -> Option<uuid::Uuid> {
        (self.permits(&self.binding, Some(device.get_id())) && successor.is_seek_successor_of(&self.binding.scope))
            .then_some(self.previous.execution_id)
    }

    pub(super) fn claim_finished(&self) {
        self.settled.store(true, Ordering::Release);
        let _ = self.zone.cast(ZoneMessage::SeekOutputClaimed {
            device_id: self.binding.scope.participant_id.clone(),
            previous: self.previous,
        });
    }

    pub(super) fn cancel(&self) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            Zone::dispatch_precise_output_retirement(
                self.zone.clone(),
                self.teardown_id,
                self.binding.scope.participant_id.clone(),
                self.binding.clone(),
                self.previous,
                false,
            );
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingSeekQuiet {
    pub(super) previous: Option<uuid::Uuid>,
    pub(super) successor_stream: Option<uuid::Uuid>,
}

impl Zone {
    /// A Pause/Stop can arrive before source preparation or while Attach is in flight.
    fn seek_quiet_target(state: &ZoneState) -> Option<PendingSeekQuiet> {
        let offers = state
            .ready_precise_operation
            .as_ref()
            .map(|ready| &ready.seek_outputs)
            .or_else(|| {
                state
                    .source_preparation
                    .current
                    .as_ref()?
                    .ready
                    .as_ref()
                    .map(|ready| &ready.seek_outputs)
            });
        state
            .source_preparation
            .pending_seek_quiet
            .or_else(|| state.precise_playback_admission.as_ref()?.seek_quiet_target())
            .or_else(|| {
                Some(PendingSeekQuiet {
                    previous: Some(offers?.values().next()?.previous_execution()),
                    successor_stream: None,
                })
            })
            .or_else(|| {
                if state.zone_audio_hub.owned_execution().is_some() || state.precise_playback_admission.is_some() {
                    return None;
                }
                if let Some(cleanup) = state
                    .precise_admission_cleanup
                    .iter()
                    .rev()
                    .find_map(|cleanup| cleanup.seek_quiet_target())
                {
                    return Some(cleanup);
                }
                // Source preparation can fail and drop its offer before the
                // original stream's full release has reached the Zone.
                state
                    .retiring_executions
                    .values()
                    .any(|retired| !retired.seek_handoffs.is_empty())
                    .then_some(PendingSeekQuiet {
                        previous: None,
                        successor_stream: None,
                    })
            })
    }

    pub(super) async fn retire_cancelled_seek(state: &mut ZoneState, message: &ZoneMessage) -> bool {
        let (intent, reason) = match message {
            ZoneMessage::Pause => (PlaybackState::Paused, Some(PauseReason::User)),
            ZoneMessage::Stop => (PlaybackState::Stopped, None),
            _ => return false,
        };
        if !Self::defer_seek_quiet(state, intent, reason) {
            return false;
        }
        Self::emit_player_state_snapshot(state, None).await;
        true
    }

    pub(super) fn defer_seek_quiet(state: &mut ZoneState, intent: PlaybackState, reason: Option<PauseReason>) -> bool {
        let Some(target) = Self::seek_quiet_target(state) else {
            return false;
        };
        state.source_preparation.pending_seek_quiet = Some(target);
        state.playback_intent = intent;
        state.pause_reason = reason;
        state.producer_push_gate.store(false, Ordering::Release);
        Self::stop_position_clock(state);
        state.playback_loop.stop();
        if intent == PlaybackState::Stopped {
            state.source_preparation.clear_seek();
            state.source_preparation.file_session.clear();
        }
        Self::discard_ready_precise_operation(state);
        Self::cancel_source_preparation(state);
        Self::cancel_precise_member_admissions(state);
        Self::replace_playback_admission_successor(state, None);
        state.playback_state = PlaybackState::Pausing;
        true
    }

    pub(super) async fn settle_seek_quiet(state: &mut ZoneState) {
        let Some(target) = state.source_preparation.pending_seek_quiet else {
            return;
        };
        if !matches!(state.playback_intent, PlaybackState::Paused | PlaybackState::Stopped)
            || state.zone_audio_hub.owned_execution().is_some()
        {
            state.source_preparation.pending_seek_quiet = None;
            return;
        }
        use lianyin_share::structs::zone_control::ZoneOutputCleanupState;

        let previous = state.retiring_executions.iter().filter(|(id, retired)| {
            target.previous.is_none_or(|wanted| wanted == **id) && !retired.seek_handoffs.is_empty()
        });
        let cleanup = target
            .successor_stream
            .and_then(|stream| Self::precise_admission_cleanup_for_stream(state, stream));
        if previous
            .clone()
            .any(|(_, retired)| !retired.seek_handoffs.is_disjoint(&retired.transaction.unproven))
            || cleanup == Some(ZoneOutputCleanupState::Unconfirmed)
        {
            if state.playback_state != PlaybackState::Error {
                state.playback_state = PlaybackState::Error;
                state.sync_state = ZoneSyncState::Frozen;
                state.zone_audio_hub.set_sync_failure(Some(
                    lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                ));
                Self::emit_zone_sync_snapshot(state).await;
                Self::emit_player_state_snapshot(state, None).await;
            }
            return;
        }
        if state.precise_playback_admission.is_some() || cleanup.is_some() || previous.count() != 0 {
            return;
        }
        state.source_preparation.pending_seek_quiet = None;
        state.zone_audio_hub.clear();
        state.playback_state = state.playback_intent;
        state.sync_state = ZoneSyncState::Disabled;
        state.participants.clear();
        let position = if state.playback_intent == PlaybackState::Stopped {
            0
        } else {
            Self::resume_position_ms(state)
        };
        Self::set_position_snapshot(state, position);
        let music = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index));
        Self::save_playback_state(state, music).await;
        Self::emit_zone_sync_snapshot(state).await;
        Self::emit_player_state_snapshot(state, None).await;
    }

    pub(super) fn is_seek(message: &ZoneMessage) -> bool {
        matches!(message, ZoneMessage::Seek { .. } | ZoneMessage::SeekAuthorized { .. })
    }

    pub(super) fn dispatch_precise_output_retirement(
        zone: ActorRef<ZoneMessage>,
        teardown_id: uuid::Uuid,
        device_id: DeviceId,
        binding: PreciseOutputBinding,
        scope: ExecutionLivenessScope,
        retain_output: bool,
    ) {
        use lianyin_share::structs::request::TeardownZoneExecutionResponse;

        let session_id = binding.scope.session_id();
        tokio::spawn(async move {
            let response = binding
                .actor
                .call(
                    |reply| {
                        if retain_output {
                            LocalDeviceMessage::RetireSeekOutput {
                                session_id,
                                scope,
                                reply,
                            }
                        } else {
                            LocalDeviceMessage::TeardownZoneExecution {
                                member_only: false,
                                session_id,
                                scope,
                                reply,
                            }
                        }
                    },
                    None,
                )
                .await;
            if retain_output {
                let retained = matches!(
                    &response,
                    Ok(ractor::rpc::CallResult::Success(
                        TeardownZoneExecutionResponse::MediaRetired(_)
                    ))
                );
                tracing::debug!(
                    event = "seek_output_retirement",
                    execution_id = %scope.execution_id,
                    participant_epoch = scope.participant_epoch,
                    retained,
                    "Settled Seek output retirement"
                );
            }
            let ack = match response {
                Ok(ractor::rpc::CallResult::Success(TeardownZoneExecutionResponse::Released(ack))) => Some(ack),
                Ok(ractor::rpc::CallResult::Success(TeardownZoneExecutionResponse::MediaRetired(ack)))
                    if retain_output =>
                {
                    Some(ack)
                }
                _ => None,
            };
            let _ = zone.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                teardown_id,
                device_id,
                ack,
                conservative_boundary_zone_us: None,
            });
        });
    }

    /// Replace a media-only proof with the existing full cleanup barrier when
    /// the intent no longer owns a Seek or a member must retire independently.
    pub(super) fn require_full_seek_retirement(state: &mut ZoneState, targets: Option<&HashSet<DeviceId>>) {
        let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() else {
            return;
        };
        let teardown_id = transaction.teardown_id;
        let outputs = transaction
            .seek_outputs
            .iter()
            .filter(|id| targets.is_none_or(|targets| targets.contains(*id)))
            .cloned()
            .collect::<Vec<_>>();
        for id in &outputs {
            transaction.seek_outputs.remove(id);
            transaction.pending_participants.insert(id.clone());
            if transaction
                .deferred_resolutions
                .get(id)
                .is_some_and(|(ack, _)| ack.as_ref().is_some_and(|ack| ack.confirms_media_retirement()))
            {
                transaction.deferred_resolutions.remove(id);
            }
        }
        let retirements = outputs
            .into_iter()
            .filter_map(|id| transaction.participant_scopes.get(&id).map(|scope| (id, *scope)))
            .collect::<Vec<_>>();
        for (id, scope) in retirements {
            if let Some(binding) = state.precise_outputs.get(&id).cloned() {
                Self::dispatch_precise_output_retirement(state.myself.clone(), teardown_id, id, binding, scope, false);
            }
        }
    }
}

impl Drop for SeekOutputOffer {
    fn drop(&mut self) {
        self.cancel();
    }
}
