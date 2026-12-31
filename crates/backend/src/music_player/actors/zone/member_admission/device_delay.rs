//! Apply saved timing to one member without disturbing the other outputs.
use super::*;
use crate::music_player::actors::zone::precise_admission::cleanup::PreciseAdmissionCleanup;
use crate::music_player::types::{PreciseDeviceDelayUs, PreciseOutputFinalization};
use lianyin_share::structs::request::TeardownZoneExecutionResponse;

impl Zone {
    pub(in crate::music_player::actors::zone) async fn apply_device_delay(
        state: &mut ZoneState,
        device_id: DeviceId,
        delay_ms: f32,
    ) {
        tracing::debug!(zone = %state.name, device_id, delay_ms, "SetDeviceDelay");
        // A draining source cannot replace its tail. The saved value applies on the next admission.
        if state.ready_precise_operation.is_some() || !Self::precise_member_execution_available(state) {
            return;
        }
        let requested = PreciseDeviceDelayUs::from_config_ms(delay_ms);
        if let Ok(delay) = &requested
            && Self::bound_device_delay(state, &device_id) == Some(*delay)
        {
            return;
        }
        if let Some(pending) = state.precise_member_admissions.get_mut(&device_id) {
            pending.supersede(&mut state.precise_cleanup_reassessment);
            return;
        }
        if !Self::participating_outputs(state).any(|p| p == &device_id) {
            return;
        }
        let Some(track_id) = state.current_track.as_ref().map(|track| track.id) else {
            return;
        };
        match requested {
            Ok(delay) => {
                let Err(error) = Self::replace_member_delay(state, &device_id, track_id, delay).await else {
                    return;
                };
                tracing::warn!(zone = %state.name, %device_id, ?error, "Precise participant delay replacement failed");
                if matches!(error, PreciseCommitError::CleanupUnproven(_)) {
                    state.playback_state = PlaybackState::Error;
                    state.sync_state = ZoneSyncState::Frozen;
                } else if let Some(proof) = state.zone_audio_hub.proven_fenced_participants().get(&device_id) {
                    let scope = proof.scope;
                    Self::retire_participant_projection(state, &device_id);
                    if !Self::retire_failed_precise_execution(state, scope) {
                        state.sync_state = ZoneSyncState::Degraded;
                        Self::settle_precise_track_end(state, None).await;
                    }
                }
            }
            Err(_) => {
                Self::freeze_precise_execution(state);
                state.playback_state = PlaybackState::Error;
            }
        }
        Self::emit_player_state_snapshot(state, None).await;
        Self::emit_zone_sync_snapshot(state).await;
    }

    fn bound_device_delay(state: &ZoneState, id: &DeviceId) -> Option<PreciseDeviceDelayUs> {
        state
            .precise_member_admissions
            .get(id)
            .map(|pending| &pending.binding)
            .or_else(|| state.precise_outputs.get(id))?
            .device_delay
    }

    async fn replace_member_delay(
        state: &mut ZoneState,
        id: &DeviceId,
        track_id: uuid::Uuid,
        device_delay: PreciseDeviceDelayUs,
    ) -> Result<(), PreciseCommitError> {
        let committed = state
            .zone_audio_hub
            .committed_execution()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let mapping = committed.mapping.clone();
        let old_binding = state
            .precise_outputs
            .get(id)
            .cloned()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let expected_old_scope = ExecutionLivenessScope {
            stream_id: committed.stream_id,
            generation: committed.generation,
            participant_epoch: *state
                .participant_epochs
                .get(id)
                .ok_or(PreciseCommitError::StaleExecution)?,
            execution_id: committed.execution_id,
            authority_revision: committed.authority_revision,
        };
        let Some(last_boundary) = state
            .zone_audio_hub
            .participant_liveness(id)
            .filter(|fact| fact.scope == expected_old_scope)
            .map(|fact| fact.boundary_zone_us)
        else {
            return Err(Self::fail_precise_revalidation(
                state,
                vec![id.clone()],
                PreciseCommitError::StaleExecution,
            ));
        };
        let scope = ExecutionLivenessScope {
            participant_epoch: state
                .zone_audio_hub
                .allocate_member_admission_epoch(expected_old_scope.participant_epoch)?,
            ..expected_old_scope
        };
        let context = PreciseOutputContext::for_member(state, id, scope, &mapping, Some(device_delay))?;

        let previous_boundary =
            Self::release_for_delay_change(state, id, &old_binding, expected_old_scope, last_boundary).await?;

        // Keep the candidate in one owner through scheduling and lease commit.
        // Every failure after reservation must settle that same output.
        let mut outputs = context.reserve_delay_change().await?;
        outputs.context.initial_gains.insert(id.clone(), state.output_gain(id));
        let scheduled = match outputs.prepare_member().await {
            Ok(()) => outputs.schedule_member(scope, &mapping).await,
            Err(error) => Err(error),
        };
        let failure = match scheduled {
            Ok((mut ack, received_at)) => {
                ack.boundary_zone_us = previous_boundary.max(ack.boundary_zone_us);
                if state.zone_audio_hub.commit_member_admission(
                    id.clone(),
                    scope,
                    track_id,
                    &mapping,
                    Some(expected_old_scope),
                    ack,
                    received_at,
                ) {
                    state
                        .active_devices
                        .insert(id.clone(), outputs.targets[0].actor.clone());
                    Self::publish_member_output(state, outputs, scope, track_id, &mapping);
                    return Ok(());
                }
                PreciseCommitError::StaleExecution
            }
            Err(error) => error,
        };
        outputs.clear_all().await;
        for binding in outputs.retired_sessions.drain(..) {
            Self::recover_unusable_precise_session(state, &binding);
        }
        if !outputs.is_empty() {
            let unproven = outputs.pending_ids();
            state
                .precise_admission_cleanup
                .push(PreciseAdmissionCleanup::Retained(outputs));
            return Err(Self::fail_precise_revalidation(state, unproven, failure));
        }
        Err(failure)
    }

    async fn release_for_delay_change(
        state: &mut ZoneState,
        id: &DeviceId,
        old_binding: &state::PreciseOutputBinding,
        expected_old_scope: ExecutionLivenessScope,
        last_boundary: i64,
    ) -> Result<i64, PreciseCommitError> {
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
            Ok(Ok(TeardownZoneExecutionResponse::Released(ack)))
                if expected_old_scope.matches_teardown_ack(&ack) && ack.confirms_full_release() =>
            {
                ack
            }
            _ => {
                return Err(Self::fail_precise_revalidation(
                    state,
                    vec![id.clone()],
                    PreciseCommitError::StaleExecution,
                ));
            }
        };
        // Record the real release once, before any fallible replacement work.
        // Old renewals no longer own a lease, even if the new reservation fails.
        let previous_boundary = teardown_ack
            .boundary_zone_us
            .unwrap_or(last_boundary)
            .max(last_boundary);
        if !state.zone_audio_hub.resolve_output_termination(
            id,
            Some(expected_old_scope),
            Some(PreciseOutputFinalization {
                scope: expected_old_scope,
                boundary_zone_us: Some(previous_boundary),
                rendered_media: teardown_ack.rendered_media,
                failure: None,
            }),
        ) {
            return Err(Self::fail_precise_revalidation(
                state,
                vec![id.clone()],
                PreciseCommitError::StaleExecution,
            ));
        }
        state.precise_outputs.remove(id);

        Ok(previous_boundary)
    }
}
