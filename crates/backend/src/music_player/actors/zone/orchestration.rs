//! Shared admission checks, timeline setup and output cleanup.

#[cfg(test)]
use crate::music_player::types::PreciseCommittedExecutionReceipt;
use futures_util::future::join_all;
use std::collections::{HashMap, HashSet};

use lianyin_share::structs::player_state::ZoneSyncState;
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use ractor::{ActorRef, call};

use super::{Zone, ZoneState};
const DEFAULT_BUFFER_MS: i64 = 1_000;
use crate::music_player::sync::queue_depth::QueueDepthInputs;
use crate::music_player::types::{
    DeviceId, DeviceManagerMessage, LocalDeviceMessage, PreciseCommitError, PreciseDeviceDelayUs,
    PreciseOperationGrant, PreciseOperationKind, RendererOutputScope, RuntimeBindingIdentity, SessionId,
    StreamExecutionTuple, ZoneId, ZoneMessage,
};
use crate::music_player::zone_audio_hub::ZonePlaybackTimeline;

impl Zone {
    pub(super) fn precise_participant_format_admission(
        device_id: &str,
        transport_metadata: &TransportProfileMetadata,
    ) -> Result<(), crate::music_player::types::PreciseAttachError> {
        let remote = crate::music_player::actors::device_manager::parse_remote_device_id(device_id).is_some();
        crate::music_player::types::admitted_transport_format(transport_metadata, remote)
            .map(drop)
            .ok_or(crate::music_player::types::PreciseAttachError::CapabilityMismatch)
    }

    pub(super) fn precise_output_scope_for(
        zone_id: &crate::music_player::types::ZoneId,
        lifetime: crate::music_player::types::ZoneLifetimeId,
        device_id: &DeviceId,
        runtime_binding_identity: &RuntimeBindingIdentity,
        execution: StreamExecutionTuple,
    ) -> RendererOutputScope {
        let output_id = runtime_binding_identity
            .occupancy_device_id
            .clone()
            .unwrap_or_else(|| device_id.clone());
        if crate::music_player::actors::device_manager::parse_remote_device_id(device_id).is_some() {
            RendererOutputScope::remote_precise(
                zone_id.clone(),
                lifetime,
                device_id.clone(),
                output_id,
                execution,
                SessionId::remote_proxy_ignored(),
            )
        } else {
            RendererOutputScope::local_precise(zone_id.clone(), lifetime, device_id.clone(), output_id, execution)
        }
    }

    pub(super) fn precise_operation_grant_is_current(
        grant: &PreciseOperationGrant,
        zone_id: &ZoneId,
        lifetime: crate::music_player::types::ZoneLifetimeId,
        operation: PreciseOperationKind,
    ) -> Result<bool, PreciseCommitError> {
        // Selection currentness belongs to explicit requests. Internal admission
        // inherits a consumed exact execution proof and is fenced by its owner,
        // cancellation, timeline and binding checks, not global publication.
        let revision = if grant.uses_current_selection_revision() {
            Self::current_control_authority_revision_result()?
        } else {
            grant.authority_revision()
        };
        Ok(grant.matches_lifetime(lifetime) && grant.matches(zone_id, revision, operation))
    }

    pub(super) fn validate_precise_operation_grant(
        state: &mut ZoneState,
        grant: Option<&crate::music_player::types::PreciseOperationGrant>,
        expected_operation: PreciseOperationKind,
    ) -> Result<(), PreciseCommitError> {
        let grant = grant.ok_or(PreciseCommitError::MissingOperationGrant)?;
        if Self::precise_operation_grant_is_current(grant, &state.zone_id, state.zone_lifetime_id, expected_operation)?
        {
            Ok(())
        } else {
            // Rejecting a request does not revoke the Zone's existing execution.
            Err(PreciseCommitError::StaleExecution)
        }
    }

    pub(super) fn reject_ungated_precise_establishment(state: &mut ZoneState) -> PreciseCommitError {
        Self::freeze_precise_execution(state);
        tracing::warn!(zone = %state.name, "Precise establishment rejected without a current operation grant");
        PreciseCommitError::MissingOperationGrant
    }

    pub(super) fn carried_target_queue_depth_ms(state: &ZoneState, _device_id: &str) -> i64 {
        let zone_manual_delay_ms = crate::db::AppDb::get()
            .get_zone_config(state.zone_id.clone())
            .ok()
            .flatten()
            .map(|config| config.manual_delay_ms)
            .unwrap_or(0.0);
        QueueDepthInputs {
            base_buffer_ms: DEFAULT_BUFFER_MS,
            zone_manual_delay_ms,
            output_observed_latency_ms: 0.0,
        }
        .fold()
        .target_queue_depth_ms
    }

    pub(super) fn carried_device_delay(device_id: &str) -> Result<PreciseDeviceDelayUs, PreciseCommitError> {
        if device_id.starts_with("remote:") {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        let delay_ms = crate::db::AppDb::get()
            .get_device_config(device_id.to_string())
            .map_err(|_| PreciseCommitError::NoReadyParticipants)?
            .map(|config| config.delay_ms)
            .unwrap_or(0.0);
        PreciseDeviceDelayUs::from_config_ms(delay_ms).map_err(|_| PreciseCommitError::NoReadyParticipants)
    }

    pub(super) async fn remote_device_delays(
        manager: &ActorRef<DeviceManagerMessage>,
        device_ids: &[DeviceId],
        deadline_ms: u64,
    ) -> Result<HashMap<DeviceId, PreciseDeviceDelayUs>, PreciseCommitError> {
        let ids = device_ids
            .iter()
            .filter(|id| id.starts_with("remote:"))
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let remaining =
            Self::remaining_precise_commit_budget(deadline_ms).ok_or(PreciseCommitError::NoReadyParticipants)?;
        let devices = tokio::time::timeout(remaining, async {
            call!(manager, DeviceManagerMessage::ListAllDevices)
        })
        .await
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
        ids.into_iter()
            .map(|id| {
                let device = devices
                    .iter()
                    .find(|device| &device.id == id)
                    .ok_or(PreciseCommitError::NoReadyParticipants)?;
                let delay = PreciseDeviceDelayUs::from_config_ms(device.delay_ms)
                    .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
                Ok((id.clone(), delay))
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) async fn prepare_and_commit_precise_execution(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
        expected_operation: PreciseOperationKind,
        resume_position_ms: u64,
    ) -> Result<PreciseCommittedExecutionReceipt, PreciseCommitError> {
        let target_device_ids = state.device_ids.clone();
        Self::prepare_and_commit_precise_execution_for_targets(
            state,
            grant,
            expected_operation,
            resume_position_ms,
            target_device_ids,
        )
        .await
    }

    #[cfg(test)]
    pub(super) async fn prepare_and_commit_precise_execution_for_targets(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
        expected_operation: PreciseOperationKind,
        resume_position_ms: u64,
        target_device_ids: Vec<DeviceId>,
    ) -> Result<PreciseCommittedExecutionReceipt, PreciseCommitError> {
        let mut excluded = HashSet::new();
        let mut retry_input = None;
        loop {
            excluded.extend(Self::precise_cleanup_conflicts(state, &target_device_ids));
            let targets = target_device_ids
                .iter()
                .filter(|id| !excluded.contains(*id))
                .cloned()
                .collect::<Vec<_>>();
            if targets.is_empty() {
                if !excluded.is_empty() {
                    let mut pending = excluded.into_iter().collect::<Vec<_>>();
                    pending.sort();
                    return Err(PreciseCommitError::CleanupUnproven(pending));
                }
                Self::freeze_precise_execution(state);
                return Err(PreciseCommitError::NoReadyParticipants);
            }
            Self::validate_precise_operation_grant(state, Some(&grant), expected_operation)?;
            Self::clear_precise_participants_for_targets(state, &targets).await?;
            let mut input = match retry_input.take().map(Ok).unwrap_or_else(|| {
                Self::precise_admission_input(
                    state,
                    grant.clone(),
                    expected_operation,
                    resume_position_ms,
                    targets.clone(),
                    tokio_util::sync::CancellationToken::new(),
                )
            }) {
                Ok(input) => input,
                Err(error) => {
                    Self::freeze_precise_execution(state);
                    return Err(error);
                }
            };
            if let Err(error) = input.refresh_missing_participant_epochs(state).await {
                Self::freeze_precise_execution(state);
                return Err(error);
            }
            let mut outward_failure = None;
            let mut unproven = Vec::new();
            let reservation = input.reserve().await;
            excluded.extend(reservation.excluded);
            let failure = match reservation.outputs {
                Err(error) => error,
                Ok(mut outputs) => {
                    if let Err(error) = input.validate_before_prepare(state, &outputs) {
                        Self::retain_precise_admission_cleanup(state, outputs);
                        Self::freeze_precise_execution(state);
                        return Err(error);
                    }
                    let result = input.prepare(&mut outputs).await;
                    outward_failure = result.as_ref().err().cloned();
                    let mut ready = super::precise_admission::PreciseAdmissionReady { input, outputs, result };
                    if Self::adopt_file_fallback(state, &mut ready) {
                        continue;
                    }
                    match Self::commit_prepared_precise_admission(state, &mut ready) {
                        Ok(receipt) => {
                            Self::handoff_skipped_outputs(state, &mut ready.outputs, true);
                            return Ok(receipt);
                        }
                        Err(error) => {
                            let failure = ready.outputs.original_failure().cloned().unwrap_or(error);
                            if !ready.outputs.was_transferred() {
                                if ready.result.is_ok() {
                                    ready.outputs.clear_all().await;
                                }
                                unproven = ready.outputs.pending_ids();
                            }
                            Self::handoff_skipped_outputs(state, &mut ready.outputs, false);
                            Self::retain_precise_admission_cleanup(state, ready.outputs);
                            if unproven.is_empty() && ready.input.retry_full_start(state, &failure) {
                                retry_input = Some(ready.input);
                                continue;
                            }
                            failure
                        }
                    }
                }
            };
            let newly_failed = Self::precise_failed_attempt_members(&failure, &targets);
            let has_new_failure = !newly_failed.is_empty();
            excluded.extend(newly_failed);
            excluded.extend(Self::precise_cleanup_conflicts(state, &targets));
            if !has_new_failure || targets.iter().all(|id| excluded.contains(id)) {
                return Err(Self::fail_precise_revalidation(
                    state,
                    unproven,
                    outward_failure.unwrap_or(failure),
                ));
            }
            tracing::warn!(
                excluded_count = excluded.len(),
                "Precise attempt aborted; selecting remaining independent outputs"
            );
            // Each retry strictly removes actual failed/conflicting members and
            // keeps the original grant, but receives a fresh schedule and scope.
            let metadata = state
                .zone_audio_hub
                .current_timeline()
                .map(|timeline| timeline.transport_metadata.clone())
                .ok_or(PreciseCommitError::MissingProducer)?;
            Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
        }
    }

    pub(super) fn precise_failed_attempt_members(
        error: &PreciseCommitError,
        targets: &[DeviceId],
    ) -> HashSet<DeviceId> {
        match error {
            PreciseCommitError::CommitIncomplete(failures) => failures
                .iter()
                .filter(|failure| targets.contains(&failure.device_id))
                .map(|failure| failure.device_id.clone())
                .collect(),
            _ => HashSet::new(),
        }
    }

    pub(super) fn partition_precise_targets(
        state: &ZoneState,
        targets: &[DeviceId],
    ) -> (Vec<DeviceId>, HashSet<DeviceId>) {
        let excluded = Self::precise_cleanup_conflicts(state, targets);
        let available = targets.iter().filter(|id| !excluded.contains(*id)).cloned().collect();
        (available, excluded)
    }

    pub(super) fn remaining_precise_commit_budget(attempt_deadline_ms: u64) -> Option<std::time::Duration> {
        let remaining_ms = attempt_deadline_ms.checked_sub(Self::monotonic_ms())?;
        (remaining_ms > 0).then(|| std::time::Duration::from_millis(remaining_ms))
    }

    #[cfg(test)]
    pub(super) fn fail_precise_reservation_acquire(
        state: &mut ZoneState,
        error: PreciseCommitError,
    ) -> Result<PreciseCommittedExecutionReceipt, PreciseCommitError> {
        Self::freeze_precise_execution(state);
        Err(error)
    }

    pub(super) fn fail_precise_revalidation(
        state: &mut ZoneState,
        mut cleanup_failed: Vec<DeviceId>,
        fallback: PreciseCommitError,
    ) -> PreciseCommitError {
        Self::freeze_precise_execution(state);
        if cleanup_failed.is_empty() {
            fallback
        } else {
            state.zone_audio_hub.set_sync_failure(Some(
                lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
            ));
            cleanup_failed.sort();
            cleanup_failed.dedup();
            PreciseCommitError::CleanupUnproven(cleanup_failed)
        }
    }

    pub(super) fn freeze_precise_execution(state: &mut ZoneState) {
        Self::cancel_precise_member_admissions(state);
        Self::discard_pending_precise_source_candidate(state);
        state.zone_audio_hub.cancel_liveness();
        state
            .producer_push_gate
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some((execution_id, authority_revision)) = state
            .zone_audio_hub
            .committed_execution()
            .map(|execution| (execution.execution_id, execution.authority_revision))
        {
            // Freezing ends the operation, not ownership of its acquired output.
            // The existing barrier dispatches exact cleanup and keeps late facts
            // reachable; its internal successor must never restart playback.
            match Self::begin_precise_teardown_with_successor(
                state,
                crate::music_player::types::PreciseTeardownReason::ParticipantFailure,
                ZoneMessage::CompletePreciseFailureCleanup {
                    execution_id,
                    authority_revision,
                    recoverable: false,
                },
            ) {
                Ok(_) => {
                    if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
                        transaction.pending_operation = None;
                    }
                }
                Err((error, _)) => {
                    tracing::error!(zone = %state.name, ?error, "could not transfer frozen Precise output cleanup")
                }
            }
        } else {
            state.zone_audio_hub.revoke_committed_execution();
        }
        Self::reset_precise_producer(state);
        state.participants.clear();
        state.sync_state = ZoneSyncState::Frozen;
        if matches!(
            state.playback_state,
            crate::music_player::types::PlaybackState::Playing
                | crate::music_player::types::PlaybackState::Buffering
                | crate::music_player::types::PlaybackState::Pausing
        ) {
            state.playback_state = crate::music_player::types::PlaybackState::Error;
        }
    }

    pub(super) async fn clear_precise_scope(
        timeline: &ZonePlaybackTimeline,
        participants: &[(DeviceId, u64, ActorRef<LocalDeviceMessage>, SessionId)],
    ) -> Vec<DeviceId> {
        join_all(
            participants
                .iter()
                .map(|(device_id, participant_epoch, device, session_id)| {
                    let device_id = device_id.clone();
                    let device = device.clone();
                    let session_id = session_id.clone();
                    async move {
                        let result = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                            call!(device, |reply| LocalDeviceMessage::ClearZoneStream {
                                member_only: true,
                                session_id,
                                stream_id: timeline.stream_id,
                                generation: timeline.generation,
                                participant_epoch: *participant_epoch,
                                reply,
                            })
                        })
                        .await;
                        let proven = matches!(result, Ok(Ok(Ok(()))));
                        (!proven).then_some(device_id)
                    }
                }),
        )
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    /// Clear only outputs actually acquired by this owner, using their original
    /// execution identity. A projected roster or timeline cannot create debt.
    pub(super) async fn clear_precise_outputs(
        state: &mut ZoneState,
        device_ids: &[DeviceId],
    ) -> Result<(), PreciseCommitError> {
        let mut unproven = Vec::new();
        let targets: Vec<_> = device_ids
            .iter()
            .filter_map(|device_id| {
                let binding = state.precise_outputs.get(device_id)?;
                Some((device_id.clone(), binding.clone()))
            })
            .collect();
        let results = join_all(targets.into_iter().map(|(id, binding)| async move {
            let execution = binding.execution;
            let result = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                call!(binding.actor, |reply| LocalDeviceMessage::ClearZoneStream {
                    member_only: false,
                    session_id: binding.scope.session_id(),
                    stream_id: execution.stream_id,
                    generation: execution.generation,
                    participant_epoch: execution.participant_epoch,
                    reply,
                })
            })
            .await;
            (id, binding, matches!(result, Ok(Ok(Ok(())))))
        }))
        .await;
        for (id, binding, released) in results {
            if released && state.precise_outputs.get(&id) == Some(&binding) {
                state.precise_outputs.remove(&id);
            } else if !released {
                unproven.push(id);
            }
        }
        unproven.sort();
        unproven.dedup();
        if unproven.is_empty() {
            Ok(())
        } else {
            Err(PreciseCommitError::CleanupUnproven(unproven))
        }
    }

    // Opaque correlation only: never print configured device names or output paths.
    pub(super) fn cleanup_diagnostic_key(id: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        hasher.finish()
    }

    pub(super) fn log_precise_cleanup_inventory(state: &ZoneState, excluded: &HashSet<DeviceId>) {
        if excluded.is_empty() || !tracing::enabled!(tracing::Level::INFO) {
            return;
        }
        let keys = |ids: Vec<DeviceId>| {
            ids.iter()
                .map(|id| Self::cleanup_diagnostic_key(id))
                .collect::<Vec<_>>()
        };
        let excluded_targets = excluded
            .iter()
            .map(|id| {
                let output_id = state
                    .participant_runtime_binding_identities
                    .get(id)
                    .and_then(|identity| identity.occupancy_device_id.as_ref())
                    .unwrap_or(id);
                (
                    Self::cleanup_diagnostic_key(id),
                    Self::cleanup_diagnostic_key(output_id),
                    state.active_devices.get(id).map(|actor| actor.get_id()),
                )
            })
            .collect::<Vec<_>>();
        let candidate_keys = keys(Self::precise_admission_cleanup_ids(state));
        let failed = state
            .zone_audio_hub
            .pending_failed_participant_scopes()
            .into_iter()
            .map(|(id, scope)| {
                (
                    Self::cleanup_diagnostic_key(&id),
                    state.zone_audio_hub.pending_failed_participant_cleanup_id(&id),
                    scope,
                )
            })
            .collect::<Vec<_>>();
        let cleanup_liveness = state
            .zone_audio_hub
            .cleanup_only_liveness()
            .iter()
            .map(|(id, fact)| (Self::cleanup_diagnostic_key(id), fact.scope))
            .collect::<Vec<_>>();
        let foreground = state.zone_audio_hub.teardown_transaction().map(|tx| {
            (
                tx.teardown_id,
                tx.execution.execution_id,
                keys(tx.pending_participants.iter().cloned().collect()),
                keys(tx.settling_renewals.iter().cloned().collect()),
                keys(tx.unproven.iter().cloned().collect()),
            )
        });
        let retired = state
            .retiring_executions
            .values()
            .map(|retired| {
                let tx = &retired.transaction;
                (
                    tx.teardown_id,
                    tx.execution.execution_id,
                    keys(tx.pending_participants.iter().cloned().collect()),
                    keys(tx.settling_renewals.iter().cloned().collect()),
                    keys(tx.unproven.iter().cloned().collect()),
                )
            })
            .collect::<Vec<_>>();
        let outputs = state
            .precise_outputs
            .iter()
            .chain(
                state
                    .retiring_executions
                    .values()
                    .flat_map(|retired| retired.outputs.iter()),
            )
            .map(|(id, binding)| {
                (
                    Self::cleanup_diagnostic_key(id),
                    Self::cleanup_diagnostic_key(&binding.scope.output_id),
                    binding.actor.get_id(),
                    binding.execution,
                )
            })
            .collect::<Vec<_>>();
        tracing::info!(event = "precise_cleanup_inventory", zone_id = %state.zone_id,
            ?excluded_targets,
            ?candidate_keys, ?failed, ?cleanup_liveness, ?foreground, ?retired, ?outputs,
            "Cleanup ownership at blocked admission or membership update");
    }

    /// Return only actual conflicts with this frozen attempt. The route owner
    /// still validates reservations after sampling; this is not new authority.
    pub(super) fn precise_cleanup_conflicts(state: &ZoneState, target_ids: &[DeviceId]) -> HashSet<DeviceId> {
        Self::precise_cleanup_conflicts_for_seek(state, target_ids, None)
    }

    pub(super) fn precise_cleanup_conflicts_for_seek(
        state: &ZoneState,
        target_ids: &[DeviceId],
        offers: Option<&super::seek_output::SeekOutputs>,
    ) -> HashSet<DeviceId> {
        let mut pending = Self::precise_admission_cleanup_ids(state)
            .into_iter()
            .collect::<HashSet<_>>();
        pending.extend(state.precise_member_admissions.keys().cloned());
        pending.extend(state.zone_audio_hub.pending_failed_participant_ids());
        pending.extend(state.zone_audio_hub.cleanup_only_liveness().keys().cloned());
        if let Some(transaction) = state.zone_audio_hub.teardown_transaction() {
            pending.extend(transaction.pending_participants.iter().cloned());
        }
        for retired in state.retiring_executions.values() {
            pending.extend(retired.transaction.pending_participants.iter().cloned());
        }
        let bindings = state
            .precise_outputs
            .iter()
            .filter(|(id, _)| pending.contains(*id))
            .map(|(_, binding)| binding.clone())
            .chain(
                state
                    .retiring_executions
                    .values()
                    .flat_map(|retired| retired.outputs.values().cloned()),
            )
            .chain(Self::precise_admission_cleanup_bindings(state))
            .chain(Self::precise_member_admission_bindings(state))
            .collect::<Vec<_>>();
        target_ids
            .iter()
            .filter(|id| {
                // A record without a concrete resource owner is not evidence
                // that a replacement may reuse its resource.
                if pending.contains(*id) && !bindings.iter().any(|binding| binding.scope.participant_id == **id) {
                    return true;
                }
                let current_actor = state.active_devices.get(*id).map(|actor| actor.get_id());
                let output_id = state
                    .participant_runtime_binding_identities
                    .get(*id)
                    .and_then(|identity| identity.occupancy_device_id.as_ref())
                    .unwrap_or(id);
                bindings.iter().any(|binding| {
                    if offers
                        .and_then(|offers| offers.get(*id))
                        .is_some_and(|offer| offer.permits(binding, current_actor))
                    {
                        return false;
                    }
                    if current_actor == Some(binding.actor.get_id()) {
                        return true;
                    }
                    if binding.scope.output_id == *output_id
                        && (binding.scope.is_local() || binding.scope.participant_id != **id)
                    {
                        // A physical route alias is still the same resource;
                        // distinct participant names do not establish replacement.
                        return true;
                    }
                    // A distinct current proxy is installed only after receiver
                    // admission. Its final reservation is still validated by DM;
                    // the previous proxy's remote error cannot veto that instance.
                    binding.scope.participant_id == **id && current_actor.is_none()
                })
            })
            .cloned()
            .collect()
    }

    pub(super) async fn clear_precise_participants_for_targets(
        state: &mut ZoneState,
        target_ids: &[DeviceId],
    ) -> Result<(), PreciseCommitError> {
        if target_ids.is_empty() {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        let conflicts = Self::precise_cleanup_conflicts(state, target_ids);
        if !conflicts.is_empty() {
            let mut conflicts = conflicts.into_iter().collect::<Vec<_>>();
            conflicts.sort();
            return Err(PreciseCommitError::CleanupUnproven(conflicts));
        }
        Self::clear_available_precise_participants(state, target_ids).await
    }

    pub(super) async fn clear_available_precise_participants(
        state: &mut ZoneState,
        target_ids: &[DeviceId],
    ) -> Result<(), PreciseCommitError> {
        if target_ids.is_empty() {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        if let Some(transaction) = state.zone_audio_hub.teardown_transaction() {
            // A new explicit preparation cannot steal an outstanding operation.
            // Its failed operation has already replied before it can be detached.
            if transaction.pending_operation.is_some() {
                return Err(PreciseCommitError::StaleExecution);
            }
            let teardown_id = transaction.teardown_id;
            let isolated = transaction.pending_participants.clone();
            if !Self::detach_isolated_precise_retirement(state, teardown_id, &isolated) {
                return Err(PreciseCommitError::StaleExecution);
            }
            let transaction = state
                .zone_audio_hub
                .take_teardown_transaction()
                .expect("validated foreground fragment still belongs to this owner turn");
            // These healthy outputs have real release proof. Do not clear the
            // prepared successor's timeline/producer while retiring metadata.
            for id in transaction.cleanup_participants {
                state.zone_audio_hub.discard_participant_liveness(&id);
                state.precise_outputs.remove(&id);
            }
        }
        if state.zone_audio_hub.owned_execution().is_some() {
            return Err(PreciseCommitError::StaleExecution);
        }
        let targets = state
            .precise_outputs
            .keys()
            .filter(|id| target_ids.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        Self::clear_precise_outputs(state, &targets).await
    }

    pub(super) async fn clear_removed_participants(state: &mut ZoneState) -> Result<(), PreciseCommitError> {
        let targets = state
            .precise_outputs
            .keys()
            .filter(|id| !state.participants.contains(id))
            .cloned()
            .collect::<Vec<_>>();
        Self::clear_precise_outputs(state, &targets).await
    }
}
