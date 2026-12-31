//! Coalesce catalog invalidations; query parameters and result application stay with each page.

use std::time::Duration;
use ui_widget::design_system as ds;

use crate::router_setup::{PageArgs, PageNavigationState, PageNavigator, page_location};
use bevy::{ecs::world::CommandQueue, prelude::*, time::Real};

use crate::{invoke_sender::InvokeSender, plugin::AsyncTask, ui::ui_event::MusicMetadataUpdated};

mod scroll;
pub(crate) use scroll::catalog_scroll;

const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Component, Default)]
pub(crate) struct CatalogQueryState {
    revision: u64,
    running: bool,
    pending: bool,
    settled_at: Option<Duration>,
    explicit_only: bool,
}

impl CatalogQueryState {
    pub(crate) fn request_refresh(&mut self) {
        self.pending = true;
    }

    /// A source scope changed while a retained page may still have a read in flight.
    /// Supersede that read and let the existing dispatcher refresh when active.
    pub(crate) fn invalidate_scope(&mut self) {
        self.revision += 1;
        self.running = false;
        self.pending = true;
    }

    /// Remote reads can themselves admit metadata; do not feed local notices back into those reads.
    pub(crate) fn explicit_only() -> Self {
        Self {
            explicit_only: true,
            ..default()
        }
    }
}

#[derive(EntityEvent)]
pub(crate) struct RefreshCatalogView {
    pub entity: Entity,
}

#[derive(EntityEvent)]
pub(crate) struct RetryCatalogWindow {
    pub entity: Entity,
}

#[derive(Component)]
pub(crate) struct CatalogEmptyState;

/// Result controls and viewports stay mounted while the empty state is visible.
#[derive(Component)]
pub(crate) struct CatalogResults;

#[derive(Component)]
pub(crate) struct CatalogCountText {
    pub key: &'static str,
    pub value: usize,
}

pub(crate) fn descendants(world: &mut World, root: Entity) -> Vec<Entity> {
    world
        .query::<&Children>()
        .query(world)
        .iter_descendants::<Children>(root)
        .collect()
}

/// Visit the page layout, including each viewport but not its virtual rows.
/// Refreshes can reuse this slice for the list, summary, notices and empty state.
pub(crate) fn layout_nodes(world: &mut World, root: Entity) -> Vec<Entity> {
    world
        .query_filtered::<&Children, Without<ui_widget::PooledList>>()
        .query(world)
        .iter_descendants::<Children>(root)
        .collect()
}

pub(crate) fn has_results(world: &mut World, root: Entity) -> bool {
    layout_nodes(world, root)
        .into_iter()
        .any(|entity| world.get::<CatalogResults>(entity).is_some())
}

pub(crate) fn show_empty_state(world: &mut World, parts: &[Entity], empty: bool) {
    for &entity in parts {
        let show = if world.get::<CatalogEmptyState>(entity).is_some() {
            empty
        } else if world.get::<CatalogResults>(entity).is_some() {
            !empty
        } else {
            continue;
        };
        let parent = world.get::<ChildOf>(entity).map_or(entity, ChildOf::parent);
        ui_widget::focus::set_flex(world, entity, show, parent);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CatalogQueryToken {
    entity: Entity,
    revision: u64,
}

impl CatalogQueryToken {
    pub(crate) fn entity(self) -> Entity {
        self.entity
    }

    pub(crate) fn revision(self) -> u64 {
        self.revision
    }

    pub(crate) fn is_current(self, world: &World) -> bool {
        world
            .get::<CatalogQueryState>(self.entity)
            .is_some_and(|state| state.revision == self.revision)
    }
}

pub(crate) fn begin(world: &mut World, entity: Entity) -> Option<CatalogQueryToken> {
    clear_detail_error(world, entity);
    let mut state = world.get_mut::<CatalogQueryState>(entity)?;
    state.revision += 1;
    state.running = true;
    state.pending = false;
    Some(CatalogQueryToken {
        entity,
        revision: state.revision,
    })
}

/// Detail recovery also offers re-selection; browser recovery retries its page-owned request target.
#[derive(Component)]
pub(crate) struct CatalogDetailRecovery(pub &'static str);
#[derive(Component)]
pub(crate) struct CatalogBrowserRecovery;
#[derive(Component)]
pub(crate) struct CatalogDetailError;
#[derive(Component)]
pub(crate) struct CatalogDetailRetry;
#[derive(Component)]
pub(crate) struct CatalogDetailReselect;

#[derive(Component)]
struct CatalogInitialLoading;

pub(crate) fn show_initial_loading(world: &mut World, entity: Entity) {
    let label = world.resource::<crate::i18n::I18n>().t("loading");
    world
        .entity_mut(entity)
        .despawn_children()
        .insert(Children::spawn(Spawn((
            CatalogInitialLoading,
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                row_gap: Val::Px(16.0),
                column_gap: Val::Px(16.0),
                ..default()
            },
            children![
                ui_widget::controls::spinner::spinner(()),
                (
                    Text::new(label),
                    ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY)
                ),
            ],
        ))));
}

fn clear_detail_error(world: &mut World, entity: Entity) {
    for child in layout_nodes(world, entity) {
        if world.get::<CatalogDetailError>(child).is_some() {
            world.despawn(child);
        }
    }
}

fn show_detail_error(world: &mut World, token: CatalogQueryToken) {
    if !token.is_current(world) {
        return;
    }
    let route = world.get::<CatalogDetailRecovery>(token.entity).map(|r| r.0);
    if route.is_none() && world.get::<CatalogBrowserRecovery>(token.entity).is_none() {
        return;
    }
    clear_detail_error(world, token.entity);
    if !has_results(world, token.entity) {
        world.entity_mut(token.entity).despawn_children();
    }
    let i18n = world.resource::<crate::i18n::I18n>();
    let message = i18n.t(if route.is_some() {
        "catalog-detail-load-failed"
    } else {
        "catalog-window-load-failed"
    });
    let retry = i18n.t("catalog-detail-retry");
    let reselect = i18n.t("catalog-detail-reselect");
    let entity = token.entity;
    let panel = world
        .spawn((
            CatalogDetailError,
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                padding: UiRect::all(Val::Px(16.0)),
                row_gap: Val::Px(8.0),
                ..default()
            },
            children![
                (
                    Text::new(message),
                    ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY)
                ),
                (
                    CatalogDetailRetry,
                    (
                        ds::labelled_button(retry, ds::ButtonKind::Secondary, None),
                        bevy::ui_widgets::observe(move |_event: On<ui_widget::TapActivate>, mut commands: Commands| {
                            commands.trigger(RetryCatalogWindow { entity });
                        })
                    )
                ),
                (
                    CatalogDetailReselect,
                    (
                        ds::labelled_button(reselect, ds::ButtonKind::Ghost, None),
                        bevy::ui_widgets::observe(
                            move |_event: On<ui_widget::TapActivate>, mut router: PageNavigator| {
                                if let Some(route) = route
                                    && !router.back()
                                    && let Err(error) = router.replace(page_location(route, PageArgs::new()))
                                {
                                    warn!(%error, "Catalog recovery navigation failed");
                                }
                            }
                        )
                    )
                ),
            ],
        ))
        .id();
    if route.is_none() {
        for child in descendants(world, panel) {
            if world.get::<CatalogDetailReselect>(child).is_some() {
                world.despawn(child);
            }
        }
    }
    world.entity_mut(entity).insert_children(0, &[panel]);
}

pub(crate) fn spawn<F, Fut>(token: CatalogQueryToken, query: F) -> AsyncTask
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = anyhow::Result<CommandQueue>> + Send + 'static,
{
    AsyncTask::spawn(async move |ivk| {
        let mut result = match query(ivk).await {
            Ok(mut result) => {
                result.push(move |world: &mut World| {
                    if token.is_current(world) {
                        clear_detail_error(world, token.entity);
                    }
                });
                result
            }
            Err(error) => {
                warn!(%error, "Catalog query failed; retaining the current view");
                let mut result = CommandQueue::default();
                result.push(move |world: &mut World| show_detail_error(world, token));
                result
            }
        };
        result.push(move |world: &mut World| {
            // Pace background reads from completion, including slow or failed
            // requests. Pending notices survive; explicit user reads bypass this.
            let now = world.resource::<Time<Real>>().elapsed();
            if let Some(mut state) = world.get_mut::<CatalogQueryState>(token.entity)
                && state.revision == token.revision
            {
                state.running = false;
                state.settled_at = Some(now);
            }
        });
        Ok(result)
    })
}

#[cfg(test)]
fn active_page(world: &World) -> Option<Entity> {
    world.get_resource::<PageNavigationState>()?.current()?.instance()
}

fn invalidate_catalog_view(ev: On<MusicMetadataUpdated>, mut states: Query<&mut CatalogQueryState>) {
    if ev.0.is_empty() || ev.0.covers_only {
        return;
    }
    for mut state in &mut states {
        if !state.explicit_only && !state.pending {
            state.pending = true;
        }
    }
}

fn dispatch_catalog_refresh(
    router: Option<Res<PageNavigationState>>,
    time: Res<Time<Real>>,
    mut demand: ResMut<ui_widget::UiUpdateDemand>,
    mut states: Query<&mut CatalogQueryState>,
    search: Query<(Entity, &Visibility), With<crate::ui::view::home::search_dialog::SearchDialog>>,
    mut commands: Commands,
) {
    let active = router.as_deref().and_then(|router| router.current()?.instance());
    let visible_search = search
        .iter()
        .find_map(|(id, v)| (*v != Visibility::Hidden).then_some(id));
    for page in [active, visible_search].into_iter().flatten() {
        let Ok(mut state) = states.get_mut(page) else { continue };
        if !state.pending || state.running {
            continue;
        }
        if let Some(at) = state.settled_at.map(|settled| settled + REFRESH_INTERVAL)
            && time.elapsed() < at
        {
            demand.wake_at(time.startup() + at);
            continue;
        }
        state.pending = false;
        commands.trigger(RefreshCatalogView { entity: page });
    }
}

// Likes, subscriptions and user playlists can change the membership of the
// personal catalog without changing a file. Keep collected and remote windows intact.
fn invalidate_personal<E: Event>(
    _: On<E>,
    mut states: Query<(&crate::ui::catalog_source::MusicView, &mut CatalogQueryState)>,
) {
    for (view, mut state) in &mut states {
        if view.personal() && !state.pending {
            state.request_refresh();
        }
    }
}

pub(crate) struct CatalogRefreshPlugin;

impl Plugin for CatalogRefreshPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ui_widget::UiUpdateDemand>()
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(
                PostUpdate,
                scroll::restore_catalog_scroll
                    .after(bevy::ui::UiSystems::Layout)
                    .after(crate::ui::widget::pooled_card_grid::sync_grid_layout),
            )
            .add_observer(invalidate_catalog_view)
            .add_observer(
                |_: On<crate::ui::ui_event::CatalogPositionsChanged>, mut states: Query<&mut CatalogQueryState>| {
                    for mut state in &mut states {
                        if !state.explicit_only && !state.pending {
                            state.request_refresh();
                        }
                    }
                },
            )
            .add_observer(invalidate_personal::<crate::ui::ui_event::MusiclistChangedEvent>)
            .add_observer(invalidate_personal::<crate::ui::ui_event::FavoritedContentChanged>)
            .add_observer(invalidate_catalog_scope)
            .add_observer(invalidate_from_scan_progress)
            .add_systems(
                Update,
                (
                    dispatch_catalog_refresh,
                    dispatch_catalog_append.after(ui_widget::PooledListRangeUpdate),
                )
                    .chain(),
            );
    }
}

#[cfg(test)]
mod tests;

/// Navigation resets mounted scroll owners; background refresh does not call this.
pub(crate) fn reset_scroll(world: &mut World, parts: &[Entity]) {
    for &child in parts {
        reset_scroll_viewport(world, child);
    }
}

/// A source/sort change owns the new position, including before the first wheel frame.
pub(crate) fn reset_scroll_viewport(world: &mut World, viewport: Entity) {
    scroll::cancel_restore(world, viewport);
    if world.get::<ui_widget::EnhancedScroll>(viewport).is_some() {
        world.trigger(ui_widget::StopScroll { entity: viewport });
    }
    if let Some(mut position) = world.get_mut::<ScrollPosition>(viewport) {
        if position.0 != Vec2::ZERO {
            position.0 = Vec2::ZERO;
        }
    }
}

fn invalidate_from_scan_progress(
    event: On<crate::ui::ui_event::ScanProgress>,
    mut states: Query<(
        &mut CatalogQueryState,
        Option<&crate::ui::view::library_detail::LibraryDetailQuery>,
    )>,
) {
    use crate::ui::ui_event::ScanProgressType;
    let ScanProgressType::Library(libraries) = &event.t else {
        return;
    };
    // Positive scan commits request a refresh without superseding the live query.
    for (mut state, detail) in &mut states {
        if !state.explicit_only
            && !state.pending
            && libraries.iter().any(|library| {
                library.is_scanning
                    && library
                        .scan_scope
                        .as_ref()
                        .is_none_or(|scope| detail.is_none_or(|query| query.affected_by_scan(scope)))
            })
        {
            state.request_refresh();
        }
    }
}

fn invalidate_catalog_scope(
    event: On<crate::ui::ui_event::CatalogScopeChanged>,
    library_pages: Query<(), With<crate::ui::view::library_detail::LibraryDetailQuery>>,
    mut states: Query<(Entity, &mut CatalogQueryState)>,
) {
    // Retained pages keep invalidations while hidden; dispatch reads only the active owner.
    for (page, mut state) in &mut states {
        if !library_pages.contains(page) && !state.explicit_only {
            if event
                .0
                .scan_scope
                .as_ref()
                .is_some_and(|scope| !scope.departed_directories.is_empty())
            {
                state.invalidate_scope();
            } else if !state.pending {
                state.request_refresh();
            }
        }
    }
}

/// Loaded prefix of a local catalog. Scope totals remain owned by the page.
#[derive(Component)]
pub(crate) struct CatalogBrowse {
    pub loaded: usize,
    pub has_more: bool,
}

#[derive(EntityEvent)]
pub(crate) struct AppendCatalog {
    pub entity: Entity,
}

fn dispatch_catalog_append(
    router: Option<Res<PageNavigationState>>,
    pages: Query<(
        &CatalogQueryState,
        Option<&CatalogBrowse>,
        Option<&RelatedCatalogBrowse>,
    )>,
    parents: Query<&ChildOf>,
    errors: Query<Entity, With<CatalogDetailError>>,
    related: Query<(Entity, &ScrollPosition, &ComputedNode, &Node), With<RelatedCatalogResults>>,
    lists: Query<(
        Entity,
        &ui_widget::PooledListState,
        Option<&crate::ui::widget::pooled_card_grid::PooledCardGrid>,
        Has<scroll::CatalogScrollOwner>,
    )>,
    mut commands: Commands,
) {
    let Some(page) = router.as_deref().and_then(|router| router.current()?.instance()) else {
        return;
    };
    let Ok((query, browse, related_browse)) = pages.get(page) else {
        return;
    };
    if query.running || query.pending {
        return;
    }
    let browse = browse.filter(|value| value.has_more && value.loaded > 0);
    let related_browse = related_browse.filter(|value| value.has_more && value.loaded > 0);
    if browse.is_none() && related_browse.is_none() {
        return;
    }
    // Query only the actual scroll/list owners, not every text/icon in the page.
    let belongs = |entity| parents.iter_ancestors(entity).any(|ancestor| ancestor == page);
    if errors.iter().any(belongs) {
        return;
    }
    if related_browse.is_some()
        && related.iter().any(|(entity, position, computed, node)| {
            if !belongs(entity) || node.display == Display::None || computed.size().x <= 0.0 {
                return false;
            }
            let width = computed.size().x * computed.inverse_scale_factor();
            let content = computed.content_size().x * computed.inverse_scale_factor();
            content > 0.0 && ui_widget::effective_scroll_position(position, computed).x + width + 240.0 >= content
        })
    {
        commands.trigger(AppendRelatedCatalog { entity: page });
        return;
    }
    let Some(browse) = browse else { return };
    // 外层音乐库中的文件夹与曲目共用滚动位置，只有目录自身的卡片负责分页。
    let visible_end = lists
        .iter()
        .find(|(entity, _, grid, owns_scroll)| (grid.is_none() || *owns_scroll) && belongs(*entity))
        .map(|(_, rows, grid, _)| grid.map_or(rows.visible_range.end, |grid| grid.visible_cards(rows).end))
        .unwrap_or(0);
    if visible_end > 0 && visible_end.saturating_add(20) >= browse.loaded {
        commands.trigger(AppendCatalog { entity: page });
    }
}

/// The related horizontal strip shares the page request/retry owner with its track list.
#[derive(Component)]
pub(crate) struct RelatedCatalogBrowse {
    pub loaded: usize,
    pub has_more: bool,
    pub revision: String,
}

#[derive(Component)]
pub(crate) struct RelatedCatalogResults;

#[derive(EntityEvent)]
pub(crate) struct AppendRelatedCatalog {
    pub entity: Entity,
}
