//! Home catalog highlights, common actions and search.

mod album_preview;
mod collection_load;
mod listening;
use collection_load::*;
mod album_shelf;
mod search_catalog;
pub(crate) mod search_dialog;
mod search_results;
use search_dialog::{HomeSearchInput, SearchBody};

use crate::ui::catalog_refresh::CatalogQueryState;
#[cfg(test)]
use album_shelf::HomeAlbums;
use album_shelf::{HomeAlbumsLoad, load_albums};
#[cfg(test)]
use search_results::fire_search_task;
use search_results::{queue_search_task, refresh_home_search};

use crate::router_setup::*;
use crate::{
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
        ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
    },
    router_setup::{R_LIBRARY, R_SETTINGS},
    ui::widget::{
        external_library_dialog::ChooseLibrarySource,
        pooled_card_grid::{
            AlbumCardItem, CardItem, LocalCardItems, PooledCardClickPolicy, PooledCardGridBundle, PooledCardGridInner,
            calculate_columns, card_grid_content_height, create_pooled_card, initial_card_visible_range,
        },
        pooled_music_list::{MUSIC_ITEM_GAP, MUSIC_ITEM_HEIGHT, MusicListDataSource},
        sort_dialog::{OpenSortDialog, SortDialogOption, SortSelected},
        statistics::Statistics,
        track_filter::{SearchDebounceTimer, SearchLoadingContent},
    },
    ui::{
        ui_event::{
            CatalogScopeChanged, MusiclistChangedEvent, NetworkRelationshipsRefreshed, ScanProgress, ScanProgressType,
        },
        view::content_actions::{AddLibraryActionSucceeded, RequestMusiclistImport},
    },
};
#[cfg(test)]
use bevy::ui_widgets::Button as HeadlessButton;
use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe, window::RequestRedraw};
use bevy_ui_router::prelude::{RouteQueries, RouteScroll, RouteScrollCommandsExt, RouteScrollRestorePolicy};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    emit::MusiclistChangeKind,
    invoke::{
        DiscoveredClientInfo, GetLibraryInvoke, InvokeSenderTrait, ParentFilter, PlaySourceContext,
        QueueSourceDescriptor, SEARCH_WINDOW_DESCRIPTOR_LIMIT, SearchAlbumsInvoke, SearchArtistsInvoke,
        SearchMusicsInvoke, SearchRemoteAlbumsInvoke, SearchRemoteArtistsInvoke, SearchRemoteMusicsInvoke,
        SearchWindowDescriptor,
    },
    music::MusicMeta,
    music_list::{SortField, SortOrder},
    musiclist_display::MusicListDisplayMeta,
    query::{AlbumInfo, AlbumSortField, ArtistInfo, ArtistSortField, SearchMatchMode, SearchTarget},
};
use tracing::{debug, info, warn};
use ui_widget::{
    PooledListBundle, TabChanged, TapActivate, TextInputValue, ThemeBackgroundColor, ThemeTextColor, compact_tab_bar,
    tokens,
};
use uuid::Uuid;

const HOME_SEARCH_SORT_PAGE_TAG: &str = "home-search";
const HOME_SEARCH_WINDOW_LIMIT: u32 = SEARCH_WINDOW_DESCRIPTOR_LIMIT as u32;
const HOME_SEARCH_INPUT_REDRAW_REASON: &str = "home-search-input";

const SEARCH_MUSIC_SORT_OPTIONS: &[(SortField, SortOrder, &str)] = &[
    (SortField::Title, SortOrder::Asc, "sort-title-asc"),
    (SortField::Title, SortOrder::Desc, "sort-title-desc"),
    (SortField::Artist, SortOrder::Asc, "sort-artist-asc"),
    (SortField::Artist, SortOrder::Desc, "sort-artist-desc"),
    (SortField::Album, SortOrder::Asc, "sort-album-asc"),
    (SortField::Album, SortOrder::Desc, "sort-album-desc"),
    (SortField::Duration, SortOrder::Asc, "sort-duration-asc"),
    (SortField::Duration, SortOrder::Desc, "sort-duration-desc"),
    (SortField::DateAdded, SortOrder::Asc, "sort-date-added-asc"),
    (SortField::DateAdded, SortOrder::Desc, "sort-date-added-desc"),
];

const SEARCH_ALBUM_SORT_OPTIONS: &[(AlbumSortField, SortOrder, &str)] = &[
    (AlbumSortField::Name, SortOrder::Asc, "sort-name-asc"),
    (AlbumSortField::Name, SortOrder::Desc, "sort-name-desc"),
    (AlbumSortField::Artist, SortOrder::Asc, "sort-artist-asc"),
    (AlbumSortField::Artist, SortOrder::Desc, "sort-artist-desc"),
    (AlbumSortField::TrackCount, SortOrder::Asc, "sort-track-count-asc"),
    (AlbumSortField::TrackCount, SortOrder::Desc, "sort-track-count-desc"),
];

const SEARCH_ARTIST_SORT_OPTIONS: &[(ArtistSortField, SortOrder, &str)] = &[
    (ArtistSortField::Name, SortOrder::Asc, "sort-name-asc"),
    (ArtistSortField::Name, SortOrder::Desc, "sort-name-desc"),
    (ArtistSortField::TrackCount, SortOrder::Asc, "sort-track-count-asc"),
    (ArtistSortField::TrackCount, SortOrder::Desc, "sort-track-count-desc"),
];

fn collection_heading<A: Bundle>(
    title: String,
    route: &'static str,
    action: A,
    icons: &SvgIconsArc,
) -> impl Bundle + use<A> {
    use ui_widget::design_system as ds;
    (
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            min_height: Val::Px(36.),
            margin: UiRect::bottom(Val::Px(8.)),
            ..default()
        },
        Name::new("home-section-heading"),
        bevy_flair::prelude::ClassList::new("home-section-heading"),
        children![
            (
                ds::button_root(ds::ButtonKind::Ghost),
                PageLink::push(page_location(route, PageArgs::new())),
                Node::default(),
                children![
                    (
                        Text::new(title),
                        bevy_flair::prelude::ClassList::new("ordinary-home-collection-heading"),
                        ui_widget::ui_text_font(16.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                        Pickable::IGNORE
                    ),
                    ds::button_icon(icons.chevron_right())
                ]
            ),
            action
        ],
    )
}

fn settings_network_link() -> PageLink {
    PageLink::push(page_location(R_SETTINGS, PageArgs::from([("tab", "network")])))
}

// ============================================================================
// 组件定义
// ============================================================================

#[derive(Component)]
struct HomeLibraryContainer;

#[derive(Component)]
struct HomeMusiclistsContainer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeContentLoadStatus {
    Loading,
    Ready,
    Stale,
    Error,
}

impl HomeContentLoadStatus {
    fn needs_retry(self) -> bool {
        matches!(self, Self::Stale | Self::Error)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeContentLoadApplication {
    RenderReady,
    ClearInitialLoading,
    PreserveReady,
}

fn decide_home_content_load_application(status: HomeContentLoadStatus, result_ok: bool) -> HomeContentLoadApplication {
    if result_ok {
        HomeContentLoadApplication::RenderReady
    } else if matches!(status, HomeContentLoadStatus::Ready | HomeContentLoadStatus::Stale) {
        HomeContentLoadApplication::PreserveReady
    } else {
        HomeContentLoadApplication::ClearInitialLoading
    }
}

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HomePairAction;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HomeAddLibraryAction;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HomeImportMusiclistAction;

#[derive(Component)]
struct HomeScrollBody;

#[derive(Component, Clone, Copy)]
struct HomeLoadKeys {
    albums_token: Uuid,
    albums_generation: u64,
    library_token: Uuid,
    library_generation: u64,
    musiclists_token: Uuid,
    musiclists_generation: u64,
}

impl HomeLoadKeys {
    fn initial() -> Self {
        Self {
            albums_token: Uuid::now_v7(),
            albums_generation: 1,
            library_token: Uuid::now_v7(),
            library_generation: 1,
            musiclists_token: Uuid::now_v7(),
            musiclists_generation: 1,
        }
    }
}

#[derive(Component)]
struct HomeOverview;

impl Default for SearchState {
    fn default() -> Self {
        Self {
            generation: 0,
            keyword: String::new(),
            active_tab: 0,
            is_searching: false,
            match_mode: SearchMatchMode::Fuzzy,
            target: SearchTarget::Music,
            music_sort_by: SortField::Title,
            music_sort_order: SortOrder::Asc,
            album_sort_by: AlbumSortField::Name,
            album_sort_order: SortOrder::Asc,
            artist_sort_by: ArtistSortField::Name,
            artist_sort_order: SortOrder::Asc,
            discovered_clients: Vec::new(),
            unavailable: None,
        }
    }
}

/// A search task owns its state independently of the page underneath it.
#[derive(Component, Clone)]
pub(crate) struct SearchState {
    /// generation 计数器，每次发送新搜索请求时递增
    generation: u32,
    /// 当前搜索关键词
    keyword: String,
    /// 当前选中的 Tab index (0 = 本机)
    active_tab: usize,
    /// 是否处于搜索模式
    is_searching: bool,
    /// 当前搜索匹配模式
    match_mode: SearchMatchMode,
    /// 当前搜索目标
    target: SearchTarget,
    /// exact music 排序字段
    music_sort_by: SortField,
    /// exact music 排序方向
    music_sort_order: SortOrder,
    /// exact album 排序字段
    album_sort_by: AlbumSortField,
    /// exact album 排序方向
    album_sort_order: SortOrder,
    /// exact artist 排序字段
    artist_sort_by: ArtistSortField,
    /// exact artist 排序方向
    artist_sort_order: SortOrder,
    /// 允许读取的提供方以及当前选中的不可用设备。
    discovered_clients: Vec<(String, String)>,
    unavailable: Option<(usize, search_catalog::Unavailable)>,
}

fn home_search_sort_options(state: &SearchState, i18n: &crate::i18n::I18n) -> Option<Vec<SortDialogOption>> {
    if state.match_mode != SearchMatchMode::Exact {
        return None;
    }

    let options = match state.target {
        SearchTarget::Music => SEARCH_MUSIC_SORT_OPTIONS
            .iter()
            .map(|(field, order, key)| SortDialogOption {
                label: i18n.t(key),
                is_current: state.music_sort_by == *field && state.music_sort_order == *order,
            })
            .collect(),
        SearchTarget::Album => SEARCH_ALBUM_SORT_OPTIONS
            .iter()
            .map(|(field, order, key)| SortDialogOption {
                label: i18n.t(key),
                is_current: state.album_sort_by == *field && state.album_sort_order == *order,
            })
            .collect(),
        SearchTarget::Artist => SEARCH_ARTIST_SORT_OPTIONS
            .iter()
            .map(|(field, order, key)| SortDialogOption {
                label: i18n.t(key),
                is_current: state.artist_sort_by == *field && state.artist_sort_order == *order,
            })
            .collect(),
    };
    Some(options)
}

fn apply_home_search_sort_selection(state: &mut SearchState, index: usize) -> bool {
    if state.match_mode != SearchMatchMode::Exact {
        return false;
    }

    match state.target {
        SearchTarget::Music => {
            let Some((field, order, _)) = SEARCH_MUSIC_SORT_OPTIONS.get(index) else {
                return false;
            };
            state.music_sort_by = *field;
            state.music_sort_order = *order;
        }
        SearchTarget::Album => {
            let Some((field, order, _)) = SEARCH_ALBUM_SORT_OPTIONS.get(index) else {
                return false;
            };
            state.album_sort_by = *field;
            state.album_sort_order = *order;
        }
        SearchTarget::Artist => {
            let Some((field, order, _)) = SEARCH_ARTIST_SORT_OPTIONS.get(index) else {
                return false;
            };
            state.artist_sort_by = *field;
            state.artist_sort_order = *order;
        }
    }
    true
}

impl SearchState {
    fn blocked_source(&self) -> Option<search_catalog::Unavailable> {
        self.unavailable
            .filter(|(index, _)| *index == self.active_tab)
            .map(|(_, reason)| reason)
    }
}

fn search_endpoint_id_from_state(state: &SearchState) -> Option<String> {
    state
        .discovered_clients
        .get(state.active_tab.wrapping_sub(1))
        .map(|(eid, _)| eid.clone())
}

fn search_request_snapshot(page_entity: Entity, state: &SearchState) -> SearchRequestSnapshot {
    SearchRequestSnapshot {
        page_entity,
        generation: state.generation,
        keyword: state.keyword.clone(),
        endpoint_id: search_endpoint_id_from_state(state),
        match_mode: state.match_mode,
        target: state.target,
        music_sort_by: state.music_sort_by,
        music_sort_order: state.music_sort_order,
        album_sort_by: state.album_sort_by,
        album_sort_order: state.album_sort_order,
        artist_sort_by: state.artist_sort_by,
        artist_sort_order: state.artist_sort_order,
    }
}

#[derive(Component)]
struct HomeSearchTabs(Entity);

/// 搜索结果容器标记
#[derive(Component)]
#[require(Node)]
struct SearchResultContainer;

#[derive(Component)]
struct SearchResultsHost;

#[derive(Component)]
pub(crate) struct CompletedSearch {
    query: SearchRequestSnapshot,
    // Keep the selected occurrences in search order across metadata refreshes.
    tracks: Vec<lianyin_share::structs::music::CatalogTrackRef>,
}

impl CompletedSearch {
    pub(crate) fn playback(&self) -> (PlaySourceContext, QueueSourceDescriptor) {
        let query = &self.query;
        (
            PlaySourceContext::Search {
                keyword: query.keyword.clone(),
                endpoint_id: query.endpoint_id.clone(),
                match_mode: query.match_mode,
                target: query.target,
                music_ids: self.tracks.iter().map(|t| t.music_id.clone()).collect(),
            },
            QueueSourceDescriptor::SearchWindow(SearchWindowDescriptor {
                keyword: query.keyword.clone(),
                endpoint_id: query.endpoint_id.clone(),
                match_mode: query.match_mode,
                target: query.target,
                tracks: self.tracks.clone(),
            }),
        )
    }
}

#[derive(Component)]
struct SearchRetry;

#[derive(Component)]
struct RemoteSearchDetailNotice;

#[derive(Clone, PartialEq, Eq)]
struct SearchRequestSnapshot {
    page_entity: Entity,
    generation: u32,
    keyword: String,
    endpoint_id: Option<String>,
    match_mode: SearchMatchMode,
    target: SearchTarget,
    music_sort_by: SortField,
    music_sort_order: SortOrder,
    album_sort_by: AlbumSortField,
    album_sort_order: SortOrder,
    artist_sort_by: ArtistSortField,
    artist_sort_order: SortOrder,
}

impl SearchRequestSnapshot {
    fn same_query(&self, other: &Self) -> bool {
        self.page_entity == other.page_entity
            && self.keyword == other.keyword
            && self.endpoint_id == other.endpoint_id
            && self.match_mode == other.match_mode
            && self.target == other.target
            && self.music_sort_by == other.music_sort_by
            && self.music_sort_order == other.music_sort_order
            && self.album_sort_by == other.album_sort_by
            && self.album_sort_order == other.album_sort_order
            && self.artist_sort_by == other.artist_sort_by
            && self.artist_sort_order == other.artist_sort_order
    }
}

// ============================================================================
// 搜索插件（注册 Update 系统）
// ============================================================================

pub struct HomeSearchPlugin;

impl Plugin for HomeSearchPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ui_widget::UiUpdateDemand>()
            .init_resource::<HomeShortcutsOpen>()
            .add_systems(
                Update,
                (
                    sections::sync_shared_libraries,
                    listening::sync.after(dispatch_collections),
                ),
            )
            .add_systems(
                Update,
                (
                    search_dialog::shortcut,
                    watch_search_input,
                    tick_search_debounce.after(watch_search_input),
                    sync_disabled_search_cards,
                ),
            )
            .add_systems(
                Update,
                (
                    search_dialog::close_on_navigation,
                    ready_home_scroll_restore,
                    refresh_home_sections_on_return,
                    dispatch_collections.after(refresh_home_sections_on_return),
                )
                    .after(crate::router_setup::PageNavigationSet::Published),
            )
            .add_observer(
                |event: On<ui_widget::CollapsibleChanged>,
                 headers: Query<(), With<HomeShortcuts>>,
                 mut saved: ResMut<HomeShortcutsOpen>,
                 mut commands: Commands| {
                    if !headers.contains(event.entity) {
                        return;
                    }
                    let open = event.expanded;
                    if saved.0 == open {
                        return;
                    }
                    saved.0 = open;
                    commands.trigger(super::settings::remember_layout(
                        lianyin_share::structs::invoke::SetFrontendSettingsInvoke::HomeShortcutsOpen(open),
                    ));
                },
            )
            .add_observer(on_search_tab_changed)
            .add_observer(on_search_clients_refreshed)
            .add_observer(dirty_libraries::<AddLibraryActionSucceeded>)
            .add_observer(dirty_libraries::<CatalogScopeChanged>)
            .add_observer(dirty_libraries::<crate::ui::ui_event::CatalogPositionsChanged>)
            .add_observer(invalidate_home_libraries_from_scan)
            .add_observer(invalidate_home_musiclists)
            .add_observer(on_search_retry)
            .add_observer(refresh_home_search);
    }
}

fn refresh_home_sections_on_return(
    navigation: Res<PageNavigationState>,
    mut previous_page: Local<Option<Entity>>,
    homes: Query<Ref<HomeOverview>>,
    children: Query<&Children>,
    mut listening: Query<&mut listening::Listening>,
    mut albums: Query<&mut HomeAlbumsLoad>,
    mut collections: Query<&mut HomeCollectionLoad>,
    mut commands: Commands,
) {
    let Some(page) = navigation.current().and_then(|page| page.instance()) else {
        return;
    };
    if *previous_page == Some(page) {
        return;
    }
    *previous_page = Some(page);
    let Ok(overview) = homes.get(page) else {
        return;
    };
    // First reads belong to the builder. Retained snapshots are refreshed by
    // catalog/membership events, with navigation retrying failed sections.
    if overview.is_added() {
        return;
    }
    for descendant in children.iter_descendants(page) {
        if let Ok(state) = listening.get_mut(descendant) {
            listening::Listening::retry_failed(state);
        }
        if let Ok(mut state) = albums.get_mut(descendant)
            && state.status.needs_retry()
        {
            state.generation = state.generation.wrapping_add(1);
            commands.trigger(load_albums(state.token, state.generation, state.offset));
        }
        if let Ok(mut state) = collections.get_mut(descendant)
            && state.status.needs_retry()
        {
            state.dirty = true;
        }
    }
}

fn ready_home_scroll_restore(
    bodies: Query<Entity, With<HomeScrollBody>>,
    children: Query<&Children>,
    albums: Query<&HomeAlbumsLoad>,
    collections: Query<(&HomeCollectionLoad, Has<HomeLibraryContainer>)>,
    restores: RouteQueries,
    mut commands: Commands,
) {
    let restores = restores.read();
    for body in &bodies {
        let Some(restore) = restores.pending(body, "body") else {
            continue;
        };
        let mut ready = (false, false, false);
        for child in children.iter_descendants(body) {
            if let Ok(state) = albums.get(child) {
                ready.0 = state.status != HomeContentLoadStatus::Loading;
            }
            if let Ok((state, library)) = collections.get(child) {
                let loaded = state.status != HomeContentLoadStatus::Loading;
                if library {
                    ready.1 = loaded;
                } else {
                    ready.2 = loaded;
                }
            }
        }
        if ready == (true, true, true) {
            commands.ready_route_scroll(restore.id());
        }
    }
}

fn sync_disabled_search_cards(
    mut commands: Commands,
    cards: Query<(Entity, &PooledCardClickPolicy, Has<InteractionDisabled>), Changed<PooledCardClickPolicy>>,
) {
    for (entity, policy, disabled) in &cards {
        if policy.disabled && !disabled {
            commands.entity(entity).insert(InteractionDisabled);
        } else if !policy.disabled && disabled {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

// ============================================================================
// 路由 build 函数
// ============================================================================

fn home_pair_action_card(icons: &SvgIconsArc, i18n: &crate::i18n::I18n) -> impl Bundle + use<> {
    shortcut_card(
        icons.link(),
        i18n.t("home-shortcut-pair"),
        icons,
        (
            HomePairAction,
            settings_network_link(),
            Name::new("home_pair_action_card"),
        ),
    )
}

fn shortcut_card<B: Bundle>(
    icon: bevy_resvg::prelude::UiSvg,
    label: String,
    icons: &SvgIconsArc,
    action: B,
) -> impl Bundle + use<B> {
    let (button, hover, tab, mut classes) =
        ui_widget::design_system::button_root(ui_widget::design_system::ButtonKind::Ghost);
    classes.add("ordinary-home-shortcut");
    (
        action,
        button,
        hover,
        tab,
        classes,
        Node {
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            min_height: Val::Px(52.0),
            align_items: AlignItems::Center,
            column_gap: Val::Px(8.0),
            padding: UiRect::horizontal(Val::Px(8.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        children![
            (
                bevy_flair::prelude::ClassList::new("ordinary-home-shortcut-mark"),
                Node {
                    width: Val::Px(32.0),
                    height: Val::Px(32.0),
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                children![(
                    icon,
                    Node {
                        width: Val::Px(16.0),
                        height: Val::Px(16.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                    bevy::picking::Pickable::IGNORE
                )],
            ),
            (
                Text::new(label),
                ui_widget::ui_text_font(13.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                ThemeTextColor(tokens::TEXT_PRIMARY),
                bevy::picking::Pickable::IGNORE,
                Node {
                    min_width: Val::ZERO,
                    flex_grow: 1.0,
                    ..default()
                },
            ),
            (
                icons.chevron_right(),
                bevy_flair::prelude::ClassList::new("ordinary-home-shortcut-chevron"),
                Node {
                    width: Val::Px(16.0),
                    height: Val::Px(16.0),
                    flex_shrink: 0.0,
                    ..default()
                },
                crate::ui::viewport::WidthLayout(|node, size| {
                    node.display = if size < crate::ui::viewport::ViewportSize::Medium {
                        Display::None
                    } else {
                        Display::Flex
                    };
                }),
                ThemeTextColor(tokens::TEXT_MUTED),
                bevy::picking::Pickable::IGNORE,
            ),
        ],
    )
}

fn home_add_library_action_card(icons: &SvgIconsArc, i18n: &crate::i18n::I18n) -> impl Bundle + use<> {
    (
        ui_widget::design_system::labelled_button(
            i18n.t("library-add"),
            ui_widget::design_system::ButtonKind::Ghost,
            Some(icons.folder_plus()),
        ),
        (
            HomeAddLibraryAction,
            Name::new("home_add_library_action_card"),
            observe(|ev: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ChooseLibrarySource {
                    owner: ev.event_target(),
                });
            }),
        ),
    )
}

fn home_import_musiclist_action_card(icons: &SvgIconsArc, i18n: &crate::i18n::I18n) -> impl Bundle + use<> {
    (
        ui_widget::design_system::labelled_button(
            i18n.t("button-import"),
            ui_widget::design_system::ButtonKind::Ghost,
            Some(icons.upload()),
        ),
        (
            HomeImportMusiclistAction,
            observe(|ev: On<TapActivate>, mut commands: Commands| {
                commands.trigger(RequestMusiclistImport {
                    owner: ev.event_target(),
                });
            }),
        ),
    )
}

#[derive(Component)]
struct HomeShortcuts;

#[derive(Resource, Default)]
pub(crate) struct HomeShortcutsOpen(pub bool);

fn home_shortcuts(icons: &SvgIconsArc, i18n: &crate::i18n::I18n, expanded: bool) -> impl Bundle + use<> {
    use bevy::text::FontWeight;
    use ui_widget::{CollapsibleChevron, CollapsibleContent, CollapsibleHeader, CollapsiblePanel};
    let (button, hover, tab, mut classes) =
        ui_widget::design_system::button_root(ui_widget::design_system::ButtonKind::Ghost);
    classes.add("ordinary-home-shortcut-toggle");
    (
        CollapsiblePanel { expanded },
        HomeShortcuts,
        bevy_flair::prelude::ClassList::new("ordinary-home-shortcuts"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            margin: UiRect::bottom(Val::Px(16.0)),
            ..default()
        },
        children![
            (
                button,
                hover,
                tab,
                classes,
                CollapsibleHeader,
                Node {
                    min_height: Val::Px(40.0),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    padding: UiRect::right(Val::Px(8.0)),
                    ..default()
                },
                children![
                    (
                        Text::new(i18n.t("home-shortcuts")),
                        ui_widget::ui_text_font(18.0).with_font_weight(FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                        bevy::picking::Pickable::IGNORE
                    ),
                    (
                        icons.chevron_up(),
                        Node {
                            width: Val::Px(18.0),
                            height: Val::Px(18.0),
                            ..default()
                        },
                        CollapsibleChevron,
                        ui_widget::CollapsibleChevronWhenClosed(Rot2::radians(std::f32::consts::PI)),
                        ThemeTextColor(tokens::TEXT_MUTED),
                        bevy::picking::Pickable::IGNORE
                    ),
                ],
            ),
            (
                CollapsibleContent,
                Node {
                    display: Display::Grid,
                    grid_template_columns: RepeatedGridTrack::flex(2, 1.0),
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    ..default()
                },
                crate::ui::viewport::WidthLayout(|node, size| {
                    // The collapsible owner controls display. Breakpoints only change columns.
                    let count = if size < crate::ui::viewport::ViewportSize::Medium {
                        2
                    } else {
                        4
                    };
                    node.grid_template_columns = RepeatedGridTrack::flex(count, 1.0);
                }),
                children![
                    shortcut_card(
                        icons.shield_check(),
                        i18n.t("home-action-activate"),
                        icons,
                        PageLink::push(page_location(R_SETTINGS_ACCOUNT, PageArgs::new()))
                    ),
                    home_pair_action_card(icons, i18n),
                    shortcut_card(
                        icons.folder_plus(),
                        i18n.t("home-shortcut-add"),
                        icons,
                        PageLink::push(page_location(R_LIBRARY, PageArgs::new()))
                    ),
                    shortcut_card(
                        icons.radio(),
                        i18n.t("connection-create-region"),
                        icons,
                        PageLink::push(page_location(
                            R_CONNECTION,
                            PageArgs::from([("action", "create-region")])
                        ))
                    ),
                ],
            ),
        ],
    )
}

fn home_collection_panel() -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            padding: UiRect::all(Val::Px(4.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
    )
}

fn build_home_sections(world: &World, keys: HomeLoadKeys, page: Entity) -> impl Bundle + use<> {
    let icons = &world.resource::<ResSvgIcons>().icons;
    let i18n = world.resource::<crate::i18n::I18n>();
    // The one local shortcut, adding music, is already available in the library panel.
    let shortcuts = (!crate::local_preview(world)).then(|| {
        home_shortcuts(
            icons,
            i18n,
            world.get_resource::<HomeShortcutsOpen>().is_some_and(|open| open.0),
        )
    });
    let library_title = i18n.t("home-section-library");
    let musiclists_title = i18n.t("home-section-musiclists");
    let loading = i18n.t("loading");

    let content = (
        bevy_flair::prelude::ClassList::new("ordinary-home-content"),
        Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            width: Val::Percent(100.0),
            align_self: AlignSelf::Center,
            ..default()
        },
        Children::spawn((
            Spawn(listening::section(page, keys)),
            SpawnIter(shortcuts.into_iter()),
            Spawn(album_shelf::shelf(i18n, keys.albums_token, keys.albums_generation)),
            Spawn((
                listening::Collections(page),
                bevy_flair::prelude::ClassList::new("ordinary-home-collections"),
                Node {
                    width: Val::Percent(100.0),
                    row_gap: Val::Px(16.0),
                    ..default()
                },
                children![
                    (
                        bevy_flair::prelude::ClassList::new("home-collection"),
                        Node {
                            flex_direction: FlexDirection::Column,
                            min_width: Val::ZERO,
                            ..default()
                        },
                        children![
                            collection_heading(
                                musiclists_title,
                                R_MUSICLISTS,
                                home_import_musiclist_action_card(icons, i18n),
                                icons
                            ),
                            (
                                HomeMusiclistsContainer,
                                HomeCollectionLoad::new(keys.musiclists_token, keys.musiclists_generation),
                                home_collection_panel(),
                                children![(
                                    Text::new(loading.clone()),
                                    (
                                        Node {
                                            padding: UiRect::all(Val::Px(16.0)),
                                            ..default()
                                        },
                                        TextFont {
                                            font_size: bevy::text::FontSize::Px(14.0),
                                            ..default()
                                        },
                                    ),
                                    ThemeTextColor(tokens::TEXT_MUTED),
                                ),],
                            ),
                        ],
                    ),
                    (
                        bevy_flair::prelude::ClassList::new("home-collection"),
                        Node {
                            flex_direction: FlexDirection::Column,
                            min_width: Val::ZERO,
                            ..default()
                        },
                        children![
                            collection_heading(
                                library_title,
                                R_LIBRARY,
                                home_add_library_action_card(icons, i18n),
                                icons
                            ),
                            (
                                HomeLibraryContainer,
                                HomeCollectionLoad::new(keys.library_token, keys.library_generation),
                                home_collection_panel(),
                                children![(
                                    Text::new(loading.clone()),
                                    (
                                        Node {
                                            padding: UiRect::all(Val::Px(16.0)),
                                            ..default()
                                        },
                                        TextFont {
                                            font_size: bevy::text::FontSize::Px(14.0),
                                            ..default()
                                        },
                                    ),
                                    ThemeTextColor(tokens::TEXT_MUTED),
                                ),],
                            ),
                        ],
                    ),
                ],
            )),
        )),
    );
    children![(
        Name::new("home_content"),
        HomeScrollBody,
        crate::ui::layout::ShellScrollStart,
        crate::ui::layout::ShellScrollEnd(16.0),
        RouteScroll::new("body").with_restore_policy(RouteScrollRestorePolicy::Explicit),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            overflow: Overflow {
                x: OverflowAxis::Hidden,
                y: OverflowAxis::Scroll,
            },
            ..default()
        },
        ui_widget::SmoothScroll,
        children![content],
    )]
}

fn trigger_home_section_loads(
    commands: &mut Commands,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
    keys: HomeLoadKeys,
) {
    commands.trigger(init_home_library_task(
        i18n.clone(),
        keys.library_token,
        keys.library_generation,
    ));
    commands.trigger(init_home_musiclists_task(
        icons,
        keys.musiclists_token,
        keys.musiclists_generation,
    ));
    commands.trigger(load_albums(keys.albums_token, keys.albums_generation, 0));
}

pub fn build(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    let content = build_view(world, parent);
    activate_view(world, content);
    content
}

pub(crate) fn build_view(world: &mut World, parent: Entity) -> Entity {
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("home_page"),
            crate::ui::catalog_source::MusicView::Personal,
            CatalogQueryState::default(),
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::hidden(),
                ..default()
            },
            HomeOverview,
        ))
        .id();

    let home_keys = HomeLoadKeys::initial();
    world.entity_mut(container_id).insert(home_keys);
    let home_sections = (
        Name::new("home_body"),
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        build_home_sections(world, home_keys, container_id),
    );

    world.entity_mut(container_id).with_child(home_sections);
    container_id
}

pub(crate) fn activate_view(world: &mut World, content: Entity) {
    let Some(keys) = world.entity_mut(content).take::<HomeLoadKeys>() else {
        return;
    };
    info!("Navigated to Home View");
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    trigger_home_section_loads(&mut world.commands(), icons, i18n, keys);
    world.entity_mut(content).insert(listening::Active);
}

// ============================================================================
// 搜索系统
// ============================================================================

fn watch_search_input(
    mut commands: Commands,
    mut search_states: Query<(&mut SearchState, &mut SearchDebounceTimer, &SearchBody)>,
    inputs: Query<(&TextInputValue, &HomeSearchInput), Changed<TextInputValue>>,
    mut nodes: Query<&mut Node>,
    i18n: Res<crate::i18n::I18n>,
    mut redraw_burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    for (value, input) in &inputs {
        let page = input.page;
        let Ok((mut state, mut timer, body)) = search_states.get_mut(page) else {
            continue;
        };
        if let Ok(mut node) = nodes.get_mut(input.clear) {
            let display = if value.0.is_empty() {
                Display::None
            } else {
                Display::Flex
            };
            if node.display != display {
                node.display = display;
            }
        }
        let keyword = lianyin_share::user_text::normalize_search(&value.0).unwrap_or_else(|_| {
            crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
            String::new()
        });
        if keyword == state.keyword {
            continue;
        }
        request_home_search_input_redraw_burst(&mut redraw_burst, &mut redraw);
        if keyword.is_empty() {
            search_dialog::reset(&mut state, &mut timer);
            let body = body.0;
            commands.queue(move |world: &mut World| {
                if world.get_entity(body).is_ok() {
                    search_dialog::show_hint(world, body);
                }
            });
            continue;
        }
        state.keyword = keyword;
        state.generation += 1;
        timer.schedule();
        if !state.is_searching {
            state.is_searching = true;
            switch_to_search_content(&mut commands, page, &state, &i18n);
            crate::emit_handler::request_client_snapshot(&mut commands);
        }
        queue_search_loading(&mut commands, page);
    }
}

fn request_home_search_input_redraw_burst(burst: &mut UiRedrawBurst, redraw: &mut MessageWriter<RequestRedraw>) {
    request_ui_redraw_burst_now(burst, redraw, HOME_SEARCH_INPUT_REDRAW_REASON);
}

/// 防抖定时器 tick + 触发搜索请求
fn tick_search_debounce(
    mut commands: Commands,
    mut search_states: Query<(Entity, &mut SearchState, &mut SearchDebounceTimer)>,
    mut demand: ResMut<ui_widget::UiUpdateDemand>,
) {
    for (page_entity, mut state, mut timer) in &mut search_states {
        if state.is_searching && !state.keyword.is_empty() && timer.pending() && timer.ready(&mut demand) {
            state.generation += 1;
            queue_search_task(&mut commands, search_request_snapshot(page_entity, &state));
        }
    }
}

fn search_results_host(world: &World, page: Entity) -> Option<Entity> {
    world
        .get::<Children>(world.get::<SearchBody>(page)?.0)?
        .iter()
        .find(|entity| world.get::<SearchResultsHost>(*entity).is_some())
}

fn show_search_results(world: &mut World, page: Entity, endpoint: Option<String>) -> Option<Entity> {
    if let Some(host) = search_results_host(world, page) {
        let (section, created) = crate::ui::widget::section_tabs::show_retained_section(world, host, endpoint, host);
        if created {
            world
                .entity_mut(section)
                .insert((SearchResultContainer, search_results_node()));
        }
        Some(section)
    } else {
        crate::ui::catalog_refresh::descendants(world, page)
            .into_iter()
            .find(|entity| world.get::<SearchResultContainer>(*entity).is_some())
    }
}

fn render_search_loading_in_world(world: &mut World, page: Entity) {
    let endpoint = world.get::<SearchState>(page).and_then(search_endpoint_id_from_state);
    let Some(container) = show_search_results(world, page, endpoint) else {
        return;
    };
    if let Some(reason) = world.get::<SearchState>(page).and_then(SearchState::blocked_source) {
        search_results::show_unavailable(world, container, reason);
        return;
    }
    if SearchLoadingContent::shown(world, container) {
        return;
    }
    if let Some(cached) = world.get::<CompletedSearch>(container)
        && let Some(state) = world.get::<SearchState>(page)
        && cached.query.same_query(&search_request_snapshot(page, state))
    {
        return;
    }
    world.entity_mut(container).remove::<CompletedSearch>();
    let loading = world.resource::<crate::i18n::I18n>().t("search-loading");
    clear_search_results(world, container, true, Val::ZERO);
    world.entity_mut(container).with_child((
        SearchLoadingContent,
        Text::new(loading),
        TextFont {
            font_size: bevy::text::FontSize::Px(14.0),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_MUTED),
    ));
}

fn clear_search_results(world: &mut World, container: Entity, centered: bool, gap: Val) {
    let mut container = world.entity_mut(container);
    container.despawn_children().remove::<MusicListDataSource>();
    let mut node = container
        .get_mut::<Node>()
        .expect("search result container requires Node");
    node.align_items = if centered {
        AlignItems::Center
    } else {
        AlignItems::Stretch
    };
    node.justify_content = if centered {
        JustifyContent::Center
    } else {
        JustifyContent::Start
    };
    node.row_gap = gap;
}

fn queue_search_loading(commands: &mut Commands, page: Entity) {
    commands.queue(move |world: &mut World| render_search_loading_in_world(world, page));
}

fn on_search_retry(
    ev: On<TapActivate>,
    mut commands: Commands,
    mut search_states: Query<(Entity, &mut SearchState, &mut SearchDebounceTimer)>,
    retries: Query<(), With<SearchRetry>>,
) {
    if !retries.contains(ev.event_target()) {
        return;
    }
    for (page_entity, mut state, mut timer) in &mut search_states {
        if !state.is_searching || state.keyword.is_empty() {
            continue;
        }
        if state.active_tab != 0 {
            crate::emit_handler::request_client_snapshot(&mut commands);
        }
        state.generation += 1;
        timer.clear();
        queue_search_loading(&mut commands, page_entity);
        queue_search_task(&mut commands, search_request_snapshot(page_entity, &state));
    }
}

/// 切换到搜索内容区
fn home_search_tab_labels(state: &SearchState, i18n: &crate::i18n::I18n) -> Vec<String> {
    let mut tab_labels = vec![i18n.t("search-tab-local")];
    for (_eid, name) in &state.discovered_clients {
        tab_labels.push(name.clone());
    }
    tab_labels
}

fn mount_home_search_tabs(world: &mut World, parent: Entity, page: Entity, labels: &[String], active: usize) {
    let labels = labels.iter().map(String::as_str).collect::<Vec<_>>();
    world.spawn((ChildOf(parent), HomeSearchTabs(page), compact_tab_bar(&labels, active)));
}

fn switch_to_search_content(
    commands: &mut Commands,
    page_entity: Entity,
    state: &SearchState,
    i18n: &crate::i18n::I18n,
) {
    let generation = state.generation;
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        let Some(mut state) = world
            .get::<SearchState>(page_entity)
            .filter(|current| current.is_searching && current.generation == generation)
            .cloned()
        else {
            return;
        };
        let Some(&SearchBody(workspace)) = world.get::<SearchBody>(page_entity) else {
            return;
        };
        if state.discovered_clients.is_empty() {
            search_catalog::initialize(world, &mut state, &i18n);
            let Some(mut current) = world.get_mut::<SearchState>(page_entity) else {
                return;
            };
            current.active_tab = state.active_tab;
            current.discovered_clients.clone_from(&state.discovered_clients);
            current.unavailable = state.unavailable;
        }
        let labels = home_search_tab_labels(&state, &i18n);
        let Ok(mut body) = world.get_entity_mut(workspace) else {
            return;
        };
        body.despawn_children();
        let tabs = world
            .spawn((
                ChildOf(workspace),
                Name::new("search_tab_bar"),
                bevy_flair::prelude::ClassList::new("home-search-width home-search-inset"),
                Node {
                    margin: UiRect::bottom(Val::Px(8.0)),
                    ..default()
                },
            ))
            .id();
        mount_home_search_tabs(world, tabs, page_entity, &labels, state.active_tab);
        search_catalog::mount(world, workspace, page_entity, &state, &i18n);
        let host = world
            .spawn((ChildOf(workspace), SearchResultsHost, search_results_node()))
            .id();
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
            world,
            host,
            search_endpoint_id_from_state(&state),
            host,
        );
        world
            .entity_mut(section)
            .insert((SearchResultContainer, search_results_node()));
    });
}

fn search_results_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: Val::Percent(0.0),
        min_height: Val::ZERO,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        overflow: Overflow::hidden(),
        ..default()
    }
}

/// Tab 切换 observer：更新 active_tab 并重新搜索
fn on_search_tab_changed(
    ev: On<TabChanged>,
    mut commands: Commands,
    tabs: Query<&HomeSearchTabs>,
    targets: Query<&search_catalog::TargetTabs>,
    mut exact: Query<(&mut Node, Has<bevy::ui::Checked>)>,
    mut search_states: Query<(Entity, &mut SearchState, &mut SearchDebounceTimer)>,
) {
    let target = targets.get(ev.tab_bar_entity).ok();
    let Some(page) = target
        .map(|owner| owner.page)
        .or_else(|| tabs.get(ev.tab_bar_entity).ok().map(|owner| owner.0))
    else {
        return;
    };
    let Ok((page_entity, mut state, mut timer)) = search_states.get_mut(page) else {
        return;
    };
    if !state.is_searching {
        return;
    }
    if let Some(owner) = target {
        let Some(&next) = [SearchTarget::Music, SearchTarget::Album, SearchTarget::Artist].get(ev.index) else {
            return;
        };
        if state.target == next {
            return;
        }
        let Ok((mut node, checked)) = exact.get_mut(owner.exact) else {
            return;
        };
        node.display = if next == SearchTarget::Music {
            Display::Flex
        } else {
            Display::None
        };
        state.target = next;
        state.match_mode = if next == SearchTarget::Music && !checked {
            SearchMatchMode::Fuzzy
        } else {
            SearchMatchMode::Exact
        };
    } else {
        if state.active_tab == ev.index || ev.index > state.discovered_clients.len() {
            return;
        }
        state.active_tab = ev.index;
    }
    state.generation += 1;
    timer.clear();
    queue_search_loading(&mut commands, page_entity);
    queue_search_task(&mut commands, search_request_snapshot(page_entity, &state));
}

fn on_home_search_sort_button_activate(
    ev: On<TapActivate>,
    mut commands: Commands,
    search_states: Query<&SearchState>,
    i18n: Res<crate::i18n::I18n>,
) {
    let core::result::Result::Ok(state) = search_states.single() else {
        return;
    };
    let Some(options) = home_search_sort_options(state, &i18n) else {
        return;
    };
    commands.trigger(OpenSortDialog {
        opener: ev.entity,
        presentation: crate::ui::widget::sort_dialog::SortDialogPresentation::Catalog,
        options,
        page_tag: HOME_SEARCH_SORT_PAGE_TAG,
    });
}

pub(crate) fn on_home_search_sort_selected(
    ev: On<SortSelected>,
    mut commands: Commands,
    mut search_states: Query<(Entity, &mut SearchState, &mut SearchDebounceTimer)>,
) {
    if ev.event().page_tag != HOME_SEARCH_SORT_PAGE_TAG {
        return;
    }
    let index = ev.event().index;

    for (page_entity, mut state, mut timer) in &mut search_states {
        if !apply_home_search_sort_selection(&mut state, index) {
            continue;
        }

        state.generation += 1;

        timer.clear();
        queue_search_loading(&mut commands, page_entity);
        queue_search_task(&mut commands, search_request_snapshot(page_entity, &state));
    }
}

fn on_search_clients_refreshed(
    event: On<NetworkRelationshipsRefreshed>,
    pages: Query<(Entity, &SearchState)>,
    mut commands: Commands,
) {
    if !event.read.is_current() {
        return;
    }
    let searching: Vec<_> = pages
        .iter()
        .filter(|(_, state)| state.is_searching)
        .map(|(page, _)| page)
        .collect();
    if searching.is_empty() {
        return;
    }
    let clients = event.clients.clone();
    let read = event.read.clone();
    commands.queue(move |world: &mut World| {
        if read.is_current() {
            // 同一设备以最后一条为准，按端点排序，保留原快照供其他页面使用。
            let by_id: std::collections::BTreeMap<_, _> = clients
                .iter()
                .map(|client| (client.endpoint_id.as_str(), client))
                .collect();
            for page in searching {
                update_search_clients(world, page, by_id.values().copied());
            }
        }
    });
}

fn update_search_clients<'a>(world: &mut World, page: Entity, clients: impl Iterator<Item = &'a DiscoveredClientInfo>) {
    let Some(mut state) = world.get_mut::<SearchState>(page).filter(|state| state.is_searching) else {
        return;
    };
    let mut next = state.clone();
    search_catalog::update_sources(&mut next, clients);
    let availability_changed = state.blocked_source() != next.blocked_source();
    if state.discovered_clients == next.discovered_clients && state.unavailable == next.unavailable {
        return;
    }
    let same_sources = state
        .discovered_clients
        .iter()
        .map(|(id, _)| id)
        .eq(next.discovered_clients.iter().map(|(id, _)| id));
    *state = next;
    let search = availability_changed.then(|| {
        state.generation += 1;
        search_request_snapshot(page, &state)
    });
    let state = state.clone();
    if !same_sources && let Some(host) = search_results_host(world, page) {
        crate::ui::widget::section_tabs::prune_retained_sections(
            world,
            host,
            |key: &Option<String>| {
                key.as_ref()
                    .is_none_or(|endpoint| state.discovered_clients.iter().any(|(id, _)| id == endpoint))
            },
            host,
        );
    }
    let old_tabs = world
        .query::<(Entity, &HomeSearchTabs, &ChildOf)>()
        .iter(world)
        .find(|(_, owner, _)| owner.0 == page)
        .map(|(entity, _, relation)| (entity, relation.parent()));
    if let Some((entity, parent)) = old_tabs {
        let labels = home_search_tab_labels(&state, world.resource::<crate::i18n::I18n>());
        if !same_sources || !ui_widget::update_tab_labels(world, entity, &labels, state.active_tab) {
            world.despawn(entity);
            mount_home_search_tabs(world, parent, page, &labels, state.active_tab);
        }
    }
    if let Some(search) = search {
        if let Some(mut timer) = world.get_mut::<SearchDebounceTimer>(page) {
            timer.clear();
        }
        let mut commands = world.commands();
        queue_search_loading(&mut commands, page);
        queue_search_task(&mut commands, search);
    }
}

fn clear_home_container_data(world: &mut World, container: Entity) -> bool {
    let Ok(mut entity) = world.get_entity_mut(container) else {
        return false;
    };
    entity.despawn_children();
    true
}

pub(crate) fn refresh_home_library_sections(world: &mut World) {
    for mut state in world
        .query_filtered::<&mut HomeCollectionLoad, With<HomeLibraryContainer>>()
        .iter_mut(world)
    {
        state.dirty = true;
    }
}

fn invalidate_home_musiclists(
    ev: On<MusiclistChangedEvent>,
    mut states: Query<&mut HomeCollectionLoad, With<HomeMusiclistsContainer>>,
) {
    if !home_musiclist_change_requires_refresh(&ev.0.kind) {
        return;
    }
    for mut state in &mut states {
        if !state.dirty {
            state.dirty = true;
        }
    }
}

fn home_musiclist_change_requires_refresh(kind: &MusiclistChangeKind) -> bool {
    matches!(
        kind,
        MusiclistChangeKind::Created
            | MusiclistChangeKind::Updated
            | MusiclistChangeKind::Deleted
            | MusiclistChangeKind::Imported
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router_setup::{PageLink, TestNavigationPlugin, handle_page_link};
    use crate::ui::viewport::ViewportPlugin;
    use bevy::asset::AssetPlugin;
    use bevy::ui_widgets::Activate;
    use bevy_resvg::prelude::{SvgAsset, SvgPlugin};

    use crate::invoke_sender::InvokeSender;
    use crate::router_setup::test_support::settle_navigation;
    use crate::{
        i18n::build_i18n, plugin::svg_icon::Icons, ui::view::content_actions::RequestMusiclistImport,
        ui::widget::music_item_menu::music_item_menu_target, ui::widget::pooled_card_grid::PooledCardData,
    };
    use lianyin_share::structs::{
        invoke::Ivk,
        music::MusicId,
        query::{PaginatedAlbums, PaginatedArtists, PaginatedMusics},
    };
    use tokio::sync::mpsc;

    #[derive(Resource, Default)]
    struct HomeActionOwners {
        add_library: Option<Entity>,
        import_musiclist: Option<Entity>,
    }

    #[derive(Resource, Default)]
    struct CapturedHomeSearchTasks(Vec<AsyncTask>);

    fn capture_home_search_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedHomeSearchTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    pub(super) fn home_conversion_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            SvgPlugin,
            ViewportPlugin,
            TestNavigationPlugin::default(),
            ui_widget::DragGuardPlugin,
        ));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.insert_resource(build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.init_resource::<HomeActionOwners>()
            .add_observer(|ev: On<ChooseLibrarySource>, mut owners: ResMut<HomeActionOwners>| {
                owners.add_library = Some(ev.owner);
            })
            .add_observer(|ev: On<RequestMusiclistImport>, mut owners: ResMut<HomeActionOwners>| {
                owners.import_musiclist = Some(ev.owner);
            })
            .add_observer(
                |ev: On<TapActivate>, links: Query<&PageLink>, mut router: PageNavigator| {
                    handle_page_link(ev.event_target(), &links, &mut router);
                },
            );
        app.update();
        register_page_fixture(
            &mut app,
            R_SETTINGS,
            |world: &mut World, parent: Entity, _params: &PageArgs| {
                world.spawn((ChildOf(parent), Name::new("test_settings"))).id()
            },
        );
        app
    }

    fn ready_home_scroll_sections(app: &mut App, musiclists_ready: bool) -> (Entity, Entity) {
        let body = app
            .world_mut()
            .query::<(Entity, &Name, &ScrollPosition)>()
            .iter(app.world())
            .find(|(_, name, _)| name.as_str() == "home_content")
            .map(|(entity, _, _)| entity)
            .unwrap();
        let clients = app
            .world_mut()
            .query_filtered::<Entity, With<HomeAlbumsLoad>>()
            .single(app.world())
            .unwrap();
        let library = app
            .world_mut()
            .query_filtered::<Entity, With<HomeLibraryContainer>>()
            .single(app.world())
            .unwrap();
        let musiclists = app
            .world_mut()
            .query_filtered::<Entity, With<HomeMusiclistsContainer>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<HomeAlbumsLoad>(clients).unwrap().status = HomeContentLoadStatus::Ready;
        {
            let mut state = app.world_mut().get_mut::<HomeCollectionLoad>(library).unwrap();
            state.status = HomeContentLoadStatus::Ready;
            state.running = false;
        }
        {
            let mut state = app.world_mut().get_mut::<HomeCollectionLoad>(musiclists).unwrap();
            state.running = !musiclists_ready;
            state.status = if musiclists_ready {
                HomeContentLoadStatus::Ready
            } else {
                HomeContentLoadStatus::Loading
            };
        }
        for entity in [clients, library, musiclists] {
            let mut node = app.world_mut().get_mut::<Node>(entity).unwrap();
            node.min_height = Val::Px(500.0);
            node.flex_shrink = 0.0;
        }
        (body, musiclists)
    }

    fn home_scroll_return_fixture(recent_position: f32) -> (App, Entity, Entity) {
        // T2: real UI layout, production Home sections, history and rebuilt page owners.
        // No OS window, GPU, backend, network or user configuration is opened.
        let mut app = crate::router_setup::test_support::normal_ui_layout_app();
        app.add_plugins(HomeSearchPlugin);
        app.insert_resource(build_i18n("en")).init_resource::<UiRedrawBurst>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        register_page_fixture(&mut app, R_HOME, |world, parent, _| {
            world
                .spawn((
                    ChildOf(parent),
                    Node {
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        flex_direction: FlexDirection::Column,
                        ..default()
                    },
                    build_home_sections(world, HomeLoadKeys::initial(), Entity::PLACEHOLDER),
                ))
                .id()
        });
        app.finish();
        app.cleanup();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let (body, _) = ready_home_scroll_sections(&mut app, true);
        app.update();
        app.world_mut().get_mut::<ScrollPosition>(body).unwrap().y = 200.0;
        app.update();
        assert_eq!(
            app.world().get::<ScrollPosition>(body).unwrap().y,
            200.0,
            "normal layout has enough scroll range"
        );
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        settle_navigation(&mut app);
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let (recent_body, _) = ready_home_scroll_sections(&mut app, true);
        app.update();
        app.world_mut().get_mut::<ScrollPosition>(recent_body).unwrap().y = recent_position;
        app.update();
        // Home normally stays mounted. Evict it through the real finite cache
        // so these tests still cover restoration while rebuilt sections load.
        for index in 0..14 {
            push_page_fixture(
                app.world_mut(),
                R_PLAYLIST_DETAIL,
                PageArgs::from([("id", format!("scroll-eviction-{index}"))]),
            );
            settle_navigation(&mut app);
        }
        for _ in 0..16 {
            assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
            settle_navigation(&mut app);
        }
        let (body, musiclists) = ready_home_scroll_sections(&mut app, false);
        app.update();
        (app, body, musiclists)
    }

    #[test]
    fn retained_home_reads_only_invalidated_or_failed_sections() {
        let mut app = home_conversion_test_app();
        app.add_plugins(HomeSearchPlugin)
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task);
        register_page_fixture(&mut app, R_HOME, build);
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        ready_home_scroll_sections(&mut app, true);
        let task_count = |world: &World| world.resource::<CapturedHomeSearchTasks>().0.len();
        let first_visit = task_count(app.world());
        assert!(first_visit > 0);

        push_page_fixture(app.world_mut(), R_SETTINGS, PageArgs::new());
        settle_navigation(&mut app);
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle_navigation(&mut app);
        assert_eq!(task_count(app.world()), first_visit);

        push_page_fixture(app.world_mut(), R_SETTINGS, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(CatalogScopeChanged(Default::default()));
        for list in ["first-import", "second-import"] {
            app.world_mut().trigger(MusiclistChangedEvent(
                lianyin_share::structs::emit::MusiclistChangedMsg {
                    kind: MusiclistChangeKind::Imported,
                    musiclist_id: list.into(),
                    musiclist: None,
                },
            ));
        }
        app.update();
        assert_eq!(task_count(app.world()), first_visit, "the hidden Home has no new reads");
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle_navigation(&mut app);
        assert_eq!(task_count(app.world()), first_visit + 3);
    }

    #[test]
    fn home_returns_as_a_fresh_usable_source_after_retained_eviction() {
        // T2: production Home content and public Router eviction/reentry. Other
        // retained destinations only fill the configured cache; no backend is run.
        use crate::router_setup::{PageNavigationState, R_PLAYLIST_DETAIL};
        let mut app = home_conversion_test_app();
        app.init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task);
        register_page_fixture(&mut app, R_HOME, build);
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let old = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        assert!(app.world().get::<HomeOverview>(old).is_some());
        let first_tasks = app.world().resource::<CapturedHomeSearchTasks>().0.len();
        assert_eq!(
            first_tasks, 3,
            "the production sections request their initial snapshots"
        );

        for index in 0..14 {
            let mut args = PageArgs::new();
            args.insert("id", format!("synthetic-queue-{index}"));
            push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, args);
            settle_navigation(&mut app);
        }
        assert!(
            app.world().get_entity(old).is_err(),
            "the source actually left the finite cache"
        );
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let new = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        assert_ne!(new, old);
        assert!(app.world().get::<HomeOverview>(new).is_some());
        assert_eq!(
            app.world().resource::<CapturedHomeSearchTasks>().0.len(),
            first_tasks + 3
        );
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<HomeAddLibraryAction>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(Activate { entity: action });
        app.update();
        assert_eq!(app.world().resource::<HomeActionOwners>().add_library, Some(action));
        assert!(app.world().get_entity(action).is_ok());
    }

    #[test]
    fn home_back_restores_the_earlier_visit_after_all_sections_finish() {
        let (mut app, body, musiclists) = home_scroll_return_fixture(400.0);
        assert_eq!(
            app.world().get::<ScrollPosition>(body).unwrap().y,
            0.0,
            "a rebuilt page waits for its sections before restoring the earlier visit"
        );
        app.world_mut()
            .get_mut::<HomeCollectionLoad>(musiclists)
            .unwrap()
            .status = HomeContentLoadStatus::Ready;
        app.update();
        assert_eq!(
            app.world().get::<ScrollPosition>(body).unwrap().y,
            200.0,
            "Back restores the original visit after normal layout"
        );
    }

    #[test]
    fn home_user_scroll_at_the_edge_cancels_waiting_restoration() {
        let (mut app, body, musiclists) = home_scroll_return_fixture(0.0);
        // Wheel input at the top leaves ScrollPosition equal, but is still user intent.
        app.world_mut().trigger(ui_widget::Scroll {
            entity: body,
            delta: Vec2::new(0.0, -50.0),
            original_delta: Vec2::new(0.0, -50.0),
            unit: bevy::input::mouse::MouseScrollUnit::Pixel,
            source: ui_widget::ScrollSource::Wheel,
        });
        app.world_mut().flush();
        app.world_mut()
            .get_mut::<HomeCollectionLoad>(musiclists)
            .unwrap()
            .status = HomeContentLoadStatus::Ready;
        app.update();
        assert_eq!(
            app.world().get::<ScrollPosition>(body).unwrap().y,
            0.0,
            "loading completion cannot override user scroll intent"
        );
    }

    pub(super) fn spawn_home_sections(app: &mut App) -> Entity {
        let sections = build_home_sections(app.world(), HomeLoadKeys::initial(), Entity::PLACEHOLDER);
        app.world_mut().spawn(sections).id()
    }

    #[test]
    fn home_conversion_builds_three_containers_with_independent_load_keys() {
        let mut app = home_conversion_test_app();
        spawn_home_sections(&mut app);

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<HomeAlbums>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<HomeLibraryContainer>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<HomeMusiclistsContainer>>()
                .iter(app.world())
                .count(),
            1
        );

        let library_token = app
            .world_mut()
            .query_filtered::<&HomeCollectionLoad, With<HomeLibraryContainer>>()
            .single(app.world())
            .expect("one library load state")
            .token;
        let musiclists_token = app
            .world_mut()
            .query_filtered::<&HomeCollectionLoad, With<HomeMusiclistsContainer>>()
            .single(app.world())
            .expect("one musiclist load state")
            .token;
        assert_ne!(library_token, musiclists_token);
    }

    #[test]
    fn local_preview_home_skips_setup_shortcuts_and_keeps_library_actions() {
        let mut app = home_conversion_test_app();
        app.insert_resource(crate::FrontendStartupOptions {
            local_preview: true,
            ..default()
        });
        spawn_home_sections(&mut app);
        let world = app.world_mut();
        assert!(world.query::<&HomePairAction>().iter(world).next().is_none());
        assert!(world.query::<&HomeAddLibraryAction>().single(world).is_ok());
        assert!(world.query::<&HomeImportMusiclistAction>().single(world).is_ok());
    }

    #[test]
    fn home_conversion_pair_and_add_library_follow_activate_chain() {
        let mut app = home_conversion_test_app();
        spawn_home_sections(&mut app);

        let pair = app
            .world_mut()
            .query_filtered::<Entity, With<HomePairAction>>()
            .single(app.world())
            .expect("pair action");
        let add = app
            .world_mut()
            .query_filtered::<Entity, With<HomeAddLibraryAction>>()
            .single(app.world())
            .expect("add library action");

        assert!(app.world().get::<bevy::ui_widgets::Button>(pair).is_some());
        assert!(app.world().get::<bevy::ui_widgets::Button>(add).is_some());

        app.world_mut().trigger(Activate { entity: pair });
        app.world_mut().trigger(Activate { entity: add });
        crate::router_setup::test_support::settle_navigation(&mut app);

        let current = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .expect("settings route");
        assert_eq!(current.route_id.as_str(), R_SETTINGS_NETWORK);
        assert_eq!(current.params.raw("tab"), Some("network"));
        assert_eq!(app.world().resource::<HomeActionOwners>().add_library, Some(add));
    }

    #[test]
    fn home_pair_routes_directly_to_the_devices_view() {
        let mut app = home_conversion_test_app();
        spawn_home_sections(&mut app);

        let pair_link = app
            .world_mut()
            .query_filtered::<&PageLink, With<HomePairAction>>()
            .single(app.world())
            .expect("pair action router link");
        assert_eq!(
            pair_link.location().map(|location| location.path()),
            Some("/connection/network")
        );
        assert_eq!(
            PageArgs::from_location(pair_link.location().unwrap()).raw("tab"),
            Some("network")
        );

        let settings_links = app
            .world_mut()
            .query::<&PageLink>()
            .iter(app.world())
            .filter(|link| {
                link.location()
                    .is_some_and(|location| location.path() == "/connection/network")
            })
            .collect::<Vec<_>>();
        assert_eq!(settings_links.len(), 1, "one direct pairing entry");
        assert!(
            settings_links
                .iter()
                .all(|link| PageArgs::from_location(link.location().unwrap()).raw("tab") == Some("network"))
        );
    }

    #[test]
    fn home_conversion_content_actions_use_the_action_entity_as_owner() {
        let mut app = home_conversion_test_app();
        spawn_home_sections(&mut app);
        let add = app
            .world_mut()
            .query_filtered::<Entity, With<HomeAddLibraryAction>>()
            .single(app.world())
            .expect("add library action");
        let import = app
            .world_mut()
            .query_filtered::<Entity, With<HomeImportMusiclistAction>>()
            .single(app.world())
            .expect("import musiclist action");

        app.world_mut().trigger(Activate { entity: add });
        app.world_mut().trigger(Activate { entity: import });
        app.update();

        let owners = app.world().resource::<HomeActionOwners>();
        assert_eq!(owners.add_library, Some(add));
        assert_eq!(owners.import_musiclist, Some(import));
    }

    #[test]
    fn home_conversion_stale_or_destroyed_load_targets_are_ignored() {
        let mut world = World::new();
        let token = Uuid::now_v7();
        let owner = world.spawn(HomeCollectionLoad::new(token, 4)).id();
        assert!(collection_load::finish(&mut world, token, 3, true).is_none());
        world.despawn(owner);
        assert!(collection_load::finish(&mut world, token, 4, true).is_none());
    }

    #[test]
    fn home_search_back_closes_only_the_search_dialog_and_retains_home() {
        use crate::{plugin::back_navigation, ui::popup::PopupPlugin, ui::viewport::ViewportSize};
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_native_widgets();
        app.add_plugins((HomeSearchPlugin, PopupPlugin, back_navigation::BackNavigationPlugin))
            .init_resource::<UiRedrawBurst>()
            .insert_resource(build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        register_page_fixture(&mut app, R_HOME, build);
        app.finish();
        app.cleanup();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let body = app
            .world_mut()
            .query_filtered::<Entity, With<HomeScrollBody>>()
            .single(app.world())
            .unwrap();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let opener = app
            .world_mut()
            .spawn(search_dialog::trigger(&icons, "Search".to_owned()))
            .id();
        app.world_mut().trigger(TapActivate { entity: opener });
        app.world_mut().flush();
        app.update();
        let panel = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::TaskDialogPanel>>()
            .single(app.world())
            .unwrap();
        assert_eq!(app.world().get::<Node>(panel).unwrap().width, Val::Percent(100.));
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<HomeSearchInput>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            app.world().resource::<bevy::input_focus::InputFocus>().get(),
            Some(input)
        );
        app.world_mut().get_mut::<TextInputValue>(input).unwrap().0 = "jay".into();
        app.insert_resource(ViewportSize::Large);
        app.update();
        assert_eq!(app.world().get::<Node>(panel).unwrap().width, Val::Px(800.));
        let page = app.world().get::<HomeSearchInput>(input).unwrap().page;
        assert!(search_results_host(app.world(), page).is_some());
        let clear = app.world().get::<HomeSearchInput>(input).unwrap().clear;
        app.world_mut().trigger(TapActivate { entity: clear });
        app.update();
        assert!(search_results_host(app.world(), page).is_none());
        assert!(app.world().get::<TextInputValue>(input).unwrap().0.is_empty());
        app.world_mut().get_mut::<TextInputValue>(input).unwrap().0 = "jay".into();
        app.update();
        back_navigation::handle_back_now(app.world_mut());
        app.update();
        assert!(app.world().get_entity(input).is_err());
        assert!(app.world().get_entity(body).is_ok());
        assert!(app.world().get_entity(page).is_err());
    }

    #[test]
    fn home_conversion_refreshes_for_every_local_musiclist_change_kind() {
        for kind in [
            MusiclistChangeKind::Created,
            MusiclistChangeKind::Updated,
            MusiclistChangeKind::Deleted,
            MusiclistChangeKind::Imported,
        ] {
            assert!(home_musiclist_change_requires_refresh(&kind));
        }
    }

    #[test]
    fn home_conversion_load_failure_clears_initial_loading_but_preserves_ready_snapshot() {
        assert_eq!(
            decide_home_content_load_application(HomeContentLoadStatus::Loading, false),
            HomeContentLoadApplication::ClearInitialLoading
        );
        assert_eq!(
            decide_home_content_load_application(HomeContentLoadStatus::Error, false),
            HomeContentLoadApplication::ClearInitialLoading
        );
        assert_eq!(
            decide_home_content_load_application(HomeContentLoadStatus::Ready, false),
            HomeContentLoadApplication::PreserveReady
        );
        assert_eq!(
            decide_home_content_load_application(HomeContentLoadStatus::Ready, true),
            HomeContentLoadApplication::RenderReady
        );
    }

    #[test]
    fn home_search_preserves_selected_provider_through_disconnect_and_recovery() {
        use lianyin_share::structs::invoke::RemoteBrowseAvailability;

        let mut app = home_conversion_test_app();
        app.init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task)
            .add_observer(on_search_clients_refreshed);
        let mut state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);
        state.active_tab = 2;
        state.discovered_clients = vec![("a".into(), "a".into()), ("b".into(), "b".into())];
        let page = app
            .world_mut()
            .spawn((state.clone(), CatalogQueryState::default()))
            .id();
        app.world_mut().entity_mut(page).insert(SearchBody(page));
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        switch_to_search_content(&mut app.world_mut().commands(), page, &state, &i18n);
        app.world_mut().flush();
        let container = app
            .world_mut()
            .query_filtered::<Entity, With<SearchResultContainer>>()
            .single(app.world())
            .unwrap();
        let result = app
            .world_mut()
            .spawn((ChildOf(container), Text::new("current result")))
            .id();

        let bar = app
            .world_mut()
            .query_filtered::<Entity, With<HomeSearchTabs>>()
            .single(app.world())
            .unwrap();
        let mut renamed = crate::ui::ui_event::browse_snapshot(&["a", "b"]);
        renamed.clients_mut()[1].nickname = "Renamed B".into();
        app.world_mut().trigger(renamed);
        app.world_mut().flush();
        assert!(
            app.world().get_entity(bar).is_ok(),
            "renaming a source retains the tab bar"
        );
        assert!(app.world().get_entity(result).is_ok());

        let mut snapshot = crate::ui::ui_event::browse_snapshot(&["a", "b"]);
        snapshot.clients_mut()[0].is_reachable = false;
        snapshot.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Offline;
        snapshot.clients_mut()[1].is_reachable = false;
        app.world_mut().trigger(snapshot);
        app.world_mut().flush();
        let current = app.world().get::<SearchState>(page).unwrap();
        assert_eq!(current.active_tab, 1);
        assert_eq!(search_endpoint_id_from_state(current).as_deref(), Some("b"));
        assert!(app.world().get_entity(result).is_ok());
        assert!(app.world().resource::<CapturedHomeSearchTasks>().0.is_empty());

        let mut snapshot = crate::ui::ui_event::browse_snapshot(&["b"]);
        snapshot.clients_mut()[0].is_reachable = false;
        snapshot.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Offline;
        app.world_mut().trigger(snapshot);
        app.world_mut().flush();
        let current = app.world().get::<SearchState>(page).unwrap();
        assert_eq!(current.active_tab, 1);
        assert_eq!(current.keyword, "jay");
        assert!(matches!(
            current.blocked_source(),
            Some(search_catalog::Unavailable::Offline)
        ));
        assert!(app.world().get_entity(result).is_err());
        assert!(app.world().resource::<CapturedHomeSearchTasks>().0.is_empty());

        let mut denied = crate::ui::ui_event::browse_snapshot(&["b"]);
        denied.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Ready { publication: 1 };
        denied.clients_mut()[0]
            .relationship_view
            .facts
            .effective_remote_permissions = Some(lianyin_share::structs::permission::Permissions::empty());
        app.world_mut().trigger(denied);
        app.world_mut().flush();
        let current = app.world().get::<SearchState>(page).unwrap();
        assert_eq!(search_endpoint_id_from_state(current).as_deref(), Some("b"));
        assert!(matches!(
            current.blocked_source(),
            Some(search_catalog::Unavailable::Denied)
        ));
        assert!(app.world().resource::<CapturedHomeSearchTasks>().0.is_empty());

        let mut snapshot = crate::ui::ui_event::browse_snapshot(&["b"]);
        snapshot.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Ready { publication: 2 };
        app.world_mut().trigger(snapshot);
        app.world_mut().flush();
        let current = app.world().get::<SearchState>(page).unwrap();
        assert_eq!(current.discovered_clients, vec![("b".into(), "b".into())]);
        assert_eq!(current.active_tab, 1);
        assert_eq!(app.world().resource::<CapturedHomeSearchTasks>().0.len(), 1);
    }

    fn search_state_for_test(match_mode: SearchMatchMode, target: SearchTarget) -> SearchState {
        SearchState {
            generation: 0,
            keyword: "jay".to_string(),
            active_tab: 0,
            is_searching: true,
            match_mode,
            target,
            music_sort_by: SortField::Title,
            music_sort_order: SortOrder::Asc,
            album_sort_by: AlbumSortField::Name,
            album_sort_order: SortOrder::Asc,
            artist_sort_by: ArtistSortField::Name,
            artist_sort_order: SortOrder::Asc,
            discovered_clients: Vec::new(),
            unavailable: None,
        }
    }

    #[test]
    fn home_search_keeps_its_scope_when_another_pages_tab_changes() {
        // T2: production search content/observer must distinguish another page's TabChanged.
        let mut app = home_conversion_test_app();
        app.init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task)
            .add_observer(on_search_tab_changed);
        let mut search_state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);
        search_state
            .discovered_clients
            .push(("remote-source".into(), "Other".into()));
        let page = app
            .world_mut()
            .spawn((
                search_state,
                CatalogQueryState::default(),
                SearchDebounceTimer::default(),
            ))
            .id();
        app.world_mut().entity_mut(page).insert(SearchBody(page));
        let state = app.world().get::<SearchState>(page).unwrap().clone();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        switch_to_search_content(&mut app.world_mut().commands(), page, &state, &i18n);
        app.world_mut().flush();
        let foreign = app.world_mut().spawn(ui_widget::tab_bar(&["Local", "Other"], 0)).id();
        app.world_mut().trigger(TabChanged {
            tab_bar_entity: foreign,
            index: 1,
        });
        assert_eq!(app.world().get::<SearchState>(page).unwrap().active_tab, 0);
        assert_eq!(app.world().get::<SearchState>(page).unwrap().keyword, "jay");
        assert_eq!(app.world().resource::<CapturedHomeSearchTasks>().0.len(), 0);
        let own = app
            .world_mut()
            .query_filtered::<Entity, With<HomeSearchTabs>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(TabChanged {
            tab_bar_entity: own,
            index: 1,
        });
        app.update();
        assert_eq!(app.world().get::<SearchState>(page).unwrap().active_tab, 1);
        assert_eq!(app.world().resource::<CapturedHomeSearchTasks>().0.len(), 1);

        let targets = app
            .world_mut()
            .query_filtered::<Entity, With<search_catalog::TargetTabs>>()
            .single(app.world())
            .unwrap();
        for (index, target, mode) in [
            (1, SearchTarget::Album, SearchMatchMode::Exact),
            (2, SearchTarget::Artist, SearchMatchMode::Exact),
            (0, SearchTarget::Music, SearchMatchMode::Fuzzy),
        ] {
            app.world_mut().trigger(TabChanged {
                tab_bar_entity: targets,
                index,
            });
            app.world_mut().flush();
            let state = app.world().get::<SearchState>(page).unwrap();
            assert_eq!(state.target, target);
            assert_eq!(state.match_mode, mode);
            assert_eq!(search_endpoint_id_from_state(state).as_deref(), Some("remote-source"));
        }
        assert_eq!(app.world().resource::<CapturedHomeSearchTasks>().0.len(), 4);
    }

    #[test]
    fn home_search_ux_loading_replaces_old_interactive_results() {
        let mut world = World::new();
        world.insert_resource(crate::i18n::build_i18n("en"));
        let page = world.spawn_empty().id();
        let container = world.spawn((ChildOf(page), SearchResultContainer)).id();
        let old_row = world.spawn((ChildOf(container), HeadlessButton)).id();

        render_search_loading_in_world(&mut world, page);

        assert!(world.get_entity(old_row).is_err());
        let loading = world
            .query_filtered::<Entity, With<SearchLoadingContent>>()
            .single(&world)
            .expect("visible loading content");
        render_search_loading_in_world(&mut world, page);
        assert_eq!(world.get::<Children>(container).unwrap().as_ref(), &[loading]);
        assert!(world.get::<HeadlessButton>(loading).is_none());
        assert_eq!(
            world.get::<Text>(loading).map(|text| text.0.as_str()),
            Some("Searching…")
        );
    }

    #[test]
    fn home_search_ux_unavailable_card_policy_disables_and_reenables_interaction() {
        let mut app = App::new();
        app.add_systems(Update, sync_disabled_search_cards);
        let remote = app.world_mut().spawn(PooledCardClickPolicy { disabled: true }).id();
        let local = app.world_mut().spawn(PooledCardClickPolicy { disabled: false }).id();

        app.update();

        assert!(app.world().get::<InteractionDisabled>(remote).is_some());
        assert!(app.world().get::<InteractionDisabled>(local).is_none());
        app.world_mut()
            .entity_mut(remote)
            .insert(PooledCardClickPolicy { disabled: false });
        app.update();
        assert!(app.world().get::<InteractionDisabled>(remote).is_none());
    }

    #[test]
    fn home_search_ux_search_icon_is_decorative_not_a_button() {
        let mut app = home_conversion_test_app();
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let input = app
            .world_mut()
            .spawn(ui_widget::design_system::search_field(
                crate::ui::widget::user_text_input::search(),
                icons.search(),
            ))
            .id();
        let children = app.world().get::<Children>(input).unwrap();
        let icon = children
            .iter()
            .find(|&child| {
                app.world()
                    .get::<Name>(child)
                    .is_some_and(|name| name.as_str() == "SearchFieldIcon")
            })
            .unwrap();

        assert!(app.world().get::<HeadlessButton>(icon).is_none());
        assert_eq!(app.world().get::<Pickable>(icon), Some(&Pickable::IGNORE));
    }

    async fn remote_music_result(app: &mut App) -> (Entity, MusicId) {
        let mut state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);
        state.generation = 7;
        state.active_tab = 1;
        state
            .discovered_clients
            .push(("endpoint-a".to_string(), "Remote".to_string()));
        let page = app
            .world_mut()
            .spawn((
                state.clone(),
                CatalogQueryState::default(),
                SearchDebounceTimer::default(),
            ))
            .id();
        let results = app.world_mut().spawn((ChildOf(page), SearchResultContainer)).id();
        let mut task = fire_search_task(search_request_snapshot(page, &state));
        let run = task.0.take().expect("remote search task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SearchRemoteMusics(reply, params) = ivk_rx.recv().await.expect("remote music search invoke is sent")
        else {
            panic!("unexpected remote search invoke");
        };
        assert_eq!(params.endpoint_id, "endpoint-a");
        assert_eq!(params.keyword, "jay");
        let music_id = MusicId::from(uuid::Uuid::from_u128(77));
        reply
            .send(Ok(PaginatedMusics {
                items: vec![MusicMeta {
                    id: music_id.clone(),
                    title: "Remote row".to_string(),
                    ..default()
                }],
                total: 4,
                has_more: true,
                ..default()
            }))
            .expect("reply remote search");
        let mut cq = invocation
            .await
            .expect("remote search task does not panic")
            .expect("remote search returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        (results, music_id)
    }

    #[tokio::test]
    async fn home_search_ux_remote_completion_marks_rows_unmaterialized_and_shows_truncation() {
        let mut app = home_conversion_test_app();
        let (results, music_id) = remote_music_result(&mut app).await;
        assert_eq!(
            app.world()
                .get::<MusicListDataSource>(results)
                .expect("search owner has result data")
                .items
                .len(),
            1
        );
        let item = &app
            .world()
            .get::<MusicListDataSource>(results)
            .expect("search owner has result data")
            .items[0];
        assert!(item.unmaterialized_remote);
        let target = music_item_menu_target(music_id, None, None, item.unmaterialized_remote);
        assert!(!target.can_add_to_musiclist);
        let visible_text: Vec<_> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(visible_text.iter().any(|text| text.contains("Showing 1 of 4 results")));
    }

    #[tokio::test]
    async fn home_search_ux_playback_missing_authority_and_invoke_failure_warn() {
        use crate::ui::{
            player_state_cache::PlayerStateCache,
            widget::pooled_music_list::{PooledMusicData, on_music_item_click},
        };
        use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
        #[derive(Resource, Default)]
        struct CapturedPlayWarnings(Vec<String>);
        let mut app = home_conversion_test_app();
        app.init_resource::<CapturedHomeSearchTasks>()
            .init_resource::<CapturedPlayWarnings>()
            .init_resource::<ResLibraryDetailContext>()
            .add_observer(capture_home_search_task)
            .add_observer(
                |ev: On<crate::ui::ui_event::WarningEvent>, mut warnings: ResMut<CapturedPlayWarnings>| {
                    warnings.0.push(ev.i18n_key.clone())
                },
            )
            .add_observer(on_music_item_click);
        register_page_fixture(
            &mut app,
            R_HOME,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let (results, music_id) = remote_music_result(&mut app).await;
        let item = app.world().get::<MusicListDataSource>(results).unwrap().items[0].clone();
        let row = app.world_mut().spawn((ChildOf(results), PooledMusicData(item))).id();
        app.world_mut().trigger(TapActivate { entity: row });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedPlayWarnings>().0,
            vec!["playback-no-active-zone"]
        );
        assert!(app.world().resource::<CapturedHomeSearchTasks>().0.is_empty());

        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: Vec::new(),
        });
        app.world_mut().insert_resource(cache);
        app.world_mut().trigger(TapActivate { entity: row });
        app.world_mut().flush();
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedHomeSearchTasks>()
            .0
            .pop()
            .expect("play task");
        let run = task.0.take().expect("play task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("play invoke") else {
            panic!("expected ordered playback request");
        };
        let Ivk::LianYin(reply, request) = *request else {
            panic!("unexpected invoke");
        };
        let Some(QueueSourceDescriptor::SearchWindow(window)) = request.source_descriptor else {
            panic!("expected a search window")
        };
        assert_eq!(window.endpoint_id.as_deref(), Some("endpoint-a"));
        assert_eq!(window.tracks, [music_id.into()]);
        reply.send(Err(anyhow::anyhow!("failed"))).expect("failure reply");
        let mut cq = invocation.await.expect("task joins").expect("failure is localized");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedPlayWarnings>().0,
            vec!["playback-no-active-zone", "playback-action-failed"]
        );
    }

    #[tokio::test]
    async fn home_search_ux_remote_album_results_open_object_details() {
        let mut app = home_conversion_test_app();
        app.add_systems(Update, sync_disabled_search_cards);
        let mut state = search_state_for_test(SearchMatchMode::Exact, SearchTarget::Album);
        state.generation = 12;
        state.active_tab = 1;
        state
            .discovered_clients
            .push(("endpoint-a".to_string(), "Remote".to_string()));
        let page = app.world_mut().spawn(state.clone()).id();
        app.world_mut().entity_mut(page).insert(SearchBody(page));
        app.world_mut().spawn((ChildOf(page), SearchResultsHost));
        let mut task = fire_search_task(search_request_snapshot(page, &state));
        let run = task.0.take().expect("remote album task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SearchRemoteAlbums(reply, _) = ivk_rx.recv().await.expect("remote album invoke") else {
            panic!("unexpected invoke");
        };
        reply
            .send(Ok(PaginatedAlbums {
                items: vec![
                    AlbumInfo {
                        version: "Deluxe edition".into(),
                        expected_tracks: None,
                        known_positions: 0,
                        object_id: "remote-object".into(),
                        scope: lianyin_share::structs::query::CatalogViewScope {
                            personal: false,
                            endpoint_id: Some("endpoint-a".into()),
                            library_id: "remote-root".into(),
                            has_file: false,
                        },
                        album: "Remote album".into(),
                        album_artist: "Remote artist".into(),
                        track_count: 1,
                        ..default()
                    },
                    AlbumInfo {
                        album: "Legacy remote album".into(),
                        scope: lianyin_share::structs::query::CatalogViewScope {
                            personal: false,
                            endpoint_id: Some("endpoint-a".into()),
                            ..default()
                        },
                        ..default()
                    },
                ],
                total: 2,
                has_more: false,
            }))
            .expect("album reply");
        let mut cq = invocation.await.expect("task joins").expect("task returns CQ");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        app.update();

        assert_eq!(
            app.world_mut()
                .query_filtered::<&Node, With<RemoteSearchDetailNotice>>()
                .iter(app.world())
                .filter(|node| node.display != Display::None)
                .count(),
            1
        );
        let card = app
            .world_mut()
            .query::<&PooledCardData>()
            .iter(app.world())
            .find(|card| !card.0.remote_detail_unavailable())
            .unwrap();
        let CardItem::Album(album_card) = &card.0 else {
            panic!("expected album card")
        };
        assert_eq!(album_card.artist, "Remote artist · Deluxe edition");
        assert_eq!(album_card.album_artist, "Remote artist");
        let (_, params) = crate::ui::widget::pooled_card_grid::detail_route_for_card(&card.0);
        assert_eq!(params.raw("object_id"), Some("remote-object"));
        assert_eq!(params.raw("endpoint_id"), Some("endpoint-a"));
        assert_eq!(params.raw("library_id"), Some("remote-root"));
        assert_eq!(params.raw("has_file"), Some("false"));
        assert_eq!(params.raw("album_artist"), Some("Remote artist"));
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Remote artist · Deluxe edition")
        );
        let remote_cards: Vec<_> = app
            .world_mut()
            .query::<(Entity, &PooledCardData, &PooledCardClickPolicy)>()
            .iter(app.world())
            .map(|(entity, data, policy)| (entity, policy.disabled, data.0.remote_detail_unavailable()))
            .collect();
        assert!(remote_cards.iter().any(|(_, _, unavailable)| *unavailable));
        assert!(remote_cards.iter().any(|(_, _, unavailable)| !*unavailable));
        for (entity, disabled, unavailable) in remote_cards {
            assert_eq!(disabled, unavailable);
            assert_eq!(app.world().get::<InteractionDisabled>(entity).is_some(), unavailable);
        }

        let remote_grid = app
            .world_mut()
            .query_filtered::<Entity, With<LocalCardItems>>()
            .single(app.world())
            .unwrap();
        let mut local_state = state;
        local_state.generation += 1;
        local_state.active_tab = 0;
        *app.world_mut().get_mut::<SearchState>(page).expect("state") = local_state.clone();
        let mut local_task = fire_search_task(search_request_snapshot(page, &local_state));
        let local_run = local_task.0.take().expect("local album task body");
        let (local_ivk_tx, mut local_ivk_rx) = mpsc::channel(1);
        let local_invocation = tokio::spawn(local_run(InvokeSender { ivk_tx: local_ivk_tx }));
        let Ivk::SearchAlbums(local_reply, _) = local_ivk_rx.recv().await.expect("local album invoke") else {
            panic!("unexpected invoke");
        };
        local_reply
            .send(Ok(PaginatedAlbums {
                items: vec![AlbumInfo {
                    version: Default::default(),
                    expected_tracks: None,
                    known_positions: 0,
                    object_id: Default::default(),
                    scope: Default::default(),
                    album: "Local album".into(),
                    album_artist: "Local artist".into(),
                    track_count: 1,
                    ..default()
                }],
                total: 1,
                has_more: false,
            }))
            .expect("local album reply");
        let mut local_cq = local_invocation.await.expect("task joins").expect("task returns CQ");
        local_cq.apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        let local_cards: Vec<_> = app
            .world_mut()
            .query::<(Entity, &PooledCardData, &PooledCardClickPolicy)>()
            .iter(app.world())
            .filter(|(_, data, _)| data.0.name() == "Local album")
            .map(|(entity, _, policy)| (entity, policy.disabled))
            .collect();
        assert!(!local_cards.is_empty());
        assert!(
            local_cards
                .iter()
                .all(|(entity, disabled)| { !*disabled && app.world().get::<InteractionDisabled>(*entity).is_none() })
        );
        // Local results must not replace the data used when the retained remote grid rebinds.
        show_search_results(app.world_mut(), page, Some("endpoint-a".into())).unwrap();
        assert_eq!(
            app.world()
                .get::<LocalCardItems>(remote_grid)
                .unwrap()
                .get(0)
                .unwrap()
                .name(),
            "Remote album"
        );
    }

    #[tokio::test]
    async fn home_search_ux_remote_artist_results_open_object_details() {
        let mut app = home_conversion_test_app();
        app.add_systems(Update, sync_disabled_search_cards);
        let mut state = search_state_for_test(SearchMatchMode::Exact, SearchTarget::Artist);
        state.generation = 13;
        state.active_tab = 1;
        state
            .discovered_clients
            .push(("endpoint-a".to_string(), "Remote".to_string()));
        let page = app.world_mut().spawn(state.clone()).id();
        app.world_mut().spawn((ChildOf(page), SearchResultContainer));
        let mut task = fire_search_task(search_request_snapshot(page, &state));
        let run = task.0.take().expect("remote artist task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SearchRemoteArtists(reply, _) = ivk_rx.recv().await.expect("remote artist invoke") else {
            panic!("unexpected invoke");
        };
        reply
            .send(Ok(PaginatedArtists {
                items: vec![ArtistInfo {
                    object_id: "remote-object".into(),
                    scope: lianyin_share::structs::query::CatalogViewScope {
                        personal: false,
                        endpoint_id: Some("endpoint-a".into()),
                        library_id: "remote-root".into(),
                        has_file: false,
                    },
                    artist: "Remote artist".into(),
                    artist_letter: "R".into(),
                    avatar_cover_hash: String::new(),
                    preview_album: None,
                    album_count: 1,
                    track_count: 2,
                    total_duration_ms: 3,
                }],
                total: 1,
                has_more: false,
            }))
            .expect("artist reply");
        let mut cq = invocation.await.expect("task joins").expect("task returns CQ");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<&Node, With<RemoteSearchDetailNotice>>()
                .iter(app.world())
                .filter(|node| node.display != Display::None)
                .count(),
            0
        );
        let card = app
            .world_mut()
            .query::<&PooledCardData>()
            .iter(app.world())
            .next()
            .unwrap();
        let (_, params) = crate::ui::widget::pooled_card_grid::detail_route_for_card(&card.0);
        assert_eq!(params.raw("object_id"), Some("remote-object"));
        assert_eq!(params.raw("endpoint_id"), Some("endpoint-a"));
        assert_eq!(params.raw("library_id"), Some("remote-root"));
        assert_eq!(params.raw("has_file"), Some("false"));
        let remote_cards: Vec<_> = app
            .world_mut()
            .query::<(Entity, &PooledCardData, &PooledCardClickPolicy)>()
            .iter(app.world())
            .map(|(entity, _, policy)| (entity, policy.disabled))
            .collect();
        assert!(!remote_cards.is_empty());
        assert!(
            remote_cards
                .iter()
                .all(|(entity, disabled)| { !*disabled && app.world().get::<InteractionDisabled>(*entity).is_none() })
        );
    }

    #[tokio::test]
    async fn home_search_ux_late_failure_cannot_replace_current_loading_page() {
        let mut app = home_conversion_test_app();
        let mut state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);
        state.generation = 7;
        let page = app.world_mut().spawn(state.clone()).id();
        let container = app.world_mut().spawn((ChildOf(page), SearchResultContainer)).id();
        render_search_loading_in_world(app.world_mut(), page);
        let loading = app
            .world_mut()
            .query_filtered::<Entity, With<SearchLoadingContent>>()
            .single(app.world())
            .expect("loading content");
        let mut task = fire_search_task(search_request_snapshot(page, &state));
        let run = task.0.take().expect("search task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SearchMusics(reply, _) = ivk_rx.recv().await.expect("search invoke") else {
            panic!("unexpected invoke");
        };
        app.world_mut().get_mut::<SearchState>(page).expect("state").generation = 8;
        reply.send(Err(anyhow::anyhow!("late failure"))).expect("failure reply");
        let mut cq = invocation.await.expect("task joins").expect("error becomes local CQ");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert!(app.world().get_entity(loading).is_ok());
        assert!(app.world().get::<Children>(container).is_some());
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<SearchRetry>>()
                .iter(app.world())
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn home_search_ux_current_failure_renders_retry() {
        let mut app = home_conversion_test_app();
        app.init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task)
            .add_observer(on_search_retry);
        let mut state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);
        state.generation = 9;
        let page = app
            .world_mut()
            .spawn((
                state.clone(),
                CatalogQueryState::default(),
                SearchDebounceTimer::default(),
            ))
            .id();
        app.world_mut().spawn((ChildOf(page), SearchResultContainer));
        let mut task = fire_search_task(search_request_snapshot(page, &state));
        let run = task.0.take().expect("search task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SearchMusics(reply, _) = ivk_rx.recv().await.expect("search invoke") else {
            panic!("unexpected invoke");
        };
        reply
            .send(Err(anyhow::anyhow!("current failure")))
            .expect("failure reply");
        let mut cq = invocation.await.expect("task joins").expect("error becomes local CQ");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        let retry = app
            .world_mut()
            .query_filtered::<Entity, With<SearchRetry>>()
            .single(app.world())
            .expect("one retry action");
        let visible_text: Vec<_> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(
            visible_text
                .iter()
                .any(|text| text == "Search failed. Please try again")
        );
        assert!(visible_text.iter().any(|text| text == "Retry"));
        app.world_mut().trigger(TapActivate { entity: retry });
        app.world_mut().flush();
        assert_eq!(app.world().get::<SearchState>(page).expect("state").generation, 10);
        assert_eq!(app.world().resource::<CapturedHomeSearchTasks>().0.len(), 1);
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<SearchLoadingContent>>()
                .iter(app.world())
                .count(),
            1
        );
        let loading = app
            .world_mut()
            .query_filtered::<&Text, With<SearchLoadingContent>>()
            .single(app.world())
            .expect("retry loading text");
        assert_eq!(loading.0, "Searching…");
    }

    #[test]
    fn fuzzy_mode_rejects_home_search_sort_selection() {
        let mut state = search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music);

        assert!(!apply_home_search_sort_selection(&mut state, 1));
        assert_eq!(state.music_sort_by, SortField::Title);
        assert_eq!(state.music_sort_order, SortOrder::Asc);
    }

    #[test]
    fn exact_music_sort_selection_updates_music_sort_state() {
        let mut state = search_state_for_test(SearchMatchMode::Exact, SearchTarget::Music);

        assert!(apply_home_search_sort_selection(&mut state, 3));
        assert_eq!(state.music_sort_by, SortField::Artist);
        assert_eq!(state.music_sort_order, SortOrder::Desc);
    }

    #[test]
    fn exact_album_sort_selection_updates_album_sort_state() {
        let mut state = search_state_for_test(SearchMatchMode::Exact, SearchTarget::Album);

        assert!(apply_home_search_sort_selection(&mut state, 5));
        assert_eq!(state.album_sort_by, AlbumSortField::TrackCount);
        assert_eq!(state.album_sort_order, SortOrder::Desc);
    }

    #[test]
    fn exact_artist_sort_selection_updates_artist_sort_state() {
        let mut state = search_state_for_test(SearchMatchMode::Exact, SearchTarget::Artist);

        assert!(apply_home_search_sort_selection(&mut state, 3));
        assert_eq!(state.artist_sort_by, ArtistSortField::TrackCount);
        assert_eq!(state.artist_sort_order, SortOrder::Desc);
    }

    #[test]
    fn search_input_redraw_burst_requests_immediate_redraw() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_message::<RequestRedraw>();
        app.init_resource::<UiRedrawBurst>();
        app.add_systems(
            Update,
            |mut burst: ResMut<UiRedrawBurst>, mut redraw: MessageWriter<RequestRedraw>| {
                request_home_search_input_redraw_burst(&mut burst, &mut redraw);
            },
        );

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();

        app.update();

        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();
        assert_eq!(redraw_count, 1);
        assert!(app.world().resource::<UiRedrawBurst>().is_active());
    }

    async fn apply_home_music_reply(app: &mut App, mut task: AsyncTask, result: anyhow::Result<PaginatedMusics>) {
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let pending = tokio::spawn(task.0.take().expect("search query body")(InvokeSender { ivk_tx }));
        let Ivk::SearchMusics(reply, params) = ivk_rx.recv().await.expect("local search query") else {
            panic!("metadata refresh must use the current local search");
        };
        assert_eq!(params.query.keyword, "jay");
        assert_eq!(params.query.offset, 0);
        reply.send(result).expect("search reply");
        pending.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
    }

    // T2: real metadata invalidation -> query -> mounted results and playback-window context.
    // Backend matching and the pooled row renderer retain their own lower-level coverage.
    #[tokio::test]
    async fn catalog_refresh_home_search_retains_mounts_updates_membership_and_keeps_results_on_failure() {
        use crate::ui::{catalog_refresh::CatalogRefreshPlugin, ui_event::MusicMetadataUpdated};
        let mut app = home_conversion_test_app();
        app.init_resource::<UiRedrawBurst>().add_message::<RequestRedraw>();
        app.add_plugins((CatalogRefreshPlugin, HomeSearchPlugin))
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
                std::time::Duration::from_millis(600),
            ))
            .init_resource::<CapturedHomeSearchTasks>()
            .add_observer(capture_home_search_task);
        register_page_fixture(&mut app, R_HOME, |world: &mut World, parent: Entity, _: &PageArgs| {
            let page = world
                .spawn((
                    ChildOf(parent),
                    CatalogQueryState::default(),
                    search_state_for_test(SearchMatchMode::Fuzzy, SearchTarget::Music),
                    SearchDebounceTimer::default(),
                ))
                .id();
            world.spawn((ChildOf(page), Name::new("retained-search-toolbar")));
            world.spawn((ChildOf(page), SearchResultContainer));
            page
        });
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::default());
        crate::router_setup::test_support::settle_navigation(&mut app);
        let page = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let state = app.world().get::<SearchState>(page).unwrap().clone();
        let track = MusicMeta {
            id: MusicId::from(uuid::Uuid::from_u128(0x524)),
            title: "jay newly indexed".into(),
            duration_ms: 60_000,
            ..default()
        };
        queue_search_task(&mut app.world_mut().commands(), search_request_snapshot(page, &state));
        app.world_mut().flush();
        app.world_mut()
            .trigger(MusicMetadataUpdated(vec![track.clone()].into()));
        app.update();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedHomeSearchTasks>().0);
        assert_eq!(tasks.len(), 1, "notice cannot supersede an in-flight explicit search");
        apply_home_music_reply(&mut app, tasks.pop().unwrap(), Ok(PaginatedMusics::default())).await;
        let list = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "search_list").then_some(entity))
            .unwrap();
        let results = app
            .world_mut()
            .query_filtered::<Entity, With<SearchResultContainer>>()
            .single(app.world())
            .unwrap();
        let toolbar = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "retained-search-toolbar").then_some(entity))
            .unwrap();
        app.world_mut()
            .trigger(MusicMetadataUpdated(vec![track.clone()].into()));
        app.update();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedHomeSearchTasks>().0);
        assert_eq!(tasks.len(), 1);
        apply_home_music_reply(
            &mut app,
            tasks.pop().unwrap(),
            Ok(PaginatedMusics {
                items: vec![track.clone()],
                total: 1,
                ..default()
            }),
        )
        .await;
        assert!(app.world().get_entity(list).is_ok());
        assert!(app.world().get_entity(toolbar).is_ok());
        assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 1);
        assert_eq!(
            app.world().get::<CompletedSearch>(results).unwrap().tracks,
            vec![(&track).into()]
        );
        assert_eq!(
            app.world().get::<MusicListDataSource>(results).unwrap().items[0].music,
            track
        );

        app.world_mut()
            .trigger(MusicMetadataUpdated(vec![track.clone()].into()));
        app.update();
        let task = app
            .world_mut()
            .resource_mut::<CapturedHomeSearchTasks>()
            .0
            .pop()
            .unwrap();
        apply_home_music_reply(&mut app, task, Err(anyhow::anyhow!("temporary catalog query failure"))).await;
        assert_eq!(
            app.world().get::<CompletedSearch>(results).unwrap().tracks,
            vec![(&track).into()]
        );
        assert_eq!(
            app.world().get::<MusicListDataSource>(results).unwrap().items[0].music,
            track
        );
        assert!(app.world().get_entity(list).is_ok());

        app.world_mut()
            .trigger(MusicMetadataUpdated(vec![track.clone()].into()));
        app.update();
        let task = app
            .world_mut()
            .resource_mut::<CapturedHomeSearchTasks>()
            .0
            .pop()
            .expect("failure settles automatic query");
        apply_home_music_reply(&mut app, task, Ok(PaginatedMusics::default())).await;
        assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 0);
        assert!(app.world().get::<CompletedSearch>(results).unwrap().tracks.is_empty());
        assert!(app.world().get_entity(toolbar).is_ok());
        let mut state = app.world_mut().get_mut::<SearchState>(page).unwrap();
        state.discovered_clients.push(("remote".into(), "Remote".into()));
        state.active_tab = 1;
        app.world_mut().trigger(MusicMetadataUpdated(vec![track].into()));
        app.update();
        assert!(
            app.world().resource::<CapturedHomeSearchTasks>().0.is_empty(),
            "remote admission must not feed its own query"
        );
    }
}

#[cfg(test)]
mod retained_sections_tests;

mod sections;
