mod members;
use lianyin_share::structs::{
    invoke::*,
    player_state::{ZoneControlPlaneSnapshot, ZoneRosterEntry},
};
use lianyin_share::{
    EndpointId,
    structs::zone_control::{ZoneAccessError, ZoneTarget},
};
use serde_json::{Value, json};

use super::{backend_error, invalid_argument, page::collection_page};
use crate::cli::{
    contract::{CliError, CliErrorDetails, CliRegionCandidate, ZoneCommand},
    invoke_client::InvokeClient,
};

pub(super) async fn snapshot(client: &InvokeClient) -> Result<ZoneControlPlaneSnapshot, CliError> {
    client
        .get_zone_control_plane_snapshot(GetZoneControlPlaneSnapshotInvoke)
        .await
        .map_err(backend_error)
}

pub(super) fn current_id(snapshot: &ZoneControlPlaneSnapshot) -> Option<&str> {
    snapshot.authority.local_zone_id().map(String::as_str)
}

/// Resolve once at request admission; subsequent reads retain this host and Zone.
pub(super) async fn target(
    client: &InvokeClient,
    selector: Option<&str>,
    host: Option<EndpointId>,
) -> Result<ZoneTarget, CliError> {
    if host.is_some() && selector.is_none() {
        return Err(invalid_argument("--host requires --zone"));
    }
    let plane = snapshot(client).await?;
    match selector {
        Some(selector) => resolve_target(&roster(client, &plane).await?, selector, host),
        None => plane
            .authority
            .authority
            .target()
            .cloned()
            .ok_or_else(|| invalid_argument("No region is selected; choose a region with --zone.")),
    }
}

pub(super) async fn target_id(client: &InvokeClient, selector: Option<&str>) -> Result<String, CliError> {
    let snapshot = snapshot(client).await?;
    match selector {
        Some(selector) => Ok(resolve(&snapshot, selector)?.id.clone()),
        None => current_id(&snapshot)
            .map(str::to_owned)
            .ok_or_else(|| invalid_argument("No local region is selected; choose a region with --zone.")),
    }
}

pub(super) fn resolve<'a>(
    snapshot: &'a ZoneControlPlaneSnapshot,
    value: &str,
) -> Result<&'a ZoneRosterEntry, CliError> {
    if let Some(zone) = snapshot.zones.iter().find(|zone| zone.id == value) {
        return Ok(zone);
    }
    let candidates: Vec<_> = snapshot.zones.iter().filter(|zone| zone.name == value).collect();
    match candidates.as_slice() {
        [zone] => Ok(zone),
        [] => Err(
            invalid_argument(format!("Region {value} was not found; use zone list.")).with_details(
                CliErrorDetails::RegionNotFound {
                    selector: value.to_owned(),
                },
            ),
        ),
        _ => Err(invalid_argument(format!(
            "Several regions are named {value}; choose an ID: {}",
            candidates
                .iter()
                .map(|zone| zone.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .with_details(CliErrorDetails::AmbiguousRegion {
            candidates: candidates
                .iter()
                .map(|zone| CliRegionCandidate {
                    target: snapshot.authority.local_endpoint_id.map(|host_endpoint_id| ZoneTarget {
                        zone_id: zone.id.clone(),
                        host_endpoint_id,
                    }),
                    id: zone.id.clone(),
                    name: zone.name.clone(),
                })
                .collect(),
        })),
    }
}

pub(super) fn zone_access_error(target: Option<ZoneTarget>, error: anyhow::Error) -> CliError {
    if let Some(failure) = error.downcast_ref::<ZoneAccessError>() {
        backend_error(&error).with_details(CliErrorDetails::ZoneAccess {
            target,
            failure: *failure,
        })
    } else {
        backend_error(error)
    }
}

pub(super) async fn roster(client: &InvokeClient, snapshot: &ZoneControlPlaneSnapshot) -> Result<Vec<Value>, CliError> {
    let host = snapshot
        .authority
        .local_endpoint_id
        .ok_or_else(|| backend_error("Local Zone namespace unavailable"))?;
    let mut items = snapshot
        .zones
        .iter()
        .map(|zone| {
            let sync = snapshot.zone_sync_snapshots.iter().find(|sync| sync.zone_id == zone.id);
            json!({"id":zone.id,"name":zone.name,"devices":zone.devices,"sync":sync,
            "target":ZoneTarget { zone_id: zone.id.clone(), host_endpoint_id:host },"local":true})
        })
        .collect::<Vec<_>>();
    for joined in client
        .get_joined_zones()
        .await
        .map_err(|error| zone_access_error(None, error))?
    {
        if joined.target.host_endpoint_id == host {
            continue;
        }
        if items.iter().any(|item| item["target"] == json!(joined.target)) {
            continue;
        }
        items.push(
            json!({"id":joined.target.zone_id,"name":joined.name,"target":joined.target,
            "membership_id":joined.membership_id,"status":joined.status,"local":false}),
        );
    }
    Ok(items)
}

pub(super) fn resolve_target(
    items: &[Value],
    selector: &str,
    host: Option<EndpointId>,
) -> Result<ZoneTarget, CliError> {
    let scoped = items
        .iter()
        .filter(|item| host.is_none_or(|host| item["target"]["host_endpoint_id"] == json!(host)))
        .collect::<Vec<_>>();
    let ids = scoped
        .iter()
        .copied()
        .filter(|item| item["id"] == selector)
        .collect::<Vec<_>>();
    let candidates = if ids.is_empty() {
        scoped.into_iter().filter(|item| item["name"] == selector).collect()
    } else {
        ids
    };
    match candidates.as_slice() {
        [item] => serde_json::from_value(item["target"].clone()).map_err(backend_error),
        [] => Err(
            invalid_argument(format!("Region {selector} was not found; use zone list.")).with_details(
                CliErrorDetails::RegionNotFound {
                    selector: selector.into(),
                },
            ),
        ),
        _ => Err(invalid_argument(format!(
            "Several regions match {selector}; choose --host and an ID: {}",
            candidates
                .iter()
                .map(|item| format!("{}:{}", item["target"]["host_endpoint_id"], item["id"]))
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .with_details(CliErrorDetails::AmbiguousRegion {
            candidates: candidates
                .into_iter()
                .map(|item| CliRegionCandidate {
                    id: item["id"].as_str().unwrap_or_default().into(),
                    name: item["name"].as_str().unwrap_or_default().into(),
                    target: serde_json::from_value(item["target"].clone()).ok(),
                })
                .collect(),
        })),
    }
}

pub(super) async fn dispatch(client: &InvokeClient, command: ZoneCommand, request_id: &str) -> Result<Value, CliError> {
    if let Some(result) = members::dispatch(client, &command, request_id).await {
        return result;
    }
    let command = match command {
        ZoneCommand::Create { name, device_ids } => {
            let name = lianyin_share::user_text::normalize_required_name(&name)
                .map_err(|error| invalid_argument(error.to_string()))?;
            let zone_id = client
                .create_zone(CreateZoneInvoke {
                    name: name.clone(),
                    device_ids,
                })
                .await
                .map_err(backend_error)?;
            return Ok(json!({"zone_id": zone_id, "name": name, "status": "created"}));
        }
        command => command,
    };
    let snapshot = snapshot(client).await?;
    let command = match command {
        ZoneCommand::List(page) => {
            let items = roster(client, &snapshot).await?;
            return collection_page(
                items.into_iter().map(|item| {
                    let key = format!(
                        "{}:{}",
                        item["target"]["host_endpoint_id"].as_str().unwrap_or_default(),
                        item["id"].as_str().unwrap_or_default()
                    );
                    (key, item)
                }),
                page,
                request_id,
                "items",
                json!({"authority":snapshot.authority}),
            );
        }
        ZoneCommand::Select { zone, host } => {
            let target = resolve_target(&roster(client, &snapshot).await?, &zone, host)?;
            client
                .set_current_zone(SetCurrentZoneInvoke { target: target.clone() })
                .await
                .map_err(|error| zone_access_error(Some(target.clone()), error))?;
            return Ok(json!({"zone_id":target.zone_id,"target":target,"status":"selected"}));
        }
        command => command,
    };
    let selector = match &command {
        ZoneCommand::Rename { zone, .. }
        | ZoneCommand::Delete { zone }
        | ZoneCommand::AddOutput { zone, .. }
        | ZoneCommand::RemoveOutput { zone, .. }
        | ZoneCommand::SetChannels { zone, .. }
        | ZoneCommand::SetTransport { zone, .. }
        | ZoneCommand::SetSource { zone, .. }
        | ZoneCommand::SetMixing { zone, .. } => zone,
        _ => unreachable!("create/list returned above"),
    };
    let zone = resolve(&snapshot, selector)?;
    let id = zone.id.clone();
    let mut name = zone.name.clone();
    let status = match command {
        ZoneCommand::Rename { name: new_name, .. } => {
            let new_name = lianyin_share::user_text::normalize_required_name(&new_name)
                .map_err(|error| invalid_argument(error.to_string()))?;
            client
                .rename_zone(RenameZoneInvoke {
                    zone_id: id.clone(),
                    name: new_name.clone(),
                })
                .await
                .map_err(backend_error)?;
            name = new_name;
            "updated"
        }
        ZoneCommand::Delete { .. } => {
            client
                .delete_zone(DeleteZoneInvoke { zone_id: id.clone() })
                .await
                .map_err(backend_error)?;
            "deleted"
        }
        ZoneCommand::AddOutput {
            device_id,
            allow_provider_view,
            ..
        } => {
            let outcome = client
                .add_device_to_zone(AddDeviceToZoneInvoke {
                    zone_id: id.clone(),
                    device_id,
                    allow_provider_view,
                })
                .await
                .map_err(backend_error)?;
            use lianyin_share::structs::zone_control::ZoneOutputJoinOutcome;
            return Ok(match outcome {
                ZoneOutputJoinOutcome::Attached => json!({"zone_id":id,"name":name,"status":"updated"}),
                ZoneOutputJoinOutcome::ProviderJoinConsentRequired => {
                    json!({"zone_id":id,"name":name,"status":"provider_view_consent_required"})
                }
                ZoneOutputJoinOutcome::Pending(request) => {
                    let status = if matches!(
                        request.status,
                        lianyin_share::structs::zone_control::ZoneJoinStatus::AwaitingConsent
                    ) {
                        "pending_approval"
                    } else {
                        "preparing_output"
                    };
                    json!({"zone_id":id,"name":name,"status":status,"request":request})
                }
                ZoneOutputJoinOutcome::JoinedOutputUnavailable(request) => {
                    json!({"zone_id":id,"name":name,"status":"joined_output_unavailable","request":request})
                }
            });
        }
        ZoneCommand::RemoveOutput { device_id, .. } => {
            if !zone.devices.contains(&device_id) {
                return Err(invalid_argument(
                    "Output is not in this region; select an output or quote the complete output ID.",
                )
                .with_details(CliErrorDetails::OutputNotInRegion { zone_id: id, device_id }));
            }
            client
                .remove_device_from_zone(RemoveDeviceFromZoneInvoke {
                    zone_id: id.clone(),
                    device_id,
                })
                .await
                .map_err(backend_error)?;
            "updated"
        }
        ZoneCommand::SetMixing {
            background_percent,
            latency_limit,
            ..
        } => {
            let mut settings = client
                .get_zone_audio_inputs(GetZoneAudioInputsInvoke { zone_id: id.clone() })
                .await
                .map_err(backend_error)?
                .mixing;
            if let Some(percent) = background_percent {
                settings.background_percent = percent;
            }
            if let Some(limit) = latency_limit {
                settings.latency_limit = limit;
            }
            let inputs = client
                .set_zone_mixing(SetZoneMixingInvoke { zone_id: id, settings })
                .await
                .map_err(backend_error)?;
            return Ok(json!({"name": name, "zone_id": inputs.zone_id, "status": "updated", "mixing": inputs.mixing}));
        }
        ZoneCommand::SetChannels { .. } | ZoneCommand::SetTransport { .. } | ZoneCommand::SetSource { .. } => {
            use lianyin_share::structs::player_state::ZonePreference;
            let preference = match command {
                ZoneCommand::SetChannels { changes, .. } => ZonePreference::Channels(changes),
                ZoneCommand::SetTransport { preference, .. } => ZonePreference::Transport(preference),
                ZoneCommand::SetSource { preference, .. } => ZonePreference::Source(preference),
                _ => unreachable!(),
            };
            let result = client
                .set_zone_preference(SetZonePreferenceInvoke {
                    control_authority_revision: snapshot.authority.control_authority_revision,
                    zone_id: id.clone(),
                    preference,
                })
                .await
                .map_err(backend_error)?;
            match result {
                SetZonePreferenceOutcome::Accepted { snapshot, issues } => {
                    return Ok(
                        json!({"zone_id": snapshot.zone_id, "name": name, "status": "updated", "sync": snapshot, "issues": issues}),
                    );
                }
                SetZonePreferenceOutcome::Rejected { reason } => {
                    return Err(backend_error(format!(
                        "Region preference could not be updated ({reason:?})."
                    )));
                }
            }
        }
        _ => unreachable!("create/list returned above"),
    };
    Ok(json!({"zone_id": id, "name": name, "status": status}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::contract::CollectionPage;

    #[test]
    fn cli_zone_shared_target_resolution_and_paging_preserve_host() {
        let host_a: EndpointId = iroh::SecretKey::generate().public();
        let host_b: EndpointId = iroh::SecretKey::generate().public();
        let targets = [host_a, host_b].map(|host_endpoint_id| ZoneTarget {
            host_endpoint_id,
            zone_id: "same-id".into(),
        });
        let items = targets
            .iter()
            .map(|target| json!({"id":target.zone_id,"name":"Room","target":target}))
            .collect::<Vec<_>>();
        for selector in ["same-id", "Room"] {
            let error = resolve_target(&items, selector, None).unwrap_err();
            assert!(
                matches!(error.details, Some(CliErrorDetails::AmbiguousRegion { candidates }) if candidates.len() == 2 && candidates.iter().all(|candidate| candidate.target.is_some()))
            );
            assert_eq!(resolve_target(&items, selector, Some(host_b)).unwrap(), targets[1]);
        }
        let entries = || {
            targets
                .iter()
                .map(|target| (members::target_key(target), target.clone()))
        };
        let first = collection_page(
            entries(),
            CollectionPage { cursor: None, limit: 1 },
            "page",
            "items",
            json!({}),
        )
        .unwrap();
        let second = collection_page(
            entries(),
            CollectionPage {
                cursor: first["next_cursor"].as_str().map(str::to_owned),
                limit: 1,
            },
            "page",
            "items",
            json!({}),
        )
        .unwrap();
        assert_ne!(
            first["items"][0]["host_endpoint_id"],
            second["items"][0]["host_endpoint_id"]
        );
        assert_eq!(second["has_more"], false);
        let legacy: ZoneCommand = serde_json::from_value(json!({"select":{"zone":"Room"}})).unwrap();
        assert_eq!(
            legacy,
            ZoneCommand::Select {
                zone: "Room".into(),
                host: None
            }
        );
    }

    #[tokio::test]
    async fn cli_zone_member_adapter_preserves_request_and_typed_failure() {
        let target = ZoneTarget {
            host_endpoint_id: iroh::SecretKey::generate().public(),
            zone_id: "room".into(),
        };
        let request_id = uuid::Uuid::from_u128(41);
        let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
        let client = InvokeClient::new(sender);
        let expected = target.clone();
        let backend = tokio::spawn(async move {
            match invokes.recv().await.unwrap() {
                Ivk::CancelZoneJoin(reply, params) => {
                    assert_eq!(params.target, expected);
                    assert_eq!(params.request_id, request_id);
                    reply.send(Err(ZoneAccessError::NotMember.into())).unwrap();
                }
                _ => panic!("expected cancel of the original request"),
            }
        });
        let error = dispatch(
            &client,
            ZoneCommand::CancelJoin {
                target: target.clone(),
                request_id,
            },
            "cancel",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error.details, Some(CliErrorDetails::ZoneAccess { target:Some(actual), failure:ZoneAccessError::NotMember }) if actual == target)
        );
        backend.await.unwrap();
        // Policy for a remote output changes this backend's provider-consent setting.
        let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
        let client = InvokeClient::new(sender);
        let device_id = format!("remote:{}:speaker", target.host_endpoint_id);
        let expected_device = device_id.clone();
        let backend = tokio::spawn(async move {
            let Ivk::GetOutputDevices(reply) = invokes.recv().await.unwrap() else {
                panic!("output roster")
            };
            reply
                .send(Ok(vec![
                    serde_json::from_value(json!({
                        "id":expected_device,"name":"Speaker","device_type":"Speaker",
                        "sample_rate":null,"channels":2,"is_default":false,"status":"Connected",
                        "current_zone_id":"","endpoint_id":target.host_endpoint_id,"candidate_online":true
                    }))
                    .unwrap(),
                ]))
                .unwrap();
            let Ivk::SetDeviceZoneJoinPolicy(reply, params) = invokes.recv().await.unwrap() else {
                panic!("remote policy must be forwarded")
            };
            assert_eq!(params.device_id, expected_device);
            assert!(params.enabled);
            reply
                .send(Ok(lianyin_share::structs::zone_control::DeviceZoneJoinPolicy {
                    require_zone_membership: false,
                    allow_provider_join_zone: true,
                }))
                .unwrap();
        });
        let policy = super::super::output::dispatch(
            &client,
            crate::cli::contract::OutputCommand::SetJoinPolicy {
                device_id,
                enabled: true,
            },
            "policy",
        )
        .await
        .unwrap();
        assert_eq!(policy["allow_provider_join_zone"], true);
        backend.await.unwrap();
    }
}

#[cfg(test)]
mod dispatch_tests;
