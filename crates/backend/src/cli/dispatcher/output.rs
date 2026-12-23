use lianyin_share::structs::{
    invoke::*,
    player_state::{AudioDeviceInfoSerializable, DeviceOccupancy},
};
use serde_json::{Value, json};

use super::{backend_error, invalid_argument, page::collection_page, parse_uuid, to_value};
use crate::cli::{
    contract::{CliError, CliErrorDetails, OutputCommand},
    invoke_client::InvokeClient,
};

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: OutputCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    // These operations have their own identity and do not require an output roster.
    let command = match command {
        OutputCommand::List(page) => {
            let (outputs, identity, settings) = tokio::try_join!(
                client.get_output_devices(),
                client.get_local_identity(),
                client.get_backend_settings()
            )
            .map_err(backend_error)?;
            return collection_page(
                outputs.into_iter().map(|d| (d.id.clone(), d)),
                page,
                request_id,
                "items",
                json!({"local_endpoint_id": identity.public_key, "auto_approve": settings.auto_approve_hw_occupy}),
            );
        }
        OutputCommand::SetAutoApprove { enabled } => {
            client
                .set_claim_auto_approve(SetClaimAutoApproveInvoke { enabled })
                .await
                .map_err(backend_error)?;
            return Ok(json!({"auto_approve": enabled}));
        }
        OutputCommand::Pending(page) => {
            let pending = client.list_pending_hw_occupy_claims().await.map_err(backend_error)?;
            return collection_page(pending.into_iter().map(|item| (item.request_id.to_string(), json!({
                "request_id": item.request_id, "endpoint_id": item.requester_endpoint_id,
                "requester_name": item.requester_name, "device_id": item.device_id,
                "device_name": item.device_name, "created_at_ms": item.created_at_ms, "expires_at_ms": item.expires_at_ms,
            }))), page, request_id, "items", json!({}));
        }
        OutputCommand::Respond { request_id, approve } => {
            client
                .respond_hw_occupy_claim(RespondHwOccupyClaimInvoke {
                    request_id: parse_uuid(&request_id, "request_id")?,
                    approve,
                })
                .await
                .map_err(backend_error)?;
            return Ok(json!({"request_id": request_id, "approved": approve}));
        }
        OutputCommand::CancelClaim {
            endpoint_id,
            request_id,
        } => {
            let outcome = client
                .cancel_remote_claim_request(CancelRemoteClaimRequestInvoke {
                    endpoint_id: endpoint_id.clone(),
                    request_id: parse_uuid(&request_id, "request_id")?,
                })
                .await
                .map_err(backend_error)?;
            let status = match outcome {
                CancelRemoteClaimRequestReturn::Cancelled => "cancelled",
                CancelRemoteClaimRequestReturn::AlreadyResolving => "already_resolving",
                CancelRemoteClaimRequestReturn::NotFound => "not_found",
            };
            return Ok(json!({"endpoint_id": endpoint_id, "request_id": request_id, "status": status}));
        }
        command => command,
    };
    let device_id = match &command {
        OutputCommand::Usage { device_id }
        | OutputCommand::JoinPolicy { device_id }
        | OutputCommand::SetJoinPolicy { device_id, .. }
        | OutputCommand::SetEnabled { device_id, .. }
        | OutputCommand::Rename { device_id, .. }
        | OutputCommand::SetDelay { device_id, .. }
        | OutputCommand::SetAutoRestore { device_id, .. }
        | OutputCommand::Claim { device_id }
        | OutputCommand::Release { device_id }
        | OutputCommand::ForceRelease { device_id }
        | OutputCommand::RevokeSharing { device_id } => device_id,
        _ => unreachable!("request-scoped commands returned above"),
    };
    let device = client
        .get_output_devices()
        .await
        .map_err(backend_error)?
        .into_iter()
        .find(|device| &device.id == device_id)
        .ok_or_else(|| {
            invalid_argument(format!("Output {device_id} was not found; use output list.")).with_details(
                CliErrorDetails::OutputNotFound {
                    device_id: device_id.clone(),
                },
            )
        })?;
    if !matches!(
        command,
        OutputCommand::Claim { .. }
            | OutputCommand::Release { .. }
            | OutputCommand::Usage { .. }
            | OutputCommand::JoinPolicy { .. }
            | OutputCommand::SetJoinPolicy { .. }
    ) {
        require_local(&device)?;
    }
    let id = device.id.clone();
    match command {
        OutputCommand::Usage { .. } => {
            return to_value(
                client
                    .get_device_zone_usage(GetDeviceZoneUsageInvoke {
                        device_id: id,
                        scope: lianyin_share::structs::invoke::DeviceZoneUsageScope::All,
                    })
                    .await
                    .map_err(|error| super::zone::zone_access_error(None, error))?,
            );
        }
        OutputCommand::JoinPolicy { .. } => {
            return to_value(
                client
                    .get_device_zone_join_policy(GetDeviceZoneJoinPolicyInvoke { device_id: id })
                    .await
                    .map_err(|error| super::zone::zone_access_error(None, error))?,
            );
        }
        OutputCommand::SetJoinPolicy { enabled, .. } => {
            return to_value(
                client
                    .set_device_zone_join_policy(SetDeviceZoneJoinPolicyInvoke { device_id: id, enabled })
                    .await
                    .map_err(|error| super::zone::zone_access_error(None, error))?,
            );
        }
        OutputCommand::SetEnabled { enabled, .. } => {
            return to_value(
                client
                    .set_device_enabled(SetDeviceEnabledInvoke {
                        device_id: id.clone(),
                        enabled,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        OutputCommand::Rename { name, .. } => {
            return to_value(
                client
                    .rename_device(RenameDeviceInvoke {
                        device_id: id.clone(),
                        nickname: name,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        OutputCommand::SetDelay { milliseconds, .. } => {
            if !milliseconds.is_finite() || !(0.0..=5000.0).contains(&milliseconds) {
                return Err(invalid_argument("Delay must be between 0 and 5000 milliseconds."));
            }
            return to_value(
                client
                    .set_device_delay(SetDeviceDelayInvoke {
                        device_id: id.clone(),
                        delay_ms: milliseconds,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        OutputCommand::SetAutoRestore { enabled, .. } => {
            return owner_result(
                client
                    .set_device_auto_restore(SetDeviceAutoRestoreInvoke {
                        device_id: id,
                        expected_share_revision: device.share_revision,
                        allow_auto_restore: enabled,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        OutputCommand::Claim { .. } => {
            if let Some(endpoint) = device.endpoint_id {
                let endpoint_id = endpoint.to_string();
                let result = client
                    .request_remote_claim(RequestRemoteClaimInvoke {
                        endpoint_id: endpoint_id.clone(),
                        device_id: id.clone(),
                        device_instance_id: device.device_instance_id,
                    })
                    .await
                    .map_err(backend_error)?;
                return Ok(match result {
                    RequestRemoteClaimReturn::Granted => {
                        json!({"device_id": id, "endpoint_id": endpoint_id, "status": "granted"})
                    }
                    RequestRemoteClaimReturn::Pending {
                        request_id,
                        expires_at_ms,
                    } => json!({
                        "device_id": id, "endpoint_id": endpoint_id, "status": "pending", "request_id": request_id, "expires_at_ms": expires_at_ms,
                    }),
                });
            }
            client
                .claim_device(ClaimDeviceInvoke {
                    device_id: id.clone(),
                    device_instance_id: device.device_instance_id,
                })
                .await
                .map_err(backend_error)?;
            return Ok(json!({"device_id": id, "status": "granted"}));
        }
        OutputCommand::Release { .. } => {
            if let Some(endpoint) = device.endpoint_id {
                client
                    .release_remote_claim(ReleaseRemoteClaimInvoke {
                        endpoint_id: endpoint.to_string(),
                        device_id: id.clone(),
                        device_instance_id: device.device_instance_id,
                    })
                    .await
                    .map_err(backend_error)?;
            } else {
                client
                    .release_device(ReleaseDeviceInvoke {
                        device_id: id.clone(),
                        device_instance_id: device.device_instance_id,
                    })
                    .await
                    .map_err(backend_error)?;
            }
            return Ok(json!({"device_id": id, "status": "released"}));
        }
        OutputCommand::ForceRelease { .. } => {
            let DeviceOccupancy::OccupiedOther {
                owner_endpoint,
                claim_request_id,
                ..
            } = device.occupancy
            else {
                return Err(invalid_argument("This output is not occupied by another device."));
            };
            return owner_result(
                client
                    .force_release_device(ForceReleaseDeviceInvoke {
                        device_id: id,
                        device_instance_id: device.device_instance_id,
                        expected_share_revision: device.share_revision,
                        occupant_endpoint_id: owner_endpoint,
                        occupant_claim_request_id: claim_request_id,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        OutputCommand::RevokeSharing { .. } => {
            return owner_result(
                client
                    .force_revoke_device_sharing(ForceRevokeDeviceSharingInvoke {
                        device_id: id,
                        device_instance_id: device.device_instance_id,
                        expected_share_revision: device.share_revision,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        _ => unreachable!("request-scoped commands returned above"),
    }
}

fn require_local(device: &AudioDeviceInfoSerializable) -> Result<(), CliError> {
    if device.endpoint_id.is_some() || device.id.starts_with("remote:") {
        return Err(invalid_argument("Configure this output on its owning device."));
    }
    Ok(())
}

fn owner_result(outcome: DeviceOwnerMutationOutcome) -> Result<Value, CliError> {
    match outcome {
        DeviceOwnerMutationOutcome::Committed { device } => {
            Ok(json!({"status": "updated", "device": to_value(device)?}))
        }
        DeviceOwnerMutationOutcome::Conflict { current_share_revision } => Err(backend_error(format!(
            "Output changed (revision {current_share_revision}); use output list before choosing again."
        ))),
        DeviceOwnerMutationOutcome::SuspendedRetryable { reason } => Err(backend_error(format!(
            "Output change pending: {reason:?}; use output list."
        ))),
    }
}
