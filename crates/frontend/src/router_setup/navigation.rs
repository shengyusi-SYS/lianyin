//! Thin application access to the router's public navigation and snapshots.
use super::{PageArgs, PageContent, PageMount};
use bevy::{
    ecs::system::{SystemParam, SystemState},
    prelude::*,
};
use bevy_ui_router::prelude::*;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

#[derive(Resource, Default)]
pub struct PageNavigationState {
    pub(super) handle: Option<RouterHandle>,
    pub(super) last_request: Option<NavigationRequestId>,
    current_mount: Option<Entity>,
    current: Option<CurrentPage>,
    snapshot: PageStackSnapshot,
    pending: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentPage {
    pub route_id: String,
    pub params: PageArgs,
    entity: Entity,
}
impl CurrentPage {
    pub fn instance(&self) -> Option<Entity> {
        Some(self.entity)
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageStackSnapshot {
    pub depth: usize,
    pub current_route_id: Option<String>,
    pub current_frame_entity: Option<Entity>,
    pub current_params_fingerprint: u64,
    pub stack_fingerprint: u64,
}
impl PageNavigationState {
    pub(crate) fn router_handle(&self) -> Option<RouterHandle> {
        self.handle
    }
    pub fn current(&self) -> Option<&CurrentPage> {
        self.current.as_ref()
    }
    pub fn depth(&self) -> usize {
        self.snapshot.depth
    }
    pub fn has_pending(&self) -> bool {
        self.pending
    }
    pub(crate) fn is_latest_request(&self, request: NavigationRequestId) -> bool {
        self.last_request == Some(request)
    }
    pub fn stack_snapshot(&self) -> PageStackSnapshot {
        self.snapshot.clone()
    }
}

/// Application hierarchy for direct entries; this does not add history entries.
pub(crate) fn page_parent(route: &str) -> Option<&'static str> {
    match route {
        super::R_COLLECTED
        | super::R_AUDIO_CACHE
        | super::R_SONGS
        | super::R_ALBUMS
        | super::R_ARTISTS
        | super::R_LIBRARY
        | super::R_MUSICLISTS => Some(super::R_MUSIC),
        super::R_LIBRARY_DETAIL => Some(super::R_LIBRARY),
        super::R_PLAYLIST_DETAIL => Some(super::R_PLAYLISTS),
        super::R_ALBUM_DETAIL => Some(super::R_ALBUMS),
        super::R_SONG_DETAIL => Some(super::R_SONGS),
        super::R_ARTIST_DETAIL => Some(super::R_ARTISTS),
        super::R_MUSICLIST_DETAIL => Some(super::R_MUSICLISTS),
        route if super::CONNECTION_CATEGORIES.iter().any(|(id, _)| *id == route) => Some(super::R_CONNECTION),
        route if super::SETTINGS_CATEGORIES.iter().any(|(id, _)| *id == route) => Some(super::R_SETTINGS),
        _ => None,
    }
}

/// Page chrome and navigation motion follow the same hierarchy as direct entry.
pub(crate) fn page_section(mut route: &str) -> &str {
    while let Some(parent) = page_parent(route) {
        route = parent;
    }
    route
}

#[derive(SystemParam)]
pub struct PageNavigator<'w> {
    navigation: ResMut<'w, RouterNavigation>,
    state: ResMut<'w, PageNavigationState>,
    snapshots: Res<'w, RouterSnapshots>,
}
impl PageNavigator<'_> {
    pub fn push(&mut self, location: RouteLocation) -> anyhow::Result<NavigationRequestId> {
        let handle = self
            .state
            .handle
            .ok_or_else(|| anyhow::anyhow!("page router not installed"))?;
        let request = self.navigation.push(handle, location)?;
        self.state.last_request = Some(request);
        self.state.pending = true;
        Ok(request)
    }
    pub fn replace(&mut self, location: RouteLocation) -> anyhow::Result<NavigationRequestId> {
        let handle = self
            .state
            .handle
            .ok_or_else(|| anyhow::anyhow!("page router not installed"))?;
        let request = self.navigation.replace(handle, location)?;
        self.state.last_request = Some(request);
        self.state.pending = true;
        Ok(request)
    }
    pub(super) fn awaiting_host(&self) -> bool {
        self.state
            .handle
            .and_then(|handle| self.snapshots.get(handle))
            .is_none_or(|snapshot| matches!(snapshot.availability(), RouterAvailability::AwaitingHost))
    }
    /// Read the router's authoritative history; callers only compare business identity.
    pub(crate) fn previous_location(&self) -> Option<&RouteLocation> {
        let history = self.snapshots.get(self.state.handle?)?.history();
        history.entries().get(history.cursor()?.checked_sub(1)?)
    }
    pub fn back(&mut self) -> bool {
        self.back_request().is_some()
    }
    pub(crate) fn back_request(&mut self) -> Option<NavigationRequestId> {
        let handle = self.state.handle?;
        match self.navigation.back(handle) {
            Ok(request) => {
                self.state.last_request = Some(request);
                self.state.pending = true;
                Some(request)
            }
            Err(error) => {
                debug!(?error, "page back was not admitted");
                None
            }
        }
    }
    pub fn back_or_parent(&mut self) -> bool {
        if self.has_pending() {
            return false;
        }
        if self.depth() > 1 {
            return self.back();
        }
        let Some(parent) = self.current().and_then(|page| page_parent(&page.route_id)) else {
            return false;
        };
        match self.replace(super::page_location(parent, PageArgs::new())) {
            Ok(_) => true,
            Err(error) => {
                warn!(?error, "page parent navigation rejected");
                false
            }
        }
    }
    pub fn current(&self) -> Option<&CurrentPage> {
        self.state.current()
    }
    pub fn depth(&self) -> usize {
        self.state.depth()
    }
    pub fn has_pending(&self) -> bool {
        self.state.has_pending()
    }
}

/// CQ callbacks use the same public navigation resource as ECS observers.
pub fn with_page_navigation<R>(world: &mut World, action: impl FnOnce(&mut PageNavigator) -> R) -> Option<R> {
    let mut system = SystemState::<PageNavigator>::new(world);
    let result = match system.get_mut(world) {
        Ok(mut navigation) => Some(action(&mut navigation)),
        Err(error) => {
            warn!(?error, "page navigation resources unavailable");
            None
        }
    };
    system.apply(world);
    result
}

pub(super) fn cancel_scroll_restore_on_user_input(
    event: On<ui_widget::ScrollInput>,
    containers: Query<&RouteScroll>,
    restores: RouteScrollRestorations,
    mut commands: Commands,
) {
    let Ok(marker) = containers.get(event.entity) else {
        return;
    };
    if let Some(restore) = restores.pending(event.entity, marker.key()) {
        commands.cancel_route_scroll(restore.id());
    }
}

#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub enum PageLink {
    Push(RouteLocation),
    Replace(RouteLocation),
    Back,
}
impl PageLink {
    pub fn location(&self) -> Option<&RouteLocation> {
        match self {
            Self::Push(location) | Self::Replace(location) => Some(location),
            Self::Back => None,
        }
    }
    pub fn push(location: RouteLocation) -> Self {
        Self::Push(location)
    }
    pub fn replace(location: RouteLocation) -> Self {
        Self::Replace(location)
    }
    pub fn back() -> Self {
        Self::Back
    }
}
pub fn handle_page_link(entity: Entity, links: &Query<&PageLink>, navigation: &mut PageNavigator) {
    let Ok(link) = links.get(entity) else {
        return;
    };
    let result = match link {
        PageLink::Push(location) => navigation.push(location.clone()).map(|_| ()),
        PageLink::Replace(location) => navigation.replace(location.clone()).map(|_| ()),
        PageLink::Back => {
            if navigation.depth() > 1 {
                navigation.back();
            } else {
                navigation.back_or_parent();
            }
            Ok(())
        }
    };
    if let Err(error) = result {
        warn!(?error, "page navigation rejected");
    }
}

pub(super) fn sync_page_navigation(
    mut state: ResMut<PageNavigationState>,
    snapshots: Res<RouterSnapshots>,
    shell_motion: Option<Res<crate::ui::layout::ShellMotion>>,
    navigation: Res<RouterNavigation>,
    inputs: RouteQueries,
    pages: Query<(Entity, &PageMount, Option<&PageContent>)>,
) {
    let Some(handle) = state.handle else {
        return;
    };
    let Some(snapshot) = snapshots.get(handle) else {
        return;
    };
    // The destination is interactive once published, even while the router
    // holds the previous surface for its exit animation.
    let pending = [state.last_request, snapshot.running_request()]
        .into_iter()
        .flatten()
        .filter(|request| !navigation.is_preview(handle, *request))
        .any(|request| match snapshots.request(handle, request) {
            RequestLookup::Found(result) => match result.status() {
                RequestStatus::Succeeded | RequestStatus::Failed(_) => false,
                RequestStatus::Running(NavigationPhase::PostCommitCleanup) => {
                    !shell_motion.as_ref().is_some_and(|motion| motion.holds_exit(request))
                }
                _ => true,
            },
            RequestLookup::Unknown => true,
            RequestLookup::NotRetained => false,
        });
    // The previous mount is only a query hint: revalidate its current input on
    // every update, including reparenting and retained-page activity changes.
    let inputs = inputs.read();
    let resolve = |(entity, mount, content): (Entity, &PageMount, Option<&PageContent>)| {
        inputs.current(entity).map(|input| {
            (
                entity,
                mount.route,
                content.map_or(entity, |content| content.0),
                input.location(),
            )
        })
    };
    let page = state
        .current_mount
        .and_then(|entity| pages.get(entity).ok())
        .and_then(resolve)
        .or_else(|| pages.iter().find_map(resolve));
    let mount = page.map(|(entity, _, _, _)| entity);
    let depth = snapshot.history().cursor().map_or(0, |cursor| cursor + 1);
    let same_content = match (state.current.as_ref(), page) {
        (Some(current), Some((_, route, entity, _))) => current.route_id == route && current.entity == entity,
        (None, None) => true,
        _ => false,
    };
    if !snapshots.is_changed() && state.current_mount == mount && same_content && state.snapshot.depth == depth {
        if state.pending != pending {
            state.pending = pending;
        }
        return;
    }
    let current = page.map(|(_, route, entity, location)| CurrentPage {
        route_id: route.to_owned(),
        params: PageArgs::from_location(location),
        entity,
    });
    let mut hasher = DefaultHasher::new();
    // Preserve the Back token's meaning, but only rebuild it when the
    // presentation/history changes, rather than on every idle update.
    snapshot.history().entries().hash(&mut hasher);
    snapshot.history().cursor().hash(&mut hasher);
    for frame in snapshot.active().frames() {
        frame.frame().hash(&mut hasher);
        frame.generation().hash(&mut hasher);
    }
    let mut params_hasher = DefaultHasher::new();
    current.as_ref().map(|page| &page.params).hash(&mut params_hasher);
    let projected = PageStackSnapshot {
        depth,
        current_route_id: current.as_ref().map(|page| page.route_id.clone()),
        current_frame_entity: current.as_ref().map(|page| page.entity),
        current_params_fingerprint: params_hasher.finish(),
        stack_fingerprint: hasher.finish(),
    };
    if state.current_mount != mount
        || state.current != current
        || state.snapshot != projected
        || state.pending != pending
    {
        state.current_mount = mount;
        state.current = current;
        state.snapshot = projected;
        state.pending = pending;
    }
}

pub(super) fn normalize_legacy_page_location(mut navigation: PageNavigator, snapshots: Res<RouterSnapshots>) {
    if navigation.has_pending() {
        return;
    }
    let Some(location) = navigation
        .state
        .handle
        .and_then(|handle| snapshots.get(handle))
        .and_then(|snapshot| snapshot.active().location())
        .and_then(super::location::canonical_legacy_location)
    else {
        return;
    };
    if let Err(error) = navigation.replace(location) {
        warn!(?error, "legacy page navigation rejected");
    }
}
