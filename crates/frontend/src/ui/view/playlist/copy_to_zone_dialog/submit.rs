//! A displayed capability is a hint. Re-read authority and directory revision
//! for the single chosen destination before issuing the write.
use super::*;
use bevy::{ui::InteractionDisabled, ui_widgets::Activate};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::{CopyPlaylistVisibleOrderToZoneInvoke, GetZoneQueuesInvoke, RemoteZonePlaybackAuthority},
    zone_control::ZoneEditError,
};
use ui_widget::controls::toast::ShowToast;

pub(super) fn activate(event: On<Activate>, mut commands: Commands) {
    let button = event.event_target();
    commands.queue(move |world: &mut World| submit(world, button));
}

fn submit(world: &mut World, button: Entity) {
    let Some(row) = world.get::<CopyTarget>(button) else {
        return;
    };
    let root = row.dialog;
    let Some(dialog) = world.get::<CopyPlaylistToZoneDialogOverlay>(root) else {
        return;
    };
    if world.get::<InteractionDisabled>(button).is_some()
        || world.get::<ui_widget::ManagedDialogClose>(root).is_some()
        || world
            .get_resource::<PlaylistDragState>()
            .is_some_and(PlaylistDragState::is_busy)
    {
        return;
    }
    let owner = dialog.owner;
    let ready = world
        .get::<PlaylistCurrentSort>(owner)
        .is_some_and(|current| current.playlist_id == dialog.source.queue_id && current.write_gate.is_ready());
    let source = resolve_copy_to_zone_source_context(world.get::<PlaylistPageSourceContext>(owner));
    if !surface::is_active(world, owner)
        || source.as_ref() != Some(&dialog.source)
        || !world
            .get::<QueueWindowState>(owner)
            .is_some_and(|window| window.version == dialog.version)
    {
        world.despawn(root);
        world.trigger(warning_event("playlist-copy-to-zone-changed"));
        return;
    }
    if !ready {
        world.despawn(root);
        world.trigger(warning_event("playlist-copy-to-zone-failed"));
        return;
    }
    let source = dialog.source.clone();
    let expected_version = dialog.version.clone();
    let local = dialog.local;
    let name = dialog.name.clone();
    let destination = row.clone();
    choices::submitting(world, root, true);
    choices::caption(world, button, "playlist-copy-submitting");
    choices::error(world, root, None);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let result = copy(ivk, local, source, expected_version, name, &destination.target).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| settle(world, button, destination, result));
        Ok(queue)
    }));
}

async fn copy(
    ivk: crate::invoke_sender::InvokeSender,
    local: EndpointId,
    source: ZoneQueueRef,
    expected_version: ZoneQueueReadVersion,
    name: String,
    target: &ZoneTarget,
) -> anyhow::Result<(String, bool)> {
    let remote = if target.host_endpoint_id == local {
        None
    } else {
        let snapshot = ivk
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await?;
        anyhow::ensure!(snapshot.target == *target, ZoneAccessError::InvalidRequest);
        anyhow::ensure!(
            snapshot.caller_capabilities.allows(Permissions::ZONE_QUEUE_EDIT),
            ZoneAccessError::CapabilityDenied
        );
        let member = snapshot
            .members
            .iter()
            .find(|member| member.endpoint_id == local)
            .ok_or(ZoneAccessError::NotMember)?;
        Some(RemoteZonePlaybackAuthority {
            host_runtime_epoch: snapshot.host_runtime_epoch,
            membership_id: member.membership_id,
        })
    };
    let directory = ivk
        .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
        .await?;
    anyhow::ensure!(directory.directory.target == *target, ZoneAccessError::InvalidRequest);
    let outcome = ivk
        .copy_playlist_visible_order_to_zone(CopyPlaylistVisibleOrderToZoneInvoke {
            source,
            expected_version: Some(expected_version),
            target: target.clone(),
            remote,
            expected_revision: directory.directory.revision,
            name: Some(name),
        })
        .await?;
    anyhow::ensure!(outcome.receipt.target == *target, ZoneAccessError::InvalidRequest);
    let commit = outcome.receipt.result.map_err(anyhow::Error::new)?;
    let created = commit.created_queue.ok_or(ZoneAccessError::InvalidRequest)?;
    Ok((created.queue.name, outcome.issues.is_empty()))
}

fn settle(world: &mut World, button: Entity, destination: CopyTarget, result: anyhow::Result<(String, bool)>) {
    let root = destination.dialog;
    let owner = world
        .get::<CopyPlaylistToZoneDialogOverlay>(root)
        .map(|dialog| dialog.owner);
    let mut args = FluentArgs::new();
    args.set("zone", destination.name.as_str());
    let error = match result {
        Ok((name, fully_published)) => {
            if owner.is_some() {
                world.despawn(root);
            }
            let i18n = world.resource::<crate::i18n::I18n>();
            let toast = if fully_published {
                args.set("name", name);
                ShowToast::success(i18n.t_args("playlist-copy-to-zone-success", &args))
            } else {
                ShowToast::warning(i18n.t_args("playlist-copy-partial", &args))
            };
            world.trigger(toast.duration_ms(5000));
            return;
        }
        Err(error) => error,
    };
    warn!(%error, "Failed to copy Queue to Zone");
    let access =
        error
            .downcast_ref::<ZoneAccessError>()
            .copied()
            .or_else(|| match error.downcast_ref::<ZoneEditError>() {
                Some(ZoneEditError::Access(error)) => Some(*error),
                _ => None,
            });
    if access == Some(ZoneAccessError::StaleRevision) {
        if let Some(owner) = owner {
            if let Some(mut state) = world.get_mut::<super::super::loading::PlaylistLoadState>(owner) {
                *state = super::super::loading::PlaylistLoadState::Stale;
            }
            world.despawn(root);
        }
        world.trigger(warning_event("playlist-copy-to-zone-changed"));
        return;
    }
    let revoked = Access::from_error(access) == Access::Denied;
    let key = if revoked {
        "playlist-copy-revoked"
    } else {
        "playlist-copy-to-zone-failed"
    };
    if owner.is_none() {
        let mut warning = warning_event(key);
        warning.args.insert("zone".into(), destination.name);
        world.trigger(warning);
        return;
    }
    choices::submitting(world, root, false);
    if revoked {
        choices::resolve(world, button, Access::Denied);
    } else {
        choices::caption(world, button, "playlist-copy-retry");
    }
    let message = world.resource::<crate::i18n::I18n>().t_args(key, &args);
    choices::error(world, root, Some(message));
}
