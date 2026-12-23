//! Reading retained browse pages. This owns requests, not a second catalogue cache.
use std::collections::HashMap;

use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    emit::RemoteEndpointContent,
    invoke::{
        DiscoveredClientInfo, GetRemoteSharedLibrariesInvoke, GetRemoteSharedMusiclistsInvoke, InvokeSenderTrait,
        RemoteBrowseAvailability, RemoteBrowseReadFailure,
    },
};

use crate::{
    plugin::AsyncTask,
    router_setup::{PageNavigationSet, PageNavigationState},
    ui::ui_event::{
        NetworkRelationshipsRefreshed, RemoteSharedLibrariesChanged, RemoteSharedMusiclistsChanged,
        has_catalog_read_permission,
    },
};
use bevy_ui_router::prelude::{RouteQueries, RouteScroll, RouteScrollCommandsExt};
use ui_widget::{PullToRefresh, PullToRefreshState, RefreshRequested, controls::toast::ShowToast};

use super::library::shared_status::{ReadStatus, update_controls};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BrowseKind {
    Library,
    Musiclists,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalScope {
    Library,
    LibraryFavorites,
    Musiclists,
    Favorites,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalRead {
    sequence: u64,
    scope: LocalScope,
    version: u64,
}

#[derive(Component)]
pub(super) struct RefreshOwner(pub Entity);

pub(super) fn indicator(world: &mut World, owner: Entity, frame: Entity, target: Entity) {
    let i18n = world.resource::<crate::i18n::I18n>();
    let pull = i18n.t("browse-refresh-pull");
    let release = i18n.t("browse-refresh-release");
    let refreshing = i18n.t("browse-refresh-loading");
    world
        .spawn_scene(bsn! {
            @PullToRefresh {
                @target: target,
                @pull_label: pull,
                @release_label: release,
                @refreshing_label: refreshing,
            }
        })
        .expect("browse refresh indicator scene")
        .insert((ChildOf(frame), RefreshOwner(owner)));
}

pub(super) fn can_show_source(info: &DiscoveredClientInfo) -> bool {
    matches!(info.browse_availability, RemoteBrowseAvailability::Ready { .. }) && has_catalog_read_permission(info)
}

pub(super) fn retain_source(info: &DiscoveredClientInfo, published: bool) -> bool {
    can_show_source(info)
        || (published
            && info.browse_availability == RemoteBrowseAvailability::Unconfirmed
            && info
                .relationship_view
                .facts
                .effective_remote_permissions
                .is_none_or(|permissions| {
                    permissions.contains(lianyin_share::structs::permission::Permissions::LIB_READ_META)
                }))
}

fn retain_library_source(info: &DiscoveredClientInfo, retained: bool) -> bool {
    retain_source(info, retained)
        || (retained
            && info.browse_availability == RemoteBrowseAvailability::Offline
            && has_catalog_read_permission(info))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BrowseTarget {
    Local(LocalScope),
    Remote(String),
}

/// Presentation state on the existing empty label; directory contents remain in TabData.
#[derive(Component)]
pub(super) struct RemoteEmptyCaption {
    kind: BrowseKind,
    endpoint: String,
    confirmed: bool,
    caption: String,
}

pub(super) fn remote_empty_caption(
    kind: BrowseKind,
    endpoint: String,
    caption: String,
    i18n: &crate::i18n::I18n,
    unread: bool,
) -> impl Bundle {
    (
        Text::new(if unread { i18n.t("loading") } else { caption.clone() }),
        RemoteEmptyCaption {
            kind,
            endpoint,
            confirmed: !unread,
            caption,
        },
    )
}

pub(super) fn patch_remote_empty_caption(world: &mut World, label: Entity, caption: String) {
    let confirmed = if let Some(mut state) = world.get_mut::<RemoteEmptyCaption>(label) {
        if state.caption != caption {
            state.caption.clone_from(&caption);
        }
        state.confirmed
    } else {
        true
    };
    if confirmed
        && let Some(mut text) = world.get_mut::<Text>(label)
        && text.0 != caption
    {
        text.0 = caption;
    }
}

#[derive(Clone, Copy)]
enum EmptyReadPresentation {
    Loading,
    Settled(Option<RemoteBrowseReadFailure>),
}

fn sync_empty_read(world: &mut World, kind: BrowseKind, endpoint: &str, outcome: EmptyReadPresentation) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let mut panels = Vec::new();
    let mut labels = world.query::<(&mut RemoteEmptyCaption, &mut Text, &ChildOf)>();
    for (mut state, mut text, parent) in labels.iter_mut(world) {
        if state.kind != kind || state.endpoint != endpoint {
            continue;
        }
        if kind == BrowseKind::Library {
            let (caption, presentation) = match outcome {
                EmptyReadPresentation::Loading => (i18n.t("loading"), ReadStatus::Loading),
                EmptyReadPresentation::Settled(Some(_)) => (i18n.t("library-shared-read-failed"), ReadStatus::Failed),
                EmptyReadPresentation::Settled(None) => (state.caption.clone(), ReadStatus::Empty),
            };
            state.confirmed = presentation == ReadStatus::Empty;
            if text.0 != caption {
                text.0 = caption;
            }
            panels.push((parent.parent(), presentation));
            continue;
        }
        let caption = match outcome {
            EmptyReadPresentation::Settled(None) => {
                if !state.confirmed {
                    state.confirmed = true;
                }
                state.caption.clone()
            }
            EmptyReadPresentation::Settled(Some(_)) if state.confirmed => continue,
            EmptyReadPresentation::Settled(Some(RemoteBrowseReadFailure::Revalidating)) => {
                i18n.t("browse-refresh-pull")
            }
            EmptyReadPresentation::Settled(Some(_)) => i18n.t("browse-refresh-failed"),
            EmptyReadPresentation::Loading if state.confirmed => continue,
            EmptyReadPresentation::Loading => i18n.t("loading"),
        };
        if text.0 != caption {
            text.0 = caption;
        }
    }
    for (panel, presentation) in panels {
        update_controls(world, panel, presentation);
    }
}

#[derive(Component)]
pub(super) struct BrowseRefresh {
    pub kind: BrowseKind,
    sequence: u64,
    // Request metadata only. Content stays in the pages' existing TabData.
    in_flight: HashMap<String, u64>,
    was_active: bool,
    signals: HashMap<String, RemoteBrowseAvailability>,
    local_sequence: u64,
    local: Option<LocalRead>,
    local_follow_up: Option<LocalScope>,
    manual_target: Option<BrowseTarget>,
    initial_local_ready: bool,
}

pub(super) struct BrowseRefreshPlugin;
impl Plugin for BrowseRefreshPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(on_relationships_refreshed)
            .add_observer(on_pull)
            .add_systems(
                Update,
                (sync_activity, sync_controls)
                    .chain()
                    .after(PageNavigationSet::Published)
                    .after(crate::plugin::async_task::handle_tasks),
            )
            .add_systems(
                Update,
                ready_scroll
                    .after(crate::plugin::async_task::handle_tasks)
                    .after(PageNavigationSet::Published)
                    .run_if(resource_exists::<PageNavigationState>),
            );
    }
}

pub(super) fn install(app: &mut App) {
    if !app.is_plugin_added::<BrowseRefreshPlugin>() {
        app.add_plugins(BrowseRefreshPlugin);
    }
}

pub(super) fn attach(world: &mut World, owner: Entity, kind: BrowseKind) {
    world.entity_mut(owner).insert(BrowseRefresh {
        kind,
        sequence: 0,
        in_flight: HashMap::new(),
        was_active: true,
        signals: HashMap::new(),
        local_sequence: 0,
        local: None,
        local_follow_up: None,
        manual_target: None,
        initial_local_ready: false,
    });
    request_local(world, owner);
    crate::emit_handler::request_client_snapshot(&mut world.commands());
}

fn on_pull(event: On<RefreshRequested>, owners: Query<&RefreshOwner>, mut commands: Commands) {
    if let Ok(owner) = owners.get(event.entity) {
        let owner = owner.0;
        commands.queue(move |world: &mut World| request_refresh(world, owner));
    }
}

fn local_scope(world: &World, kind: BrowseKind) -> Option<LocalScope> {
    match kind {
        BrowseKind::Library => super::library::refresh_scope(world),
        BrowseKind::Musiclists => super::musiclists::refresh_scope(world),
    }
}

fn local_version(world: &World, scope: LocalScope) -> u64 {
    match scope {
        LocalScope::Library | LocalScope::LibraryFavorites => super::library::refresh_version(world),
        LocalScope::Musiclists | LocalScope::Favorites => super::musiclists::refresh_version(world, scope),
    }
}

fn selected_target(world: &World, kind: BrowseKind) -> Option<BrowseTarget> {
    if let Some(scope) = local_scope(world, kind) {
        return Some(BrowseTarget::Local(scope));
    }
    let endpoint = match kind {
        BrowseKind::Library => super::library::remote_endpoint(world),
        BrowseKind::Musiclists => super::musiclists::remote_endpoint(world),
    };
    endpoint.map(BrowseTarget::Remote)
}

pub(super) fn request_refresh(world: &mut World, owner: Entity) {
    let Some(state) = world.get::<BrowseRefresh>(owner) else {
        return;
    };
    if state.manual_target.is_some() {
        return;
    }
    let kind = state.kind;
    let target = selected_target(world, kind);
    if let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) {
        state.manual_target = target.clone();
    }
    crate::emit_handler::request_client_snapshot(&mut world.commands());
    if kind == BrowseKind::Library && super::library::showing_sharing(world) {
        let endpoint = super::library::peer_view(super::library::active_view(world)).and_then(|id| id.parse().ok());
        super::resources::refresh_shared_radio(world, endpoint);
    }
    match target {
        Some(BrowseTarget::Local(_)) => request_local(world, owner),
        Some(BrowseTarget::Remote(_)) => request_remote(world, owner),
        None => {}
    }
}

/// A selection ends the old gesture wait; its valid result may still update its source.
pub(super) fn selection_changed(world: &mut World, owner: Entity) {
    if let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) {
        state.manual_target = None;
    }
}

pub(super) fn request_local(world: &mut World, owner: Entity) {
    let Some(kind) = world.get::<BrowseRefresh>(owner).map(|state| state.kind) else {
        return;
    };
    let Some(scope) = local_scope(world, kind) else {
        return;
    };
    let version = local_version(world, scope);
    let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) else {
        return;
    };
    if let Some(previous) = state.local {
        if previous.scope != scope || previous.version != version {
            state.local_follow_up = Some(scope);
        }
        return;
    }
    state.local_sequence = state.local_sequence.wrapping_add(1);
    let sequence = state.local_sequence;
    let initial = !state.initial_local_ready;
    let mut task = match kind {
        BrowseKind::Library => super::library::refresh_task(world, owner, initial),
        BrowseKind::Musiclists => super::musiclists::refresh_task(world, scope),
    };
    let read = LocalRead {
        sequence,
        scope,
        version: local_version(world, scope),
    };
    if let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) {
        state.local = Some(read);
    }
    let run = task.0.take().expect("new local browse task");
    world.commands().trigger(AsyncTask::spawn(move |ivk| async move {
        let result = run(ivk).await;
        let mut completion = CommandQueue::default();
        completion.push(move |world: &mut World| {
            if world
                .get::<BrowseRefresh>(owner)
                .is_none_or(|state| state.local != Some(read))
            {
                return;
            }
            let obsolete = local_version(world, scope) != read.version;
            let failed = match result {
                Ok(mut commands) => {
                    commands.apply(world);
                    false
                }
                Err(error) => {
                    debug!(%error, "local browse refresh failed; retaining content");
                    true
                }
            };
            let follow_up = {
                let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) else {
                    return;
                };
                state.local = None;
                state.initial_local_ready = true;
                // Tab/notification loads can supersede this branch even after
                // the manual request joined it. Settle current work, not its old CQ.
                let follow_up = state.local_follow_up.take();
                follow_up.or((state.manual_target == Some(BrowseTarget::Local(scope)) && obsolete).then_some(scope))
            };
            if follow_up.is_some_and(|scope| local_scope(world, kind) == Some(scope)) {
                request_local(world, owner);
            }
            if world
                .get::<BrowseRefresh>(owner)
                .is_some_and(|state| state.local.is_none())
            {
                settle_manual(world, owner, &BrowseTarget::Local(scope), failed && !obsolete);
            }
        });
        Ok(completion)
    }));
}

fn settle_manual(world: &mut World, owner: Entity, target: &BrowseTarget, failed: bool) {
    let Some(state) = world.get::<BrowseRefresh>(owner) else {
        return;
    };
    if state.manual_target.as_ref() != Some(target) {
        return;
    }
    let still_selected = selected_target(world, state.kind).as_ref() == Some(target);
    let active = world
        .get_resource::<PageNavigationState>()
        .and_then(|router| router.current().and_then(|page| page.instance()))
        == Some(owner);
    selection_changed(world, owner);
    if failed && active && still_selected {
        let message = world.resource::<crate::i18n::I18n>().t("browse-refresh-failed");
        world.commands().trigger(ShowToast::warning(message));
    }
}

fn sync_controls(
    router: Option<Res<PageNavigationState>>,
    pages: Query<&BrowseRefresh>,
    mut indicators: Query<(&RefreshOwner, &mut PullToRefreshState)>,
) {
    let current = router.and_then(|router| router.current().and_then(|page| page.instance()));
    for (owner, mut indicator) in &mut indicators {
        let Ok(state) = pages.get(owner.0) else {
            continue;
        };
        indicator.set_if_neq(PullToRefreshState {
            enabled: current == Some(owner.0),
            refreshing: state.manual_target.is_some(),
        });
    }
}

fn ready_scroll(
    viewports: Query<(Entity, &RefreshOwner, &RouteScroll)>,
    pages: Query<&BrowseRefresh>,
    restores: RouteQueries,
    mut commands: Commands,
) {
    let restores = restores.read();
    for (viewport, owner, marker) in &viewports {
        if pages.get(owner.0).is_ok_and(|state| state.initial_local_ready)
            && let Some(restore) = restores.pending(viewport, marker.key())
        {
            commands.ready_route_scroll(restore.id());
        }
    }
}

pub(super) fn request_remote(world: &mut World, owner: Entity) {
    let Some(state) = world.get::<BrowseRefresh>(owner) else {
        return;
    };
    let kind = state.kind;
    let Some(BrowseTarget::Remote(endpoint)) = selected_target(world, kind) else {
        return;
    };
    if state.in_flight.contains_key(&endpoint) {
        return;
    }
    let signal = state.signals.get(&endpoint);
    let readable = match kind {
        BrowseKind::Library => matches!(signal, Some(RemoteBrowseAvailability::Ready { .. })),
        BrowseKind::Musiclists => signal.is_some(),
    };
    if !readable {
        sync_empty_read(
            world,
            kind,
            &endpoint,
            EmptyReadPresentation::Settled(Some(RemoteBrowseReadFailure::Revalidating)),
        );
        settle_manual(world, owner, &BrowseTarget::Remote(endpoint), false);
        return;
    }
    let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) else {
        return;
    };
    state.sequence = state.sequence.wrapping_add(1);
    let sequence = state.sequence;
    state.in_flight.insert(endpoint.clone(), sequence);
    sync_empty_read(world, kind, &endpoint, EmptyReadPresentation::Loading);
    world.commands().trigger(AsyncTask::spawn(move |ivk| async move {
        let mut cq = CommandQueue::default();
        match kind {
            BrowseKind::Library => {
                let result = ivk
                    .get_remote_shared_libraries(GetRemoteSharedLibrariesInvoke {
                        endpoint_id: Some(endpoint.clone()),
                    })
                    .await;
                cq.push(move |world: &mut World| {
                    finish(world, owner, &endpoint, sequence, result, |world, result| {
                        let reply = result
                            .iter()
                            .find(|entry| entry.endpoint_id == endpoint)
                            .map(|entry| &entry.items);
                        let mut data = world.resource_mut::<super::library::RemoteLibraryTabData>();
                        if data.tabs.iter().any(|(id, _, _)| id == &endpoint) {
                            match reply {
                                Some(Ok(items)) if items.is_empty() => {
                                    data.confirmed_empty.insert(endpoint.clone());
                                }
                                Some(Ok(_)) => {
                                    data.confirmed_empty.remove(&endpoint);
                                }
                                Some(Err(RemoteBrowseReadFailure::AccessDenied)) => {
                                    data.tabs.retain(|(id, _, _)| id != &endpoint);
                                    data.confirmed_empty.remove(&endpoint);
                                    data.offline.remove(&endpoint);
                                    data.read_failed.remove(&endpoint);
                                }
                                _ => {}
                            }
                        }
                        let (content, failed) = merge_source(&data.tabs, &endpoint, result);
                        if let Some(content) = content {
                            world.trigger(RemoteSharedLibrariesChanged(content));
                        }
                        failed
                    });
                });
            }
            BrowseKind::Musiclists => {
                let result = ivk
                    .get_remote_shared_musiclists(GetRemoteSharedMusiclistsInvoke {
                        endpoint_id: Some(endpoint.clone()),
                    })
                    .await;
                cq.push(move |world: &mut World| {
                    finish(world, owner, &endpoint, sequence, result, |world, result| {
                        let previous = &world.resource::<super::musiclists::RemoteMusiclistTabData>().tabs;
                        let (content, failed) = merge_source(previous, &endpoint, result);
                        if let Some(content) = content {
                            world.trigger(RemoteSharedMusiclistsChanged(content));
                        }
                        failed
                    });
                });
            }
        }
        Ok(cq)
    }));
}

fn finish<T>(
    world: &mut World,
    owner: Entity,
    endpoint: &str,
    sequence: u64,
    result: anyhow::Result<T>,
    apply: impl FnOnce(&mut World, T) -> Option<RemoteBrowseReadFailure>,
) {
    let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) else {
        return;
    };
    if state.in_flight.get(endpoint) != Some(&sequence) {
        return;
    }
    let kind = state.kind;
    state.in_flight.remove(endpoint);
    let target = BrowseTarget::Remote(endpoint.to_owned());
    settle_manual(world, owner, &target, false);
    let outcome = match result {
        Ok(result) => apply(world, result),
        Err(error) => {
            debug!(%error, "browse source refresh failed; retaining content");
            Some(RemoteBrowseReadFailure::Failed)
        }
    };
    if kind == BrowseKind::Library {
        let mut data = world.resource_mut::<super::library::RemoteLibraryTabData>();
        let failed = outcome.is_some_and(|failure| {
            failure != RemoteBrowseReadFailure::Revalidating && failure != RemoteBrowseReadFailure::AccessDenied
        });
        if failed && data.tabs.iter().any(|(id, _, _)| id == endpoint) {
            data.read_failed.insert(endpoint.to_owned());
        } else if outcome.is_none() && data.read_failed.contains(endpoint) {
            data.read_failed.remove(endpoint);
        }
    }
    let active = world
        .get_resource::<PageNavigationState>()
        .and_then(|router| router.current().and_then(|page| page.instance()))
        == Some(owner);
    if active
        && selected_target(world, kind).as_ref() == Some(&target)
        && outcome.is_some_and(|failure| failure != RemoteBrowseReadFailure::Revalidating)
        && kind != BrowseKind::Library
    {
        let message = world.resource::<crate::i18n::I18n>().t("browse-refresh-failed");
        world.commands().trigger(ShowToast::warning(message));
    }
    let endpoint = endpoint.to_owned();
    // The page observers have queued the existing empty/card reconciliation.
    // Patch that label after it has adopted the directory result.
    world.commands().queue(move |world: &mut World| {
        if world
            .get::<BrowseRefresh>(owner)
            .is_some_and(|state| state.signals.contains_key(&endpoint) && !state.in_flight.contains_key(&endpoint))
        {
            sync_empty_read(world, kind, &endpoint, EmptyReadPresentation::Settled(outcome));
        }
    });
}

// A directory result never owns entry visibility or the source name. Both come
// from the current client snapshot, already projected into the existing tabs.
fn merge_source<T: Clone + PartialEq>(
    previous: &[(String, String, Vec<T>)],
    endpoint: &str,
    results: Vec<RemoteEndpointContent<Result<Vec<T>, RemoteBrowseReadFailure>>>,
) -> (
    Option<Vec<RemoteEndpointContent<Vec<T>>>>,
    Option<RemoteBrowseReadFailure>,
) {
    let result = results
        .into_iter()
        .find(|entry| entry.endpoint_id == endpoint)
        .map(|entry| entry.items);
    let replacement = match result {
        Some(Ok(items)) => items,
        Some(Err(failure)) => return (None, Some(failure)),
        None => return (None, Some(RemoteBrowseReadFailure::Failed)),
    };
    if !previous
        .iter()
        .any(|(id, _, items)| id == endpoint && *items != replacement)
    {
        return (None, None);
    }
    let mut replacement = Some(replacement);
    let content = previous
        .iter()
        .map(|(id, name, items)| RemoteEndpointContent {
            endpoint_id: id.clone(),
            display_name: name.clone(),
            items: if id == endpoint {
                replacement.take().unwrap_or_else(|| items.clone())
            } else {
                items.clone()
            },
        })
        .collect();
    (Some(content), None)
}

fn on_relationships_refreshed(
    event: On<NetworkRelationshipsRefreshed>,
    pages: Query<Entity, With<BrowseRefresh>>,
    mut commands: Commands,
) {
    if !event.read.is_current() {
        return;
    }
    let clients = event.clients.clone();
    let owners: Vec<_> = pages.iter().collect();
    let read = event.read.clone();
    commands.queue(move |world: &mut World| {
        if !read.is_current() {
            return;
        }
        // Publish source entries independently of catalogue responses, including empty sources.
        if let Some(data) = world.get_resource::<super::library::RemoteLibraryTabData>()
            && let Some(content) = project_sources_with(&data.tabs, &clients, retain_library_source)
        {
            world.trigger(RemoteSharedLibrariesChanged(content));
        }
        if let Some(data) = world.get_resource::<super::musiclists::RemoteMusiclistTabData>()
            && let Some(content) = project_sources(&data.tabs, &clients)
        {
            world.trigger(RemoteSharedMusiclistsChanged(content));
        }
        for owner in owners {
            let Some(state) = world.get::<BrowseRefresh>(owner) else {
                continue;
            };
            let kind = state.kind;
            let signals: HashMap<_, _> = clients
                .iter()
                .filter(|info| {
                    let retained = state.signals.contains_key(&info.endpoint_id);
                    if kind == BrowseKind::Library {
                        retain_library_source(info, retained)
                    } else {
                        retain_source(info, retained)
                    }
                })
                .map(|info| (info.endpoint_id.clone(), info.browse_availability))
                .collect();
            let target = selected_target(world, kind);
            let refresh = match &target {
                Some(BrowseTarget::Remote(endpoint)) => signals.get(endpoint).is_some_and(|availability| {
                    matches!(availability, RemoteBrowseAvailability::Ready { .. })
                        && state.signals.get(endpoint) != Some(availability)
                }),
                _ => false,
            };
            let invalidated: Vec<_> = state
                .signals
                .iter()
                .filter_map(|(id, old)| (signals.get(id) != Some(old)).then_some(id.clone()))
                .collect();
            if kind == BrowseKind::Library {
                let offline = signals
                    .iter()
                    .filter(|(_, availability)| **availability == RemoteBrowseAvailability::Offline)
                    .map(|(id, _)| id.clone())
                    .collect();
                let mut data = world.resource_mut::<super::library::RemoteLibraryTabData>();
                if data.offline != offline {
                    data.offline = offline;
                }
                for id in &invalidated {
                    if matches!(signals.get(id), Some(RemoteBrowseAvailability::Ready { .. }))
                        && data.confirmed_empty.contains(id)
                    {
                        data.confirmed_empty.remove(id);
                    }
                }
            }
            if let Some(mut state) = world.get_mut::<BrowseRefresh>(owner) {
                for id in &invalidated {
                    state.in_flight.remove(id);
                }
                let pending_revalidation = match &state.manual_target {
                    Some(BrowseTarget::Remote(id)) => invalidated.contains(id),
                    _ => false,
                };
                if state.manual_target.as_ref() != target.as_ref() || pending_revalidation {
                    state.manual_target = None;
                }
                state.signals = signals;
            }
            let active = world
                .get_resource::<PageNavigationState>()
                .and_then(|router| router.current().and_then(|page| page.instance()))
                == Some(owner);
            if refresh && active {
                request_remote(world, owner);
            } else if let Some(BrowseTarget::Remote(endpoint)) = target
                && invalidated.contains(&endpoint)
            {
                sync_empty_read(
                    world,
                    kind,
                    &endpoint,
                    EmptyReadPresentation::Settled(Some(RemoteBrowseReadFailure::Revalidating)),
                );
            }
        }
    });
}

fn project_sources<T: Clone>(
    tabs: &[(String, String, Vec<T>)],
    clients: &[DiscoveredClientInfo],
) -> Option<Vec<RemoteEndpointContent<Vec<T>>>> {
    project_sources_with(tabs, clients, retain_source)
}

fn project_sources_with<T: Clone>(
    tabs: &[(String, String, Vec<T>)],
    clients: &[DiscoveredClientInfo],
    retain: impl Fn(&DiscoveredClientInfo, bool) -> bool,
) -> Option<Vec<RemoteEndpointContent<Vec<T>>>> {
    let mut sources: Vec<_> = clients
        .iter()
        .filter_map(|info| {
            let previous = tabs.iter().find(|(id, _, _)| id == &info.endpoint_id);
            let name = if info.nickname.is_empty() {
                &info.display_name
            } else {
                &info.nickname
            };
            retain(info, previous.is_some()).then_some((&info.endpoint_id, name, previous))
        })
        .collect();
    sources.sort_by(|left, right| left.0.cmp(right.0));
    sources.dedup_by(|left, right| left.0 == right.0);
    if sources
        .iter()
        .map(|(id, name, _)| (*id, *name))
        .eq(tabs.iter().map(|(id, name, _)| (id, name)))
    {
        return None;
    }
    Some(
        sources
            .into_iter()
            .map(|(id, name, previous)| RemoteEndpointContent {
                endpoint_id: id.clone(),
                display_name: name.clone(),
                items: previous.map_or_else(Vec::new, |(_, _, items)| items.clone()),
            })
            .collect(),
    )
}

fn sync_activity(
    router: Option<Res<PageNavigationState>>,
    mut pages: Query<(Entity, &mut BrowseRefresh)>,
    mut commands: Commands,
) {
    let Some(router) = router else {
        return;
    };
    let current = router.current().and_then(|page| page.instance());
    for (owner, mut state) in &mut pages {
        let active = current == Some(owner);
        if state.was_active != active {
            state.was_active = active;
            if active {
                crate::emit_handler::request_client_snapshot(&mut commands);
                commands.queue(move |world: &mut World| request_remote(world, owner));
            } else {
                state.manual_target = None;
            }
        }
    }
}

#[cfg(test)]
mod manual_tests;
