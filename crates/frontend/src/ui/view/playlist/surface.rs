//! Queue content ownership shared by route pages and embedded surfaces.
use super::*;
use bevy::ecs::system::SystemParam;
use lianyin_share::structs::zone_control::ZoneQueueRef;

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueueSurfaceOwner {
    pub(crate) host_page: Entity,
    pub(crate) selection: QueueSurfaceSelection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueueSurfaceSelection {
    FollowZoneBrowse,
    PinnedQueue(MusicListId),
}

/// An embedded Queue may show a different list from the saved browse choice.
#[derive(Component)]
pub(super) struct DisplayedPlayingQueue(pub(super) ZoneQueueRef);

pub(super) fn show_playing_queue(world: &mut World, container: Entity, queue: ZoneQueueRef) {
    let already_displayed = world.get::<loading::PlaylistLoadState>(container)
        == Some(&loading::PlaylistLoadState::Ready)
        && world
            .get::<MusicListDataSource>(container)
            .is_some_and(|data| data.zone_queue.as_ref() == Some(&queue));
    let already_loading = world
        .get::<DisplayedPlayingQueue>(container)
        .is_some_and(|current| current.0 == queue)
        && world.get::<loading::PlaylistLoadState>(container) == Some(&loading::PlaylistLoadState::Loading);
    world
        .entity_mut(container)
        .insert(locate::LocatePlayingQueue(queue.clone()));
    if !already_displayed && !already_loading {
        locate::clear_search(world, container);
        world.entity_mut(container).insert(DisplayedPlayingQueue(queue));
        request(world, container);
    }
}

impl QueueSurfaceOwner {
    pub(crate) fn is_active(&self, navigation: &PageNavigationState) -> bool {
        !navigation.has_pending() && navigation.current().and_then(|page| page.instance()) == Some(self.host_page)
    }

    pub(crate) fn accepts_queue(&self, queue: &str) -> bool {
        match &self.selection {
            QueueSurfaceSelection::FollowZoneBrowse => true,
            QueueSurfaceSelection::PinnedQueue(selected) => selected == queue,
        }
    }
}

#[derive(SystemParam)]
pub(crate) struct QueueSurfaces<'w, 's> {
    navigation: Option<Res<'w, PageNavigationState>>,
    owners: Query<'w, 's, (Entity, &'static QueueSurfaceOwner)>,
}

impl QueueSurfaces<'_, '_> {
    pub(crate) fn active_owner(&self, container: Entity) -> Option<&QueueSurfaceOwner> {
        let navigation = self.navigation.as_deref()?;
        self.owners
            .get(container)
            .ok()
            .map(|(_, owner)| owner)
            .filter(|owner| owner.is_active(navigation))
    }

    pub(crate) fn active_container(&self) -> Option<Entity> {
        let navigation = self.navigation.as_deref()?;
        let mut active = self.owners.iter().filter(|(_, owner)| owner.is_active(navigation));
        let (container, _) = active.next()?;
        active.next().is_none().then_some(container)
    }
}

pub(super) fn bootstrap_guard(host: Option<Entity>, generation: Option<u64>) -> SharedPlaybackBootstrapGuard {
    // Loads may start before navigation publishes the new route. The opaque
    // route key therefore uses the actual host identity, including its generation.
    SharedPlaybackBootstrapGuard::new(
        host.map(|host| format!("{host:?}")),
        generation.map(|value| value.to_string()),
    )
}

pub(crate) fn is_active(world: &World, container: Entity) -> bool {
    world
        .get::<QueueSurfaceOwner>(container)
        .zip(world.get_resource::<PageNavigationState>())
        .is_some_and(|(owner, navigation)| owner.is_active(navigation))
}

pub(crate) fn active_container(world: &mut World) -> Option<Entity> {
    let mut state = bevy::ecs::system::SystemState::<QueueSurfaces>::new(world);
    state.get(world).ok()?.active_container()
}

pub(crate) fn request(world: &mut World, container: Entity) {
    let Some(owner) = world.get::<QueueSurfaceOwner>(container).cloned() else {
        return;
    };
    match owner.selection {
        QueueSurfaceSelection::FollowZoneBrowse => request_playlists(world, container),
        QueueSurfaceSelection::PinnedQueue(queue) => request_playlist_detail(world, container, queue),
    }
}

/// Saving a browse selection does not publish a Queue or playback change.
pub(super) fn invalidate_browse_views(world: &mut World, queue: &ZoneQueueRef, preserve: Option<Entity>) {
    let mut pages = world.query_filtered::<(
        Entity,
        &QueueSurfaceOwner,
        &PlaylistAuthorityIdentity,
        Option<&PlaylistPageSourceContext>,
        &mut loading::PlaylistLoadState,
    ), Without<DisplayedPlayingQueue>>();
    for (container, owner, authority, source, mut state) in pages.iter_mut(world) {
        if Some(container) != preserve
            && owner.selection == QueueSurfaceSelection::FollowZoneBrowse
            && authority.authority.target() == Some(&queue.target)
            && !source.is_some_and(|source| {
                source.source_target == queue.target
                    && source.queue_id == queue.queue_id
                    && *state == loading::PlaylistLoadState::Ready
            })
            && *state != loading::PlaylistLoadState::Stale
        {
            *state = loading::PlaylistLoadState::Stale;
        }
    }
}

/// Adopt a successful browse selection. A standalone pinned route updates its
/// URL; embedded containers continue under the same host.
pub(crate) fn adopt_selected_queue(world: &mut World, container: Entity, queue: MusicListId) {
    let Some(owner) = world.get::<QueueSurfaceOwner>(container).cloned() else {
        return;
    };
    world.entity_mut(container).remove::<DisplayedPlayingQueue>();
    if !is_active(world, container) {
        return;
    }
    if matches!(owner.selection, QueueSurfaceSelection::PinnedQueue(_)) {
        set_selection(world, container, QueueSurfaceSelection::PinnedQueue(queue));
    } else if let Some(mut state) = world.get_mut::<loading::PlaylistLoadState>(container) {
        *state = loading::PlaylistLoadState::Stale;
    }
}

pub(crate) fn set_selection(world: &mut World, container: Entity, selection: QueueSurfaceSelection) {
    let Some(owner) = world.get::<QueueSurfaceOwner>(container).cloned() else {
        return;
    };
    if !is_active(world, container) {
        return;
    }
    let standalone_route = owner.host_page == container
        && world
            .get_resource::<PageNavigationState>()
            .and_then(|nav| nav.current())
            .is_some_and(|page| matches!(page.route_id.as_str(), R_PLAYLISTS | R_PLAYLIST_DETAIL));
    if standalone_route {
        let location = match &selection {
            QueueSurfaceSelection::FollowZoneBrowse => page_location(R_PLAYLISTS, PageArgs::new()),
            QueueSurfaceSelection::PinnedQueue(queue) => {
                page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", queue.clone())]))
            }
        };
        let _ = with_page_navigation(world, |nav| nav.replace(location));
        return;
    }
    world.entity_mut(container).insert(QueueSurfaceOwner {
        selection: selection.clone(),
        ..owner
    });
    if matches!(selection, QueueSurfaceSelection::FollowZoneBrowse) {
        world
            .entity_mut(container)
            .remove::<DisplayedPlayingQueue>()
            .insert(PlaylistRootContainer);
    } else {
        world.entity_mut(container).remove::<PlaylistRootContainer>();
    }
    // Advancing the request also invalidates results from the previous selection.
    request(world, container);
}

/// Initialize a caller-created, size-constrained queue content container.
/// The container owns queue data and requests; `host_page` owns navigation.
pub(crate) fn initialize_queue_surface(
    world: &mut World,
    container: Entity,
    host_page: Entity,
    selection: QueueSurfaceSelection,
) {
    world.entity_mut(container).insert(QueueSurfaceOwner {
        host_page,
        selection: selection.clone(),
    });
    match selection {
        QueueSurfaceSelection::FollowZoneBrowse => {
            world.entity_mut(container).insert(PlaylistRootContainer);
            if container == host_page
                && world
                    .get_resource::<CurrentZonePlaybackProjection>()
                    .is_some_and(CurrentZonePlaybackProjection::pending_queue_entry)
            {
                world
                    .entity_mut(container)
                    .insert(loading::PlaylistLoadState::WaitingForPlayback);
                loading::show_feedback(world, container, false);
            } else {
                request_playlists(world, container);
            }
        }
        QueueSurfaceSelection::PinnedQueue(queue) => request_playlist_detail(world, container, queue),
    }
}

/// Opening the player panel prioritizes the playing Queue for this surface.
pub(crate) fn initialize_playing_queue_surface(world: &mut World, container: Entity, host_page: Entity) {
    if let Some(queue) = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .and_then(locate::playing_queue)
    {
        world
            .entity_mut(container)
            .insert((DisplayedPlayingQueue(queue.clone()), locate::LocatePlayingQueue(queue)));
    }
    initialize_queue_surface(world, container, host_page, QueueSurfaceSelection::FollowZoneBrowse);
}
