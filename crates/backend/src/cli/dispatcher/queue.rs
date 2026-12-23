use lianyin_share::structs::{invoke::*, zone_control::*};
use serde_json::{Value, json};

use super::{backend_error, to_value, validate_page, zone};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CliError, CliErrorCode, CliErrorDetails, QueueCommand},
    invoke_client::InvokeClient,
};

async fn browse_queue(client: &InvokeClient, target: &ZoneTarget, id: Option<String>) -> Result<String, CliError> {
    if let Some(id) = id {
        return Ok(id);
    }
    client
        .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
        .await
        .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?
        .browse_queue_id
        .ok_or_else(|| backend_error("No queue is selected; use queue list and queue select."))
}

async fn edit_target(
    client: &InvokeClient,
    selector: Option<&str>,
    host: Option<lianyin_share::EndpointId>,
) -> Result<(ZoneTarget, Option<RemoteZonePlaybackAuthority>), CliError> {
    if host.is_some() && selector.is_none() {
        return Err(super::invalid_argument("--host requires --zone"));
    }
    let plane = zone::snapshot(client).await?;
    let target = match selector {
        Some(selector) => zone::resolve_target(&zone::roster(client, &plane).await?, selector, host)?,
        None => plane
            .authority
            .authority
            .target()
            .cloned()
            .ok_or_else(|| super::invalid_argument("No region is selected"))?,
    };
    let remote = if plane.authority.local_endpoint_id == Some(target.host_endpoint_id) {
        None
    } else {
        let shared = client
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await
            .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
        let member = shared
            .members
            .iter()
            .find(|member| Some(member.endpoint_id) == plane.authority.local_endpoint_id)
            .ok_or_else(|| backend_error("Zone membership missing from snapshot"))?;
        Some(RemoteZonePlaybackAuthority {
            host_runtime_epoch: shared.host_runtime_epoch,
            membership_id: member.membership_id,
        })
    };
    Ok((target, remote))
}

pub(super) fn edit_error(error: anyhow::Error) -> CliError {
    if let Some(attempt) = error.downcast_ref::<ZoneQueueEditAttemptError>() {
        let code = match &attempt.failure {
            ZoneEditInputFailure::Unconfirmed(_) => CliErrorCode::Indeterminate,
            ZoneEditInputFailure::Cancelled => CliErrorCode::Cancelled,
            _ => CliErrorCode::BackendError,
        };
        CliError::new(code, attempt.to_string()).with_details(CliErrorDetails::ZoneQueueEdit {
            queue: attempt.queue.clone(),
            operation_id: attempt.operation_id,
            failure: attempt.failure.clone(),
        })
    } else if let Some(attempt) = error.downcast_ref::<ZoneWorkspaceEditAttemptError>() {
        let code = match &attempt.failure {
            ZoneEditInputFailure::Unconfirmed(_) => CliErrorCode::Indeterminate,
            ZoneEditInputFailure::Cancelled => CliErrorCode::Cancelled,
            _ => CliErrorCode::BackendError,
        };
        CliError::new(code, attempt.to_string()).with_details(CliErrorDetails::ZoneWorkspaceEdit {
            target: attempt.target.clone(),
            operation_id: attempt.operation_id,
            failure: attempt.failure.clone(),
        })
    } else {
        backend_error(error)
    }
}

pub(super) fn edit_value(outcome: ZoneQueueEditOutcome) -> Result<Value, CliError> {
    if let Err(error) = &outcome.receipt.result {
        return Err(
            CliError::new(CliErrorCode::BackendError, error.to_string()).with_details(CliErrorDetails::ZoneQueueEdit {
                queue: outcome.receipt.queue.clone(),
                operation_id: Some(outcome.receipt.operation_id),
                failure: ZoneEditInputFailure::Rejected(error.clone()),
            }),
        );
    }
    to_value(outcome)
}

fn workspace_edit_value(outcome: ZoneWorkspaceEditOutcome) -> Result<Value, CliError> {
    if let Err(error) = &outcome.receipt.result {
        return Err(
            CliError::new(CliErrorCode::BackendError, error.to_string()).with_details(
                CliErrorDetails::ZoneWorkspaceEdit {
                    target: outcome.receipt.target.clone(),
                    operation_id: Some(outcome.receipt.operation_id),
                    failure: ZoneEditInputFailure::Rejected(error.clone()),
                },
            ),
        );
    }
    to_value(outcome)
}

async fn workspace_revision(
    client: &InvokeClient,
    target: &ZoneTarget,
    expected: Option<u64>,
) -> Result<u64, CliError> {
    if let Some(revision) = expected {
        return Ok(revision);
    }
    Ok(client
        .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
        .await
        .map_err(backend_error)?
        .directory
        .revision)
}

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: QueueCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    match command {
        QueueCommand::List {
            zone: selector,
            host,
            offset,
            limit,
        } => {
            validate_page(limit)?;
            let target = zone::target(client, selector.as_deref(), host).await?;
            let workspace = client
                .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
                .await
                .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
            let total = workspace.directory.queues.len();
            let items: Vec<_> = workspace
                .directory
                .queues
                .iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect();
            ResponseBudget::new(request_id)?.fit_prefix(items.len(), |count| {
                let next = u64::from(offset) + count as u64;
                let has_more = count > 0 && next < total as u64;
                json!({"target":target,"zone_id": target.zone_id, "workspace_revision": workspace.directory.revision, "current_queue_id": workspace.browse_queue_id, "items": &items[..count], "total": total, "has_more": has_more, "next_offset": has_more.then_some(next)})
            })
        }
        QueueCommand::Tracks {
            queue_id,
            zone: selector,
            host,
            expected_version,
            offset,
            limit,
        } => {
            validate_page(limit)?;
            let target = zone::target(client, selector.as_deref(), host).await?;
            let queue_id = browse_queue(client, &target, queue_id).await?;
            let page = client
                .get_zone_queue_window(GetZoneQueueWindowInvoke {
                    after_entry_id: None,
                    target: target.clone(),
                    queue_id: queue_id.clone(),
                    offset,
                    limit,
                    expected_version,
                })
                .await
                .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
            // Trim the one consistent snapshot to the CLI response budget; do
            // not reread a potentially newer queue to find a smaller page.
            ResponseBudget::new(request_id)?.fit_prefix(page.items.len(), |count| {
                let next = u64::from(offset) + count as u64;
                let has_more = count > 0 && next < page.total;
                json!({"target":target,"queue_id":queue_id,"items":&page.items[..count],
                    "total":page.total,"has_more":has_more,"next_offset":has_more.then_some(next),
                    "version":page.version,"resume_entry_id":page.resume_entry_id,"editable_authority":page.editable_authority})
            })
        }
        QueueCommand::Select {
            queue_id,
            zone: selector,
            host,
        } => {
            let target = zone::target(client, selector.as_deref(), host).await?;
            client
                .set_zone_browse_queue(SetZoneBrowseQueueInvoke {
                    target: target.clone(),
                    queue_id: queue_id.clone(),
                })
                .await
                .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
            Ok(json!({"target":target,"zone_id":target.zone_id,"queue_id":queue_id,"browse_queue_id":queue_id}))
        }
        QueueCommand::Add {
            zone: selector,
            host,
            source,
            queue_id,
            position,
        } => {
            let (zone_target, remote) = edit_target(client, selector.as_deref(), host).await?;
            let queue_id = browse_queue(client, &zone_target, queue_id).await?;
            edit_value(
                client
                    .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
                        source,
                        zone_target,
                        remote,
                        queue_id,
                        position,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Remove {
            zone: selector,
            host,
            entry_id,
            queue_id,
        } => {
            let (zone_target, remote) = edit_target(client, selector.as_deref(), host).await?;
            let queue_id = browse_queue(client, &zone_target, queue_id).await?;
            let result = client
                .remove_playlist_track(RemovePlaylistTrackInvoke {
                    zone_target,
                    remote,
                    playlist_id: queue_id.clone(),
                    entry_id: entry_id.clone(),
                })
                .await
                .map_err(edit_error)?;
            let mut result = edit_value(result)?;
            result["queue_id"] = json!(queue_id);
            result["entry_id"] = json!(entry_id);
            Ok(result)
        }
        QueueCommand::Move {
            zone: selector,
            host,
            context,
            entry_id,
            queue_id,
            target,
        } => {
            let (zone_target, remote) = edit_target(client, selector.as_deref(), host).await?;
            let queue_id = browse_queue(client, &zone_target, queue_id).await?;
            let authority_guard = if let Some(context) = context {
                context
            } else {
                let page = client
                    .get_zone_queue_window(GetZoneQueueWindowInvoke {
                        after_entry_id: None,
                        target: zone_target.clone(),
                        queue_id: queue_id.clone(),
                        offset: 0,
                        limit: 1,
                        expected_version: None,
                    })
                    .await
                    .map_err(backend_error)?;
                page.editable_authority
                    .ok_or_else(|| backend_error("Queue is not ready for editing; use queue tracks."))?
                    .authority_guard()
            };
            edit_value(
                client
                    .move_playlist_entry(MovePlaylistEntryInvoke {
                        zone_target,
                        remote,
                        queue_id,
                        moved_entry_id: entry_id,
                        target,
                        authority_guard,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Rename {
            zone: selector,
            host,
            expected_name,
            queue_id,
            name,
        } => {
            let (zone_target, remote) = edit_target(client, selector.as_deref(), host).await?;
            let expected_name = match expected_name {
                Some(name) => name,
                None => {
                    client
                        .get_zone_queues(GetZoneQueuesInvoke {
                            target: zone_target.clone(),
                        })
                        .await
                        .map_err(backend_error)?
                        .directory
                        .queues
                        .into_iter()
                        .find(|queue| queue.id == queue_id)
                        .ok_or_else(|| backend_error("Queue no longer exists"))?
                        .name
                }
            };
            edit_value(
                client
                    .rename_playlist(RenamePlaylistInvoke {
                        zone_target,
                        remote,
                        expected_name,
                        playlist_id: queue_id,
                        name,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Delete {
            zone,
            host,
            expected_revision,
            queue_id,
        } => {
            let (zone_target, remote) = edit_target(client, zone.as_deref(), host).await?;
            let expected_revision = workspace_revision(client, &zone_target, expected_revision).await?;
            workspace_edit_value(
                client
                    .delete_playlist(DeletePlaylistInvoke {
                        zone_target,
                        remote,
                        expected_revision,
                        playlist_id: queue_id,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Reorder {
            zone,
            host,
            expected_revision,
            queue_id,
            before_queue_id,
        } => {
            let (zone_target, remote) = edit_target(client, zone.as_deref(), host).await?;
            let expected_revision = workspace_revision(client, &zone_target, expected_revision).await?;
            workspace_edit_value(
                client
                    .move_zone_workspace_queue(MoveZoneWorkspaceQueueInvoke {
                        zone_target,
                        remote,
                        expected_revision,
                        playlist_id: queue_id,
                        before_queue_id,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::ClearOthers {
            zone,
            host,
            expected_revision,
            keep_queue_id,
        } => {
            let (zone_target, remote) = edit_target(client, zone.as_deref(), host).await?;
            let keep_playlist_id = browse_queue(client, &zone_target, keep_queue_id).await?;
            let expected_revision = workspace_revision(client, &zone_target, expected_revision).await?;
            workspace_edit_value(
                client
                    .delete_other_zone_queues(DeleteOtherZoneQueuesInvoke {
                        zone_target,
                        remote,
                        expected_revision,
                        keep_playlist_id,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Copy {
            queue_id,
            source_zone,
            source_host,
            expected_version,
            zone: selector,
            host,
            expected_revision,
            name,
        } => {
            let source = ZoneQueueRef {
                target: zone::target(client, source_zone.as_deref(), source_host).await?,
                queue_id,
            };
            let (target, remote) = edit_target(client, Some(&selector), host).await?;
            if source.target == target {
                return Err(super::invalid_argument(
                    "Choose a different destination Zone with --to-zone or --to-host.",
                ));
            }
            let expected_revision = workspace_revision(client, &target, expected_revision).await?;
            workspace_edit_value(
                client
                    .copy_playlist_visible_order_to_zone(CopyPlaylistVisibleOrderToZoneInvoke {
                        source,
                        expected_version,
                        target,
                        remote,
                        expected_revision,
                        name,
                    })
                    .await
                    .map_err(edit_error)?,
            )
        }
        QueueCommand::Save {
            zone,
            host,
            queue_id,
            expected_version,
            name,
        } => {
            let target = zone::target(client, zone.as_deref(), host).await?;
            to_value(
                client
                    .save_playlist_as_musiclist(SavePlaylistAsMusiclistInvoke {
                        queue: ZoneQueueRef {
                            target: target.clone(),
                            queue_id,
                        },
                        name,
                        expected_version,
                    })
                    .await
                    .map_err(|error| zone::zone_access_error(Some(target), error))?,
            )
        }
    }
}
