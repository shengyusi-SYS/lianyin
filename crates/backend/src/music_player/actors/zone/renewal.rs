//! Zone renewal scheduling and resulting playback decisions.
//! The hub owns each output's lease and media progress, including during retirement.
use super::*;
use crate::music_player::{
    sync::lifecycle_clock::{PreciseLifecycleClock, PreciseLifecycleInstant},
    types::{ExecutionLivenessGrant, ExecutionRenewalRequest},
    zone_audio_hub::PreciseLivenessAckError,
};
use lianyin_share::structs::request::RenewZoneExecutionLivenessResponse as RenewalResponse;
use std::time::Duration;
use uuid::Uuid;

impl ExecutionRenewalRequest {
    fn is_current(&self, hub: &ZoneAudioHub) -> bool {
        hub.renewals.request_id(&self.device_id) == Some(self.request_id)
            && hub.owned_execution().is_some_and(|execution| {
                execution.execution_id == self.execution_id && execution.authority_revision == self.authority_revision
            })
    }

    fn wake_at(
        &self,
        zone: &ActorRef<ZoneMessage>,
        clock: Arc<dyn PreciseLifecycleClock>,
        deadline: PreciseLifecycleInstant,
    ) {
        let request = self.clone();
        let zone = zone.clone();
        tokio::spawn(async move {
            clock.wait_until(deadline).await;
            let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewTimedOut(request));
        });
    }

    pub(super) fn await_late_reply(&self, zone: &ActorRef<ZoneMessage>, clock: Arc<dyn PreciseLifecycleClock>) {
        let deadline = clock
            .now()
            .saturating_add(Duration::from_millis(ExecutionLivenessGrant::TTL_MS));
        self.wake_at(zone, clock, deadline);
    }
}

impl Zone {
    pub(super) fn start_precise_liveness_loop(state: &mut ZoneState, execution_id: Uuid, authority_revision: u64) {
        Self::bind_renewal_outputs(state, execution_id);
        Self::schedule_renewals(state, execution_id, authority_revision);
    }

    fn bind_renewal_outputs(state: &mut ZoneState, execution_id: Uuid) -> bool {
        let limit = state.output_latency_limit();
        let participants = state
            .zone_audio_hub
            .committed_execution()
            .map_or(&[][..], |execution| execution.participants.as_slice());
        let period_changed = state
            .audio_inputs
            .latency
            .bind(execution_id, participants, limit, |id| {
                state.precise_outputs.get(id).map(|binding| binding.scope.attempt_id)
            });
        Self::sync_producer_latency(state);
        period_changed
    }

    fn schedule_renewals(state: &mut ZoneState, execution_id: Uuid, authority_revision: u64) {
        let zone = state.myself.clone();
        let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
        let interval = crate::music_player::zone_audio::latency::observation_period(state.output_latency_limit());
        state.zone_audio_hub.replace_liveness_handle(tokio::spawn(async move {
            loop {
                let deadline = lifecycle_clock.now().saturating_add(interval);
                lifecycle_clock.wait_until(deadline).await;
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
        }));
    }

    pub(super) fn renew_committed_precise_execution_liveness(
        state: &mut ZoneState,
        execution_id: Uuid,
        authority_revision: u64,
    ) {
        let Some(committed) = state.zone_audio_hub.committed_execution() else {
            return;
        };
        if committed.execution_id != execution_id || committed.authority_revision != authority_revision {
            return;
        }
        if Self::bind_renewal_outputs(state, execution_id) {
            Self::schedule_renewals(state, execution_id, authority_revision);
        }
        Self::send_precise_renewals(state);
    }

    pub(super) fn send_precise_renewals(state: &mut ZoneState) {
        let Some(committed) = state.zone_audio_hub.committed_execution() else {
            return;
        };
        let execution_id = committed.execution_id;
        let authority_revision = committed.authority_revision;
        let committed_stream_id = committed.stream_id;
        let committed_generation = committed.generation;
        let committed_participants = committed.participants.clone();
        for device_id in &committed_participants {
            let request = |request_id| ExecutionRenewalRequest {
                request_id,
                execution_id,
                authority_revision,
                device_id: device_id.clone(),
            };
            if state.zone_audio_hub.participant_is_fenced(device_id) {
                continue;
            }
            if state
                .zone_audio_hub
                .renewals
                .recovery_deadline(device_id)
                .is_some_and(|deadline| state.zone_audio_hub.lifecycle_clock().now() >= deadline)
            {
                if let Some(id) = state.zone_audio_hub.renewals.request_id(device_id) {
                    Self::defer_unconfirmed_playing_renewal(state, &request(id));
                }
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
            let Some(request_id) = state.zone_audio_hub.renewals.begin(device_id) else {
                continue;
            };
            let request = request(request_id);
            let output_budget = state.audio_inputs.latency.budget_request(device_id);
            let scope = ExecutionLivenessScope {
                stream_id: committed_stream_id,
                generation: committed_generation,
                participant_epoch,
                execution_id,
                authority_revision,
            };
            let zone = state.myself.clone();
            let lifecycle_clock = state.zone_audio_hub.lifecycle_clock();
            let deadline = lifecycle_clock.now().saturating_add(Duration::from_millis(500));
            request.wake_at(&zone, lifecycle_clock, deadline);
            tokio::spawn(async move {
                let terminal = || output_facts.as_ref().and_then(|facts| facts.termination(scope));
                let response = if let Some(fact) = terminal() {
                    Some(RenewalResponse::OutputTerminated(fact))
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
                        Err(ractor::RactorErr::Messaging(ractor::MessagingErr::SendErr(_))) => {
                            Some(terminal().map_or(RenewalResponse::Rejected, RenewalResponse::OutputTerminated))
                        }
                        // A closed reply channel does not prove whether the handler
                        // accepted before terminating/dropping the reply.
                        Err(_) => None,
                    }
                };
                let _ = zone.cast(ZoneMessage::PreciseExecutionLivenessRenewed { request, response });
            });
        }
    }

    /// Playing members share a fixed recovery deadline. Cleanup still needs proof of release.
    fn defer_unconfirmed_playing_renewal(state: &mut ZoneState, request: &ExecutionRenewalRequest) -> bool {
        let device_id = &request.device_id;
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
        state.zone_audio_hub.renewals.mark_unproven(device_id);
        let clock = state.zone_audio_hub.lifecycle_clock();
        if clock.now() >= deadline {
            // Exhausting the controller budget is not a remote release proof.
            // Retain ambiguity for the original cleanup owner and fence late ACKs
            // by ending this request before reporting the participant failure.
            state.zone_audio_hub.renewals.finish(device_id);
            Self::report_precise_participant_failure(
                state,
                device_id,
                PreciseParticipantFailure::TransportDisconnected,
            );
        } else {
            request.wake_at(&state.myself, clock, deadline);
        }
        true
    }

    pub(super) async fn handle_renewal_reply(
        state: &mut ZoneState,
        request: ExecutionRenewalRequest,
        response: Option<RenewalResponse>,
    ) {
        if !request.is_current(&state.zone_audio_hub) {
            return;
        }
        let was_muted = state.audio_inputs.latency.is_muted(&request.device_id);
        Self::finish_renewal(state, &request, response);
        if Self::confirm_presented_seek(state) {
            Self::emit_player_state_snapshot(state, None).await;
        }
        if was_muted != state.audio_inputs.latency.is_muted(&request.device_id) {
            Self::emit_audio_inputs(state).await;
        }
        Self::settle_precise_track_end(state, Some(request.authority_revision)).await;
    }

    fn finish_renewal(state: &mut ZoneState, request: &ExecutionRenewalRequest, response: Option<RenewalResponse>) {
        let device_id = &request.device_id;
        if let Some(scope) = response.as_ref().and_then(ExecutionLivenessScope::renewal_scope)
            && !state.zone_audio_hub.execution_scope_matches_current(device_id, scope)
        {
            return;
        }
        if matches!(response, Some(RenewalResponse::Accepted(_)) | None)
            && state
                .zone_audio_hub
                .renewals
                .recovery_deadline(device_id)
                .is_some_and(|deadline| state.zone_audio_hub.lifecycle_clock().now() >= deadline)
            && Self::defer_unconfirmed_playing_renewal(state, request)
        {
            return;
        }
        if !state.zone_audio_hub.renewals.finish_reply(device_id, response.as_ref()) {
            return;
        }
        match response {
            Some(RenewalResponse::Accepted(ack)) => {
                let feedback = ack.latency;
                let published = state
                    .audio_inputs
                    .producer_prefix
                    .as_ref()
                    .and_then(|producer| producer.published_end_us());
                match state.zone_audio_hub.accept_renewal(device_id, ack, published) {
                    Ok(stalled) => {
                        let timeline = state.audio_inputs.timeline.as_ref();
                        state.audio_inputs.latency.acknowledge(
                            device_id,
                            feedback,
                            crate::music_player::sync::monotonic_clock::monotonic_usec(),
                            |media_us| timeline?.lock().ok()?.earliest_source_us(media_us),
                        );
                        Self::sync_producer_latency(state);
                        if stalled {
                            Self::report_precise_participant_failure(
                                state,
                                device_id,
                                PreciseParticipantFailure::PcmStreamFailed,
                            );
                        }
                    }
                    Err(PreciseLivenessAckError::InvalidFileEnd) => {
                        Self::report_precise_participant_failure(
                            state,
                            device_id,
                            PreciseParticipantFailure::TransportMalformed,
                        );
                    }
                    Err(PreciseLivenessAckError::Stale) => {}
                }
            }
            Some(RenewalResponse::OutputTerminated(fact)) => {
                Self::report_precise_participant_failure(state, device_id, fact.failure.into());
            }
            Some(RenewalResponse::Rejected) => {
                Self::report_precise_participant_failure(state, device_id, PreciseParticipantFailure::LeaseLost);
            }
            None => {
                let deferred = Self::defer_unconfirmed_playing_renewal(state, request);
                let clock = state.zone_audio_hub.lifecycle_clock();
                let expires_at = state.zone_audio_hub.extend_ambiguous_renewal_liveness(
                    device_id,
                    request.execution_id,
                    request.authority_revision,
                    clock.now(),
                );
                if deferred {
                    return;
                }
                Self::report_precise_participant_failure(
                    state,
                    device_id,
                    PreciseParticipantFailure::TransportDisconnected,
                );
                if let Some(expires_at) = expires_at {
                    request.wake_at(&state.myself, clock, expires_at);
                }
            }
        }
        Self::settle_teardown_renewal(state, device_id.clone(), false);
    }

    pub(super) fn handle_renewal_timeout(state: &mut ZoneState, request: ExecutionRenewalRequest) {
        if !request.is_current(&state.zone_audio_hub) {
            return;
        }
        let device_id = &request.device_id;
        let renewals = &state.zone_audio_hub.renewals;
        if (renewals.in_flight(device_id) || renewals.unproven(device_id))
            && Self::defer_unconfirmed_playing_renewal(state, &request)
        {
            return;
        }
        if state.zone_audio_hub.renewals.in_flight(device_id) {
            if state.zone_audio_hub.renewals.mark_unproven(device_id) {
                Self::report_precise_participant_failure(
                    state,
                    device_id,
                    PreciseParticipantFailure::TransportDisconnected,
                );
                request.await_late_reply(&state.myself, state.zone_audio_hub.lifecycle_clock());
            } else {
                state.zone_audio_hub.renewals.finish(device_id);
                state.zone_audio_hub.discard_participant_liveness(device_id);
                Self::settle_teardown_renewal(state, request.device_id, true);
            }
            return;
        }
        let ExecutionRenewalRequest {
            device_id,
            execution_id,
            authority_revision,
            ..
        } = request;
        if state.zone_audio_hub.renewals.unproven(&device_id) {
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
            } else if force_unproven_resolution || state.zone_audio_hub.renewals.unproven(&device_id) {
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
            let ambiguous = state.zone_audio_hub.renewals.unproven(&device_id);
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

    fn report_precise_participant_failure(state: &ZoneState, device_id: &str, failure: PreciseParticipantFailure) {
        let Some(execution) = state.zone_audio_hub.committed_execution() else {
            return;
        };
        let Some(fact) = state.zone_audio_hub.participant_liveness(device_id) else {
            return;
        };
        let _ = state.myself.cast(ZoneMessage::PreciseExecutionEvent(
            PreciseExecutionEvent::ParticipantFailed {
                execution_id: execution.execution_id,
                authority_revision: execution.authority_revision,
                device_id: device_id.to_string(),
                participant_epoch: fact.scope.participant_epoch,
                failure,
            },
        ));
    }
}
