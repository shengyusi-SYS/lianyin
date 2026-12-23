//! Pure client-membership decisions, applied by the original Zone/device
//! owners under the existing zones.json transaction. No runtime or IO owner.

use lianyin_share::{
    EndpointId,
    structs::{
        player_state::{RemoteZoneDeviceRelation, ZoneConfig},
        zone_control::{
            PersistedZoneJoin, ZoneAccessError, ZoneCapabilities, ZoneClientMembership, ZoneJoinAbortReason,
            ZoneJoinOutput, ZoneJoinRequest, ZoneJoinStatus, ZoneTarget,
        },
    },
};
use uuid::Uuid;

pub(crate) const RETAINED_JOIN_RESULTS: usize = 256;

/// Constructed by an authenticated local/remote entry point. Consent flags are
/// derived there from the two device policies or explicit user decisions.
#[derive(Debug, Clone)]
pub struct BeginZoneJoin {
    pub initial_capabilities: ZoneCapabilities,
    pub automatic_resume: bool,
    pub target: ZoneTarget,
    pub client: EndpointId,
    pub output: Option<ZoneJoinOutput>,
    pub host_consented: bool,
    pub client_consented: bool,
}

pub(crate) fn begin_join(
    config: &mut ZoneConfig,
    input: BeginZoneJoin,
    relationship_epoch: u64,
) -> Result<ZoneJoinRequest, ZoneAccessError> {
    if input.target.zone_id != config.id || input.target.host_endpoint_id == input.client {
        return Err(ZoneAccessError::InvalidRequest);
    }
    if let Some(existing) = config.collaboration.joins.iter_mut().find(|join| {
        join.request.client_endpoint_id == input.client
            && join.relationship_epoch == relationship_epoch
            && join.request.output == input.output
            && join.automatic_resume == input.automatic_resume
            && !join.request.status.is_terminal()
    }) {
        let request = &mut existing.request;
        if input.output.is_none() {
            // Only the other party's explicit action completes a crossing request.
            if input.host_consented && !input.client_consented && !request.host_consented {
                request.host_consented = true;
                request.initial_capabilities = input.initial_capabilities;
            }
            if input.client_consented {
                request.client_consented = true;
            }
            if request.host_consented && request.client_consented {
                request.status = ZoneJoinStatus::Preparing;
            }
        }
        return Ok(request.clone());
    }
    for join in &mut config.collaboration.joins {
        if join.request.client_endpoint_id == input.client
            && join.request.output == input.output
            && !join.request.status.is_terminal()
        {
            join.request.status = ZoneJoinStatus::Aborted {
                reason: ZoneJoinAbortReason::RelationChanged,
            };
        }
    }
    let member = config
        .collaboration
        .members
        .iter()
        .find(|m| m.endpoint_id == input.client && m.relationship_epoch == relationship_epoch);
    let member_id = member.map(|m| m.membership_id);
    let expected_output = input.output.as_ref().and_then(|output| {
        let stable_id = super::make_remote_device_id(&input.client, &output.device_id);
        config
            .remote_device_relations
            .iter()
            .find(|relation| relation.stable_device_id == stable_id)
            .cloned()
    });
    let host_consented = member_id.is_some() || input.host_consented;
    let client_consented = member_id.is_some() || input.client_consented;
    let request = ZoneJoinRequest {
        invitation: input.output.is_none() && !input.client_consented,
        initial_capabilities: member.map_or(input.initial_capabilities, |m| m.capabilities),
        output_result: None,
        request_id: Uuid::new_v4(),
        zone_name: config.name.clone(),
        target: input.target,
        client_endpoint_id: input.client,
        output: input.output,
        host_consented,
        client_consented,
        status: if host_consented && client_consented {
            ZoneJoinStatus::Preparing
        } else {
            ZoneJoinStatus::AwaitingConsent
        },
    };
    config.collaboration.joins.push(PersistedZoneJoin {
        automatic_resume: input.automatic_resume,
        request: request.clone(),
        relationship_epoch,
        expected_member_id: member_id,
        expected_output,
    });
    trim_join_results(config);
    Ok(request)
}

pub(crate) fn decide_join(
    config: &mut ZoneConfig,
    request_id: Uuid,
    caller: EndpointId,
    initial_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
    accept: bool,
) -> Result<ZoneJoinRequest, ZoneAccessError> {
    let join = config
        .collaboration
        .joins
        .iter_mut()
        .find(|join| join.request.request_id == request_id)
        .ok_or(ZoneAccessError::OperationUnknown)?;
    let request = &mut join.request;
    let is_host = caller == request.target.host_endpoint_id;
    if !is_host && caller != request.client_endpoint_id {
        return Err(ZoneAccessError::CapabilityDenied);
    }
    if request.status.is_terminal() {
        return Ok(request.clone());
    }
    if request.output.is_none() && !request.needs_decision(caller) {
        return Err(ZoneAccessError::CapabilityDenied);
    }
    if !accept {
        request.status = ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Declined,
        };
    } else {
        if is_host {
            if !request.host_consented && request.output.is_none() {
                request.initial_capabilities = initial_capabilities;
            }
            request.host_consented = true;
        } else {
            request.client_consented = true;
        }
        if request.host_consented && request.client_consented {
            request.status = ZoneJoinStatus::Preparing;
        }
    }
    Ok(request.clone())
}

pub(crate) fn cancel_join(
    config: &mut ZoneConfig,
    request_id: Uuid,
    caller: EndpointId,
) -> Result<ZoneJoinRequest, ZoneAccessError> {
    let join = config
        .collaboration
        .joins
        .iter_mut()
        .find(|join| join.request.request_id == request_id)
        .ok_or(ZoneAccessError::OperationUnknown)?;
    if caller != join.request.target.host_endpoint_id && caller != join.request.client_endpoint_id {
        return Err(ZoneAccessError::CapabilityDenied);
    }
    if join.request.status == ZoneJoinStatus::Committed {
        return Err(ZoneAccessError::AlreadyCommitted);
    }
    if !join.request.status.is_terminal() {
        if join.request.output.is_none() && !join.request.can_withdraw(caller) {
            return Err(ZoneAccessError::CapabilityDenied);
        }
        join.request.status = ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Cancelled,
        };
    }
    Ok(join.request.clone())
}

/// Must run in the same file transaction as the output relationship CAS.
pub(crate) fn commit_join(
    config: &mut ZoneConfig,
    request_id: Uuid,
    output: Option<&RemoteZoneDeviceRelation>,
) -> Result<ZoneJoinRequest, ZoneAccessError> {
    let index = config
        .collaboration
        .joins
        .iter()
        .position(|join| join.request.request_id == request_id)
        .ok_or(ZoneAccessError::OperationUnknown)?;
    let join = &config.collaboration.joins[index];
    if join.request.status == ZoneJoinStatus::Committed {
        return Err(ZoneAccessError::AlreadyCommitted);
    }
    if join.request.status != ZoneJoinStatus::Preparing
        || !join.request.host_consented
        || !join.request.client_consented
    {
        return Err(ZoneAccessError::Conflict);
    }
    let client = join.request.client_endpoint_id;
    let current_member = config.collaboration.members.iter().find(|m| m.endpoint_id == client);
    if current_member.map(|m| m.membership_id) != join.expected_member_id {
        return Err(ZoneAccessError::StaleRevision);
    }
    match (&join.request.output, output) {
        (None, None) => {}
        (Some(requested), Some(relation))
            if relation.owner_endpoint_id == client
                && relation.stable_device_id == super::make_remote_device_id(&client, &requested.device_id)
                && relation.share_revision == requested.share_revision =>
        {
            let current = config
                .remote_device_relations
                .iter()
                .find(|r| r.stable_device_id == relation.stable_device_id);
            if current != join.expected_output.as_ref() {
                return Err(ZoneAccessError::StaleRevision);
            }
        }
        _ => return Err(ZoneAccessError::InvalidRequest),
    }
    let new_member = current_member.is_none();
    if new_member {
        config.collaboration.revision = config
            .collaboration
            .revision
            .checked_add(1)
            .ok_or(ZoneAccessError::Conflict)?;
        config.collaboration.members.push(ZoneClientMembership {
            endpoint_id: client,
            relationship_epoch: join.relationship_epoch,
            membership_id: request_id,
            capabilities: join.request.initial_capabilities,
        });
    }
    if join.request.output.is_some() && new_member {
        // Output admission can establish membership while a manual invitation
        // is still waiting. Retire it without applying the proposed grant.
        let epoch = join.relationship_epoch;
        for pending in &mut config.collaboration.joins {
            if pending.request.client_endpoint_id == client
                && pending.relationship_epoch == epoch
                && pending.request.output.is_none()
                && !pending.request.status.is_terminal()
            {
                pending.request.host_consented = true;
                pending.request.client_consented = true;
                pending.expected_member_id = Some(request_id);
                pending.request.initial_capabilities = Default::default();
                pending.request.status = ZoneJoinStatus::Committed;
            }
        }
    }
    config.collaboration.joins[index].request.status = ZoneJoinStatus::Committed;
    let request = config.collaboration.joins[index].request.clone();
    trim_join_results(config);
    Ok(request)
}

pub(crate) fn set_capabilities(
    config: &mut ZoneConfig,
    client: EndpointId,
    membership_id: Uuid,
    capabilities: ZoneCapabilities,
) -> Result<(), ZoneAccessError> {
    let member = config
        .collaboration
        .members
        .iter_mut()
        .find(|m| m.endpoint_id == client)
        .ok_or(ZoneAccessError::NotMember)?;
    if member.membership_id != membership_id {
        return Err(ZoneAccessError::StaleRevision);
    }
    if member.capabilities != capabilities {
        config.collaboration.revision = config
            .collaboration
            .revision
            .checked_add(1)
            .ok_or(ZoneAccessError::Conflict)?;
        member.capabilities = capabilities;
    }
    Ok(())
}

/// Returns only outputs removed by this commit. A repeated leave must never
/// resolve a device ID to a later session and clean that newer session.
pub(crate) fn remove_member(
    config: &mut ZoneConfig,
    client: EndpointId,
    membership_id: Uuid,
) -> Result<Vec<RemoteZoneDeviceRelation>, ZoneAccessError> {
    let Some(index) = config
        .collaboration
        .members
        .iter()
        .position(|m| m.endpoint_id == client)
    else {
        return Ok(Vec::new());
    };
    if config.collaboration.members[index].membership_id != membership_id {
        return Err(ZoneAccessError::StaleRevision);
    }
    config.collaboration.revision = config
        .collaboration
        .revision
        .checked_add(1)
        .ok_or(ZoneAccessError::Conflict)?;
    config.collaboration.members.remove(index);
    for join in &mut config.collaboration.joins {
        if join.request.client_endpoint_id == client && !join.request.status.is_terminal() {
            join.request.status = ZoneJoinStatus::Aborted {
                reason: ZoneJoinAbortReason::RelationChanged,
            };
        }
    }
    // Older files omitted the per-output dependency. Only a committed join
    // for this exact output and relationship proves that legacy dependency.
    let depends_on_member = |relation: &RemoteZoneDeviceRelation| {
        if relation.owner_endpoint_id != client {
            return false;
        }
        match relation.membership {
            lianyin_share::structs::player_state::RemoteOutputMembership::Independent => false,
            lianyin_share::structs::player_state::RemoteOutputMembership::Member {
                membership_id: dependency,
            } => dependency == membership_id,
            lianyin_share::structs::player_state::RemoteOutputMembership::Legacy => {
                config.collaboration.joins.iter().any(|join| {
                    join.request.client_endpoint_id == client
                        && join.request.status == ZoneJoinStatus::Committed
                        && (join.expected_member_id == Some(membership_id) || join.request.request_id == membership_id)
                        && join.request.output.as_ref().is_some_and(|output| {
                            relation.stable_device_id == super::make_remote_device_id(&client, &output.device_id)
                                && relation.share_revision == output.share_revision
                        })
                })
            }
        }
    };
    let removed = config
        .remote_device_relations
        .iter()
        .filter(|relation| depends_on_member(relation))
        .cloned()
        .collect::<Vec<_>>();
    config.remote_device_relations.retain(|relation| {
        !removed
            .iter()
            .any(|removed| removed.stable_device_id == relation.stable_device_id)
    });
    config
        .device_ids
        .retain(|id| !removed.iter().any(|r| &r.stable_device_id == id));
    Ok(removed)
}

pub(crate) fn abort_uncommitted_after_restart(config: &mut ZoneConfig) {
    for join in &mut config.collaboration.joins {
        if !join.request.status.is_terminal() {
            join.request.status = ZoneJoinStatus::Aborted {
                reason: ZoneJoinAbortReason::Restarted,
            };
        } else if join.request.is_pending() {
            // Relationships survived, but the old output preparation did not
            // report completion. Do not replay it or leave progress unresolved.
            join.request.output_result = Some(lianyin_share::structs::zone_control::ZoneJoinOutputResult::Unavailable);
        }
    }
    trim_join_results(config);
}

pub(crate) fn trim_join_results(config: &mut ZoneConfig) {
    let terminal_count = config
        .collaboration
        .joins
        .iter()
        .filter(|join| !join.request.is_pending())
        .count();
    let mut remove = terminal_count.saturating_sub(RETAINED_JOIN_RESULTS);
    config.collaboration.joins.retain(|join| {
        if remove > 0 && !join.request.is_pending() {
            remove -= 1;
            false
        } else {
            true
        }
    });
}
