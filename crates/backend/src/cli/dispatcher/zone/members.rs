//! Thin CLI adaptation of the existing Zone membership Invoke contracts.
use super::*;
use crate::cli::dispatcher::to_value;
use lianyin_share::structs::zone_control::{ZoneJoinRequest, ZoneTarget};

fn progress(join: &ZoneJoinRequest, local: EndpointId) -> Value {
    let mut result = json!(join);
    result["kind"] = json!(if join.output.is_some() {
        "output"
    } else if join.invitation {
        "invitation"
    } else {
        "application"
    });
    result["needs_decision"] = json!(join.needs_decision(local));
    if join.invitation
        && join.client_endpoint_id == local
        && join.status == lianyin_share::structs::zone_control::ZoneJoinStatus::Preparing
    {
        result["retry_decision"] = json!(join.client_consented);
    }
    result["can_resend"] = json!(join.invitation && join.target.host_endpoint_id == local && join.can_withdraw(local));
    result["can_withdraw"] = json!(join.can_withdraw(local));
    result
}

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: &ZoneCommand,
    request_id: &str,
) -> Option<Result<Value, CliError>> {
    let target = match command {
        ZoneCommand::Details { target }
        | ZoneCommand::Invite { target, .. }
        | ZoneCommand::Join { target }
        | ZoneCommand::JoinStatus { target, .. }
        | ZoneCommand::RespondJoin { target, .. }
        | ZoneCommand::CancelJoin { target, .. }
        | ZoneCommand::Capabilities { target, .. }
        | ZoneCommand::RemoveMember { target, .. }
        | ZoneCommand::Leave { target, .. } => Some(target),
        ZoneCommand::Directory { .. }
        | ZoneCommand::Joined(_)
        | ZoneCommand::Pending(_)
        | ZoneCommand::PeerPolicy { .. }
        | ZoneCommand::SetPeerPolicy { .. } => None,
        _ => return None,
    };
    let error = |error| zone_access_error(target.cloned(), error);
    Some(async {
        let local = || async {
            client.get_local_identity().await.map_err(backend_error)?.public_key.parse::<EndpointId>().map_err(backend_error)
        };
        match command {
            ZoneCommand::PeerPolicy { peer } => to_value(client.get_zone_peer_policy(*peer).await.map_err(error)?),
            ZoneCommand::SetPeerPolicy { peer, policy } => {
                client.set_zone_peer_policy(SetZonePeerPolicyInvoke { endpoint_id: *peer, policy: *policy }).await.map_err(error)?;
                to_value(policy)
            }
            ZoneCommand::Invite { target, client_endpoint_id, initial_capabilities,retry_request_id } => {
                let request = client.invite_zone_client(InviteZoneClientInvoke {retry_request_id:*retry_request_id, target: target.clone(), client_endpoint_id: *client_endpoint_id, initial_capabilities: *initial_capabilities }).await.map_err(error)?;
                Ok(progress(&request, target.host_endpoint_id))
            }
            ZoneCommand::Directory { host, page } => {
                let directory = client.get_zone_directory(GetZoneDirectoryInvoke { endpoint_id: *host }).await.map_err(error)?;
                collection_page(directory.zones.into_iter().map(|zone| (target_key(&zone.target), zone)), page.clone(), request_id, "items", json!({"schema_version": directory.schema_version}))
            }
            ZoneCommand::Joined(page) => {
                let joined = client.get_joined_zones().await.map_err(error)?;
                collection_page(joined.into_iter().map(|zone| (target_key(&zone.target), zone)), page.clone(), request_id, "items", json!({}))
            }
            ZoneCommand::Pending(page) => {
                let viewer = local().await?;
                let pending = client.get_pending_zone_joins().await.map_err(error)?;
                collection_page(pending.into_iter().map(|join| (format!("{}:{}", target_key(&join.target), join.request_id), progress(&join, viewer))), page.clone(), request_id, "items", json!({}))
            }
            ZoneCommand::Details { target } => {
                let details = client.get_zone_member_details(GetZoneMemberDetailsInvoke { target: target.clone() }).await.map_err(error)?;
                let mut value = to_value(&details)?;
                if !details.joins.is_empty() {
                    let viewer = local().await?;
                    value["joins"] = Value::Array(details.joins.iter().map(|request| progress(request, viewer)).collect());
                }
                Ok(value)
            }
            ZoneCommand::Join { target } => {
                let request = client.request_zone_join(RequestZoneJoinInvoke { target: target.clone() }).await.map_err(error)?;
                Ok(progress(&request, request.client_endpoint_id))
            }
            ZoneCommand::JoinStatus { target, request_id } => { let viewer = local().await?; Ok(progress(&client.get_zone_join_status(GetZoneJoinStatusInvoke { target: target.clone(), request_id: *request_id }).await.map_err(error)?, viewer)) },
            ZoneCommand::RespondJoin { target, request_id, accept, initial_capabilities } => { let viewer = local().await?; Ok(progress(&client.respond_zone_join(RespondZoneJoinInvoke { initial_capabilities: *initial_capabilities, target: target.clone(), request_id: *request_id, accept: *accept }).await.map_err(error)?, viewer)) },
            ZoneCommand::CancelJoin { target, request_id } => {
                let request = client.cancel_zone_join(CancelZoneJoinInvoke { target: target.clone(), request_id: *request_id }).await.map_err(error)?;
                Ok(progress(&request, request.client_endpoint_id))
            }
            ZoneCommand::Capabilities { target, client_endpoint_id, membership_id, capabilities } => {
                client.set_zone_client_capabilities(SetZoneClientCapabilitiesInvoke { target: target.clone(), client_endpoint_id: *client_endpoint_id, membership_id: *membership_id, capabilities: *capabilities }).await.map_err(error)?;
                Ok(json!({"target":target,"client_endpoint_id":client_endpoint_id,"membership_id":membership_id,"capabilities":capabilities,"status":"updated"}))
            }
            ZoneCommand::RemoveMember { target, client_endpoint_id, membership_id } => {
                client.remove_zone_client(RemoveZoneClientInvoke { target: target.clone(), client_endpoint_id: *client_endpoint_id, membership_id: *membership_id }).await.map_err(error)?;
                Ok(json!({"target":target,"client_endpoint_id":client_endpoint_id,"membership_id":membership_id,"status":"member_removed"}))
            }
            ZoneCommand::Leave { target, membership_id } => {
                client.leave_shared_zone(LeaveSharedZoneInvoke { target: target.clone(), membership_id: *membership_id }).await.map_err(error)?;
                Ok(json!({"target":target,"membership_id":membership_id,"status":"left"}))
            }
            _ => unreachable!("membership command classified above"),
        }
    }.await)
}

pub(super) fn target_key(target: &ZoneTarget) -> String {
    format!("{}:{}", target.host_endpoint_id, target.zone_id)
}
