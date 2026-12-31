//! Search owns fetching and result projection; the page owns input and request identity.

use super::*;
use crate::ui::view::catalog_header;
use crate::{
    invoke_sender::InvokeSender,
    ui::{
        catalog_refresh::{
            self, CatalogCountText, CatalogEmptyState, CatalogQueryToken, CatalogResults, RefreshCatalogView,
        },
        view::music::{set_catalog_text, update_category_count},
        widget::{
            empty_state::{CatalogEmptyHint, catalog_empty},
            pooled_card_grid::PooledCardGrid,
            statistics::{format_duration, statistic},
        },
    },
};
use ui_widget::design_system::{ButtonKind, labelled_button, set_flex_visible};

enum SearchResultPayload {
    Music(Vec<MusicMeta>),
    Album(Vec<AlbumInfo>),
    Artist(Vec<ArtistInfo>),
}

struct SearchPageData {
    payload: SearchResultPayload,
    total: u64,
    has_more: bool,
}

impl SearchResultPayload {
    fn len(&self) -> usize {
        match self {
            SearchResultPayload::Music(items) => items.len(),
            SearchResultPayload::Album(items) => items.len(),
            SearchResultPayload::Artist(items) => items.len(),
        }
    }
}

#[cfg(test)]
pub(super) fn fire_search_task(snapshot: SearchRequestSnapshot) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| query_search_results(ivk, snapshot, None).await)
}

pub(super) fn queue_search_task(commands: &mut Commands, snapshot: SearchRequestSnapshot) {
    commands.queue(move |world: &mut World| {
        let Some(state) = world.get::<SearchState>(snapshot.page_entity) else {
            return;
        };
        if !state.is_searching || state.generation != snapshot.generation || state.blocked_source().is_some() {
            return;
        }
        let Some(token) = catalog_refresh::begin(world, snapshot.page_entity) else {
            return;
        };
        // Explicit reads and background refreshes share one in-flight owner. A
        // notice during an explicit read stays pending until that read settles.
        world
            .commands()
            .trigger(catalog_refresh::spawn(token, async move |ivk| {
                query_search_results(ivk, snapshot, None).await
            }));
    });
}

pub(super) fn refresh_home_search(ev: On<RefreshCatalogView>, mut commands: Commands) {
    let page = ev.entity;
    commands.queue(move |world: &mut World| {
        if world.get::<HomeOverview>(page).is_some() {
            super::album_shelf::refresh_shelf(world, page);
            return;
        }
        let Some(state) = world.get::<SearchState>(page) else {
            return;
        };
        // A remote read can admit local metadata; it must not trigger itself again.
        if state.keyword.is_empty() || search_endpoint_id_from_state(state).is_some() {
            return;
        }
        if world
            .get::<SearchDebounceTimer>(page)
            .is_some_and(SearchDebounceTimer::pending)
        {
            return;
        }
        let Some(mut state) = world.get_mut::<SearchState>(page) else {
            return;
        };
        state.generation += 1;
        let snapshot = search_request_snapshot(page, &state);
        let Some(token) = catalog_refresh::begin(world, page) else {
            return;
        };
        world
            .commands()
            .trigger(catalog_refresh::spawn(token, async move |ivk| {
                query_search_results(ivk, snapshot, Some(token)).await
            }));
    });
}

async fn query_search_results(
    ivk: InvokeSender,
    snapshot: SearchRequestSnapshot,
    background: Option<CatalogQueryToken>,
) -> anyhow::Result<CommandQueue> {
    let eid = snapshot.endpoint_id.clone();
    let result: anyhow::Result<SearchPageData> = async {
        let page = match snapshot.target {
            SearchTarget::Music => {
                let result = if let Some(ref endpoint_id) = eid {
                    let result = ivk
                        .search_remote_musics(SearchRemoteMusicsInvoke {
                            endpoint_id: endpoint_id.clone(),
                            keyword: snapshot.keyword.clone(),
                            offset: 0,
                            limit: HOME_SEARCH_WINDOW_LIMIT,
                            match_mode: snapshot.match_mode,
                            sort_by: (snapshot.match_mode == SearchMatchMode::Exact).then_some(snapshot.music_sort_by),
                            sort_order: (snapshot.match_mode == SearchMatchMode::Exact)
                                .then_some(snapshot.music_sort_order),
                        })
                        .await?;
                    result
                } else {
                    let result = ivk
                        .search_musics(SearchMusicsInvoke {
                            library_id: None,
                            query: lianyin_share::structs::query::SearchMusicsQuery {
                                keyword: snapshot.keyword.clone(),
                                offset: 0,
                                limit: HOME_SEARCH_WINDOW_LIMIT,
                                match_mode: snapshot.match_mode,
                                sort_by: (snapshot.match_mode == SearchMatchMode::Exact)
                                    .then_some(snapshot.music_sort_by),
                                sort_order: (snapshot.match_mode == SearchMatchMode::Exact)
                                    .then_some(snapshot.music_sort_order),
                            },
                        })
                        .await?;
                    result
                };
                SearchPageData {
                    payload: SearchResultPayload::Music(result.items),
                    total: result.total,
                    has_more: result.has_more,
                }
            }
            SearchTarget::Album => {
                let result = if let Some(ref endpoint_id) = eid {
                    let result = ivk
                        .search_remote_albums(SearchRemoteAlbumsInvoke {
                            endpoint_id: endpoint_id.clone(),
                            keyword: snapshot.keyword.clone(),
                            offset: 0,
                            limit: 200,
                            match_mode: snapshot.match_mode,
                            sort_by: snapshot.album_sort_by,
                            sort_order: snapshot.album_sort_order,
                        })
                        .await?;
                    result
                } else {
                    let result = ivk
                        .search_albums(SearchAlbumsInvoke {
                            keyword: snapshot.keyword.clone(),
                            offset: 0,
                            limit: 200,
                            match_mode: snapshot.match_mode,
                            sort_by: snapshot.album_sort_by,
                            sort_order: snapshot.album_sort_order,
                        })
                        .await?;
                    result
                };
                SearchPageData {
                    payload: SearchResultPayload::Album(result.items),
                    total: result.total,
                    has_more: result.has_more,
                }
            }
            SearchTarget::Artist => {
                let result = if let Some(ref endpoint_id) = eid {
                    let result = ivk
                        .search_remote_artists(SearchRemoteArtistsInvoke {
                            endpoint_id: endpoint_id.clone(),
                            keyword: snapshot.keyword.clone(),
                            offset: 0,
                            limit: 200,
                            match_mode: snapshot.match_mode,
                            sort_by: snapshot.artist_sort_by,
                            sort_order: snapshot.artist_sort_order,
                        })
                        .await?;
                    result
                } else {
                    let result = ivk
                        .search_artists(SearchArtistsInvoke {
                            keyword: snapshot.keyword.clone(),
                            offset: 0,
                            limit: 200,
                            match_mode: snapshot.match_mode,
                            sort_by: snapshot.artist_sort_by,
                            sort_order: snapshot.artist_sort_order,
                        })
                        .await?;
                    result
                };
                SearchPageData {
                    payload: SearchResultPayload::Artist(result.items),
                    total: result.total,
                    has_more: result.has_more,
                }
            }
        };
        Ok(page)
    }
    .await;

    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        if background.is_some_and(|token| !token.is_current(world)) {
            return;
        }
        let Some(state) = world.get::<SearchState>(snapshot.page_entity) else {
            debug!(generation = snapshot.generation, "Search page gone, discarding results");
            return;
        };
        let is_current = state.is_searching
            && state.generation == snapshot.generation
            && search_request_snapshot(snapshot.page_entity, state).same_query(&snapshot);
        if !is_current {
            debug!(
                generation = snapshot.generation,
                "Search snapshot mismatch, discarding results"
            );
            return;
        }

        let Some(container) = search_panels::show_results(world, snapshot.page_entity, snapshot.endpoint_id.clone())
        else {
            return;
        };
        let retained_query = world
            .get::<CompletedSearch>(container)
            .is_some_and(|ready| ready.query.same_query(&snapshot));
        let SearchPageData {
            payload,
            total,
            has_more,
        } = match result {
            Ok(data) => data,
            Err(error) => {
                warn!(
                    scope = "home_search",
                    action = "load_results",
                    error = ?error,
                    retained_query,
                    "home search request failed"
                );
                if retained_query {
                    return;
                }
                if snapshot.endpoint_id.is_some() {
                    crate::emit_handler::request_client_snapshot(&mut world.commands());
                }
                show_error(world, container, "search-failed", None, true);
                return;
            }
        };

        let total_count = payload.len();
        let tracks = match &payload {
            SearchResultPayload::Music(items) => items.iter().map(Into::into).collect(),
            SearchResultPayload::Album(_) | SearchResultPayload::Artist(_) => Vec::new(),
        };

        apply_search_results(world, container, &snapshot, payload, total, has_more, retained_query);

        info!(total_count, generation = snapshot.generation, "Search results rendered");
        world.entity_mut(container).insert(CompletedSearch {
            query: snapshot,
            tracks,
        });
    });

    Ok(cq)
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

pub(super) fn show_unavailable(world: &mut World, container: Entity, reason: search_catalog::Unavailable) {
    match reason {
        search_catalog::Unavailable::Offline => show_error(
            world,
            container,
            "search-device-offline",
            Some("search-offline-hint"),
            true,
        ),
        search_catalog::Unavailable::Denied => show_error(world, container, "search-read-denied", None, false),
    }
}

fn show_error(world: &mut World, container: Entity, key: &str, hint: Option<&str>, retry: bool) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    world.entity_mut(container).remove::<CompletedSearch>();
    clear_search_results(world, container, true, px(12.));
    world.entity_mut(container).with_children(|parent| {
        for key in [Some(key), hint].into_iter().flatten() {
            parent.spawn((
                Text::new(i18n.t(key)),
                ui_widget::ui_text_font(14.),
                TextLayout::justify(Justify::Center),
                Node {
                    max_width: Val::Percent(90.),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
        }
        if retry {
            parent.spawn((
                labelled_button(i18n.t("search-retry"), ButtonKind::Secondary, None),
                SearchRetry,
            ));
        }
    });
}

use crate::ui::widget::music_item_menu::SearchMusicList;
#[derive(Component)]
struct DurationGroup;
#[derive(Component)]
struct DurationText;
#[derive(Component)]
struct SearchWindowNotice;
#[derive(Component)]
struct SearchSortControl;

enum SearchRows {
    Music(Vec<MusicMeta>),
    Cards(Vec<CardItem>),
}

fn search_notice(text: Text) -> impl Bundle {
    (
        bevy_flair::prelude::ClassList::new("home-search-width home-search-inset"),
        text,
        Node {
            padding: UiRect::vertical(px(8.0)),
            flex_shrink: 0.0,
            ..default()
        },
        TextFont {
            font_size: bevy::text::FontSize::Px(12.0),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

fn statistics_bundle(icons: &SvgIconsArc, target: SearchTarget) -> impl Bundle + use<> {
    let (icon, key) = match target {
        SearchTarget::Music => (icons.music(), "music-index-track-count"),
        SearchTarget::Album => (icons.disc_3(), "catalog-album-count"),
        SearchTarget::Artist => (icons.users(), "catalog-artist-count"),
    };
    let time = (target == SearchTarget::Music).then(|| icons.clock());
    (
        Name::new("statistics"),
        Node {
            align_items: AlignItems::Center,
            flex_wrap: FlexWrap::Wrap,
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn(statistic(icon, CatalogCountText { key, value: 0 }));
            if let Some(time) = time {
                parent.spawn((
                    DurationGroup,
                    Node {
                        align_items: AlignItems::Center,
                        ..default()
                    },
                    children![
                        (
                            Text::new("·"),
                            ui_widget::ui_text_font(12.),
                            ThemeTextColor(tokens::TEXT_MUTED),
                            Node {
                                margin: UiRect::horizontal(px(6.)),
                                ..default()
                            }
                        ),
                        statistic(time, DurationText),
                    ],
                ));
            }
        })),
    )
}

// Discovery can rename or add a source while the same empty results stay mounted.
pub(super) fn refresh_empty_hint(world: &mut World, page: Entity, container: Entity) {
    let empty = ui_widget::retained::rows::<CatalogEmptyState>(world, container)
        .next()
        .map(|(id, _)| id);
    let Some(empty) = empty.filter(|&id| world.get::<Node>(id).is_some_and(|node| node.display != Display::None))
    else {
        return;
    };
    let hint = ui_widget::retained::rows::<CatalogEmptyHint>(world, empty)
        .next()
        .map(|(id, _)| id);
    let (Some(hint), Some(state)) = (hint, world.get::<SearchState>(page)) else {
        return;
    };
    let i18n = world.resource::<crate::i18n::I18n>();
    let message = if state.discovered_clients.is_empty() {
        i18n.t("search-empty-local-hint")
    } else {
        let source = state
            .discovered_clients
            .get(state.active_tab.wrapping_sub(1))
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| i18n.t("search-tab-local"));
        let mut args = FluentArgs::new();
        args.set("source", source);
        i18n.t_args("search-empty-source-hint", &args)
    };
    set_catalog_text(world, hint, message);
}

fn apply_search_results(
    world: &mut World,
    container: Entity,
    snapshot: &SearchRequestSnapshot,
    payload: SearchResultPayload,
    total: u64,
    has_more: bool,
    retained_query: bool,
) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let count = payload.len();
    let duration = match &payload {
        SearchResultPayload::Music(items) => items.iter().map(|item| u64::from(item.duration_ms)).sum(),
        _ => 0,
    };
    let rows = match payload {
        SearchResultPayload::Music(items) => SearchRows::Music(items),
        SearchResultPayload::Album(items) => {
            let unknown_album = i18n.t("library-unknown-album");
            let unknown_artist = i18n.t("library-unknown-artist");
            SearchRows::Cards(
                items
                    .into_iter()
                    .map(|info| {
                        CardItem::Album(super::super::albums::album_card_item(
                            info,
                            &unknown_album,
                            &unknown_artist,
                        ))
                    })
                    .collect(),
            )
        }
        SearchResultPayload::Artist(items) => {
            let unknown = i18n.t("library-unknown-artist");
            SearchRows::Cards(
                items
                    .into_iter()
                    .map(|info| CardItem::Artist(crate::ui::view::artists::artist_card_item_from_info(info, &unknown)))
                    .collect(),
            )
        }
    };
    let missing_remote_identity =
        matches!(&rows, SearchRows::Cards(items) if items.iter().any(CardItem::remote_detail_unavailable));
    let mut parts = if world
        .get::<CompletedSearch>(container)
        .is_some_and(|previous| previous.query.target == snapshot.target)
    {
        catalog_refresh::layout_nodes(world, container)
    } else {
        Vec::new()
    };
    let mounted = parts.iter().copied().find(|&entity| match &rows {
        SearchRows::Music(_) => world.get::<SearchMusicList>(entity).is_some(),
        SearchRows::Cards(_) => world.get::<PooledCardGrid>(entity).is_some(),
    });
    if let Some(mounted) = mounted {
        if !retained_query {
            catalog_refresh::reset_scroll_viewport(world, mounted);
            SearchMusicList::clear_feedback(world, mounted);
        }
        match rows {
            SearchRows::Music(items) => crate::ui::widget::pooled_music_list::replace_music_list_source(
                world,
                mounted,
                MusicListDataSource::from_search_metas(items, snapshot.endpoint_id.clone()),
            ),
            SearchRows::Cards(items) => crate::ui::widget::pooled_card_grid::replace_card_items(world, mounted, items),
        }
    } else {
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        clear_search_results(world, container, false, Val::ZERO);
        let stats = (
            CatalogResults,
            bevy_flair::prelude::ClassList::new("home-search-width home-search-inset"),
            (bevy::ui::Node {
                align_items: bevy::ui::AlignItems::Center,
                row_gap: bevy::ui::Val::Px(8.0),
                column_gap: bevy::ui::Val::Px(8.0),
                padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(8.0)),
                flex_shrink: 0.0,
                ..Default::default()
            },),
            children![
                statistics_bundle(&icons, snapshot.target),
                (bevy::ui::Node {
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: bevy::ui::Val::Percent(0.0),
                    ..Default::default()
                },),
                (
                    SearchSortControl,
                    Name::new("search-result-sort"),
                    catalog_header::sort(&i18n, &icons),
                    observe(on_home_search_sort_button_activate),
                ),
            ],
        );
        world.entity_mut(container).with_children(|parent| {
            parent.spawn((SearchWindowNotice, search_notice(Text::default())));
            if matches!(&rows, SearchRows::Cards(_)) && snapshot.endpoint_id.is_some() {
                parent.spawn((
                    RemoteSearchDetailNotice,
                    search_notice(Text::new(i18n.t("search-remote-detail-unavailable"))),
                ));
            }
            parent.spawn((
                CatalogEmptyState,
                catalog_empty(i18n.t("search-no-results"), String::new()),
            ));
            parent.spawn(stats);
        });
        match rows {
            SearchRows::Music(items) => {
                let source = MusicListDataSource::from_search_metas(items, snapshot.endpoint_id.clone());
                world.entity_mut(container).insert(source);
                let inner = (
                    Name::new("search_list_inner"),
                    crate::ui::widget::pooled_music_list::PooledMusicListContent {
                        compact: true,
                        ..default()
                    },
                    Node {
                        position_type: PositionType::Relative,
                        width: Val::Percent(100.0),
                        flex_shrink: 0.0,
                        ..default()
                    },
                );
                let list = (
                    SearchMusicList::default(),
                    Name::new("search_list"),
                    ui_widget::EnhancedScroll,
                    PooledListBundle::new(count, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP),
                    (bevy::ui::Node {
                        flex_direction: bevy::ui::FlexDirection::Column,
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: bevy::ui::Val::Percent(0.0),
                        overflow: bevy::ui::Overflow {
                            x: bevy::ui::OverflowAxis::Hidden,
                            y: bevy::ui::OverflowAxis::Scroll,
                            ..Default::default()
                        },
                        ..Default::default()
                    },),
                    bevy_flair::prelude::ClassList::new("home-search-inset compact-tracks"),
                    Children::spawn(Spawn(inner)),
                );
                world.entity_mut(container).with_child((
                    CatalogResults,
                    ui_widget::scroll_viewport_frame(),
                    Children::spawn(SpawnWith(move |builder: &mut bevy::ecs::hierarchy::ChildSpawner| {
                        let list = builder.spawn(list).id();
                        builder.spawn(ui_widget::scrollbar(list));
                    })),
                ));
            }
            SearchRows::Cards(items) => {
                let name = if snapshot.target == SearchTarget::Album {
                    "search_album_grid"
                } else {
                    "search_artist_grid"
                };
                let grid = (
                    Name::new(name),
                    PooledCardGrid::catalog(items, format!("{name}_inner")),
                    bevy_flair::prelude::ClassList::new("home-search-inset"),
                    Node {
                        flex_direction: FlexDirection::Column,
                        flex_grow: 1.0,
                        flex_basis: Val::ZERO,
                        min_height: Val::ZERO,
                        overflow: Overflow::scroll_y(),
                        ..default()
                    },
                );
                world.entity_mut(container).with_child((
                    CatalogResults,
                    ui_widget::scroll_viewport_frame(),
                    Children::spawn(SpawnWith(move |builder: &mut bevy::ecs::hierarchy::ChildSpawner| {
                        let grid = builder.spawn(grid).id();
                        builder.spawn(ui_widget::scrollbar(grid));
                    })),
                ));
            }
        }
        parts = catalog_refresh::layout_nodes(world, container);
    }
    catalog_refresh::show_empty_state(world, &parts, count == 0);
    if count == 0 {
        refresh_empty_hint(world, snapshot.page_entity, container);
    } else {
        update_category_count(world, &parts, count);
    }
    for entity in parts {
        if world.get::<SearchSortControl>(entity).is_some() {
            let sortable = snapshot.target != SearchTarget::Music || snapshot.match_mode == SearchMatchMode::Exact;
            ui_widget::focus::set_flex(world, entity, count > 0 && sortable, container);
        } else if world.get::<DurationGroup>(entity).is_some() {
            set_flex_visible(world, entity, duration != 0);
        } else if duration != 0 && world.get::<DurationText>(entity).is_some() {
            set_catalog_text(world, entity, format_duration(duration));
        } else if world.get::<RemoteSearchDetailNotice>(entity).is_some() {
            set_flex_visible(world, entity, missing_remote_identity);
        } else if world.get::<SearchWindowNotice>(entity).is_some() {
            let truncated = count > 0 && (has_more || total > count as u64);
            set_flex_visible(world, entity, truncated);
            if truncated {
                let mut args = FluentArgs::new();
                args.set("shown", count as i64);
                args.set("total", total as i64);
                let key = if has_more && total <= count as u64 {
                    "search-results-window"
                } else {
                    "search-results-truncated"
                };
                set_catalog_text(world, entity, i18n.t_args(key, &args));
            }
        }
    }
}
