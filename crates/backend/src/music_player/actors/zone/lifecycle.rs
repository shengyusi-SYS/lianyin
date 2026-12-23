use super::*;
use crate::music_player::types::{FrozenPreciseCursor, PreciseTeardownError, PreciseTeardownReason};
use crate::music_player::zone_audio_hub::PendingPreciseTeardownOperation;

mod decision;

pub(super) enum PreciseTeardownCompletion {
    Ready(ReadyPreciseOperation, Vec<DeviceId>),
    Failed(PreciseTeardownError, ZoneMessage),
    RetiredAfterFailure(Option<FrozenPreciseCursor>, Vec<DeviceId>),
}

/// The same operation after its output has retired. This owns no old audio
/// execution; the candidate and continuation remain with their pending command.
pub(super) struct ReadyPreciseOperation {
    pub(super) teardown_id: uuid::Uuid,
    pub(super) cursor: FrozenPreciseCursor,
    pub(super) operation: PendingPreciseTeardownOperation,
    pub(super) candidate: Option<state::PendingPreciseSourceCandidate>,
    pub(super) seek_outputs: super::seek_output::SeekOutputs,
}

impl ReadyPreciseOperation {
    pub(super) fn into_successor(self) -> (ZoneMessage, super::precise_source::SourceReadyContext) {
        (
            self.operation.successor,
            super::precise_source::SourceReadyContext {
                reason: self.operation.reason,
                cursor: self.cursor,
                permit: self.operation.continuation_permit,
                candidate: self.candidate,
                seek_outputs: self.seek_outputs,
            },
        )
    }
}

impl Zone {
    pub(super) fn retiring_precise_cleanup_ids(state: &ZoneState) -> Vec<DeviceId> {
        let mut ids = state
            .retiring_executions
            .values()
            .flat_map(|retired| retired.transaction.pending_participants.iter().cloned())
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        ids
    }

    /// The caller has frozen an independent next target set. Only failed old
    /// outputs may move; all other old outputs must already have release proof.
    pub(super) fn detach_isolated_precise_retirement(
        state: &mut ZoneState,
        teardown_id: uuid::Uuid,
        isolated_ids: &HashSet<DeviceId>,
    ) -> bool {
        if !Self::settle_precise_remove_waiters_before_retirement(state, isolated_ids) {
            return false;
        }
        let Some(transaction) = state.zone_audio_hub.teardown_transaction() else {
            return false;
        };
        if transaction.teardown_id != teardown_id
            || isolated_ids.is_empty()
            || state
                .retiring_executions
                .contains_key(&transaction.execution.execution_id)
            || !transaction.pending_participants.is_subset(isolated_ids)
            || isolated_ids.iter().any(|id| {
                (!state.zone_audio_hub.participant_is_fenced(id) && !transaction.unproven.contains(id))
                    || transaction.participant_scopes.get(id).is_none_or(|scope| {
                        state.precise_outputs.get(id).is_none_or(|binding| {
                            binding.scope.zone_id != state.zone_id
                                || binding.scope.zone_lifetime_id != state.zone_lifetime_id
                                || binding.scope.participant_id != *id
                                || binding.execution
                                    != StreamExecutionTuple::new(
                                        scope.stream_id,
                                        scope.generation,
                                        scope.participant_epoch,
                                    )
                        })
                    })
            })
        {
            return false;
        }
        Self::move_retiring_outputs(state, isolated_ids);
        for id in isolated_ids {
            state.participants.retain(|participant| participant != id);
            state.participant_epochs.remove(id);
        }
        true
    }

    fn move_retiring_outputs(state: &mut ZoneState, ids: &HashSet<DeviceId>) {
        let original = state
            .zone_audio_hub
            .teardown_transaction()
            .expect("original resource owner");
        let retired = state
            .retiring_executions
            .entry(original.execution.execution_id)
            .or_insert_with(|| state::PreciseRetiredExecution {
                transaction: original.retirement_fragment(),
                outputs: HashMap::new(),
                liveness: Default::default(),
                seek_handoffs: HashSet::new(),
            });
        for id in ids {
            if original.seek_outputs.contains(id) {
                retired.seek_handoffs.insert(id.clone());
            }
            if let Some(binding) = state.precise_outputs.remove(id) {
                retired.outputs.insert(id.clone(), binding);
            }
        }
        state
            .zone_audio_hub
            .move_retiring_participants(&mut retired.transaction, &mut retired.liveness, ids);
    }

    /// Route by original teardown/member identity before any current-state work.
    /// A retired completion can only release its original resources.
    pub(super) fn resolve_retiring_precise_result(state: &mut ZoneState, message: &ZoneMessage) -> bool {
        let clock = state.zone_audio_hub.lifecycle_clock();
        let mut consumed = false;
        let mut released_binding = None;
        let mut unproven_binding = None;
        match message {
            ZoneMessage::SeekOutputClaimed { device_id, previous } => {
                if let Some(retired) = state.retiring_executions.get_mut(&previous.execution_id)
                    && retired.seek_handoffs.contains(device_id)
                    && retired.transaction.participant_scopes.get(device_id) == Some(previous)
                {
                    retired.release_output(device_id);
                }
                consumed = true;
            }
            ZoneMessage::PreciseMemberTeardownReturned {
                cleanup_id: teardown_id,
                device_id,
                ack,
            }
            | ZoneMessage::PreciseTeardownParticipantResolved {
                teardown_id,
                device_id,
                ack,
                ..
            } => {
                let hint = match message {
                    ZoneMessage::PreciseTeardownParticipantResolved {
                        conservative_boundary_zone_us,
                        ..
                    } => *conservative_boundary_zone_us,
                    _ => None,
                };
                for retired in state.retiring_executions.values_mut() {
                    if !retired.owns_result(*teardown_id, device_id) {
                        continue;
                    }
                    let binding = retired
                        .outputs
                        .get(device_id)
                        .filter(|binding| !binding.scope.is_local())
                        .cloned();
                    let unproven = ack.is_none()
                        && hint.is_none()
                        && retired
                            .transaction
                            .deferred_resolutions
                            .get(device_id)
                            .is_none_or(|(ack, _)| ack.is_none());
                    released_binding = retired.resolve(*teardown_id, device_id, ack.clone(), hint, clock.now());
                    if unproven && retired.outputs.contains_key(device_id) {
                        unproven_binding = binding;
                    }
                    tracing::info!(event = "precise_retired_cleanup_result", zone_id = %state.zone_id,
                        %teardown_id, execution_id = %retired.transaction.execution.execution_id,
                        participant_key = Self::cleanup_diagnostic_key(device_id),
                        ack_received = ack.is_some(), expiry_hint = hint.is_some(),
                        still_pending = retired.transaction.pending_participants.contains(device_id),
                        renewal_settling = retired.transaction.settling_renewals.contains(device_id),
                        "Original retirement owner consumed cleanup result");
                    consumed = true;
                    break;
                }
            }
            ZoneMessage::PreciseExecutionLivenessRenewed {
                request_id,
                execution_id,
                authority_revision,
                device_id,
                response,
            } => {
                if let Some(retired) = state.retiring_executions.get_mut(execution_id)
                    && retired.transaction.execution.authority_revision == *authority_revision
                    && retired.transaction.participant_scopes.contains_key(device_id)
                {
                    if retired.liveness.renew_request_ids.get(device_id) != Some(request_id) {
                        return true;
                    }
                    released_binding =
                        retired.finish_renewal(device_id, response.clone(), &state.myself, clock.clone());
                    consumed = true;
                }
            }
            ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                request_id,
                execution_id,
                authority_revision,
                device_id,
            } => {
                if let Some(retired) = state.retiring_executions.get_mut(execution_id)
                    && retired.transaction.execution.authority_revision == *authority_revision
                    && retired.transaction.participant_scopes.contains_key(device_id)
                {
                    if retired.liveness.renew_request_ids.get(device_id) != Some(request_id) {
                        return true;
                    }
                    released_binding = retired.renewal_timeout(device_id, &state.myself, clock.clone());
                    consumed = true;
                }
            }
            ZoneMessage::DrivePreciseTeardown { teardown_id } => {
                // A split transaction shares this drive, but each participant
                // result has only one owner. Do not hide a foreground drive.
                consumed = state
                    .retiring_executions
                    .values()
                    .any(|retired| retired.transaction.teardown_id == *teardown_id)
                    && state
                        .zone_audio_hub
                        .teardown_transaction()
                        .is_none_or(|current| current.teardown_id != *teardown_id);
            }
            _ => {}
        }
        state
            .retiring_executions
            .retain(|_, retired| !retired.transaction.pending_participants.is_empty());
        if let Some(binding) = released_binding.filter(|binding| !binding.scope.is_local()) {
            Self::reassess_proven_remote_member(state, &binding.scope.participant_id, binding.actor.get_id());
        }
        if let Some(binding) = unproven_binding {
            Self::handoff_precise_session_recovery(state, binding.scope.participant_id, binding.actor.get_id());
        }
        Self::wake_precise_cleanup_reassessment(state);
        consumed
    }

    pub(super) fn begin_finished_precise_track_cleanup(
        state: &mut ZoneState,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            if state.playback_state != PlaybackState::Playing {
                return false;
            }
            let Some(producer_id) = Self::current_producer_id(state) else {
                return false;
            };
            let unproven = state.zone_audio_hub.finished_track_unproven_participants(producer_id);
            if unproven.is_empty() {
                return false;
            }
            let Some(execution) = state.zone_audio_hub.committed_execution() else {
                return false;
            };
            let (healthy, _) = Self::partition_precise_targets(state, &execution.participants);
            let control_authority_revision = execution.authority_revision;
            if !healthy.is_empty() {
                state.zone_audio_hub.consume_auto_next();
                if !Self::finish_presented_producer(state, control_authority_revision).await {
                    Self::freeze_precise_execution(state);
                    state.playback_state = PlaybackState::Error;
                }
                return true;
            }
            let successor = ZoneMessage::CompletePreciseFailureCleanup {
                execution_id: execution.execution_id,
                authority_revision: execution.authority_revision,
                recoverable: false,
            };
            // No next-track candidate or playback grant is created. The same owner
            // retires the finished execution and reports this operation's failure.
            let Ok(_) = Self::begin_precise_teardown_with_successor(
                state,
                PreciseTeardownReason::ParticipantFailure,
                successor,
            ) else {
                return false;
            };
            tracing::warn!(
                event = "precise_auto_next_cleanup_unproven",
                participant_count = unproven.len(),
                "Precise source ended with unresolved participant cleanup"
            );
            state
                .zone_audio_hub
                .teardown_transaction_mut()
                .expect("teardown was created in this owner turn")
                .unproven
                .extend(unproven);
            // begin_precise_teardown_with_successor already queued the original
            // Drive message; it consumes these failure facts in the next owner turn.
            true
        })
    }

    pub(super) fn discard_ready_precise_operation(state: &mut ZoneState) {
        if let Some(ready) = state.ready_precise_operation.take() {
            Self::reply_precise_replacement_failure(
                state,
                ready.operation.successor,
                PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled),
            );
        }
    }

    /// A newer quiet intent consumes the same proven retirement. It must not
    pub(super) async fn complete_ready_precise_terminal_intent(state: &mut ZoneState, message: &ZoneMessage) -> bool {
        let (intent, reason, successor) = match message {
            ZoneMessage::Pause => (PlaybackState::Paused, PreciseTeardownReason::Pause, ZoneMessage::Pause),
            ZoneMessage::Stop => (PlaybackState::Stopped, PreciseTeardownReason::Stop, ZoneMessage::Stop),
            _ => return false,
        };
        let Some(mut ready) = state.ready_precise_operation.take() else {
            return false;
        };
        let superseded = std::mem::replace(&mut ready.operation.successor, successor);
        ready.operation.reason = reason;
        ready.candidate = None;
        ready.seek_outputs.clear();
        Self::reply_precise_replacement_failure(state, superseded, PreciseCommitError::StaleExecution);
        state.playback_intent = intent;
        state.pause_reason = (intent == PlaybackState::Paused).then_some(PauseReason::User);
        state.participants.clear();
        Self::apply_precise_teardown_completion(state, Some(PreciseTeardownCompletion::Ready(ready, Vec::new()))).await;
        true
    }

    /// Consume termination facts while their acquired output still identifies
    /// the old Actor. Device topology and user intentions are handled separately.
    pub(super) async fn consume_precise_local_removal_proofs(
        state: &mut ZoneState,
        removed: &[(DeviceId, DeviceLostReason)],
    ) {
        Self::consume_precise_output_removal_proofs(state, removed, false, None).await;
    }

    /// DeviceManager only sends this after the current remote owner has proved
    /// its runtime absent and fenced the relation against replacement.
    pub(super) async fn consume_precise_terminal_remote_proof(state: &mut ZoneState, device_id: DeviceId) {
        // Capture only resources already owned when this fenced terminal proof
        // arrives. Never match a later candidate by its stable device ID.
        let candidates = Self::precise_admission_cleanup_bindings(state)
            .chain(Self::preparing_precise_output_bindings(state))
            .filter(|binding| binding.scope.participant_id == device_id && !binding.scope.is_local())
            .collect::<Vec<_>>();
        for binding in candidates {
            let fact = super::precise_admission::PreciseOutputTermination {
                actor_id: binding.actor.get_id(),
                scope: Some(binding.scope),
            };
            Self::record_admission_output_termination(state, &fact);
            Self::record_playback_admission_termination(state, &fact);
            Self::record_precise_member_termination(state, &fact);
        }
        Self::consume_precise_output_removal_proofs(
            state,
            &[(device_id, DeviceLostReason::RemoteSessionInvalid)],
            true,
            None,
        )
        .await;
    }

    pub(super) async fn consume_precise_remote_proxy_termination(state: &mut ZoneState, actor_id: ractor::ActorId) {
        let fact = super::precise_admission::PreciseOutputTermination { actor_id, scope: None };
        // Preserve early completion in the actual in-flight owners; no independent tombstone cache.
        Self::record_admission_output_termination(state, &fact);
        Self::record_playback_admission_termination(state, &fact);
        Self::record_precise_member_termination(state, &fact);
        let ids = state
            .precise_outputs
            .iter()
            .chain(
                state
                    .retiring_executions
                    .values()
                    .flat_map(|retired| retired.outputs.iter()),
            )
            .filter(|(_, binding)| binding.actor.get_id() == actor_id)
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>();
        let removed = ids
            .into_iter()
            .map(|id| (id, DeviceLostReason::RemoteSessionInvalid))
            .collect::<Vec<_>>();
        Self::consume_precise_output_removal_proofs(state, &removed, false, Some(actor_id)).await;
        Self::wake_supply_replacement(state);
        Self::wake_precise_cleanup_reassessment(state);
    }

    async fn consume_precise_output_removal_proofs(
        state: &mut ZoneState,
        removed: &[(DeviceId, DeviceLostReason)],
        terminal_remote: bool,
        released_actor: Option<ractor::ActorId>,
    ) {
        for (device_id, reason) in removed {
            if is_local_device(device_id)
                && let DeviceLostReason::LocalRemovedProven { actor_id }
                | DeviceLostReason::DefaultSwitchedProven { actor_id } = reason
            {
                let fact = super::precise_admission::PreciseOutputTermination {
                    actor_id: *actor_id,
                    scope: None,
                };
                Self::record_admission_output_termination(state, &fact);
                Self::record_playback_admission_termination(state, &fact);
                Self::record_precise_member_termination(state, &fact);
            }
        }
        for (device_id, reason) in removed {
            for retired in state.retiring_executions.values_mut() {
                let Some(binding) = retired.outputs.get(device_id) else {
                    continue;
                };
                let Some(scope) = retired.transaction.participant_scopes.get(device_id) else {
                    continue;
                };
                let proven = if let Some(actor_id) = released_actor {
                    binding.actor.get_id() == actor_id
                } else if terminal_remote {
                    // This message is the existing relation-owner commit proof:
                    // the relation is fenced against replacement before delivery.
                    !is_local_device(device_id) && !binding.scope.is_local()
                } else {
                    matches!(reason, DeviceLostReason::LocalRemovedProven { actor_id } | DeviceLostReason::DefaultSwitchedProven { actor_id }
                        if *actor_id == binding.actor.get_id() && is_local_device(device_id) && binding.scope.is_local())
                };
                if !proven
                    || binding.scope.zone_id != state.zone_id
                    || binding.scope.zone_lifetime_id != state.zone_lifetime_id
                    || binding.scope.participant_id != *device_id
                    || binding.execution
                        != StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch)
                {
                    continue;
                }
                // A termination proof releases resources without inventing an
                // audible boundary. There is no retired cursor or successor.
                retired.release_output(device_id);
            }
        }
        state
            .retiring_executions
            .retain(|_, retired| !retired.transaction.pending_participants.is_empty());
        let original_teardown = state
            .zone_audio_hub
            .teardown_transaction()
            .map(|transaction| transaction.teardown_id);
        let mut last_scope = None;
        let mut changed = false;
        for (device_id, reason) in removed {
            let Some(binding) = state.precise_outputs.get(device_id).cloned() else {
                if terminal_remote && !is_local_device(device_id) {
                    // An earlier exact cleanup may already have returned the
                    // output. Its Hub proof still owns membership retirement;
                    // keep that old boundary out of subsequent controls.
                    Self::consume_precise_remove_proofs(state);
                    state.zone_audio_hub.retire_proven_terminal_member(device_id);
                }
                continue;
            };
            let actor_id = binding.actor.get_id();
            let proven = if let Some(actor_id) = released_actor {
                binding.actor.get_id() == actor_id
            } else if terminal_remote {
                !is_local_device(device_id) && !binding.scope.is_local()
            } else {
                matches!(reason, DeviceLostReason::LocalRemovedProven { actor_id: joined } | DeviceLostReason::DefaultSwitchedProven { actor_id: joined }
                    if *joined == actor_id && is_local_device(device_id) && binding.scope.is_local())
            };
            if !proven {
                continue;
            }
            let scope = state
                .zone_audio_hub
                .teardown_transaction()
                .and_then(|transaction| transaction.participant_scopes.get(device_id).copied())
                .or_else(|| {
                    state
                        .zone_audio_hub
                        .pending_failed_participant_cleanup_id(device_id)
                        .and_then(|cleanup_id| {
                            state
                                .zone_audio_hub
                                .failed_participant_cleanup_scope(cleanup_id, device_id)
                        })
                })
                .or_else(|| {
                    state
                        .zone_audio_hub
                        .participant_liveness(device_id)
                        .map(|fact| fact.scope)
                });
            if binding.scope.zone_id != state.zone_id
                || binding.scope.zone_lifetime_id != state.zone_lifetime_id
                || binding.scope.participant_id != *device_id
                || scope.is_some_and(|scope| {
                    binding.execution
                        != StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch)
                })
                || !state.zone_audio_hub.resolve_output_termination(
                    device_id,
                    scope,
                    binding
                        .facts
                        .as_ref()
                        .and_then(|facts| scope.and_then(|scope| facts.finalization(scope))),
                )
            {
                continue;
            }
            Self::consume_precise_remove_proofs(state);
            if terminal_remote {
                state.zone_audio_hub.retire_proven_terminal_member(device_id);
            }
            last_scope = scope.or(last_scope);
            changed = true;
            let fact = super::precise_admission::PreciseOutputTermination {
                actor_id,
                scope: Some(binding.scope.clone()),
            };
            Self::record_admission_output_termination(state, &fact);
            Self::record_playback_admission_termination(state, &fact);
            Self::record_precise_member_termination(state, &fact);
            state.precise_outputs.remove(device_id);
            state.participants.retain(|id| id != device_id);
            state.participant_epochs.remove(device_id);
            if state
                .active_devices
                .get(device_id)
                .is_some_and(|actor| actor.get_id() == actor_id)
            {
                state.active_devices.remove(device_id);
                Self::update_excluded_devices_from_runtime(state, &[(device_id.clone(), reason.clone())], &[], None);
                if let Some(manager) = &state.device_manager {
                    let _ = manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                        device_id: device_id.clone(),
                        user: DeviceUser::Zone(state.zone_id.clone()),
                    });
                }
            }
        }
        Self::wake_precise_cleanup_reassessment(state);
        if !changed {
            return;
        }
        Self::drive_precise_admission_cleanup(state, true);
        if let Some(teardown_id) = original_teardown {
            let completion = Self::finish_precise_teardown_if_ready(state, teardown_id);
            Self::apply_precise_teardown_completion(state, completion).await;
        } else if let Some(scope) = last_scope
            && state.zone_audio_hub.committed_execution().is_some()
        {
            if !Self::retire_failed_precise_execution(state, scope) {
                state.sync_state = ZoneSyncState::Degraded;
            }
        }
        Self::wake_supply_replacement(state);
        Self::emit_player_state_snapshot(state, None).await;
        Self::emit_zone_sync_snapshot(state).await;
    }

    pub(super) fn remember_precise_cleanup_reassessment(state: &mut ZoneState, added: &[DeviceId]) {
        let configured = added
            .iter()
            .filter(|id| state.device_ids.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        let mut blocked = Self::precise_cleanup_conflicts(state, &configured);
        // A duplicate candidate notification is not a new retry fact. Its
        // owner records a changed binding explicitly before cancelling it.
        blocked.retain(|id| {
            !state.precise_member_admissions.contains_key(id) || state.precise_cleanup_reassessment.contains(id)
        });
        let newly_waiting = blocked
            .difference(&state.precise_cleanup_reassessment)
            .cloned()
            .collect();
        Self::log_precise_cleanup_inventory(state, &newly_waiting);
        state.precise_cleanup_reassessment.extend(blocked);
    }

    pub(super) fn wake_precise_cleanup_reassessment(state: &mut ZoneState) {
        Self::wake_recovered_member_preparations(state);
        Self::wake_ready_renderer_clocks(state);
        state
            .precise_cleanup_reassessment
            .retain(|id| state.device_ids.contains(id));
        if state.precise_cleanup_reassessment.is_empty() {
            return;
        }
        let pending = state.precise_cleanup_reassessment.iter().cloned().collect::<Vec<_>>();
        let blocked = Self::precise_cleanup_conflicts(state, &pending);
        let ready = pending
            .into_iter()
            .filter(|id| !blocked.contains(id) && !state.precise_member_admissions.contains_key(id))
            .collect::<Vec<_>>();
        for id in &ready {
            state.precise_cleanup_reassessment.remove(id);
            tracing::info!(event = "precise_cleanup_reassessment_ready", zone_id = %state.zone_id,
                participant_key = Self::cleanup_diagnostic_key(id), intent = ?state.playback_intent,
                admission_in_flight = state.precise_playback_admission.is_some(),
                "Cleanup no longer blocks member re-evaluation");
        }
        Self::queue_precise_topology_refresh(state, ready);
    }

    fn queue_precise_topology_refresh(state: &ZoneState, device_ids: Vec<DeviceId>) {
        if !device_ids.is_empty() {
            let _ = state
                .myself
                .cast(ZoneMessage::RefreshPreciseTopologyAfterTeardown { device_ids });
        }
    }

    /// The last failed member transfers to the existing barrier immediately.
    /// Classification is sampled before begin_teardown resets terminal metadata.
    pub(super) fn retire_failed_precise_execution(state: &mut ZoneState, scope: ExecutionLivenessScope) -> bool {
        use decision::{FailedMemberDecision, decide_failed_member};
        let FailedMemberDecision::RetireExecution { recoverable } = decide_failed_member(
            state.zone_audio_hub.unfenced_participant_count(),
            state.zone_audio_hub.all_fenced_failures_recoverable(),
        ) else {
            return false;
        };
        let reason = if recoverable {
            PreciseTeardownReason::Replacement
        } else {
            PreciseTeardownReason::ParticipantFailure
        };
        if let Err((error, _)) = Self::begin_precise_teardown_with_successor(
            state,
            reason,
            ZoneMessage::CompletePreciseFailureCleanup {
                execution_id: scope.execution_id,
                authority_revision: scope.authority_revision,
                recoverable,
            },
        ) {
            tracing::error!(zone = %state.name, ?error, "Precise failed execution cleanup could not start");
            Self::freeze_precise_execution(state);
        }
        true
    }

    /// Timer messages are wake-ups, never proof independent of the current lease.
    pub(super) fn precise_cleanup_expiry_boundary(
        state: &ZoneState,
        cleanup_id: uuid::Uuid,
        device_id: &str,
        hint: Option<i64>,
    ) -> Option<i64> {
        hint?;
        if state.zone_audio_hub.renew_is_in_flight(device_id) || state.zone_audio_hub.renew_is_unproven(device_id) {
            return None;
        }
        let scope = state
            .zone_audio_hub
            .failed_participant_cleanup_scope(cleanup_id, device_id)
            .or_else(|| {
                state.zone_audio_hub.teardown_transaction().and_then(|transaction| {
                    ((transaction.teardown_id == cleanup_id
                        || transaction.inherited_cleanup_ids.get(device_id) == Some(&cleanup_id))
                        && transaction.pending_participants.contains(device_id))
                    .then(|| transaction.participant_scopes.get(device_id).copied())
                    .flatten()
                })
            })?;
        let fact = state
            .zone_audio_hub
            .participant_liveness(device_id)
            .or_else(|| state.zone_audio_hub.cleanup_only_liveness().get(device_id))?;
        (fact.scope == scope && state.zone_audio_hub.lifecycle_clock().now() >= fact.expires_at)
            .then_some(fact.boundary_zone_us)
    }

    pub(super) fn schedule_failed_participant_expiry(state: &ZoneState, cleanup_id: uuid::Uuid, device_id: DeviceId) {
        if state.zone_audio_hub.renew_is_unproven(&device_id) {
            return;
        }
        let Some(fact) = state.zone_audio_hub.participant_liveness(&device_id).cloned() else {
            return;
        };
        let zone = state.myself.clone();
        let clock = state.zone_audio_hub.lifecycle_clock();
        tokio::spawn(async move {
            clock.wait_until(fact.expires_at).await;
            let _ = zone.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                teardown_id: cleanup_id,
                device_id,
                ack: None,
                conservative_boundary_zone_us: Some(fact.boundary_zone_us),
            });
        });
    }

    pub(super) fn begin_precise_teardown(
        state: &mut ZoneState,
        reason: PreciseTeardownReason,
    ) -> Result<uuid::Uuid, PreciseTeardownError> {
        let successor = match reason {
            PreciseTeardownReason::Stop => ZoneMessage::Stop,
            _ => ZoneMessage::Pause,
        };
        Self::begin_precise_teardown_with_successor(state, reason, successor).map_err(|(error, _successor)| error)
    }

    pub(super) fn begin_precise_teardown_with_successor(
        state: &mut ZoneState,
        mut reason: PreciseTeardownReason,
        mut successor: ZoneMessage,
    ) -> Result<uuid::Uuid, (PreciseTeardownError, ZoneMessage)> {
        if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
            let Some(operation) = transaction.pending_operation.as_mut() else {
                let mut pending = transaction.pending_participants.iter().cloned().collect::<Vec<_>>();
                pending.sort();
                return Err((PreciseTeardownError::ParticipantCleanupUnproven(pending), successor));
            };
            operation.reason = reason;
            let replaced = std::mem::replace(&mut operation.successor, successor);
            let teardown_id = transaction.teardown_id;
            Self::supersede_precise_queue_operation(state, replaced);
            let _ = state.myself.cast(ZoneMessage::DrivePreciseTeardown { teardown_id });
            return Ok(teardown_id);
        }
        if state.zone_audio_hub.committed_execution().is_none() {
            return Err((PreciseTeardownError::StaleExecution, successor));
        }
        let continuation_permit = if reason == PreciseTeardownReason::Replacement {
            let continuation = state
                .zone_audio_hub
                .take_replacement_continuation(&state.zone_id)
                .map_err(|_| PreciseTeardownError::StaleExecution);
            match continuation {
                Ok(permit) => Some(permit),
                Err(error) => {
                    if let ZoneMessage::CompletePreciseFailureCleanup { recoverable, .. } = &mut successor {
                        // Recovery capability can fail independently of the duty
                        // to retire already acquired resources. Do not drop their
                        // execution identity or skip their cleanup producers.
                        *recoverable = false;
                        reason = PreciseTeardownReason::ParticipantFailure;
                        tracing::warn!(zone = %state.name, "Precise recovery unavailable; retiring failed execution");
                        None
                    } else {
                        return Err((error, successor));
                    }
                }
            }
        } else {
            None
        };
        Self::cancel_precise_member_admissions(state);
        let cleanup_only_liveness = state.zone_audio_hub.cleanup_only_liveness().clone();
        let active_member_cleanups = state.zone_audio_hub.active_member_cleanup_scopes();
        let retain_for_seek = state.current_track.is_some() && Self::is_seek(&successor);
        Self::stop_position_clock(state);
        let keep_file = matches!(
            &successor,
            ZoneMessage::CompletePreciseFailureCleanup { recoverable: true, .. }
        );
        let teardown_id = state
            .zone_audio_hub
            .begin_teardown_transaction(
                reason,
                successor,
                continuation_permit,
                state.precise_outputs.keys().cloned(),
            )
            .expect("committed execution was checked immediately before teardown ownership transfer");
        let cleanup_participants = state
            .zone_audio_hub
            .teardown_transaction()
            .expect("transaction just acquired cleanup ownership")
            .cleanup_participants
            .clone();

        state.zone_audio_hub.cancel_liveness();
        state.playback_state = PlaybackState::Pausing;
        state
            .producer_push_gate
            .store(false, std::sync::atomic::Ordering::Release);
        // Recovery reopens the already selected file at the frozen cursor.
        // Outputs and the clock retire; no decoder is kept alive.
        let file = if keep_file {
            state.source_preparation.file.take()
        } else {
            None
        };
        Self::reset_precise_producer(state);
        state.source_preparation.file = file;

        let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
        for device_id in cleanup_participants {
            if state
                .zone_audio_hub
                .teardown_transaction()
                .is_some_and(|transaction| !transaction.pending_participants.contains(&device_id))
            {
                continue;
            }
            let cached = state
                .zone_audio_hub
                .participant_liveness(&device_id)
                .cloned()
                .or_else(|| cleanup_only_liveness.get(&device_id).cloned());
            let renew_in_flight = state.zone_audio_hub.renew_is_in_flight(&device_id);
            let renew_unproven = state.zone_audio_hub.renew_is_unproven(&device_id);
            let conservative_fact = (!renew_unproven).then_some(cached.clone()).flatten();
            if renew_in_flight {
                // The scheduler is cancelled above, but an already dispatched
                // handler is allowed to settle. Its exact result decides whether
                // a conservative expiry remains trustworthy.
            } else if renew_unproven {
                state.zone_audio_hub.discard_participant_liveness(&device_id);
            } else if let Some(fact) = conservative_fact.clone() {
                let zone = state.myself.clone();
                let clock = Arc::clone(&lifecycle_clock);
                let device_id_for_expiry = device_id.clone();
                tokio::spawn(async move {
                    clock.wait_until(fact.expires_at).await;
                    let _ = zone.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                        teardown_id,
                        device_id: device_id_for_expiry,
                        ack: None,
                        conservative_boundary_zone_us: Some(fact.boundary_zone_us),
                    });
                });
            }

            if state.zone_audio_hub.teardown_transaction().is_some_and(|transaction| {
                transaction.inherited_cleanup_ids.contains_key(&device_id)
                    && active_member_cleanups.get(&device_id) == transaction.participant_scopes.get(&device_id)
                    && active_member_cleanups.contains_key(&device_id)
            }) {
                // Its original request or validated deferred ACK already owns
                // completion. A second teardown can reject an already released
                // output while that first success is still travelling back.
                continue;
            }
            let Some(binding) = state.precise_outputs.get(&device_id).cloned() else {
                if conservative_fact.is_none() && !renew_in_flight {
                    let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                        teardown_id,
                        device_id,
                        ack: None,
                        conservative_boundary_zone_us: None,
                    });
                }
                continue;
            };
            let Some(scope) = state
                .zone_audio_hub
                .teardown_transaction()
                .and_then(|transaction| transaction.participant_scopes.get(&device_id).copied())
            else {
                let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id,
                    device_id,
                    ack: None,
                    conservative_boundary_zone_us: None,
                });
                continue;
            };
            let retain_output =
                retain_for_seek && binding.defers_start && !active_member_cleanups.contains_key(&device_id);
            if retain_output {
                state
                    .zone_audio_hub
                    .teardown_transaction_mut()
                    .expect("retirement is still owned")
                    .seek_outputs
                    .insert(device_id.clone());
            }
            Self::dispatch_precise_output_retirement(
                state.myself.clone(),
                teardown_id,
                device_id,
                binding,
                scope,
                retain_output,
            );
        }
        let _ = state.myself.cast(ZoneMessage::DrivePreciseTeardown { teardown_id });
        Ok(teardown_id)
    }

    pub(super) fn resolve_precise_teardown_participant(
        state: &mut ZoneState,
        teardown_id: uuid::Uuid,
        device_id: DeviceId,
        ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
        conservative_boundary_zone_us: Option<i64>,
    ) -> Option<PreciseTeardownCompletion> {
        let expiry_wake = ack.is_none() && conservative_boundary_zone_us.is_some();
        let conservative_boundary_zone_us =
            Self::precise_cleanup_expiry_boundary(state, teardown_id, &device_id, conservative_boundary_zone_us);
        if expiry_wake && conservative_boundary_zone_us.is_none() {
            return None;
        }
        let has_conservative_liveness = state.zone_audio_hub.participant_liveness(&device_id).is_some()
            || state.zone_audio_hub.cleanup_only_liveness().contains_key(&device_id);
        let transaction = state.zone_audio_hub.teardown_transaction_mut()?;
        let current_teardown_id = transaction.teardown_id;
        let ack_received = ack.is_some();
        let resolution = transaction.resolve_participant(
            teardown_id,
            device_id.clone(),
            ack,
            conservative_boundary_zone_us,
            has_conservative_liveness,
        );
        tracing::info!(event = "precise_foreground_cleanup_result", zone_id = %state.zone_id,
            %teardown_id, execution_id = %transaction.execution.execution_id,
            participant_key = Self::cleanup_diagnostic_key(&device_id), ack_received,
            resolution_returned = resolution.is_some(),
            still_pending = transaction.pending_participants.contains(&device_id),
            renewal_settling = transaction.settling_renewals.contains(&device_id),
            "Foreground retirement consumed cleanup result");
        resolution?;
        Self::finish_precise_teardown_if_ready(state, current_teardown_id)
    }

    pub(super) fn finish_precise_teardown_if_ready(
        state: &mut ZoneState,
        teardown_id: uuid::Uuid,
    ) -> Option<PreciseTeardownCompletion> {
        use decision::{CompletionDecision, CompletionFacts, decide_completion};

        if state.zone_audio_hub.teardown_transaction().is_some_and(|transaction| {
            transaction.teardown_id == teardown_id
                && transaction
                    .pending_operation
                    .as_ref()
                    .is_none_or(|operation| !Self::is_seek(&operation.successor))
        }) {
            Self::require_full_seek_retirement(state, None);
        }
        Self::consume_precise_remove_proofs(state);
        // The foreground cursor belongs to healthy audible members. Retire
        // fenced independent outputs under their original identity once the
        // healthy old outputs have actual release proof.
        if let Some(transaction) = state.zone_audio_hub.teardown_transaction()
            && transaction.teardown_id == teardown_id
            && transaction.pending_operation.as_ref().is_some_and(|operation| {
                matches!(
                    operation.reason,
                    PreciseTeardownReason::Pause | PreciseTeardownReason::Stop | PreciseTeardownReason::Replacement
                )
            })
        {
            let isolated = transaction
                .pending_participants
                .iter()
                .filter(|id| transaction.unproven.contains(*id) || state.zone_audio_hub.participant_is_fenced(id))
                .cloned()
                .collect::<HashSet<_>>();
            let healthy = transaction
                .cleanup_participants
                .difference(&isolated)
                .cloned()
                .collect::<Vec<_>>();
            let independent = !healthy.is_empty()
                && healthy.iter().all(|id| {
                    let Some(binding) = state.precise_outputs.get(id) else {
                        return true;
                    };
                    isolated.iter().all(|failed| {
                        state.precise_outputs.get(failed).is_none_or(|old| {
                            old.scope.output_id != binding.scope.output_id
                                && old.actor.get_id() != binding.actor.get_id()
                        })
                    })
                });
            if !isolated.is_empty() && independent {
                if !transaction.pending_participants.is_subset(&isolated) {
                    return None;
                }
                Self::require_full_seek_retirement(state, Some(&isolated));
                Self::detach_isolated_precise_retirement(state, teardown_id, &isolated);
            }
        }
        let transaction = state.zone_audio_hub.teardown_transaction()?;
        if transaction.teardown_id != teardown_id {
            return None;
        }
        let decision = decide_completion(CompletionFacts {
            member_removal_position_ms: transaction
                .pending_operation
                .as_ref()
                .filter(|operation| operation.reason == PreciseTeardownReason::MemberRemoval)
                .map(|_| state.position.current_ms),
            operation_pending: transaction.pending_operation.is_some(),
            stop_requested: transaction
                .pending_operation
                .as_ref()
                .is_some_and(|operation| operation.reason == PreciseTeardownReason::Stop),
            pending_count: transaction.pending_participants.len(),
            settling_count: transaction.settling_renewals.len(),
            cursor_participants: &transaction.cursor_participants,
            cleanup_participants: &transaction.cleanup_participants,
            boundaries: &transaction.boundaries,
            unproven: &transaction.unproven,
            mapping: &transaction.execution.mapping,
            total_ms: state.position.total_ms,
        });
        let cursor = match decision {
            CompletionDecision::Waiting => return None,
            CompletionDecision::Failed(error) => {
                Self::require_full_seek_retirement(state, None);
                let operation = state
                    .zone_audio_hub
                    .teardown_transaction_mut()?
                    .pending_operation
                    .take()?;
                let replies = std::mem::take(
                    &mut state
                        .zone_audio_hub
                        .teardown_transaction_mut()?
                        .superseded_queue_deletions,
                );
                for reply in replies {
                    Self::settle_queue_deletion(
                        state,
                        reply,
                        Some(Self::precise_commit_error_from_teardown(error.clone())),
                    );
                }
                // Even an already resource-free failure needs a completion drive;
                // there may be no further participant result to retire this owner.
                let _ = state.myself.cast(ZoneMessage::DrivePreciseTeardown { teardown_id });
                return Some(PreciseTeardownCompletion::Failed(error, operation.successor));
            }
            CompletionDecision::RetiredAfterFailure(cursor) => {
                let transaction = state.zone_audio_hub.take_teardown_transaction()?;
                for device_id in &transaction.cleanup_participants {
                    state.zone_audio_hub.discard_participant_liveness(device_id);
                    state.participant_epochs.remove(device_id);
                    state.precise_outputs.remove(device_id);
                }
                state.zone_audio_hub.clear();
                state.participants.clear();
                return Some(PreciseTeardownCompletion::RetiredAfterFailure(
                    cursor,
                    transaction.deferred_added_devices.into_iter().collect(),
                ));
            }
            CompletionDecision::Ready(cursor) => cursor,
        };
        let retained = transaction.seek_outputs.clone();
        let mut seek_outputs = super::seek_output::SeekOutputs::new();
        if !retained.is_empty() {
            Self::move_retiring_outputs(state, &retained);
            let execution = state.zone_audio_hub.teardown_transaction()?.execution.execution_id;
            let retired = state
                .retiring_executions
                .get_mut(&execution)
                .expect("transferred outputs");
            let now = state.zone_audio_hub.lifecycle_clock().now();
            for id in &retained {
                // The original expiry wake remains scheduled. It may already have
                // run while another member's media retirement was still pending.
                if let Some(fact) = retired.liveness.facts.get(id).filter(|fact| now >= fact.expires_at) {
                    let _ = retired.resolve(teardown_id, id, None, Some(fact.boundary_zone_us), now);
                }
                if let Some(binding) = retired.outputs.get(id) {
                    let scope = retired.transaction.participant_scopes[id];
                    if let Some(track) = &state.current_track {
                        seek_outputs.insert(
                            id.clone(),
                            Arc::new(super::seek_output::SeekOutputOffer::new(
                                state.myself.clone(),
                                teardown_id,
                                binding.clone(),
                                scope,
                                track.id,
                            )),
                        );
                    } else {
                        Self::dispatch_precise_output_retirement(
                            state.myself.clone(),
                            teardown_id,
                            id.clone(),
                            binding.clone(),
                            scope,
                            false,
                        );
                    }
                }
            }
        }
        let transaction = state.zone_audio_hub.take_teardown_transaction()?;
        if cursor
            .presentation_boundary_zone_us
            .is_some_and(|boundary| boundary > transaction.execution.mapping.timeline_origin_zone_us)
        {
            state
                .source_preparation
                .finish_presented_seek(transaction.execution.execution_id);
        }
        for device_id in &transaction.cleanup_participants {
            state.zone_audio_hub.discard_participant_liveness(device_id);
            state.precise_outputs.remove(device_id);
        }
        // Output retirement does not remove the committed member projection.
        // A replacement consumes those epochs before its next roster commit.
        let operation = transaction.pending_operation?;
        state.zone_audio_hub.clear();
        for reply in transaction.superseded_queue_deletions {
            Self::settle_queue_deletion(state, reply, None);
        }
        if operation.reason != PreciseTeardownReason::Replacement {
            state.participants.clear();
        }
        state.sync_state = ZoneSyncState::Frozen;
        Some(PreciseTeardownCompletion::Ready(
            ReadyPreciseOperation {
                teardown_id,
                cursor,
                operation,
                candidate: state.pending_precise_source_candidate.take(),
                seek_outputs,
            },
            transaction.deferred_added_devices.into_iter().collect(),
        ))
    }

    pub(super) fn precise_retirement_playback_state(reason: PreciseTeardownReason) -> PlaybackState {
        match reason {
            PreciseTeardownReason::Replacement => PlaybackState::Buffering,
            PreciseTeardownReason::Stop => PlaybackState::Stopped,
            PreciseTeardownReason::ParticipantFailure | PreciseTeardownReason::MemberRemoval => PlaybackState::Error,
            _ => PlaybackState::Paused,
        }
    }

    pub(super) async fn apply_precise_teardown_completion(
        state: &mut ZoneState,
        completion: Option<PreciseTeardownCompletion>,
    ) {
        Self::wake_precise_cleanup_reassessment(state);
        match completion {
            Some(PreciseTeardownCompletion::Ready(ready, topology)) => {
                let ReadyPreciseOperation {
                    teardown_id,
                    mut cursor,
                    operation,
                    candidate,
                    seek_outputs,
                } = ready;
                let PendingPreciseTeardownOperation {
                    reason: teardown_reason,
                    successor,
                    continuation_permit,
                } = operation;
                Self::settle_audio_input_positions(state, &mut cursor);
                if teardown_reason != PreciseTeardownReason::Replacement
                    && let Some((_, position)) = state.audio_inputs.release_quiet_background()
                {
                    cursor.position_ms = position;
                }
                Self::queue_precise_topology_refresh(state, topology);
                if Self::accept_precise_retirement_for_supply(state, Some(&cursor)) {
                    Self::emit_zone_sync_snapshot(state).await;
                    return;
                }
                Self::set_position_snapshot(
                    state,
                    if teardown_reason == PreciseTeardownReason::Stop {
                        0
                    } else {
                        cursor.position_ms
                    },
                );
                state.playback_loop.stop();
                // A new selection can already have settled while the previous
                // output retired. Only its intermediate Pausing state is ours.
                if !matches!(successor, ZoneMessage::CompleteSelectionRetirement { .. })
                    || state.playback_state == PlaybackState::Pausing
                {
                    state.playback_state = Self::precise_retirement_playback_state(teardown_reason);
                }
                if matches!(
                    teardown_reason,
                    PreciseTeardownReason::Pause | PreciseTeardownReason::Stop
                ) {
                    state.sync_state = ZoneSyncState::Disabled;
                }
                if teardown_reason != PreciseTeardownReason::MemberRemoval {
                    Self::emit_zone_sync_snapshot(state).await;
                }
                match successor {
                    ZoneMessage::CompleteSelectionRetirement { .. } => {
                        Self::emit_player_state_snapshot(state, None).await;
                    }
                    ZoneMessage::CompletePreciseMemberRemoval => {
                        state.playback_state = PlaybackState::Error;
                        state.sync_state = ZoneSyncState::Frozen;
                        state.zone_audio_hub.set_sync_failure(Some(
                            lianyin_share::structs::player_state::PreciseSyncFailure::NoReadyParticipants,
                        ));
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_device_topology_snapshot(state).await;
                    }
                    ZoneMessage::Pause | ZoneMessage::Stop => {
                        // The barrier has already completed this terminal intent.
                        // Requeueing it could override a newer queued command.
                        let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                        Self::save_playback_state(state, current_music_id).await;
                        Self::emit_player_state_snapshot(state, None).await;
                    }
                    ZoneMessage::CompletePreciseFailureCleanup {
                        execution_id,
                        authority_revision,
                        recoverable,
                    } => {
                        if !recoverable {
                            state.playback_state = PlaybackState::Error;
                            state.sync_state = ZoneSyncState::Frozen;
                            state.zone_audio_hub.set_sync_failure(Some(
                                lianyin_share::structs::player_state::PreciseSyncFailure::AllParticipantsFailed,
                            ));
                            Self::emit_player_state_snapshot(state, None).await;
                            Self::emit_zone_sync_snapshot(state).await;
                            return;
                        }
                        let Some(frozen_boundary_zone_us) = cursor.presentation_boundary_zone_us else {
                            state.playback_state = PlaybackState::Error;
                            state.sync_state = ZoneSyncState::Frozen;
                            state.zone_audio_hub.set_sync_failure(Some(
                                lianyin_share::structs::player_state::PreciseSyncFailure::AllParticipantsFailed,
                            ));
                            Self::emit_player_state_snapshot(state, None).await;
                            Self::emit_zone_sync_snapshot(state).await;
                            return;
                        };
                        let deadline = PreciseRecoveryDeadline {
                            execution_id,
                            authority_revision,
                            frozen_boundary_zone_us,
                            expires_at: state
                                .zone_audio_hub
                                .lifecycle_clock()
                                .now()
                                .saturating_add(std::time::Duration::from_secs(30)),
                        };
                        state.zone_audio_hub.install_pending_continuation(continuation_permit);
                        if state.zone_audio_hub.set_recovery_deadline(deadline) {
                            let clock = state.zone_audio_hub.lifecycle_clock();
                            let zone = state.myself.clone();
                            let interval = state
                                .source_preparation
                                .file
                                .as_ref()
                                .map(|_| crate::music_player::zone_audio::latency::observation_period(None));
                            let wake = tokio::spawn(async move {
                                loop {
                                    let wake_at = interval.map_or(deadline.expires_at, |period| {
                                        clock.now().saturating_add(period).min(deadline.expires_at)
                                    });
                                    clock.wait_until(wake_at).await;
                                    if clock.now() >= deadline.expires_at {
                                        let _ = zone.cast(ZoneMessage::PreciseRecoveryDeadlineExpired(deadline));
                                        break;
                                    }
                                    if zone
                                        .cast(ZoneMessage::RenewPreciseExecutionLiveness {
                                            execution_id,
                                            authority_revision,
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                            state.zone_audio_hub.replace_liveness_handle(wake);
                        }
                        Self::emit_player_state_snapshot(state, None).await;
                    }
                    successor => {
                        state.ready_precise_operation = Some(ReadyPreciseOperation {
                            teardown_id,
                            cursor,
                            operation: PendingPreciseTeardownOperation {
                                reason: teardown_reason,
                                successor,
                                continuation_permit,
                            },
                            candidate,
                            seek_outputs,
                        });
                        if state
                            .myself
                            .cast(ZoneMessage::DriveReadyPreciseOperation { teardown_id })
                            .is_err()
                        {
                            Self::discard_ready_precise_operation(state);
                            state.playback_state = PlaybackState::Error;
                            state.sync_state = ZoneSyncState::Frozen;
                            Self::emit_zone_sync_snapshot(state).await;
                        }
                    }
                }
            }
            Some(PreciseTeardownCompletion::Failed(error, successor)) => {
                Self::discard_pending_precise_source_candidate(state);
                tracing::error!(zone = %state.name, ?error, "Precise teardown operation could not complete");
                let commit_error = Self::precise_commit_error_from_teardown(error);
                Self::freeze_precise_execution(state);
                state.zone_audio_hub.set_sync_failure(Some(
                    lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                ));
                Self::emit_player_state_snapshot(state, None).await;
                Self::emit_zone_sync_snapshot(state).await;
                if let ZoneMessage::CompleteSelectionRetirement { guard } = successor {
                    Self::finish_selected_track_request(state, &guard, Err(commit_error.into())).await;
                } else {
                    Self::reply_precise_replacement_failure(state, successor, commit_error);
                }
                Self::wake_supply_replacement(state);
            }
            Some(PreciseTeardownCompletion::RetiredAfterFailure(mut cursor, topology)) => {
                if let Some(cursor) = &mut cursor {
                    Self::settle_audio_input_positions(state, cursor);
                }
                Self::queue_precise_topology_refresh(state, topology);
                if Self::accept_precise_retirement_for_supply(state, cursor.as_ref()) {
                    Self::emit_zone_sync_snapshot(state).await;
                    return;
                }
                if let Some(cursor) = cursor {
                    Self::set_position_snapshot(state, cursor.position_ms);
                }
                // Resource completion cannot replay an operation already reported
                // as failed, or create a recovery/continuation grant.
                state.playback_state = PlaybackState::Error;
                state.sync_state = ZoneSyncState::Frozen;
                Self::emit_player_state_snapshot(state, None).await;
                Self::emit_zone_sync_snapshot(state).await;
            }
            None => {}
        }
    }
}

impl state::PreciseRetiredExecution {
    fn owns_result(&self, teardown_id: uuid::Uuid, id: &str) -> bool {
        (self.transaction.teardown_id == teardown_id
            || self.transaction.inherited_cleanup_ids.get(id) == Some(&teardown_id))
            && self.transaction.participant_scopes.contains_key(id)
    }

    fn resolve(
        &mut self,
        teardown_id: uuid::Uuid,
        id: &str,
        ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
        hint: Option<i64>,
        now: crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant,
    ) -> Option<state::PreciseOutputBinding> {
        let boundary = if hint.is_some()
            && !self.liveness.renew_in_flight.contains(id)
            && !self.liveness.renew_unproven.contains(id)
        {
            self.liveness
                .facts
                .get(id)
                .filter(|fact| {
                    Some(&fact.scope) == self.transaction.participant_scopes.get(id) && now >= fact.expires_at
                })
                .map(|fact| fact.boundary_zone_us)
        } else {
            None
        };
        if ack.is_none() && hint.is_some() && boundary.is_none() {
            return None;
        }
        let full_release = ack.as_ref().is_some_and(|ack| ack.confirms_full_release());
        let settled = self.transaction.resolve_participant(
            teardown_id,
            id.into(),
            ack,
            boundary,
            self.liveness.facts.contains_key(id) && !self.liveness.renew_unproven.contains(id),
        );
        if !self.transaction.pending_participants.contains(id) {
            let proven_binding = (full_release && settled.is_some())
                .then(|| self.outputs.get(id).cloned())
                .flatten();
            self.release_output(id);
            return proven_binding;
        }
        None
    }

    fn release_output(&mut self, id: &str) {
        self.outputs.remove(id);
        self.seek_handoffs.remove(id);
        self.transaction.pending_participants.remove(id);
        self.transaction.participant_scopes.remove(id);
        self.transaction.settling_renewals.remove(id);
        self.transaction.deferred_resolutions.remove(id);
        self.transaction.inherited_cleanup_ids.remove(id);
        self.transaction.unproven.remove(id);
        self.liveness.facts.remove(id);
        self.liveness.renew_in_flight.remove(id);
        self.liveness.renew_request_ids.remove(id);
        self.liveness.renew_unproven.remove(id);
    }

    fn settle_renewal(
        &mut self,
        id: &str,
        zone: &ActorRef<ZoneMessage>,
        clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    ) -> Option<state::PreciseOutputBinding> {
        self.transaction.settling_renewals.remove(id);
        let released_binding = self
            .transaction
            .deferred_resolutions
            .remove(id)
            .and_then(|(ack, hint)| self.resolve(self.transaction.teardown_id, id, ack, hint, clock.now()));
        if !self.transaction.pending_participants.contains(id) || self.liveness.renew_unproven.contains(id) {
            return released_binding;
        }
        if let Some(fact) = self.liveness.facts.get(id).cloned() {
            let zone = zone.clone();
            let device_id = id.to_owned();
            let teardown_id = self.transaction.teardown_id;
            tokio::spawn(async move {
                clock.wait_until(fact.expires_at).await;
                let _ = zone.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id,
                    device_id,
                    ack: None,
                    conservative_boundary_zone_us: Some(fact.boundary_zone_us),
                });
            });
        }
        released_binding
    }

    fn finish_renewal(
        &mut self,
        id: &str,
        response: Option<lianyin_share::structs::request::RenewZoneExecutionLivenessResponse>,
        zone: &ActorRef<ZoneMessage>,
        clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    ) -> Option<state::PreciseOutputBinding> {
        use lianyin_share::structs::request::RenewZoneExecutionLivenessResponse;
        let scope = *self.transaction.participant_scopes.get(id)?;
        if let Some(RenewZoneExecutionLivenessResponse::Accepted(ack)) = &response
            && (ack.stream_id != scope.stream_id
                || ack.generation != scope.generation
                || ack.participant_epoch != scope.participant_epoch
                || ack.execution_id != scope.execution_id
                || ack.authority_revision != scope.authority_revision)
        {
            return None;
        }
        if let Some(RenewZoneExecutionLivenessResponse::OutputTerminated(fact)) = &response
            && crate::music_player::types::ExecutionLivenessScope::from(fact) != scope
        {
            return None;
        }
        if !self.liveness.renew_in_flight.remove(id) {
            return None;
        }
        match response {
            Some(RenewZoneExecutionLivenessResponse::Accepted(ack)) => {
                self.transaction.observe_playback(&ack.rendered_media);
                self.liveness.renew_unproven.remove(id);
                self.liveness.facts.insert(
                    id.into(),
                    crate::music_player::zone_audio_hub::PreciseParticipantLivenessFact {
                        scope,
                        file_end: ack.file_end,
                        boundary_zone_us: ack.boundary_zone_us,
                        expires_at: clock.now().saturating_add(std::time::Duration::from_millis(
                            crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
                        )),
                    },
                );
            }
            Some(
                RenewZoneExecutionLivenessResponse::Rejected | RenewZoneExecutionLivenessResponse::OutputTerminated(_),
            ) => {
                self.liveness.renew_unproven.remove(id);
            }
            None => {
                self.liveness.renew_unproven.insert(id.into());
                // An ambiguous old renewal never authorizes an expiry proof.
                self.liveness.facts.remove(id);
            }
        }
        self.settle_renewal(id, zone, clock)
    }

    fn renewal_timeout(
        &mut self,
        id: &str,
        zone: &ActorRef<ZoneMessage>,
        clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    ) -> Option<state::PreciseOutputBinding> {
        if !self.liveness.renew_in_flight.contains(id) {
            return None;
        }
        let request_id = *self.liveness.renew_request_ids.get(id)?;
        if self.liveness.renew_unproven.insert(id.into()) {
            let zone = zone.clone();
            let device_id = id.to_owned();
            let execution_id = self.transaction.execution.execution_id;
            let authority_revision = self.transaction.execution.authority_revision;
            let deadline = clock.now().saturating_add(std::time::Duration::from_millis(
                crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
            ));
            tokio::spawn(async move {
                clock.wait_until(deadline).await;
                let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                    request_id,
                    execution_id,
                    authority_revision,
                    device_id,
                });
            });
            None
        } else {
            self.liveness.renew_in_flight.remove(id);
            self.liveness.facts.remove(id);
            self.settle_renewal(id, zone, clock)
        }
    }
}
