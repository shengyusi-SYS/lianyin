use lianyin_share::structs::{
    invoke::*,
    music::MusicListEntryId,
    music_list::{SortField, SortOrder},
};
use lianyin_share::{
    EndpointId,
    structs::zone_control::{ZoneCommand as DirectCommand, ZoneEntryIntent, ZoneQueueRef, ZoneSharedSnapshot},
};
use serde_json::{Value, json};

use super::{
    backend_error, invalid_argument,
    page::{collection_page, offset_page},
    to_value, validate_page, zone,
};
use crate::cli::{
    budget::ResponseBudget,
    contract::{CliError, CliErrorCode, CollectionTrack, PlaybackCommand, PlaybackSource},
    invoke_client::InvokeClient,
};

fn playback_error(error: anyhow::Error) -> CliError {
    use lianyin_share::structs::zone_control::{ZoneCommandAttemptError, ZoneInputFailure};
    let source_sharing = error
        .downcast_ref::<lianyin_share::structs::zone_control::ZoneSourceSharingHint>()
        .cloned();
    let mut mapped = if let Some(attempt) = error.downcast_ref::<ZoneCommandAttemptError>() {
        let code = match &attempt.failure {
            ZoneInputFailure::Unconfirmed(_) => CliErrorCode::Indeterminate,
            ZoneInputFailure::Cancelled => CliErrorCode::Cancelled,
            _ => CliErrorCode::BackendError,
        };
        CliError::new(code, attempt.to_string()).with_details(crate::cli::contract::CliErrorDetails::ZoneCommand {
            target: attempt.target.clone(),
            operation_id: attempt.operation_id,
            failure: attempt.failure.clone(),
        })
    } else if error.downcast_ref::<PlaybackActionCancelled>().is_some() {
        CliError::new(CliErrorCode::Cancelled, "Playback request was superseded.")
    } else {
        // Preserve the underlying error text when the advisory is an anyhow context.
        if source_sharing.is_some() {
            backend_error(
                error
                    .chain()
                    .nth(1)
                    .map(|cause| cause.to_string())
                    .unwrap_or_else(|| error.to_string()),
            )
        } else {
            backend_error(error)
        }
    };
    mapped.source_sharing = source_sharing;
    mapped
}

pub(super) async fn dispatch(
    client: &InvokeClient,
    command: PlaybackCommand,
    request_id: &str,
) -> Result<Value, CliError> {
    let command = match command {
        PlaybackCommand::PlayResource {
            zone: selector,
            from,
            resource,
            behavior,
        } => {
            let zone_id = match selector {
                Some(zone) => Some(zone::target_id(client, Some(&zone)).await?),
                None => None,
            };
            let id = super::resource::source_id(client, &resource, from).await?;
            return to_value(
                client
                    .play_audio_source(PlayAudioSourceInvoke {
                        zone_id,
                        source: AudioSourceSelection::Saved { id, endpoint_id: from },
                        behavior,
                    })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::PlayFile {
            host,
            zone: selector,
            path,
            behavior,
        } => {
            let target = zone::target(client, Some(&selector), host).await?;
            return to_value(
                client
                    .play_audio_file(PlayAudioFileInvoke {
                        host: Some(target.host_endpoint_id),
                        zone_id: target.zone_id,
                        path,
                        behavior,
                    })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::PlayUrl { zone: selector, url } => {
            let zone_id = zone::target_id(client, Some(&selector)).await?;
            return to_value(
                client
                    .play_audio_source(PlayAudioSourceInvoke {
                        zone_id: Some(zone_id),
                        source: AudioSourceSelection::Location {
                            location: lianyin_share::structs::audio_input::AudioSourceLocation::Url { url },
                        },
                        behavior: None,
                    })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::OpenPcm {
            host, zone: selector, ..
        } => {
            let target = zone::target(client, Some(&selector), host).await?;
            return to_value(
                client
                    .local_audio_receiver(LocalAudioReceiverInvoke {
                        target,
                        action: ReceiverAction::Start,
                    })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::Receiver {
            host,
            zone: selector,
            action,
        } => {
            let target = zone::target(client, Some(&selector), host).await?;
            return to_value(
                client
                    .local_audio_receiver(LocalAudioReceiverInvoke { target, action })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::Inputs { zone: selector } => {
            let zone_id = zone::target_id(client, Some(&selector)).await?;
            return to_value(
                client
                    .get_zone_audio_inputs(GetZoneAudioInputsInvoke { zone_id })
                    .await
                    .map_err(backend_error)?,
            );
        }
        PlaybackCommand::Input {
            host,
            zone: selector,
            id,
        } => {
            let target = zone::target(client, Some(&selector), host).await?;
            return to_value(
                client
                    .get_audio_input(GetAudioInputInvoke {
                        host: Some(target.host_endpoint_id),
                        zone_id: target.zone_id,
                        id,
                    })
                    .await
                    .map_err(backend_error)?,
            );
        }
        PlaybackCommand::StopInput {
            host,
            zone: selector,
            id,
        } => {
            let target = zone::target(client, Some(&selector), host).await?;
            return to_value(
                client
                    .stop_audio_input(StopAudioInputInvoke {
                        host: Some(target.host_endpoint_id),
                        zone_id: target.zone_id,
                        id,
                    })
                    .await
                    .map_err(playback_error)?,
            );
        }
        PlaybackCommand::Status { zone: selector, host } => return status(client, selector.as_deref(), host).await,
        PlaybackCommand::Collections(page) => {
            let mut collections = client.get_musiclists_meta().await.map_err(backend_error)?;
            collections.extend(
                client
                    .get_favorited_musiclists()
                    .await
                    .map_err(backend_error)?
                    .into_iter()
                    .map(|favorite| favorite.meta),
            );
            return collection_page(
                collections.into_iter().map(|item| (item.music_list.id.clone(), item)),
                page,
                request_id,
                "items",
                json!({}),
            );
        }
        PlaybackCommand::CollectionTracks {
            collection_id,
            offset,
            limit,
        } => {
            validate_page(limit)?;
            return ResponseBudget::new(request_id)?
                .fit_query(limit, |limit| {
                    let collection_id = collection_id.clone();
                    async move {
                        let page = client
                            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                                musiclist_id: collection_id,
                                offset,
                                limit,
                            })
                            .await
                            .map_err(backend_error)?;
                        let count = page.items.len();
                        let has_more = page.has_more;
                        let data = super::local_selections(to_value(&page)?, page.items.iter().map(|e| &e.music));
                        Ok((count, offset_page(data, offset, count, has_more)?))
                    }
                })
                .await;
        }
        PlaybackCommand::Play {
            source,
            selection,
            zone: selector,
            host,
            guard,
        } => {
            let guard = match guard {
                Some(guard) if selector.is_none() && host.is_none() => guard,
                Some(_) => {
                    return Err(invalid_argument(
                        "A captured playback guard cannot be combined with --zone/--host",
                    ));
                }
                None if selector.is_none() && host.is_none() => {
                    client
                        .get_current_playback_control()
                        .await
                        .map_err(playback_error)?
                        .guard
                }
                None => {
                    let data = status(client, selector.as_deref(), host).await?;
                    serde_json::from_value(data["guard"].clone()).map_err(backend_error)?
                }
            };
            return to_value(play(client, source, guard, selection).await.map_err(playback_error)?);
        }
        command => command,
    };
    let (selector, host) = match &command {
        PlaybackCommand::Resume { zone, host }
        | PlaybackCommand::Pause { zone, host }
        | PlaybackCommand::Stop { zone, host }
        | PlaybackCommand::Toggle { zone, host }
        | PlaybackCommand::Next { zone, host }
        | PlaybackCommand::Previous { zone, host }
        | PlaybackCommand::Seek { zone, host, .. }
        | PlaybackCommand::Volume { zone, host, .. }
        | PlaybackCommand::Loop { zone, host, .. } => (zone.as_deref(), *host),
        _ => (None, None),
    };
    if host.is_some() && selector.is_none() {
        return Err(invalid_argument("--host requires --zone"));
    }
    if matches!(&command, PlaybackCommand::Volume { output: Some(_), .. }) && selector.is_none() {
        return Err(invalid_argument("--output requires --zone"));
    }
    if let Some(selector) = selector {
        let plane = zone::snapshot(client).await?;
        let target = zone::resolve_target(&zone::roster(client, &plane).await?, selector, host)?;
        let snapshot = client
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await
            .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
        let remote = if plane.authority.local_endpoint_id == Some(target.host_endpoint_id) {
            None
        } else {
            let member = snapshot
                .members
                .iter()
                .find(|member| Some(member.endpoint_id) == plane.authority.local_endpoint_id)
                .ok_or_else(|| backend_error("Zone membership missing from snapshot"))?;
            Some(RemoteZonePlaybackAuthority {
                host_runtime_epoch: snapshot.host_runtime_epoch,
                membership_id: member.membership_id,
            })
        };
        let command = match command {
            PlaybackCommand::Resume { .. } => DirectCommand::Play,
            PlaybackCommand::Pause { .. } => DirectCommand::Pause,
            PlaybackCommand::Stop { .. } => DirectCommand::Stop,
            PlaybackCommand::Next { .. } => DirectCommand::Next,
            PlaybackCommand::Previous { .. } => DirectCommand::Previous,
            PlaybackCommand::Toggle { .. } => match snapshot.playback_intent {
                lianyin_share::structs::player_state::PlaybackState::Playing
                | lianyin_share::structs::player_state::PlaybackState::Buffering => DirectCommand::Pause,
                lianyin_share::structs::player_state::PlaybackState::Pausing => {
                    return Err(backend_error("Zone is pausing; wait for its next state"));
                }
                _ => DirectCommand::Play,
            },
            PlaybackCommand::Seek { position_ms, .. } => DirectCommand::Seek {
                position_ms,
                entry: snapshot_entry(&snapshot)
                    .ok_or_else(|| invalid_argument("No current playback entry to seek"))?,
            },
            PlaybackCommand::Volume { volume, output, .. } => {
                validate_volume(volume)?;
                let output = output
                    .as_deref()
                    .map(|selector| resolve_zone_output(&snapshot, selector))
                    .transpose()?;
                DirectCommand::SetVolume { volume, output }
            }
            PlaybackCommand::Loop { mode, .. } => DirectCommand::SetLoopMode { mode },
            _ => unreachable!("explicit transport only"),
        };
        return to_value(
            client
                .control_zone_playback(ControlZonePlaybackInvoke {
                    target,
                    remote,
                    command,
                })
                .await
                .map_err(playback_error)?,
        );
    }
    let GetCurrentPlaybackControlReturn { guard, entry, player } =
        client.get_current_playback_control().await.map_err(playback_error)?;
    if let PlaybackCommand::Order { mode } = command {
        let queue_id = player
            .music_list_id
            .ok_or_else(|| invalid_argument("No playback queue is selected"))?;
        let window = client
            .get_zone_queue_window(GetZoneQueueWindowInvoke {
                after_entry_id: None,
                target: guard.target.clone(),
                queue_id: queue_id.clone(),
                offset: 0,
                limit: 1,
                expected_version: None,
            })
            .await
            .map_err(super::queue::edit_error)?;
        let outcome = client
            .set_playback_order_mode(SetPlaybackOrderModeInvoke {
                guard,
                queue_id,
                expected_version: window.version,
                mode,
            })
            .await
            .map_err(super::queue::edit_error)?;
        return super::queue::edit_value(outcome);
    }
    let result = match command {
        PlaybackCommand::Resume { .. } => client.play_zone(PlayZoneInvoke { guard }).await,
        PlaybackCommand::Pause { .. } => client.pause_zone(PauseZoneInvoke { guard }).await,
        PlaybackCommand::Stop { .. } => client.stop_zone(StopZoneInvoke { guard }).await,
        PlaybackCommand::Toggle { .. } => {
            client
                .switch_play_pause_music(SwitchPlayPauseMusicInvoke { guard })
                .await
        }
        PlaybackCommand::Next { .. } => client.next_music(NextMusicInvoke { guard }).await,
        PlaybackCommand::Previous { .. } => client.prev_music(PrevMusicInvoke { guard }).await,
        PlaybackCommand::Seek { position_ms, .. } => {
            client
                .seek_music(SeekMusicInvoke {
                    guard,
                    entry,
                    position_ms,
                })
                .await
        }
        PlaybackCommand::Volume { volume, .. } => {
            validate_volume(volume)?;
            client
                .set_zone_volume(SetZoneVolumeInvoke {
                    guard,
                    volume,
                    output: None,
                })
                .await
        }
        PlaybackCommand::Loop { mode, .. } => {
            client
                .set_playback_loop_mode(SetPlaybackLoopModeInvoke { guard, mode })
                .await
        }
        _ => unreachable!("queries, order mode and source playback returned above"),
    };
    to_value(result.map_err(playback_error)?)
}

fn resolve_zone_output(snapshot: &ZoneSharedSnapshot, selector: &str) -> Result<String, CliError> {
    if let Some(id) = snapshot.devices.iter().find(|id| id.as_str() == selector) {
        return Ok(id.clone());
    }
    let mut matching = snapshot.devices.iter().filter(|id| {
        snapshot
            .output_device_names
            .get(*id)
            .is_some_and(|name| name == selector)
    });
    let id = matching
        .next()
        .ok_or_else(|| invalid_argument(format!("Output {selector} was not found in this region.")))?;
    if matching.next().is_some() {
        return Err(invalid_argument(format!(
            "Several outputs are named {selector}; use an output ID."
        )));
    }
    Ok(id.clone())
}

fn validate_volume(volume: f32) -> Result<(), CliError> {
    if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
        return Err(invalid_argument("volume must be between 0 and 1"));
    }
    Ok(())
}

fn snapshot_entry(snapshot: &ZoneSharedSnapshot) -> Option<ZoneEntryIntent> {
    ZoneEntryIntent::from_player_state(&snapshot.player, Some(snapshot.input_id))
}

async fn status(client: &InvokeClient, selector: Option<&str>, host: Option<EndpointId>) -> Result<Value, CliError> {
    if host.is_some() && selector.is_none() {
        return Err(invalid_argument("--host requires --zone"));
    }
    let snapshot = zone::snapshot(client).await?;
    let target = match selector {
        Some(selector) => Some(zone::resolve_target(
            &zone::roster(client, &snapshot).await?,
            selector,
            host,
        )?),
        None => snapshot.authority.authority.target().cloned(),
    };
    let Some(target) = target else {
        return Ok(
            json!({"authority":snapshot.authority,"target":null,"zone_id":null,"player":null,"sync":null,"selected_queue_id":null}),
        );
    };
    let mut guard = PlaybackAuthorityGuard {
        target: target.clone(),
        control_authority_revision: snapshot.authority.control_authority_revision,
        authority_phase: if snapshot.authority.authority.target() == Some(&target)
            && matches!(
                snapshot.authority.authority,
                lianyin_share::structs::player_state::ZoneControlAuthorityState::Frozen { .. }
            ) {
            lianyin_share::structs::player_state::AuthorityLifecyclePhase::Frozen
        } else {
            lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active
        },
        remote: None,
    };
    let directory = client
        .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
        .await
        .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
    let queue_name = |id: Option<&str>| {
        directory
            .directory
            .queues
            .iter()
            .find(|queue| Some(queue.id.as_str()) == id)
            .map(|queue| queue.name.clone())
    };
    let selected_queue_name = queue_name(directory.browse_queue_id.as_deref());
    if Some(target.host_endpoint_id) != snapshot.authority.local_endpoint_id {
        let shared = client
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await
            .map_err(|error| zone::zone_access_error(Some(target.clone()), error))?;
        let member = shared
            .members
            .iter()
            .find(|member| Some(member.endpoint_id) == snapshot.authority.local_endpoint_id)
            .ok_or_else(|| backend_error("Zone membership missing from snapshot"))?;
        guard.remote = Some(RemoteZonePlaybackAuthority {
            host_runtime_epoch: shared.host_runtime_epoch,
            membership_id: member.membership_id,
        });
        let playing_queue_name = queue_name(shared.player.music_list_id.as_deref());
        return Ok(
            json!({"target":target,"zone_id":target.zone_id,"name":shared.name,"authority":snapshot.authority,
            "player":shared.player,"sync":shared.sync,"host_runtime_epoch":shared.host_runtime_epoch,"snapshot_revision":shared.snapshot_revision,
            "playback_intent":shared.playback_intent,"caller_capabilities":shared.caller_capabilities,"queues":shared.queues,
            "guard":guard,"selected_queue_id":directory.browse_queue_id,"selected_queue_name":selected_queue_name,"playing_queue_name":playing_queue_name}),
        );
    }
    let zone_id = target.zone_id.clone();
    let name = snapshot
        .zones
        .iter()
        .find(|zone| zone.id == zone_id)
        .map(|zone| &zone.name);
    let name_ambiguous = name.is_some_and(|name| snapshot.zones.iter().filter(|zone| &zone.name == name).count() > 1);
    let player = client
        .get_player_state(GetPlayerStateInvoke {
            zone_id: zone_id.clone(),
        })
        .await
        .map_err(backend_error)?;
    let mut sync = client
        .get_zone_sync_snapshot(GetZoneSyncSnapshotInvoke {
            zone_id: zone_id.clone(),
        })
        .await
        .map_err(backend_error)?;
    // Local player and sync reads are separate mailbox turns. A track may have
    // changed between them. Remote shared snapshots are already atomic.
    if sync
        .audio_path
        .as_ref()
        .is_some_and(|path| player.precise_progress.map(|progress| progress.execution_id) != Some(path.execution_id))
    {
        sync.audio_path = None;
    }
    let playing_queue_name = queue_name(player.music_list_id.as_deref());
    Ok(
        json!({"target":target,"zone_id": zone_id, "name": name, "name_ambiguous": name_ambiguous, "authority": snapshot.authority, "player": player, "sync": sync,
        "guard":guard,"selected_queue_id": directory.browse_queue_id, "selected_queue_name": selected_queue_name, "playing_queue_name": playing_queue_name}),
    )
}

fn source_sort() -> SourceSortDescriptor {
    SourceSortDescriptor {
        field: SortField::Title,
        order: SortOrder::Asc,
    }
}

async fn play(
    client: &InvokeClient,
    source: PlaybackSource,
    guard: PlaybackAuthorityGuard,
    selection: Option<lianyin_share::structs::music::TrackSelection>,
) -> anyhow::Result<PlaybackReceipt> {
    let (music_id, source_context, source_descriptor) = match source {
        PlaybackSource::Music { music_id } => (
            music_id,
            PlaySourceContext::AllSongs { music_ids: Vec::new() },
            Some(QueueSourceDescriptor::Complete(CompleteSourceDescriptor::AllSongs {
                filter: String::new(),
                personal: false,
                sort: source_sort(),
                visible_music_ids_hint: Vec::new(),
            })),
        ),
        PlaybackSource::Library {
            library_id,
            include_children,
            music_id,
        } => {
            let play_scope = if include_children {
                LibraryPlayScope::AllSubtree
            } else {
                LibraryPlayScope::Directory
            };
            let descriptor = CompleteSourceDescriptor::Library {
                library_id: library_id.clone(),
                include_children,
                play_scope,
                sort: source_sort(),
                visible_music_ids_hint: Vec::new(),
            };
            let Some(music_id) = music_id else {
                return client
                    .play_library(PlayLibraryInvoke {
                        guard,
                        library_id,
                        include_children,
                        music_ids: Vec::new(),
                        source_descriptor: Some(descriptor),
                        remote_context: None,
                    })
                    .await;
            };
            (
                music_id,
                PlaySourceContext::Library {
                    library_id,
                    play_scope,
                    music_ids: Vec::new(),
                },
                Some(QueueSourceDescriptor::Complete(descriptor)),
            )
        }
        PlaybackSource::Collection { collection_id, track } => {
            let (music_id, entry_id) = match track {
                None => {
                    return client
                        .play_musiclist(LianYinlistInvoke {
                            guard,
                            musiclist_id: collection_id,
                        })
                        .await;
                }
                Some(CollectionTrack::Music(music_id)) => (music_id, None),
                Some(CollectionTrack::Entry(entry_id)) => {
                    let entry = collection_entry(client, &collection_id, &entry_id).await?;
                    (entry.music_id, Some(entry_id))
                }
            };
            (
                music_id,
                PlaySourceContext::Musiclist {
                    musiclist_id: collection_id,
                    entry_id,
                },
                None,
            )
        }
        PlaybackSource::Queue {
            queue_id,
            source_target,
            expected_version,
            entry_id,
        } => {
            let source = ZoneQueueRef {
                target: source_target.unwrap_or_else(|| guard.target.clone()),
                queue_id: queue_id.clone(),
            };
            if source.target != guard.target {
                return client
                    .play_playlist(PlayPlaylistInvoke {
                        guard,
                        source,
                        expected_version,
                        entry_id,
                    })
                    .await;
            }
            let entry_id = match entry_id {
                Some(entry_id) => entry_id,
                None => client
                    .get_zone_queue_window(GetZoneQueueWindowInvoke {
                        after_entry_id: None,
                        target: guard.target.clone(),
                        queue_id: queue_id.clone(),
                        offset: 0,
                        limit: 1,
                        expected_version,
                    })
                    .await?
                    .resume_entry_id
                    .ok_or_else(|| anyhow::anyhow!("Queue is empty; use queue tracks."))?,
            };
            return client
                .control_zone_playback(ControlZonePlaybackInvoke {
                    target: guard.target,
                    remote: guard.remote,
                    command: DirectCommand::SelectEntry { queue_id, entry_id },
                })
                .await;
        }
    };
    client
        .play_music(LianYinInvoke {
            selection,
            music_id,
            guard,
            source_context,
            source_descriptor,
            remote_context: None,
        })
        .await
}

async fn collection_entry(
    client: &InvokeClient,
    collection_id: &str,
    selected: &MusicListEntryId,
) -> anyhow::Result<PlaylistTrackEntry> {
    let mut offset = 0;
    loop {
        let page = client
            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                musiclist_id: collection_id.into(),
                offset,
                limit: super::page::ORDERED_PAGE_LIMIT,
            })
            .await?;
        let count = page.items.len();
        if let Some(entry) = page.items.into_iter().find(|entry| &entry.entry_id == selected) {
            return Ok(entry);
        }
        if !page.has_more || count == 0 {
            anyhow::bail!("Collection entry was not found; use playback collection-tracks.");
        }
        offset = offset
            .checked_add(u32::try_from(count)?)
            .ok_or_else(|| anyhow::anyhow!("collection offset overflow"))?;
    }
}

#[cfg(test)]
mod source_sharing_tests {
    use super::*;
    use lianyin_share::structs::zone_control::*;

    #[test]
    fn playback_failure_keeps_source_hint_and_command_identity() {
        let target = crate::test_harness::zone_target("host-zone");
        let operation_id = ZoneOperationId {
            session: ZoneInputSession {
                host_runtime_epoch: uuid::Uuid::nil(),
                session_id: uuid::Uuid::nil(),
                membership_id: uuid::Uuid::nil(),
            },
            domain: ZoneCommandDomain::Transport,
            sequence: 4,
        };
        let hint = ZoneSourceSharingHint {
            target: target.clone(),
            host_name: "Host".into(),
            missing_permissions: true,
            unshared_music_count: 2,
        };
        let error = anyhow::Error::new(ZoneCommandAttemptError {
            target: target.clone(),
            operation_id: Some(operation_id),
            failure: ZoneInputFailure::Unconfirmed("completion unavailable".into()),
        })
        .context(hint.clone());
        let mapped = playback_error(error);
        assert_eq!(mapped.code, CliErrorCode::Indeterminate);
        assert_eq!(mapped.source_sharing, Some(hint));
        assert!(
            matches!(mapped.details, Some(crate::cli::contract::CliErrorDetails::ZoneCommand { target: actual, operation_id: Some(id), failure: ZoneInputFailure::Unconfirmed(reason) }) if actual == target && id == operation_id && reason == "completion unavailable")
        );
    }
}
