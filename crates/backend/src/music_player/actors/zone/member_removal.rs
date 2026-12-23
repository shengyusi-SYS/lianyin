//! Explicit membership deletion borrows cleanup evidence from the existing Hub.
use super::*;
use crate::music_player::zone_audio_hub::PreciseMemberCleanupCause;

pub(super) struct PreciseRemoveWaiter {
    scope: ExecutionLivenessScope,
    binding: state::PreciseOutputBinding,
    reply: ractor::RpcReplyPort<Result<(), PreciseCommitError>>,
}

impl Zone {
    /// Commit local membership independently of remote cleanup. Real proxy tasks
    /// retain their handles through post_stop; Precise resources retire only on
    /// the original proxy's local-detachment fact, not on this reply.
    pub(super) async fn remove_remote_member_locally(
        state: &mut ZoneState,
        device_id: DeviceId,
        reply: ractor::RpcReplyPort<Result<(), PreciseCommitError>>,
    ) {
        if reply.is_closed() || reply.send(Ok(())).is_err() {
            return;
        }
        let was_member = state.device_ids.contains(&device_id);
        if !was_member && !state.active_devices.contains_key(&device_id) {
            // A retry after committed removal is a no-op, including for an
            // unrelated preparation currently using healthy members.
            return;
        }
        Self::cancel_source_preparation(state);
        state.device_ids.retain(|id| id != &device_id);
        state.output_levels.remove(&device_id);
        Self::cancel_pending_device_activation(state, &device_id);
        state.participants.retain(|id| id != &device_id);
        state.precise_cleanup_reassessment.remove(&device_id);
        state.ready_renderer_reassessment.remove(&device_id);
        state.device_recovery_state.remove(&device_id);

        Self::invalidate_preparing_output(state, &device_id);
        if was_member {
            Self::invalidate_supply_preparation_after_member_removal(state);
        }

        if let Some(waiter) = state.precise_remove_waiters.remove(&device_id) {
            let _ = waiter.reply.send(Ok(()));
        }
        // Stop only captured original actors. Remote post_stop joins the local
        // feeder first, then separately attempts release of the old session.
        let mut proxies = HashMap::new();
        if let Some(actor) = state.active_devices.remove(&device_id) {
            proxies.insert(actor.get_id(), actor);
        }
        for (id, binding) in state.precise_outputs.iter().chain(
            state
                .retiring_executions
                .values()
                .flat_map(|retired| retired.outputs.iter()),
        ) {
            if id == &device_id && !binding.scope.is_local() {
                proxies.insert(binding.actor.get_id(), binding.actor.clone());
            }
        }
        for binding in
            Self::precise_admission_cleanup_bindings(state).chain(Self::preparing_precise_output_bindings(state))
        {
            if binding.scope.participant_id == device_id && !binding.scope.is_local() {
                proxies.insert(binding.actor.get_id(), binding.actor);
            }
        }
        for proxy in proxies.into_values() {
            proxy.stop(Some("remote member removed locally".into()));
        }
        if let Some(manager) = &state.device_manager {
            let _ = manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                device_id: device_id.clone(),
                user: DeviceUser::Zone(state.zone_id.clone()),
            });
        }
        if let Some(registry) = &state.endpoint_clock_registry {
            Self::remove_endpoint_clock_bindings_for_zone_device_ids(std::slice::from_ref(&device_id), registry);
        }

        if state.precise_playback_admission.is_none() {
            Self::pause_due_to_missing_active_devices(state).await;
            Self::refresh_sync_snapshot_from_device_manager(state).await;
        }
        Self::emit_device_topology_snapshot(state).await;
    }

    /// Consume the existing RPC's exact proof/failure/closed-caller state before
    /// moving its resources. A still-live request keeps its original ACK and
    /// bounded renewal/expiry settlement path; no waiter enters retirement.
    pub(super) fn settle_precise_remove_waiters_before_retirement(
        state: &mut ZoneState,
        isolated_ids: &HashSet<DeviceId>,
    ) -> bool {
        Self::consume_precise_remove_proofs(state);
        isolated_ids
            .iter()
            .all(|id| !state.precise_remove_waiters.contains_key(id))
    }

    /// Grants configuration removal when no participating output needs it.
    /// Already failed outputs keep their current or retired exact cleanup owner.
    pub(super) fn remove_precise_member(
        state: &mut ZoneState,
        device_id: &DeviceId,
        reply: ractor::RpcReplyPort<Result<(), PreciseCommitError>>,
    ) -> Option<ractor::RpcReplyPort<Result<(), PreciseCommitError>>> {
        if reply.is_closed() {
            return None;
        }
        if state
            .precise_remove_waiters
            .get(device_id)
            .is_some_and(|waiter| waiter.reply.is_closed())
        {
            state.precise_remove_waiters.remove(device_id);
        }
        if state.precise_remove_waiters.contains_key(device_id) {
            let _ = reply.send(Err(PreciseCommitError::CleanupUnproven(vec![device_id.clone()])));
            return None;
        }
        let binding = state.precise_outputs.get(device_id).cloned();
        if Self::precise_admission_cleanup_ids(state).contains(device_id)
            || state.source_preparation.replacement.is_some()
        {
            let _ = reply.send(Err(PreciseCommitError::CleanupUnproven(vec![device_id.clone()])));
            return None;
        }
        // This member already stopped participating. Keep its exact output,
        // liveness and cleanup in the Hub while removing only configuration.
        // A whole-execution operation and an active member still use their
        // existing completion contract.
        if state.zone_audio_hub.teardown_transaction().is_none()
            && state.zone_audio_hub.unfenced_participant_count() > 0
            && state.zone_audio_hub.participant_has_failure_cleanup(device_id)
        {
            return Some(reply);
        }
        let scope = state
            .zone_audio_hub
            .teardown_transaction()
            .and_then(|tx| tx.participant_scopes.get(device_id).copied())
            .or_else(|| {
                state
                    .zone_audio_hub
                    .proven_fenced_participants()
                    .get(device_id)
                    .map(|proof| proof.scope)
            })
            .or_else(|| {
                state
                    .zone_audio_hub
                    .pending_failed_participant_cleanup_id(device_id)
                    .and_then(|id| state.zone_audio_hub.failed_participant_cleanup_scope(id, device_id))
            })
            .or_else(|| {
                state
                    .zone_audio_hub
                    .participant_liveness(device_id)
                    .map(|fact| fact.scope)
            });
        let Some(scope) = scope else {
            if binding.is_some() {
                let _ = reply.send(Err(PreciseCommitError::CleanupUnproven(vec![device_id.clone()])));
                return None;
            }
            return Some(reply);
        };
        let Some(binding) = binding else {
            // A proven fence may already have retired its output after a failed
            // or closed earlier RPC. No new cleanup or replay is necessary.
            if state
                .zone_audio_hub
                .proven_fenced_participants()
                .get(device_id)
                .is_some_and(|proof| proof.scope == scope)
                || state
                    .zone_audio_hub
                    .teardown_transaction()
                    .is_some_and(|tx| !tx.pending_participants.contains(device_id) && !tx.unproven.contains(device_id))
            {
                return Some(reply);
            }
            let _ = reply.send(Err(PreciseCommitError::CleanupUnproven(vec![device_id.clone()])));
            return None;
        };
        state
            .precise_remove_waiters
            .insert(device_id.clone(), PreciseRemoveWaiter { scope, binding, reply });
        Self::consume_precise_remove_proofs(state);
        if !state.precise_remove_waiters.contains_key(device_id) {
            return None;
        }
        if state.zone_audio_hub.teardown_transaction().is_some() {
            return None;
        }
        if let Some(cleanup_id) = state.zone_audio_hub.pending_failed_participant_cleanup_id(device_id) {
            // A previous RPC may have failed after its I/O settled without
            // proof. Explicit removal retries this original scope through its
            // in-flight guard; automatic recovery exits the original session.
            Self::dispatch_precise_member_cleanup(state, cleanup_id, device_id.clone(), scope);
            return None;
        }
        let Some(cleanup_id) = state.zone_audio_hub.begin_member_cleanup(
            device_id.clone(),
            scope,
            PreciseMemberCleanupCause::Remove,
            true,
        ) else {
            Self::fail_precise_remove_waiter(state, device_id);
            return None;
        };
        if state.zone_audio_hub.unfenced_participant_count() == 0 {
            if let Err((_, _)) = Self::begin_precise_teardown_with_successor(
                state,
                PreciseTeardownReason::MemberRemoval,
                ZoneMessage::CompletePreciseMemberRemoval,
            ) {
                Self::fail_precise_remove_waiter(state, device_id);
            }
        } else {
            Self::dispatch_precise_member_cleanup(state, cleanup_id, device_id.clone(), scope);
        }
        None
    }

    pub(super) fn recover_precise_member_binding(
        state: &mut ZoneState,
        device_id: DeviceId,
        actor_id: ractor::ActorId,
    ) {
        if Self::remember_playback_binding_recovery(state, &device_id, actor_id)
            || Self::remember_member_binding_recovery(state, &device_id, actor_id)
        {
            return;
        }
        if Self::replace_recovered_member_preparation(state, &device_id, actor_id) {
            return;
        }
        if Self::remember_admission_cleanup_binding_recovery(state, &device_id, actor_id) {
            return;
        }
        // Resource responsibility outlives the current supply and roster. Match
        // the recovered session to its actual owner, including retired output.
        let matches = |binding: &state::PreciseOutputBinding| {
            binding.actor.get_id() == actor_id && binding.scope.participant_id == device_id && !binding.scope.is_local()
        };
        if state.precise_outputs.get(&device_id).is_some_and(&matches) {
            if state.zone_audio_hub.member_cleanup_awaits_result(&device_id)
                || state.zone_audio_hub.teardown_transaction().is_some_and(|transaction| {
                    transaction.pending_participants.contains(&device_id) && !transaction.unproven.contains(&device_id)
                })
            {
                return;
            }
            if state.zone_audio_hub.participant_is_fenced(&device_id)
                || state
                    .zone_audio_hub
                    .teardown_transaction()
                    .is_some_and(|transaction| transaction.unproven.contains(&device_id))
            {
                Self::handoff_precise_session_recovery(state, device_id, actor_id);
            }
            return;
        }
        if state.retiring_executions.values().any(|retired| {
            retired.transaction.unproven.contains(&device_id) && retired.outputs.get(&device_id).is_some_and(&matches)
        }) {
            Self::handoff_precise_session_recovery(state, device_id, actor_id);
            return;
        }
        if Self::retry_retained_precise_admission_cleanup(state, &device_id, actor_id) {
            return;
        }
        let candidate = Self::precise_admission_cleanup_bindings(state).any(|binding| matches(&binding));
        if candidate {
            Self::handoff_precise_session_recovery(state, device_id, actor_id);
        } else if state.zone_audio_hub.can_reuse_remote_session(&device_id) {
            Self::reassess_proven_remote_member(state, &device_id, actor_id);
            Self::wake_precise_cleanup_reassessment(state);
        }
    }

    pub(super) fn reassess_proven_remote_member(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) {
        if Self::member_recovery_is_current(state, device_id, actor_id) {
            state.precise_cleanup_reassessment.insert(device_id.clone());
        }
    }

    /// Attach proved that this authorized route now requires a different session.
    pub(super) fn recover_unusable_precise_session(state: &mut ZoneState, binding: &state::PreciseOutputBinding) {
        let device_id = &binding.scope.participant_id;
        if binding.scope.is_local()
            || !state.device_ids.contains(device_id)
            || !Self::precise_member_execution_available(state)
            || !state.zone_audio_hub.committed_execution().is_some_and(|execution| {
                execution.stream_id == binding.execution.stream_id
                    && execution.generation == binding.execution.generation
            })
            || !state
                .active_devices
                .get(device_id)
                .is_some_and(|actor| actor.get_id() == binding.actor.get_id())
        {
            return;
        }
        Self::handoff_precise_session_recovery(state, device_id.clone(), binding.actor.get_id());
    }

    pub(super) fn handoff_precise_session_recovery(state: &ZoneState, device_id: DeviceId, actor_id: ractor::ActorId) {
        // A shared Actor is a session boundary. Never stop a healthy current
        // output merely because a historical resource references that Actor.
        if state.precise_outputs.iter().any(|(id, binding)| {
            binding.actor.get_id() == actor_id
                && !state.zone_audio_hub.participant_is_fenced(id)
                && !state
                    .zone_audio_hub
                    .teardown_transaction()
                    .is_some_and(|transaction| transaction.pending_participants.contains(id))
        }) {
            return;
        }
        if let Some(manager) = &state.device_manager {
            tracing::debug!(
                event = "precise_binding_session_recovery",
                participant_key = Self::cleanup_diagnostic_key(&device_id),
                ?actor_id,
                "Precise output handed to its existing session recovery owner"
            );
            let _ = manager.cast(DeviceManagerMessage::RecoverFailedRemoteBinding { device_id, actor_id });
        }
    }

    pub(super) fn recover_unproven_remote_teardown(state: &ZoneState, cleanup_id: uuid::Uuid, device_id: &DeviceId) {
        let member_failed = state.zone_audio_hub.participant_has_failure_cleanup(device_id)
            && state
                .zone_audio_hub
                .failed_participant_cleanup_scope(cleanup_id, device_id)
                .is_some()
            && !state
                .zone_audio_hub
                .member_cleanup_has_deferred_ack(cleanup_id, device_id);
        let foreground_failed = state.zone_audio_hub.teardown_transaction().is_some_and(|tx| {
            (tx.teardown_id == cleanup_id || tx.inherited_cleanup_ids.get(device_id) == Some(&cleanup_id))
                && tx.pending_participants.contains(device_id)
                && tx
                    .deferred_resolutions
                    .get(device_id)
                    .is_none_or(|(ack, _)| ack.is_none())
        });
        if (member_failed || foreground_failed)
            && let Some(binding) = state
                .precise_outputs
                .get(device_id)
                .filter(|binding| !binding.scope.is_local())
        {
            Self::handoff_precise_session_recovery(state, device_id.clone(), binding.actor.get_id());
        }
    }

    pub(super) fn dispatch_precise_member_cleanup(
        state: &mut ZoneState,
        cleanup_id: uuid::Uuid,
        device_id: DeviceId,
        scope: ExecutionLivenessScope,
    ) {
        if !state
            .zone_audio_hub
            .begin_member_cleanup_request(cleanup_id, &device_id, scope)
        {
            return;
        }
        Self::schedule_failed_participant_expiry(state, cleanup_id, device_id.clone());
        let binding = state.precise_outputs.get(&device_id).cloned();
        let member_only = state.zone_audio_hub.participant_has_failure_cleanup(&device_id)
            && binding.as_ref().is_some_and(|binding| !binding.scope.is_local());
        let zone = state.myself.clone();
        tokio::spawn(async move {
            let ack = if let Some(binding) = binding {
                let session_id = binding.scope.session_id();
                match ractor::call!(binding.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
                    member_only,
                    session_id,
                    scope,
                    reply
                }) {
                    Ok(lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ack)) => Some(ack),
                    _ => None,
                }
            } else {
                None
            };
            let _ = zone.cast(ZoneMessage::PreciseMemberTeardownReturned {
                cleanup_id,
                device_id,
                ack,
            });
        });
    }

    pub(super) fn fail_precise_remove_waiter(state: &mut ZoneState, device_id: &str) {
        if let Some(waiter) = state.precise_remove_waiters.remove(device_id) {
            let _ = waiter
                .reply
                .send(Err(PreciseCommitError::CleanupUnproven(vec![device_id.to_owned()])));
        }
    }

    /// A failed cleanup request ends only the matching RPC. Renewal settlement
    /// and every acquired resource remain with the original Hub owner.
    pub(super) fn fail_precise_remove_for_cleanup_result(
        state: &mut ZoneState,
        cleanup_id: uuid::Uuid,
        device_id: &str,
    ) {
        Self::consume_precise_remove_proofs(state);
        let Some(waiter) = state.precise_remove_waiters.get(device_id) else {
            return;
        };
        let member_scope = state
            .zone_audio_hub
            .failed_participant_cleanup_scope(cleanup_id, device_id);
        let transaction = state
            .zone_audio_hub
            .teardown_transaction()
            .filter(|tx| tx.teardown_id == cleanup_id || tx.inherited_cleanup_ids.get(device_id) == Some(&cleanup_id));
        let scope = member_scope.or_else(|| transaction?.participant_scopes.get(device_id).copied());
        if scope != Some(waiter.scope) {
            return;
        }
        // A terminal ACK validated earlier still wins over a duplicate failed
        // response while its renewal settles; do not erase that pending proof.
        if state
            .zone_audio_hub
            .member_cleanup_has_deferred_ack(cleanup_id, device_id)
            || transaction.is_some_and(|tx| {
                tx.deferred_resolutions
                    .get(device_id)
                    .is_some_and(|(ack, _)| ack.is_some())
            })
        {
            return;
        }
        Self::fail_precise_remove_waiter(state, device_id);
    }

    /// Consume the Hub's exact proof before either output or Hub identity leaves.
    /// This owns only the RPC commit grant, never a second cleanup ledger.
    pub(super) fn consume_precise_remove_proofs(state: &mut ZoneState) {
        let mut proven = Vec::new();
        let mut failed = Vec::new();
        for (device_id, waiter) in &state.precise_remove_waiters {
            if waiter.reply.is_closed() {
                failed.push(device_id.clone());
                continue;
            }
            if state
                .precise_outputs
                .get(device_id)
                .is_some_and(|binding| binding != &waiter.binding)
            {
                failed.push(device_id.clone());
                continue;
            }
            let proof = state
                .zone_audio_hub
                .proven_fenced_participants()
                .get(device_id)
                .is_some_and(|proof| proof.scope == waiter.scope)
                || state.zone_audio_hub.teardown_transaction().is_some_and(|tx| {
                    tx.participant_scopes.get(device_id) == Some(&waiter.scope)
                        && !tx.pending_participants.contains(device_id)
                        && !tx.settling_renewals.contains(device_id)
                        && !tx.unproven.contains(device_id)
                });
            if proof {
                proven.push(device_id.clone());
            } else if state
                .zone_audio_hub
                .teardown_transaction()
                .is_some_and(|tx| tx.unproven.contains(device_id))
            {
                failed.push(device_id.clone());
            }
        }
        for device_id in failed {
            Self::fail_precise_remove_waiter(state, &device_id);
        }
        for device_id in proven {
            let Some(waiter) = state.precise_remove_waiters.remove(&device_id) else {
                continue;
            };
            if waiter.reply.send(Ok(())).is_err() {
                continue;
            }
            state.device_ids.retain(|id| id != &device_id);
            state.output_levels.remove(&device_id);
            Self::cancel_pending_device_activation(state, &device_id);
            state.precise_cleanup_reassessment.remove(&device_id);
            state.ready_renderer_reassessment.remove(&device_id);
            if let Some(registry) = &state.endpoint_clock_registry {
                Self::remove_endpoint_clock_bindings_for_zone_device_ids(std::slice::from_ref(&device_id), registry);
            }
            if state
                .active_devices
                .get(&device_id)
                .is_some_and(|actor| actor.get_id() == waiter.binding.actor.get_id())
            {
                state.active_devices.remove(&device_id);
                if let Some(manager) = &state.device_manager {
                    let _ = manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                        device_id: device_id.clone(),
                        user: DeviceUser::Zone(state.zone_id.clone()),
                    });
                }
            }
        }
    }
}
