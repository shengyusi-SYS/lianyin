//! Zone 辅助方法
//!
//! 包含音轨加载、播放列表管理、状态持久化等辅助功能。

#[cfg(test)]
use crate::music_player::types::PreciseCommittedExecutionReceipt;
use futures_util::future::join_all;
use std::collections::{HashMap, HashSet};

use lianyin_share::structs::player_state::ZoneSyncState;
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use ractor::{ActorRef, call};

use super::{PreciseOutputBinding, Zone, ZoneState};
const DEFAULT_BUFFER_MS: i64 = 1_000;
use crate::music_player::sync::queue_depth::{PRECISE_COMMIT_BUDGET_MS, QueueDepthInputs};
use crate::music_player::types::{
    DeviceId, DeviceManagerMessage, ExecutionLivenessScope, LocalDeviceMessage, PlaybackState, PreciseCommitError,
    PreciseCommitStage, PreciseDeviceDelayUs, PreciseOperationGrant, PreciseOperationKind, PreciseOutputReservation,
    PrecisePrepareFailure, RendererOutputScope, RuntimeBindingIdentity, SessionId, StreamExecutionTuple, ZoneId,
    ZoneMessage,
};
use crate::music_player::zone_audio_hub::ZonePlaybackTimeline;

impl Zone {
    pub(super) fn preserve_proven_fenced_delay_participant(state: &mut ZoneState, device_id: &str) {
        if state.precise_outputs.contains_key(device_id) {
            return;
        }
        if !state
            .zone_audio_hub
            .proven_fenced_participants()
            .contains_key(device_id)
        {
            let Some(fact) = state.zone_audio_hub.participant_liveness(device_id).cloned() else {
                return;
            };
            if let Some(cleanup_id) = state.zone_audio_hub.begin_failed_participant_cleanup(
                device_id.to_string(),
                fact.scope,
                crate::music_player::types::PreciseParticipantFailure::RouteInvalidated,
                true,
            ) {
                let _ = state.zone_audio_hub.resolve_failed_participant_cleanup(
                    cleanup_id,
                    device_id,
                    None,
                    Some(fact.boundary_zone_us),
                );
            }
        }
        if state
            .zone_audio_hub
            .proven_fenced_participants()
            .contains_key(device_id)
        {
            state.participants.retain(|participant| participant != device_id);
            state.participant_epochs.remove(device_id);
            state.participant_binding_fingerprints.remove(device_id);
            state.participant_runtime_binding_identities.remove(device_id);
            state.sync_state = ZoneSyncState::Degraded;
        }
    }

    /// Replaces one live Precise output binding after its configured static delay changes.
    ///
    /// The committed execution and timeline remain current for healthy peers. The affected
    /// binding is retired first, then re-established under a fresh participant epoch and
    /// output attempt on the same stream generation.
    pub(super) async fn replace_precise_participant_delay(
        state: &mut ZoneState,
        device_id: &str,
        device_delay: PreciseDeviceDelayUs,
    ) -> Result<(), PreciseCommitError> {
        let committed = state
            .zone_audio_hub
            .committed_execution()
            .filter(|execution| {
                execution
                    .participants
                    .iter()
                    .any(|participant| participant == device_id)
            })
            .ok_or(PreciseCommitError::StaleExecution)?;
        let committed_execution_id = committed.execution_id;
        let committed_stream_id = committed.stream_id;
        let committed_generation = committed.generation;
        let committed_authority_revision = committed.authority_revision;
        let committed_mapping = committed.mapping.clone();
        let timeline = state
            .zone_audio_hub
            .current_timeline()
            .filter(|timeline| timeline.stream_id == committed_stream_id && timeline.generation == committed_generation)
            .cloned()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let supply = super::precise_admission::BackgroundSupply::at_current_position(state, &committed_mapping)?;
        let device_manager = state
            .device_manager
            .clone()
            .ok_or(PreciseCommitError::NoReadyParticipants)?;
        let old_epoch = state
            .participant_epochs
            .get(device_id)
            .copied()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let old_binding = state
            .precise_outputs
            .get(device_id)
            .cloned()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let expected_old_scope = ExecutionLivenessScope {
            stream_id: committed_stream_id,
            generation: committed_generation,
            participant_epoch: old_epoch,
            execution_id: committed_execution_id,
            authority_revision: committed_authority_revision,
        };
        let Some(mut old_liveness) = state
            .zone_audio_hub
            .participant_liveness(device_id)
            .filter(|fact| fact.scope == expected_old_scope)
            .cloned()
        else {
            return Err(Self::fail_precise_revalidation(
                state,
                vec![device_id.to_string()],
                PreciseCommitError::StaleExecution,
            ));
        };

        // A committed binding is retired only by the execution teardown protocol. ClearZoneStream
        // remains reserved for candidate/precommit rollback and is not terminal proof.
        let teardown = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            call!(old_binding.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
                member_only: false,
                session_id: old_binding.scope.session_id(),
                scope: expected_old_scope,
                reply,
            })
        })
        .await;
        let teardown_ack = match teardown {
            Ok(Ok(lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ack)))
                if Self::teardown_ack_matches_scope(&ack, expected_old_scope) =>
            {
                ack
            }
            _ => {
                return Err(Self::fail_precise_revalidation(
                    state,
                    vec![device_id.to_string()],
                    PreciseCommitError::StaleExecution,
                ));
            }
        };
        let Some(boundary_zone_us) = teardown_ack.boundary_zone_us else {
            return Err(Self::fail_precise_revalidation(
                state,
                vec![device_id.to_string()],
                PreciseCommitError::StaleExecution,
            ));
        };
        if !state.zone_audio_hub.update_presentation_boundary(
            expected_old_scope.execution_id,
            expected_old_scope.authority_revision,
            device_id,
            expected_old_scope.participant_epoch,
            boundary_zone_us,
        ) {
            return Err(Self::fail_precise_revalidation(
                state,
                vec![device_id.to_string()],
                PreciseCommitError::StaleExecution,
            ));
        }
        old_liveness.boundary_zone_us = old_liveness.boundary_zone_us.max(boundary_zone_us);
        state.precise_outputs.remove(device_id);

        let new_epoch = old_epoch.checked_add(1).ok_or_else(|| {
            Self::freeze_precise_execution(state);
            PreciseCommitError::StaleExecution
        })?;
        state.participant_epochs.insert(device_id.to_string(), new_epoch);
        let attempt_deadline_ms = Self::monotonic_ms().saturating_add(PRECISE_COMMIT_BUDGET_MS);
        let mut targets =
            Self::precise_prepare_targets(state, &device_manager, &[device_id.to_string()], attempt_deadline_ms)
                .await?;
        let Some((target_id, target_epoch, runtime_binding_identity, _, target_queue_depth_ms, target_device)) =
            targets.pop()
        else {
            return Err(PreciseCommitError::NoReadyParticipants);
        };
        if target_id != device_id || target_epoch != new_epoch || !targets.is_empty() {
            return Err(PreciseCommitError::StaleExecution);
        }
        if let Err(error) = Self::precise_participant_format_admission(device_id, &timeline.transport_metadata) {
            return Err(PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                device_id: device_id.to_string(),
                stage: PreciseCommitStage::Attach,
                admission_reason: Some(error.exclusion_reason()),
                output_route_reason: error.output_route_reason(),
            }]));
        }

        let execution = StreamExecutionTuple::new(timeline.stream_id, timeline.generation, new_epoch);
        let output_scope = Self::precise_output_scope(state, &target_id, &runtime_binding_identity, execution);
        let acquired = tokio::time::timeout(
            Self::remaining_precise_commit_budget(attempt_deadline_ms)
                .ok_or(PreciseCommitError::NoReadyParticipants)?,
            async {
                call!(device_manager.clone(), |reply| {
                    DeviceManagerMessage::AcquirePreciseOutputReservation {
                        output_scope: output_scope.clone(),
                        runtime_binding_identity: runtime_binding_identity.clone(),
                        execution,
                        reply,
                    }
                })
            },
        )
        .await;
        let reservation = match acquired {
            Ok(Ok(Ok(reservation))) => reservation,
            Ok(Ok(Err(reason))) => {
                return Err(PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                    device_id: target_id,
                    stage: PreciseCommitStage::Attach,
                    admission_reason: Some(reason),
                    output_route_reason: None,
                }]));
            }
            _ => {
                let _ = device_manager.cast(DeviceManagerMessage::ReconcilePreciseOutputReservationAttempt {
                    output_scope,
                    runtime_binding_identity,
                    execution,
                    reply: None,
                });
                return Err(PreciseCommitError::NoReadyParticipants);
            }
        };

        let candidate_session_id = reservation.output_scope().session_id();
        let attach = tokio::time::timeout(
            Self::remaining_precise_commit_budget(attempt_deadline_ms)
                .ok_or(PreciseCommitError::NoReadyParticipants)?,
            async {
                if !super::device::is_local_device(&target_id) {
                    target_device
                        .cast(LocalDeviceMessage::SetZoneRef {
                            session_id: SessionId::remote_proxy_ignored(),
                            zone_ref: state.myself.clone(),
                        })
                        .map_err(|_| crate::music_player::types::PreciseAttachError::LeaseExpired)?;
                }
                let transport_role = supply
                    .prepare_role(
                        &target_device,
                        &reservation,
                        &timeline.transport_metadata,
                        None,
                        false,
                        None,
                    )
                    .await?;
                let remaining = Self::remaining_precise_commit_budget(attempt_deadline_ms)
                    .ok_or(crate::music_player::types::PreciseAttachError::LeaseExpired)?;
                target_device
                    .call(
                        |reply| LocalDeviceMessage::AttachZoneStream {
                            session_id: candidate_session_id.clone(),
                            output_scope: reservation.output_scope().clone(),
                            stream_id: timeline.stream_id,
                            generation: timeline.generation,
                            participant_epoch: new_epoch,
                            runtime_binding_identity: runtime_binding_identity.clone(),
                            reservation_manager: device_manager.clone(),
                            output_reservation: reservation.clone(),
                            transport_role,
                            transport_metadata: timeline.transport_metadata.clone(),
                            device_delay,
                            target_queue_depth_ms,
                            reuse_output_from: None,
                            reply,
                        },
                        Some(remaining),
                    )
                    .await
                    .map_err(|_| crate::music_player::types::PreciseAttachError::LeaseExpired)?
                    .success_or(crate::music_player::types::PreciseAttachError::LeaseExpired)?
            },
        )
        .await;
        let (receipt, attach_error) = match attach {
            Ok(Ok(receipt)) => (receipt, None),
            Ok(Err(error)) => (Default::default(), Some(error)),
            _ => (
                Default::default(),
                Some(crate::music_player::types::PreciseAttachError::LeaseExpired),
            ),
        };
        if let Some(error) = attach_error {
            let cleanup_unproven = Self::clear_precise_scope(
                &timeline,
                &[(target_id.clone(), new_epoch, target_device, candidate_session_id)],
            )
            .await;
            Self::release_proven_precise_reservations(
                &device_manager,
                &[(target_id.clone(), reservation)],
                &cleanup_unproven,
            );
            if cleanup_unproven.is_empty() {
                if let Some(cleanup_id) = state.zone_audio_hub.begin_failed_participant_cleanup(
                    target_id.clone(),
                    old_liveness.scope,
                    crate::music_player::types::PreciseParticipantFailure::RouteInvalidated,
                    true,
                ) {
                    let _ = state.zone_audio_hub.resolve_failed_participant_cleanup(
                        cleanup_id,
                        &target_id,
                        None,
                        Some(old_liveness.boundary_zone_us),
                    );
                }
                return Err(PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                    device_id: target_id,
                    stage: PreciseCommitStage::Attach,
                    admission_reason: Some(error.exclusion_reason()),
                    output_route_reason: error.output_route_reason(),
                }]));
            }
            return Err(Self::fail_precise_revalidation(
                state,
                cleanup_unproven,
                PreciseCommitError::StaleExecution,
            ));
        }

        let schedule = tokio::time::timeout(
            Self::remaining_precise_commit_budget(attempt_deadline_ms)
                .ok_or(PreciseCommitError::NoReadyParticipants)?,
            async {
                if !receipt.defers_start()
                    && target_device
                        .cast(LocalDeviceMessage::SetVolume {
                            session_id: candidate_session_id.clone(),
                            volume: state.output_gain(&target_id),
                            execution: Some(execution),
                        })
                        .is_err()
                {
                    return Ok(Err(anyhow::anyhow!("replacement volume delivery failed")));
                }
                call!(target_device.clone(), |reply| LocalDeviceMessage::ScheduleStart {
                    session_id: candidate_session_id.clone(),
                    stream_id: timeline.stream_id,
                    generation: timeline.generation,
                    participant_epoch: new_epoch,
                    execution_id: committed_execution_id,
                    authority_revision: committed_authority_revision,
                    mapping: committed_mapping.clone(),
                    reply,
                })
            },
        )
        .await;
        if !matches!(schedule, Ok(Ok(Ok(())))) {
            let cleanup_unproven = Self::clear_precise_scope(
                &timeline,
                &[(target_id.clone(), new_epoch, target_device, candidate_session_id)],
            )
            .await;
            Self::release_proven_precise_reservations(
                &device_manager,
                &[(target_id.clone(), reservation)],
                &cleanup_unproven,
            );
            let failure = PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                device_id: target_id,
                stage: PreciseCommitStage::ScheduleCommit,
                admission_reason: None,
                output_route_reason: None,
            }]);
            if cleanup_unproven.is_empty() {
                return Err(failure);
            }
            return Err(Self::fail_precise_revalidation(state, cleanup_unproven, failure));
        }

        let liveness_scope = ExecutionLivenessScope {
            stream_id: timeline.stream_id,
            generation: timeline.generation,
            participant_epoch: new_epoch,
            execution_id: committed_execution_id,
            authority_revision: committed_authority_revision,
        };
        let latency_limit = state.output_latency_limit();
        let renewed = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            call!(target_device.clone(), |reply| {
                LocalDeviceMessage::RenewExecutionLiveness {
                    session_id: candidate_session_id.clone(),
                    scope: liveness_scope,
                    output_budget: Some(lianyin_share::structs::request::OutputPlaybackBudget::Hold),
                    reply,
                }
            })
        })
        .await;
        let ack = match renewed {
            Ok(Ok(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)))
                if ack.stream_id == liveness_scope.stream_id
                    && ack.generation == liveness_scope.generation
                    && ack.participant_epoch == liveness_scope.participant_epoch
                    && ack.execution_id == liveness_scope.execution_id
                    && ack.authority_revision == liveness_scope.authority_revision
                    && (latency_limit.is_none() || ack.latency.is_some_and(|feedback| feedback.muted)) =>
            {
                ack
            }
            _ => {
                let cleanup_unproven = Self::clear_precise_scope(
                    &timeline,
                    &[(target_id.clone(), new_epoch, target_device, candidate_session_id)],
                )
                .await;
                Self::release_proven_precise_reservations(
                    &device_manager,
                    &[(target_id, reservation)],
                    &cleanup_unproven,
                );
                if cleanup_unproven.is_empty() {
                    return Err(PreciseCommitError::StaleExecution);
                }
                return Err(Self::fail_precise_revalidation(
                    state,
                    cleanup_unproven,
                    PreciseCommitError::StaleExecution,
                ));
            }
        };
        let accepted_at = state.zone_audio_hub.lifecycle_clock().now();
        let replaced = state.zone_audio_hub.replace_participant_liveness_ack(
            device_id.to_string(),
            old_liveness.scope,
            ack.clone(),
            accepted_at,
        );
        if !replaced {
            let cleanup_unproven = Self::clear_precise_scope(
                &timeline,
                &[(target_id.clone(), new_epoch, target_device, candidate_session_id)],
            )
            .await;
            Self::release_proven_precise_reservations(
                &device_manager,
                &[(target_id.clone(), reservation)],
                &cleanup_unproven,
            );
            if cleanup_unproven.is_empty() {
                if state
                    .zone_audio_hub
                    .fence_replacement_after_proven_cleanup(target_id.clone(), &ack)
                {
                    Self::preserve_proven_fenced_delay_participant(state, &target_id);
                }
                return Err(PreciseCommitError::StaleExecution);
            }
            return Err(Self::fail_precise_revalidation(
                state,
                cleanup_unproven,
                PreciseCommitError::StaleExecution,
            ));
        }
        let mut binding = PreciseOutputBinding {
            observation: None,
            device_format: receipt.device_format.clone(),
            facts: receipt.facts.clone(),
            defers_start: receipt.defers_start(),
            actor: target_device.clone(),
            scope: reservation.output_scope().clone(),
            execution: reservation.execution(),
        };
        if let Some(track) = state.current_track.as_ref() {
            supply.record_binding(
                &mut binding,
                committed_execution_id,
                track.id,
                &timeline.transport_metadata,
                &committed_mapping,
            );
        }
        state.precise_outputs.insert(device_id.to_string(), binding);
        state.active_devices.insert(device_id.to_string(), target_device);
        Self::release_output_start(
            state,
            &state.precise_outputs[device_id],
            &receipt,
            liveness_scope,
            &committed_mapping,
        );
        Self::renew_committed_precise_execution_liveness(state, committed_execution_id, committed_authority_revision);
        Ok(())
    }

    pub(super) fn precise_participant_format_admission(
        device_id: &str,
        transport_metadata: &TransportProfileMetadata,
    ) -> Result<(), crate::music_player::types::PreciseAttachError> {
        let remote = crate::music_player::actors::device_manager::parse_remote_device_id(device_id).is_some();
        crate::music_player::types::admitted_transport_format(transport_metadata, remote)
            .map(drop)
            .ok_or(crate::music_player::types::PreciseAttachError::CapabilityMismatch)
    }

    fn teardown_ack_matches_scope(
        ack: &lianyin_share::structs::request::PreciseTeardownAck,
        scope: ExecutionLivenessScope,
    ) -> bool {
        ack.stream_id == scope.stream_id
            && ack.generation == scope.generation
            && ack.participant_epoch == scope.participant_epoch
            && ack.execution_id == scope.execution_id
            && ack.authority_revision == scope.authority_revision
            && ack.ingress_closed
            && ack.feeder_stopped
            && ack.callback_stopped
            && ack.stream_released
            && ack.output_slot_released
    }

    fn precise_output_scope(
        state: &ZoneState,
        device_id: &DeviceId,
        runtime_binding_identity: &RuntimeBindingIdentity,
        execution: StreamExecutionTuple,
    ) -> RendererOutputScope {
        Self::precise_output_scope_for(
            &state.zone_id,
            state.zone_lifetime_id,
            device_id,
            runtime_binding_identity,
            execution,
        )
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

    pub(super) fn start_precise_liveness_loop(
        state: &mut ZoneState,
        execution_id: uuid::Uuid,
        authority_revision: u64,
    ) {
        let zone = state.myself.clone();
        let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
        let limit = state.output_latency_limit();
        let interval = crate::music_player::zone_audio::latency::observation_period(limit);
        let participants = state
            .zone_audio_hub
            .committed_execution()
            .map_or(&[][..], |execution| execution.participants.as_slice());
        state
            .audio_inputs
            .latency
            .bind(execution_id, participants, limit, |id| {
                state.precise_outputs.get(id).map(|binding| binding.scope.attempt_id)
            });
        Self::sync_producer_latency(state);
        state.zone_audio_hub.replace_liveness_handle(tokio::spawn(async move {
            loop {
                let deadline = lifecycle_clock.now().saturating_add(interval);
                lifecycle_clock.wait_until(deadline).await;
                if zone
                    .cast(crate::music_player::types::ZoneMessage::RenewPreciseExecutionLiveness {
                        execution_id,
                        authority_revision,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    pub(super) fn renew_committed_precise_execution_liveness(
        state: &mut ZoneState,
        execution_id: uuid::Uuid,
        authority_revision: u64,
    ) {
        let Some(committed) = state.zone_audio_hub.committed_execution() else {
            return;
        };
        if committed.execution_id != execution_id || committed.authority_revision != authority_revision {
            return;
        }
        let committed_stream_id = committed.stream_id;
        let committed_generation = committed.generation;
        let committed_participants = committed.participants.clone();
        let limit = state.output_latency_limit();
        let period_changed = state
            .audio_inputs
            .latency
            .bind(execution_id, &committed_participants, limit, |id| {
                state.precise_outputs.get(id).map(|binding| binding.scope.attempt_id)
            });
        if period_changed {
            Self::start_precise_liveness_loop(state, execution_id, authority_revision);
        }
        Self::sync_producer_latency(state);
        for device_id in &committed_participants {
            if state.zone_audio_hub.participant_is_fenced(device_id) {
                continue;
            }
            if state
                .zone_audio_hub
                .renewal_recovery_deadline(device_id)
                .is_some_and(|deadline| state.zone_audio_hub.lifecycle_clock().now() >= deadline)
            {
                Self::defer_unconfirmed_playing_renewal(state, execution_id, authority_revision, device_id);
                continue;
            }
            let Some(binding) = state.precise_outputs.get(device_id) else {
                continue;
            };
            let device = binding.actor.clone();
            let output_facts = binding.facts.clone();
            // Eligibility is a projection for future admission. The acquired
            // output continues to own this execution even if that projection
            // disappears or advances to another participant epoch.
            let participant_epoch = binding.execution.participant_epoch;
            let session_id = binding.scope.session_id();
            if !state.zone_audio_hub.begin_renew(device_id) {
                continue;
            }
            let request_id = state
                .zone_audio_hub
                .renew_request_id(device_id)
                .expect("begin_renew installed this request identity in the same owner turn");
            let device_id = device_id.clone();
            let output_budget = state.audio_inputs.latency.budget_request(&device_id);
            let scope = ExecutionLivenessScope {
                stream_id: committed_stream_id,
                generation: committed_generation,
                participant_epoch,
                execution_id,
                authority_revision,
            };
            let zone = state.myself.clone();
            let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
            let timeout_zone = zone.clone();
            let timeout_device_id = device_id.clone();
            tokio::spawn(async move {
                let deadline = lifecycle_clock
                    .now()
                    .saturating_add(std::time::Duration::from_millis(500));
                lifecycle_clock.wait_until(deadline).await;
                let _ = timeout_zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                    request_id,
                    execution_id,
                    authority_revision,
                    device_id: timeout_device_id,
                });
            });
            tokio::spawn(async move {
                let terminal = || output_facts.as_ref().and_then(|facts| facts.termination(scope));
                let response = if let Some(fact) = terminal() {
                    Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(fact))
                } else {
                    match call!(device, |reply| LocalDeviceMessage::RenewExecutionLiveness {
                        session_id,
                        scope,
                        output_budget,
                        reply,
                    }) {
                        Ok(response) => Some(response),
                        // A failed send proves the handler never observed the renew;
                        // the prior accepted fact therefore remains conservative.
                        Err(ractor::RactorErr::Messaging(ractor::MessagingErr::SendErr(_))) => Some(terminal().map_or(
                            lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Rejected,
                            lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated,
                        )),
                        // A closed reply channel does not prove whether the handler
                        // accepted before terminating/dropping the reply.
                        Err(_) => None,
                    }
                };
                let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewed {
                    request_id,
                    execution_id,
                    authority_revision,
                    device_id,
                    response,
                });
            });
        }
    }

    /// Keep an unconfirmed playing member until its fixed recovery budget ends.
    /// Teardown and isolated-member resource accounting retain their own policy.
    fn defer_unconfirmed_playing_renewal(
        state: &mut ZoneState,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: &DeviceId,
    ) -> bool {
        if state.playback_state != PlaybackState::Playing
            || state.zone_audio_hub.teardown_transaction().is_some()
            || state.zone_audio_hub.participant_is_fenced(device_id)
            || state
                .zone_audio_hub
                .pending_failed_participant_cleanup_id(device_id)
                .is_some()
        {
            return false;
        }
        let Some(deadline) = state.zone_audio_hub.begin_renewal_recovery(device_id) else {
            return false;
        };
        let Some(request_id) = state.zone_audio_hub.renew_request_id(device_id) else {
            return false;
        };
        state.zone_audio_hub.mark_renew_unproven(device_id.clone());
        let clock = state.zone_audio_hub.lifecycle_clock();
        if clock.now() >= deadline {
            // Exhausting the controller budget is not a remote release proof.
            // Retain ambiguity for the original cleanup owner and fence late ACKs
            // by ending this request before reporting the participant failure.
            state.zone_audio_hub.finish_renew(device_id);
            Self::report_precise_participant_failure(
                state,
                device_id,
                crate::music_player::types::PreciseParticipantFailure::TransportDisconnected,
            );
        } else {
            let zone = state.myself.clone();
            let device_id = device_id.clone();
            tokio::spawn(async move {
                clock.wait_until(deadline).await;
                let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                    request_id,
                    execution_id,
                    authority_revision,
                    device_id,
                });
            });
        }
        true
    }

    pub(super) fn finish_precise_execution_liveness_renewal(
        state: &mut ZoneState,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
        response: Option<lianyin_share::structs::request::RenewZoneExecutionLivenessResponse>,
    ) {
        let Some(request_id) = state.zone_audio_hub.renew_request_id(&device_id) else {
            return;
        };
        let Some(committed) = state.zone_audio_hub.owned_execution() else {
            return;
        };
        if committed.execution_id != execution_id || committed.authority_revision != authority_revision {
            return;
        }
        if let Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)) = &response
            && !state.zone_audio_hub.liveness_ack_matches_current_scope(&device_id, ack)
        {
            // Wrong-scope completion cannot settle or mutate the current operation.
            // Its deterministic timeout remains the only admissible settlement.
            return;
        }
        if let Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(fact)) =
            &response
            && !state
                .zone_audio_hub
                .execution_scope_matches_current(&device_id, ExecutionLivenessScope::from(fact))
        {
            return;
        }
        if !matches!(
            response,
            Some(
                lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Rejected
                    | lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(_)
            )
        ) && state
            .zone_audio_hub
            .renewal_recovery_deadline(&device_id)
            .is_some_and(|deadline| state.zone_audio_hub.lifecycle_clock().now() >= deadline)
            && Self::defer_unconfirmed_playing_renewal(state, execution_id, authority_revision, &device_id)
        {
            return;
        }
        if !state.zone_audio_hub.finish_renew(&device_id) {
            return;
        }
        match response {
            Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)) => {
                use crate::music_player::zone_audio_hub::PreciseLivenessAckError;

                let accepted_at = state.zone_audio_hub.lifecycle_clock().now();
                let feedback = ack.latency;
                match state
                    .zone_audio_hub
                    .record_liveness_sample(device_id.clone(), ack, accepted_at)
                {
                    Ok(()) => {
                        let timeline = state.audio_inputs.timeline.as_ref();
                        state.audio_inputs.latency.acknowledge(
                            &device_id,
                            feedback,
                            crate::music_player::sync::monotonic_clock::monotonic_usec(),
                            |media_us| timeline?.lock().ok()?.earliest_source_us(media_us),
                        );
                        Self::sync_producer_latency(state);
                        state.zone_audio_hub.clear_renew_unproven(&device_id);
                    }
                    Err(PreciseLivenessAckError::InvalidFileEnd) => {
                        state.zone_audio_hub.clear_renew_unproven(&device_id);
                        Self::report_precise_participant_failure(
                            state,
                            &device_id,
                            crate::music_player::types::PreciseParticipantFailure::TransportMalformed,
                        );
                    }
                    Err(PreciseLivenessAckError::Stale) => {}
                }
            }
            Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(fact)) => {
                state.zone_audio_hub.clear_renew_unproven(&device_id);
                Self::report_precise_participant_failure(state, &device_id, fact.failure.into());
            }
            Some(lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Rejected) => {
                // The same in-flight request has now explicitly failed to renew.
                // Its earlier timeout must not poison the prior accepted lease.
                state.zone_audio_hub.clear_renew_unproven(&device_id);
                Self::report_precise_participant_failure(
                    state,
                    &device_id,
                    crate::music_player::types::PreciseParticipantFailure::LeaseLost,
                );
            }
            None => {
                let deferred =
                    Self::defer_unconfirmed_playing_renewal(state, execution_id, authority_revision, &device_id);
                state.zone_audio_hub.mark_renew_unproven(device_id.clone());
                let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
                let expires_at = state.zone_audio_hub.extend_ambiguous_renewal_liveness(
                    &device_id,
                    execution_id,
                    authority_revision,
                    lifecycle_clock.now(),
                );
                if deferred {
                    return;
                }
                Self::report_precise_participant_failure(
                    state,
                    &device_id,
                    crate::music_player::types::PreciseParticipantFailure::TransportDisconnected,
                );
                if let Some(expires_at) = expires_at {
                    let zone = state.myself.clone();
                    let timeout_device_id = device_id.clone();
                    tokio::spawn(async move {
                        lifecycle_clock.wait_until(expires_at).await;
                        let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                            request_id,
                            execution_id,
                            authority_revision,
                            device_id: timeout_device_id,
                        });
                    });
                }
            }
        }
        Self::settle_teardown_renewal(state, device_id, false);
    }

    pub(super) fn mark_precise_execution_liveness_renew_timeout(
        state: &mut ZoneState,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
    ) {
        let Some(request_id) = state.zone_audio_hub.renew_request_id(&device_id) else {
            return;
        };
        if !state.zone_audio_hub.owned_execution().is_some_and(|execution| {
            execution.execution_id == execution_id && execution.authority_revision == authority_revision
        }) {
            return;
        }
        if (state.zone_audio_hub.renew_is_in_flight(&device_id) || state.zone_audio_hub.renew_is_unproven(&device_id))
            && Self::defer_unconfirmed_playing_renewal(state, execution_id, authority_revision, &device_id)
        {
            return;
        }
        if state.zone_audio_hub.renew_is_in_flight(&device_id) {
            if state.zone_audio_hub.renew_is_unproven(&device_id) {
                if state.zone_audio_hub.finish_renew(&device_id) {
                    state.zone_audio_hub.discard_participant_liveness(&device_id);
                    Self::settle_teardown_renewal(state, device_id, true);
                }
                return;
            }
            state.zone_audio_hub.mark_renew_unproven(device_id.clone());
            Self::report_precise_participant_failure(
                state,
                &device_id,
                crate::music_player::types::PreciseParticipantFailure::TransportDisconnected,
            );
            let zone = state.myself.clone();
            let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
            let deadline = lifecycle_clock.now().saturating_add(std::time::Duration::from_millis(
                crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
            ));
            tokio::spawn(async move {
                lifecycle_clock.wait_until(deadline).await;
                let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                    request_id,
                    execution_id,
                    authority_revision,
                    device_id,
                });
            });
            return;
        }
        if state.zone_audio_hub.renew_is_unproven(&device_id) {
            if state
                .zone_audio_hub
                .participant_liveness(&device_id)
                .is_some_and(|fact| state.zone_audio_hub.lifecycle_clock().now() < fact.expires_at)
            {
                return;
            }
            let teardown_id = state.zone_audio_hub.teardown_transaction().and_then(|transaction| {
                (transaction.execution.execution_id == execution_id
                    && transaction.execution.authority_revision == authority_revision
                    && transaction.pending_participants.contains(&device_id)
                    && !transaction.settling_renewals.contains(&device_id)
                    && !transaction.deferred_resolutions.contains_key(&device_id))
                .then_some(transaction.teardown_id)
            });
            if let Some(teardown_id) = teardown_id {
                state.zone_audio_hub.discard_participant_liveness(&device_id);
                let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id,
                    device_id,
                    ack: None,
                    conservative_boundary_zone_us: None,
                });
            }
        }
    }

    fn settle_teardown_renewal(state: &mut ZoneState, device_id: DeviceId, force_unproven_resolution: bool) {
        if let Some(cleanup_id) = state.zone_audio_hub.pending_failed_participant_cleanup_id(&device_id) {
            if let Some(ack) = state.zone_audio_hub.take_failed_participant_deferred_ack(&device_id) {
                let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id: cleanup_id,
                    device_id: device_id.clone(),
                    ack: Some(ack),
                    conservative_boundary_zone_us: None,
                });
            } else if force_unproven_resolution || state.zone_audio_hub.renew_is_unproven(&device_id) {
                let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id: cleanup_id,
                    device_id: device_id.clone(),
                    ack: None,
                    conservative_boundary_zone_us: None,
                });
            }
            Self::schedule_failed_participant_expiry(state, cleanup_id, device_id);
            return;
        }
        let (teardown_id, deferred, ambiguous) = {
            let ambiguous = state.zone_audio_hub.renew_is_unproven(&device_id);
            let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() else {
                return;
            };
            if !transaction.settling_renewals.remove(&device_id) {
                return;
            }
            (
                transaction.teardown_id,
                transaction.deferred_resolutions.remove(&device_id),
                ambiguous,
            )
        };
        let _ = state.myself.cast(ZoneMessage::DrivePreciseTeardown { teardown_id });
        let had_deferred = if let Some((ack, conservative_boundary_zone_us)) = deferred {
            let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                teardown_id,
                device_id: device_id.clone(),
                ack,
                conservative_boundary_zone_us,
            });
            true
        } else {
            false
        };
        if ambiguous {
            // The exact teardown request remains authoritative if it eventually
            // proves release. Without such a proof, its None result resolves the
            // participant as TeardownUnproven; ordinary renew timeout is not proof.
            if force_unproven_resolution && !had_deferred {
                let _ = state.myself.cast(ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id,
                    device_id,
                    ack: None,
                    conservative_boundary_zone_us: None,
                });
            }
            return;
        }
        if let Some(fact) = state.zone_audio_hub.participant_liveness(&device_id).cloned() {
            let zone = state.myself.clone();
            let clock = state.zone_audio_hub.lifecycle_clock();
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
    }

    fn report_precise_participant_failure(
        state: &ZoneState,
        device_id: &str,
        failure: crate::music_player::types::PreciseParticipantFailure,
    ) {
        let Some(execution) = state.zone_audio_hub.committed_execution() else {
            return;
        };
        let Some(fact) = state.zone_audio_hub.participant_liveness(device_id) else {
            return;
        };
        let _ = state.myself.cast(ZoneMessage::PreciseExecutionEvent(
            crate::music_player::types::PreciseExecutionEvent::ParticipantFailed {
                execution_id: execution.execution_id,
                authority_revision: execution.authority_revision,
                device_id: device_id.to_string(),
                participant_epoch: fact.scope.participant_epoch,
                failure,
            },
        ));
    }

    async fn precise_prepare_targets(
        state: &ZoneState,
        device_manager: &ActorRef<DeviceManagerMessage>,
        device_ids: &[DeviceId],
        attempt_deadline_ms: u64,
    ) -> Result<
        Vec<(
            DeviceId,
            u64,
            RuntimeBindingIdentity,
            PreciseDeviceDelayUs,
            i64,
            ActorRef<LocalDeviceMessage>,
        )>,
        PreciseCommitError,
    > {
        let remaining = Self::remaining_precise_commit_budget(attempt_deadline_ms)
            .ok_or(PreciseCommitError::NoReadyParticipants)?;
        let eligibility = tokio::time::timeout(remaining, async {
            call!(device_manager, |reply| DeviceManagerMessage::GetDeviceEligibility {
                zone_id: state.zone_id.clone(),
                device_ids: device_ids.to_vec(),

                reply,
            })
        })
        .await
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
        let requested: std::collections::HashSet<_> = device_ids.iter().cloned().collect();
        let returned: std::collections::HashSet<_> = eligibility.iter().map(|r| r.device_id.clone()).collect();
        if requested != returned || eligibility.len() != returned.len() {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        let admitted_ids = eligibility
            .iter()
            .filter(|result| result.eligible)
            .map(|result| result.device_id.clone())
            .collect::<Vec<_>>();
        let remote_delays = Self::remote_device_delays(device_manager, &admitted_ids, attempt_deadline_ms).await?;
        let mut targets = Vec::new();
        for result in eligibility {
            if !result.eligible {
                continue;
            }
            let Some(identity) = result.runtime_binding_identity else {
                return Err(PreciseCommitError::NoReadyParticipants);
            };
            let Some(epoch) = state.participant_epochs.get(&result.device_id).copied() else {
                return Err(PreciseCommitError::NoReadyParticipants);
            };
            let remaining = Self::remaining_precise_commit_budget(attempt_deadline_ms)
                .ok_or(PreciseCommitError::NoReadyParticipants)?;
            let actor = tokio::time::timeout(remaining, async {
                call!(device_manager, |reply| DeviceManagerMessage::GetLocalDevice {
                    device_id: result.device_id.clone(),
                    reply,
                })
            })
            .await
            .map_err(|_| PreciseCommitError::NoReadyParticipants)?
            .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
            let Some(actor) = actor else {
                return Err(PreciseCommitError::NoReadyParticipants);
            };
            targets.push((
                result.device_id.clone(),
                epoch,
                identity,
                if result.device_id.starts_with("remote:") {
                    *remote_delays
                        .get(&result.device_id)
                        .ok_or(PreciseCommitError::NoReadyParticipants)?
                } else {
                    Self::carried_device_delay(&result.device_id)?
                },
                Self::carried_target_queue_depth_ms(state, &result.device_id),
                actor,
            ));
        }
        Ok(targets)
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

    /// Attach keeps caller ownership until the participant replies success. For every
    /// failed, timed-out, or actor-failed call, release only after exact-scope Clear
    /// proves that a possibly late Attach can no longer own the output.
    fn release_proven_precise_reservations(
        device_manager: &ActorRef<DeviceManagerMessage>,
        reservations: &[(DeviceId, PreciseOutputReservation)],
        cleanup_unproven: &[DeviceId],
    ) {
        for (device_id, reservation) in reservations {
            if cleanup_unproven.contains(device_id) {
                continue;
            }
            let _ = device_manager.cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                reservation: reservation.clone(),
                reply: None,
            });
        }
    }

    fn fail_precise_revalidation(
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
