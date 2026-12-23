//! The dialog owns its source and lifetime. Directory and permission reads may
//! populate that dialog, but never open one or postpone an already usable row.
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::{
    EndpointId,
    structs::{
        invoke::{GetZonePlaybackSnapshotInvoke, InvokeSenderTrait},
        permission::Permissions,
        player_state::ZoneInfo,
        zone_control::{JoinedZoneTarget, ZoneAccessError, ZoneQueueRef, ZoneSharedSnapshot, ZoneTarget},
    },
};

use super::{
    PlaylistCurrentSort, PlaylistDragState, PlaylistPageSourceContext, QueueWindowState, ZoneQueueReadVersion,
    resolve_copy_to_zone_source_context, surface, warning_event,
};
use crate::{
    plugin::AsyncTask,
    ui::{
        player_state_cache::PlayerStateCache,
        widget::{zone_members, zone_popup::ZonePopupRoster},
    },
};

#[path = "copy_to_zone_dialog/choices.rs"]
mod choices;
#[path = "copy_to_zone_dialog/submit.rs"]
mod submit;

#[derive(Component)]
pub(super) struct CopyPlaylistToZoneDialogOverlay {
    owner: Entity,
    source: ZoneQueueRef,
    version: ZoneQueueReadVersion,
    name: String,
    local: EndpointId,
}

#[derive(Component, Clone)]
struct CopyTarget {
    dialog: Entity,
    target: ZoneTarget,
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Checking,
    Ready,
    Denied,
    Offline,
}

impl Access {
    fn from_snapshot(target: &ZoneTarget, snapshot: &ZoneSharedSnapshot) -> Self {
        if snapshot.target == *target && snapshot.caller_capabilities.allows(Permissions::ZONE_QUEUE_EDIT) {
            Self::Ready
        } else {
            Self::Denied
        }
    }

    fn from_error(error: Option<ZoneAccessError>) -> Self {
        match error {
            Some(ZoneAccessError::CapabilityDenied | ZoneAccessError::NotMember | ZoneAccessError::ZoneGone) => {
                Self::Denied
            }
            _ => Self::Offline,
        }
    }

    fn cached(cache: &PlayerStateCache, target: &ZoneTarget, local: EndpointId) -> Self {
        if target.host_endpoint_id == local {
            Self::Ready
        } else if let Some(snapshot) = cache.current_observed_snapshot(target) {
            Self::from_snapshot(target, snapshot)
        } else if let Some(error) = cache.shared_observation_error(target) {
            Self::from_error(Some(error))
        } else if cache.shared_observation_closed(target) {
            Self::Offline
        } else {
            Self::Checking
        }
    }
}

pub(super) fn open(world: &mut World, owner: Entity, playlist_id: &str, name: String) {
    if world
        .query::<&CopyPlaylistToZoneDialogOverlay>()
        .iter(world)
        .next()
        .is_some()
    {
        return;
    }
    let Some(source) = resolve_copy_to_zone_source_context(world.get::<PlaylistPageSourceContext>(owner)) else {
        return;
    };
    if source.queue_id != playlist_id {
        return;
    }
    let (Some(window), Some(local)) = (world.get::<QueueWindowState>(owner), zone_members::joined_viewer(world)) else {
        world.trigger(warning_event("playlist-copy-to-zone-failed"));
        return;
    };
    let dialog = CopyPlaylistToZoneDialogOverlay {
        owner,
        source,
        version: window.version.clone(),
        name,
        local,
    };
    choices::present(world, dialog);
}

pub(super) fn dismiss_departed(
    dialogs: Query<(Entity, &CopyPlaylistToZoneDialogOverlay)>,
    surfaces: surface::QueueSurfaces,
    mut commands: Commands,
) {
    for (root, dialog) in &dialogs {
        if surfaces.active_owner(dialog.owner).is_none() {
            commands.entity(root).try_despawn();
        }
    }
}

type Destinations = Vec<(ZoneTarget, String)>;

fn local_zones(zones: &[ZoneInfo], local: EndpointId) -> Destinations {
    zones
        .iter()
        .map(|zone| {
            (
                ZoneTarget {
                    host_endpoint_id: local,
                    zone_id: zone.id.clone(),
                },
                zone.name.clone(),
            )
        })
        .collect()
}

fn joined_zones(zones: &[JoinedZoneTarget], local: EndpointId) -> Destinations {
    zones
        .iter()
        .filter(|zone| zone.target.host_endpoint_id != local)
        .map(|zone| (zone.target.clone(), zone.name.clone()))
        .collect()
}

fn populate(world: &mut World, root: Entity, local: EndpointId) {
    let published = world
        .get_resource::<ZonePopupRoster>()
        .filter(|roster| roster.revision > 0);
    if let Some(roster) = published {
        let zones = local_zones(&roster.zones, local);
        choices::append(world, root, Ok(zones), true);
    } else {
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let zones = ivk.get_all_zones().await.map(|zones| local_zones(&zones, local));
            Ok(directory_result(root, zones))
        }));
    }
    if let Some(roster) = zone_members::joined_roster(world) {
        let zones = joined_zones(roster, local);
        choices::append(world, root, Ok(zones), true);
    } else {
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let zones = ivk.get_joined_zones().await.map(|zones| joined_zones(&zones, local));
            Ok(directory_result(root, zones))
        }));
    }
}

fn directory_result(root: Entity, zones: anyhow::Result<Destinations>) -> CommandQueue {
    let mut queue = CommandQueue::default();
    queue.push(move |world: &mut World| choices::append(world, root, zones, false));
    queue
}

fn check_access(world: &mut World, button: Entity, target: ZoneTarget) {
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let access = match ivk
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await
        {
            Ok(snapshot) => Access::from_snapshot(&target, &snapshot),
            Err(error) => Access::from_error(error.downcast_ref::<ZoneAccessError>().copied()),
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Some(row) = world.get::<CopyTarget>(button) else {
                return;
            };
            let Some(dialog) = world.get::<CopyPlaylistToZoneDialogOverlay>(row.dialog) else {
                return;
            };
            let latest = Access::cached(world.resource::<PlayerStateCache>(), &target, dialog.local);
            choices::resolve(world, button, if latest == Access::Checking { access } else { latest });
        });
        Ok(queue)
    }));
}
