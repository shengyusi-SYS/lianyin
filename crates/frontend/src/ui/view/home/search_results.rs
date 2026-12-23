//! Search owns fetching and result projection; the page owns input and request identity.

use super::*;
use crate::{
    invoke_sender::InvokeSender,
    ui::catalog_refresh::{self, CatalogQueryToken, RefreshCatalogView},
};
use ui_widget::design_system::{ButtonKind, labelled_button};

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

        let Some(container) = show_search_results(world, snapshot.page_entity, snapshot.endpoint_id.clone()) else {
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
                    "home search request failed; showing retry"
                );
                if background.is_some() || retained_query {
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

        apply_search_results(
            world,
            container,
            &snapshot,
            payload,
            total,
            has_more,
            background.is_some() || retained_query,
        );

        info!(total_count, generation = snapshot.generation, "Search results rendered");
        world.entity_mut(container).insert(CompletedSearch {
            query: snapshot,
            tracks,
        });
    });

    Ok(cq)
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
struct SearchCardGrid;
#[derive(Component)]
struct SearchStatistics;
#[derive(Component)]
struct SearchResultsBody;
#[derive(Component)]
struct SearchEmptyState;
#[derive(Component)]
struct SearchWindowNotice;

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

fn statistics_bundle(icons: &SvgIconsArc, target: SearchTarget, count: usize, duration: u64) -> impl Bundle + use<> {
    let builder = Statistics::new(icons);
    match target {
        SearchTarget::Music => builder.music(count).duration_ms(duration),
        SearchTarget::Album => builder.album(count),
        SearchTarget::Artist => builder.artist(count),
    }
    .build()
}

fn apply_search_results(
    world: &mut World,
    container: Entity,
    snapshot: &SearchRequestSnapshot,
    payload: SearchResultPayload,
    total: u64,
    has_more: bool,
    background: bool,
) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let count = payload.len();
    let duration = match &payload {
        SearchResultPayload::Music(items) => items.iter().map(|item| u64::from(item.duration_ms)).sum(),
        _ => 0,
    };
    let rows = match payload {
        SearchResultPayload::Music(items) => SearchRows::Music(items),
        SearchResultPayload::Album(items) => SearchRows::Cards(
            items
                .into_iter()
                .map(|info| {
                    let name = if info.album.is_empty() {
                        i18n.t("library-unknown-album")
                    } else {
                        info.album.clone()
                    };
                    let artist = if info.album_artist.is_empty() {
                        i18n.t("library-unknown-artist")
                    } else {
                        info.album_artist.clone()
                    };
                    let artist = super::super::music::release_subtitle(&artist, &info.version);
                    CardItem::Album(AlbumCardItem {
                        catalog: Some(lianyin_share::structs::query::CatalogObjectRef {
                            object_id: info.object_id.clone(),
                            scope: info.scope.clone(),
                        }),
                        name,
                        artist,
                        album_name: info.album,
                        album_artist: info.album_artist,
                        song_count: info.track_count as usize,
                        cover_hash: if info.album_cover_hash.is_empty() {
                            info.cover_hash
                        } else {
                            info.album_cover_hash
                        },
                    })
                })
                .collect(),
        ),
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
    let descendants = catalog_refresh::descendants(world, container);
    let mounted = background
        .then(|| {
            descendants.iter().copied().find(|entity| match &rows {
                SearchRows::Music(_) => world.get::<SearchMusicList>(*entity).is_some(),
                SearchRows::Cards(_) => world.get::<SearchCardGrid>(*entity).is_some(),
            })
        })
        .flatten();
    if let Some(mounted) = mounted {
        match rows {
            SearchRows::Music(items) => crate::ui::widget::pooled_music_list::replace_music_list_source(
                world,
                mounted,
                MusicListDataSource::from_search_metas(items, snapshot.endpoint_id.clone()),
            ),
            SearchRows::Cards(items) => crate::ui::widget::pooled_card_grid::replace_card_items(world, mounted, items),
        }
        for entity in descendants {
            if world.get::<SearchStatistics>(entity).is_some() {
                world.entity_mut(entity).despawn_children().insert(statistics_bundle(
                    &icons,
                    snapshot.target,
                    count,
                    duration,
                ));
            }
        }
    } else {
        clear_search_results(world, container, false, Val::ZERO);
        let empty = (
            SearchEmptyState,
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: bevy::ui::Val::Percent(0.0),
                align_items: bevy::ui::AlignItems::Center,
                justify_content: bevy::ui::JustifyContent::Center,
                padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(48.0)),
                ..Default::default()
            },
            children![(
                Text::new(i18n.t("search-no-results")),
                bevy::text::TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..Default::default()
                },
                ThemeTextColor(tokens::TEXT_MUTED)
            )],
        );
        let stats = (
            SearchResultsBody,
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
                (
                    SearchStatistics,
                    statistics_bundle(&icons, snapshot.target, count, duration)
                ),
                (bevy::ui::Node {
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: bevy::ui::Val::Percent(0.0),
                    ..Default::default()
                },),
                (
                    Node {
                        display: if snapshot.target == SearchTarget::Music
                            && snapshot.match_mode != SearchMatchMode::Exact
                        {
                            Display::None
                        } else {
                            Display::Flex
                        },
                        ..default()
                    },
                    children![(
                        ui_widget::design_system::icon_button_root(i18n.t("sort-dialog-title"), ButtonKind::Ghost),
                        children![ui_widget::design_system::button_icon(icons.sort())],
                        observe(on_home_search_sort_button_activate),
                    )],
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
            parent.spawn(empty);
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
                    SearchResultsBody,
                    ui_widget::scroll_viewport_frame(),
                    Children::spawn(SpawnWith(move |builder: &mut bevy::ecs::hierarchy::ChildSpawner| {
                        let list = builder.spawn(list).id();
                        builder.spawn(ui_widget::scrollbar(list));
                    })),
                ));
            }
            SearchRows::Cards(items) => {
                let dims = crate::ui::widget::pooled_card_grid::card_dimensions(
                    world.resource::<crate::ui::viewport::ViewportSize>(),
                );
                let columns = calculate_columns(800.0, &dims);
                let range = initial_card_visible_range(count, columns, &dims);
                let pooled = items
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| range.contains(index))
                    .map(|(index, item)| {
                        (
                            create_pooled_card(index, item, columns, &dims, &icons, &i18n),
                            PooledCardClickPolicy {
                                disabled: item.remote_detail_unavailable(),
                            },
                        )
                    })
                    .collect::<Vec<_>>();

                let height = card_grid_content_height(count, columns, &dims);
                let (name, inner_name) = if snapshot.target == SearchTarget::Album {
                    ("search_album_grid", "search_album_grid_inner")
                } else {
                    ("search_artist_grid", "search_artist_grid_inner")
                };
                let inner = (
                    Name::new(inner_name),
                    PooledCardGridInner,
                    Node {
                        position_type: PositionType::Relative,
                        width: Val::Percent(100.0),
                        height: Val::Px(height),
                        min_height: Val::Px(height),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    Children::spawn(SpawnIter(pooled.into_iter())),
                );
                let grid = (
                    SearchCardGrid,
                    LocalCardItems::new(items),
                    Name::new(name),
                    PooledCardGridBundle::new(count, columns, dims),
                    PooledCardClickPolicy { disabled: false },
                    (
                        bevy::ui::Node {
                            flex_direction: bevy::ui::FlexDirection::Column,
                            flex_grow: 1.0,
                            flex_shrink: 1.0,
                            flex_basis: bevy::ui::Val::Percent(0.0),
                            padding: bevy::ui::UiRect::horizontal(bevy::ui::Val::Px(12.0)),
                            overflow: bevy::ui::Overflow {
                                x: bevy::ui::OverflowAxis::Hidden,
                                y: bevy::ui::OverflowAxis::Scroll,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        crate::ui::viewport::WidthLayout(|node, viewport| {
                            let inset = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                24.
                            } else {
                                12.
                            };
                            node.padding = UiRect::horizontal(px(inset));
                        }),
                    ),
                    Children::spawn(Spawn(inner)),
                );
                world.entity_mut(container).with_child((
                    SearchResultsBody,
                    ui_widget::scroll_viewport_frame(),
                    Children::spawn(SpawnWith(move |builder: &mut bevy::ecs::hierarchy::ChildSpawner| {
                        let grid = builder.spawn(grid).id();
                        builder.spawn(ui_widget::scrollbar(grid));
                    })),
                ));
            }
        }
    }
    for entity in catalog_refresh::descendants(world, container) {
        let display = if world.get::<SearchEmptyState>(entity).is_some() {
            Some(if count == 0 { Display::Flex } else { Display::None })
        } else if world.get::<SearchResultsBody>(entity).is_some() {
            Some(if count == 0 { Display::None } else { Display::Flex })
        } else if world.get::<RemoteSearchDetailNotice>(entity).is_some() {
            Some(if missing_remote_identity {
                Display::Flex
            } else {
                Display::None
            })
        } else if world.get::<SearchWindowNotice>(entity).is_some() {
            let truncated = has_more || total > count as u64;
            if let Some(mut text) = world.get_mut::<Text>(entity) {
                let mut args = FluentArgs::new();
                args.set("shown", count as i64);
                args.set("total", total as i64);
                let key = if has_more && total <= count as u64 {
                    "search-results-window"
                } else {
                    "search-results-truncated"
                };
                text.0 = i18n.t_args(key, &args);
            }
            Some(if truncated { Display::Flex } else { Display::None })
        } else {
            None
        };
        if let Some(display) = display
            && let Some(mut node) = world.get_mut::<Node>(entity)
            && node.display != display
        {
            node.display = display;
        }
    }
}
