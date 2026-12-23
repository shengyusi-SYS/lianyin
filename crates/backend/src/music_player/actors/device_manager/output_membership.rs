//! The existing asynchronous resume attempt resolves provider membership before
//! reporting completion to its original DeviceManager owner.

use super::*;
use crate::{endpoint_client::DeviceSessionRequestError, endpoint_server::EndpointServer};
use lianyin_share::structs::{
    player_state::RemoteOutputMembership,
    request::{DeviceSessionRejectionReason, DeviceSessionRequest, DeviceSessionResponse},
};

impl DeviceManager {
    pub(super) fn schedule_zone_output_resume(
        actor: ActorRef<DeviceManagerMessage>,
        recovery_server: Arc<EndpointServer>,
        mut attempt: RemoteRelationResumeAttempt,
        request: DeviceSessionRequest,
    ) {
        let endpoint_id = attempt.relation.owner_endpoint_id;
        let request_api = recovery_server.request_api();
        tokio::spawn(async move {
            let mut request = request;
            let mut result = request_api
                .request_device_session(&endpoint_id.to_string(), request.clone())
                .await;
            let mut recovery_join = None;
            if matches!(&result, Err(DeviceSessionRequestError::Rejected(rejected))
                if rejected.reason == DeviceSessionRejectionReason::MembershipRequired)
            {
                match recovery_server.prepare_zone_output_recovery(attempt.clone()).await {
                    Ok(Some((resolved, context))) => {
                        attempt.relation = resolved;
                        recovery_join = Some(context.clone());
                        request.zone_join = Some(context);
                        // Retain AutomaticResume and its exact token/epochs.
                        result = request_api
                            .request_device_session(&endpoint_id.to_string(), request)
                            .await;
                    }
                    Ok(None) => {}
                    Err(error) => tracing::debug!(%error, "Zone output recovery remains suspended"),
                }
            } else if matches!(&result, Ok(DeviceSessionResponse::ResumeEstablished { .. }))
                && attempt.relation.membership != RemoteOutputMembership::Independent
            {
                // A successful no-join request with the new target field
                // proves that this provider admitted an independent output.
                let resolved = ractor::call!(actor, |reply| {
                    DeviceManagerMessage::CommitExistingRemoteZoneMembership {
                        zone_id: attempt.zone_id.clone(),
                        relation: attempt.relation.clone(),
                        join_request_id: None,
                        recovery_attempt: Some(attempt.clone()),
                        reply,
                    }
                });
                if let Ok(Ok(Some(resolved))) = resolved {
                    attempt.relation = resolved;
                } else {
                    result = Err(DeviceSessionRequestError::RetryableTransport);
                }
            }
            if let Err(error) = &result {
                tracing::debug!(request_generation = ?attempt.request_generation, %error, "remote output resume request failed");
            }
            let outcome = Self::classify_remote_relation_resume_result(result);
            if let Some(context) = recovery_join
                && !matches!(&outcome, RemoteRelationResumeOutcome::Established { .. })
                && let Err(error) = recovery_server
                    .settle_zone_output_recovery(context.target, context.request_id, false)
                    .await
            {
                tracing::debug!(%error, "Zone output recovery result remains available for reconciliation");
            }
            let release_capability =
                crate::endpoint_server::DeviceSessionReleaseCapability::new(request_api, endpoint_id);
            Self::dispatch_remote_relation_resume_completion(
                actor,
                DeviceManagerMessage::CompleteRemoteRelationResume {
                    zone_id: attempt.zone_id,
                    relation: attempt.relation,
                    device_instance_id: attempt.device_instance_id,
                    recovery_generation: attempt.recovery_generation,
                    control_revision: attempt.control_revision,
                    request_generation: attempt.request_generation,
                    wake_revision: attempt.wake_revision,
                    release_capability,
                    outcome,
                },
            )
            .await;
        });
    }
}
