//! Current UI Back policy shared by all platform input sources.
//! Router owns history/pending facts; no cross-thread Back snapshot is published.
use crate::lifecycle::GuiLifecycleState;
use crate::router_setup::*;
use crate::ui::view::{library_detail, musiclists, player, playlist};
use bevy::prelude::*;
use ui_widget::design_system as ds;
mod target;
pub(crate) use target::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DialogBackLayer {
    entity: Entity,
    order: u64,
}
#[derive(Resource, Default)]
struct DialogLayers {
    next_order: u64,
    layers: Vec<DialogBackLayer>,
    legacy_fallback: Option<Entity>,
}
struct BackQueries {
    dialogs: QueryState<Entity, With<ui_widget::DialogOverlay>>,
    musiclists: musiclists::MusiclistsBackQueries,
    playlist: playlist::PlaylistBackQueries,
}
impl FromWorld for BackQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            dialogs: world.query_filtered(),
            musiclists: musiclists::MusiclistsBackQueries::from_world(world),
            playlist: playlist::PlaylistBackQueries::from_world(world),
        }
    }
}
pub(crate) struct BackNavigationPlugin;
impl Plugin for BackNavigationPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DialogLayers>()
            .add_observer(on_dialog_overlay_added)
            .add_observer(on_dialog_overlay_removed);
    }
}
pub(crate) fn handle_back_now(world: &mut World) -> BackOutcome {
    if crate::ui::layout::cancel_navigation_preview(world) {
        return BackOutcome::PagePrivateBack;
    }
    let target = resolve_target(world);
    if target.kind == BackTargetKind::None {
        return BackOutcome::Unhandled;
    }
    execute_current_target(world, target)
}
fn on_dialog_overlay_added(add: On<Add<ui_widget::DialogOverlay>>, mut layers: ResMut<DialogLayers>) {
    if layers.layers.iter().any(|layer| layer.entity == add.entity) {
        return;
    }
    layers.next_order = layers.next_order.saturating_add(1);
    let order = layers.next_order;
    layers.layers.push(DialogBackLayer {
        entity: add.entity,
        order,
    });
}

fn on_dialog_overlay_removed(remove: On<Remove<ui_widget::DialogOverlay>>, mut layers: ResMut<DialogLayers>) {
    layers.layers.retain(|layer| layer.entity != remove.entity);
}

fn select_private_back_target(targets: &[BackTarget], kind: BackTargetKind) -> Option<BackTarget> {
    targets.iter().copied().find(|target| target.kind == kind)
}

fn warn_if_multiple_private_candidates(targets: &[BackTarget]) {
    if targets.len() <= 1 {
        return;
    }
    warn!(
        count = targets.len(),
        families = ?targets.iter().map(|target| target.family).collect::<Vec<_>>(),
        "multiple Back private popup candidates; using priority order"
    );
}

fn sync_dialog_layers(world: &mut World, query: &mut QueryState<Entity, With<ui_widget::DialogOverlay>>) {
    let entities: Vec<Entity> = query.iter(world).collect();
    let mut layers = world.resource_mut::<DialogLayers>();
    layers.layers.retain(|layer| entities.contains(&layer.entity));
    let unregistered: Vec<Entity> = entities
        .into_iter()
        .filter(|entity| !layers.layers.iter().any(|layer| layer.entity == *entity))
        .collect();
    layers.legacy_fallback = None;
    if layers.layers.is_empty() {
        match unregistered.as_slice() {
            [entity] => {
                layers.legacy_fallback = Some(*entity);
            }
            [] => {}
            _ => {
                warn!(
                    count = unregistered.len(),
                    "multiple unregistered dialog overlays; Back will not guess current layer"
                );
            }
        }
    }
}

fn resolve_target(world: &mut World) -> BackTarget {
    let mut queries = BackQueries::from_world(world);
    sync_dialog_layers(world, &mut queries.dialogs);
    let router = world.get_resource::<PageNavigationState>();
    let pending = router.is_some_and(PageNavigationState::has_pending);
    let snapshot = router.map(PageNavigationState::stack_snapshot);
    let current_route = snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.current_route_id.as_deref());
    let current_frame = snapshot.as_ref().and_then(|snapshot| snapshot.current_frame_entity);
    let setup_host = world
        .get_resource::<State<GuiLifecycleState>>()
        .is_some_and(|state| state.get() == &GuiLifecycleState::SetupHost);
    let private_targets: Vec<_> = queries
        .musiclists
        .resolve(world)
        .into_iter()
        .flatten()
        .chain(queries.playlist.resolve(world))
        .collect();
    warn_if_multiple_private_candidates(&private_targets);
    resolve_current_back_target(ResolveBackTargetInput {
        remote_library_all_subtree: library_detail::resolve_remote_library_all_subtree_back(
            world,
            current_route,
            current_frame,
        ),
        private_blocker: select_private_back_target(&private_targets, BackTargetKind::Blocker),
        design_overlay: world
            .get_resource::<ds::OpenOverlays>()
            .and_then(ds::OpenOverlays::top)
            .map(|_| BackTarget {
                kind: BackTargetKind::DesignOverlay,
                family: BackTargetFamily::DesignOverlay,
            }),
        private_popup: select_private_back_target(&private_targets, BackTargetKind::PrivatePopup),
        dialog_overlay: current_dialog_layer(world).map(|_| BackTarget {
            kind: BackTargetKind::DialogOverlay,
            family: BackTargetFamily::DialogOverlay,
        }),
        setup_host,
        router_pending: pending,
        page_private: (!pending)
            .then(|| resolve_page_private_target(world, current_route, current_frame))
            .flatten(),
        history: (!pending
            && world
                .get_resource::<PageNavigationState>()
                .is_some_and(|router| router.depth() > 1))
        .then_some(BackTarget {
            kind: BackTargetKind::History,
            family: BackTargetFamily::RouterHistory,
        }),
    })
}
fn current_dialog_layer(world: &World) -> Option<Entity> {
    let layers = world.get_resource::<DialogLayers>()?;
    layers
        .layers
        .iter()
        .copied()
        .filter(|layer| world.get::<Visibility>(layer.entity) != Some(&Visibility::Hidden))
        .max_by_key(|layer| layer.order)
        .map(|layer| layer.entity)
        .or_else(|| {
            layers
                .legacy_fallback
                .filter(|entity| world.get::<Visibility>(*entity) != Some(&Visibility::Hidden))
        })
}
fn resolve_page_private_target(
    world: &mut World,
    current_route: Option<&str>,
    current_frame: Option<Entity>,
) -> Option<BackTarget> {
    if current_route == Some(R_LIBRARY_DETAIL) {
        return library_detail::resolve_library_detail_back(world, current_route, current_frame);
    }
    if current_route == Some(R_PLAYER) {
        return player::resolve_player_back(current_route, current_frame);
    }
    if world
        .get_resource::<PageNavigationState>()
        .is_some_and(|state| state.depth() <= 1)
        && current_route.and_then(page_parent).is_some()
    {
        return Some(BackTarget {
            kind: BackTargetKind::PagePrivate,
            family: BackTargetFamily::PageParent,
        });
    }
    None
}
fn execute_current_target(world: &mut World, target: BackTarget) -> BackOutcome {
    match (target.kind, target.family) {
        (BackTargetKind::Blocker, _) => BackOutcome::BlockConsumed,
        (BackTargetKind::NavigationBusy, BackTargetFamily::RouterPending) => BackOutcome::NavigationBusy,
        (BackTargetKind::DesignOverlay, BackTargetFamily::DesignOverlay) => {
            let Some(owner) = world.get_resource::<ds::OpenOverlays>().and_then(ds::OpenOverlays::top) else {
                return BackOutcome::StaleIgnored;
            };
            if world.get::<ui_widget::DialogOverlay>(owner).is_some()
                && crate::ui::widget::folder_browser::handle_system_back(world, owner)
            {
                BackOutcome::DialogBackConsumed
            } else if ds::request_top_overlay_close(world) {
                BackOutcome::PrivateOverlayDismissed
            } else {
                BackOutcome::StaleIgnored
            }
        }
        (BackTargetKind::PrivatePopup, family) => {
            if musiclists::trigger_musiclists_private_back(world, family)
                || playlist::trigger_playlist_private_back(world, family)
            {
                BackOutcome::PrivateOverlayDismissed
            } else {
                BackOutcome::StaleIgnored
            }
        }
        (BackTargetKind::DialogOverlay, BackTargetFamily::DialogOverlay) => {
            let Some(entity) = current_dialog_layer(world) else {
                return BackOutcome::StaleIgnored;
            };
            if crate::ui::widget::folder_browser::handle_system_back(world, entity) {
                BackOutcome::DialogBackConsumed
            } else if world.get::<ui_widget::ManagedDialogClose>(entity).is_some() {
                world.trigger(ui_widget::RequestDialogClose { entity });
                BackOutcome::DialogClosed
            } else if let Ok(entity) = world.get_entity_mut(entity) {
                entity.despawn();
                BackOutcome::DialogClosed
            } else {
                BackOutcome::StaleIgnored
            }
        }
        (BackTargetKind::PagePrivate, BackTargetFamily::LibraryDetailPage) => {
            library_detail::execute_library_detail_back(world)
        }
        (BackTargetKind::PagePrivate, BackTargetFamily::PlayerPage) => player::execute_player_back(world),
        (BackTargetKind::PagePrivate, BackTargetFamily::PageParent) => {
            let eligible = world
                .get_resource::<PageNavigationState>()
                .is_some_and(|state| !state.has_pending() && state.depth() <= 1);
            if eligible && with_page_navigation(world, |navigation| navigation.back_or_parent()).unwrap_or(false) {
                BackOutcome::PagePrivateBack
            } else {
                BackOutcome::StaleIgnored
            }
        }
        (BackTargetKind::History, BackTargetFamily::RouterHistory) => {
            let eligible = world
                .get_resource::<PageNavigationState>()
                .is_some_and(|state| !state.has_pending() && state.depth() > 1);
            if eligible && with_page_navigation(world, |navigation| navigation.back()).unwrap_or(false) {
                BackOutcome::RouterBack
            } else {
                BackOutcome::StaleIgnored
            }
        }
        _ => BackOutcome::StaleIgnored,
    }
}

#[cfg(test)]
mod tests;
