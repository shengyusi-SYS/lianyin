//! Personal and collected tracks share the paginated, sorted catalog and pooled rows.
use crate::router_setup::*;
use crate::ui::catalog_refresh::{
    self, CatalogEmptyState, CatalogQueryState, CatalogQueryToken, CatalogResults, RefreshCatalogView,
};
use crate::ui::widget::track_filter::TrackFilter;
use crate::{
    invoke_sender::InvokeSender,
    plugin::svg_icon::ResSvgIcons,
    ui::{
        player_state_cache::PlayerStateCache,
        widget::{
            empty_state::catalog_empty,
            pooled_music_list::{CATALOG_MUSIC_ITEM_GAP, CATALOG_MUSIC_ITEM_HEIGHT, MusicListDataSource},
            sort_dialog::{OpenSortDialog, SortDialogOption, SortSelected},
        },
    },
};
use anyhow::Result;
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::{
    CompleteSourceDescriptor, GetLibraryMusicsInvoke, InvokeSenderTrait, LianYinInvoke, PlaySourceContext,
    QueueSourceDescriptor, SourceSortDescriptor,
};
use lianyin_share::structs::music::{MusicId, MusicMeta};
use lianyin_share::structs::music_list::{SortField, SortOrder};
use std::sync::{Arc, Weak};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{PooledListBundle, TapActivate, ThemeTextColor, tokens};

const PAGE_TAG: &str = "songs";

const SONG_SORT_OPTIONS: &[(SortField, SortOrder, &str)] = &[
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

#[derive(Component)]
pub(crate) struct SongsCurrentSort {
    filter: String,
    pub(crate) sort_field: SortField,
    pub(crate) sort_order: SortOrder,
}

impl SongsCurrentSort {
    pub(crate) fn source(&self, personal: bool, music_ids: &[MusicId]) -> QueueSourceDescriptor {
        QueueSourceDescriptor::Complete(CompleteSourceDescriptor::AllSongs {
            personal,
            filter: self.filter.clone(),
            sort: SourceSortDescriptor {
                field: self.sort_field,
                order: self.sort_order,
            },
            visible_music_ids_hint: music_ids.to_vec(),
        })
    }
}

fn ordered_music_ids_from_data_source(data_source: Option<&MusicListDataSource>) -> Vec<MusicId> {
    data_source
        .map(|items| items.items.iter().map(|item| item.music.id.clone()).collect())
        .unwrap_or_default()
}

pub(crate) fn play_from_catalog(
    commands: &mut Commands,
    cache: Option<&PlayerStateCache>,
    music_id: MusicId,
    preview: Option<MusicMeta>,
    ordered_music_ids: Vec<MusicId>,
    personal: bool,
    sort: SourceSortDescriptor,
) {
    let descriptor = SongsCurrentSort {
        filter: String::new(),
        sort_field: sort.field,
        sort_order: sort.order,
    }
    .source(personal, &ordered_music_ids);
    play_tracks(commands, cache, music_id, preview, ordered_music_ids, descriptor);
}

fn play_tracks(
    commands: &mut Commands,
    cache: Option<&PlayerStateCache>,
    music_id: MusicId,
    preview: Option<MusicMeta>,
    ordered_music_ids: Vec<MusicId>,
    descriptor: QueueSourceDescriptor,
) {
    let Some(guard) = crate::ui::playback_projection::selection_feedback::selection_guard(commands, cache, None) else {
        return;
    };
    let zone_id = guard.target.zone_id.clone();
    let selection = preview.as_ref().and_then(|m| m.selection.clone());
    let task = crate::ui::playback_projection::selection_feedback::selection_task(
        commands,
        guard.clone(),
        preview,
        async move |ivk| {
            let result = ivk
                .play_music(LianYinInvoke {
                    selection,
                    music_id,
                    guard,
                    source_context: PlaySourceContext::AllSongs {
                        music_ids: ordered_music_ids,
                    },
                    source_descriptor: Some(descriptor),
                    remote_context: None,
                })
                .await;
            Ok(crate::ui::playback_projection::selection_feedback::selection_result(
                result,
                "play_all_songs",
                Some(zone_id),
            ))
        },
    );
    commands.trigger(task);
}

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    info!("Navigated to Songs View");
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("songs_page"),
            crate::ui::catalog_source::MusicView::read(params),
            super::music::catalog_workspace(),
            SongFilter::default(),
            SongsCurrentSort {
                filter: String::new(),
                sort_field: SortField::Title,
                sort_order: SortOrder::Asc,
            },
        ))
        .id();
    world
        .entity_mut(container_id)
        .insert((
            CatalogQueryState::default(),
            catalog_refresh::CatalogBrowserRecovery,
            SongsWindow::default(),
        ))
        .observe(refresh_songs)
        .observe(retry_window)
        .observe(append_catalog);
    catalog_refresh::show_initial_loading(world, container_id);
    request_songs(world, container_id, i18n);
    container_id
}

async fn build_songs(
    ivk: InvokeSender,
    token: CatalogQueryToken,
    initial: bool,
    i18n: crate::i18n::I18n,
    sort_by: SortField,
    sort_order: SortOrder,
    mut window: SongsWindow,
    reset_scroll: bool,
    load_count: usize,
    view: crate::ui::catalog_source::MusicView,
    filter: String,
    current: Weak<()>,
) -> Result<CommandQueue> {
    let mut cq = CommandQueue::default();
    let container_id = token.entity();

    if reset_scroll && !filter.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(180)).await;
    }
    let start_time = std::time::Instant::now();
    let mut result = lianyin_share::structs::query::PaginatedMusics::default();
    let mut cursor = window.cursor.clone();
    loop {
        // A fresh single-page read is already guarded by the catalog token. Skip
        // superseded work after a debounce or when continuing a long refresh.
        if ((!filter.is_empty() && reset_scroll) || !result.items.is_empty()) && current.upgrade().is_none() {
            return Ok(cq);
        }
        let query = lianyin_share::structs::query::GetLibraryMusicsQuery {
            personal: view.personal(),
            library_id: String::new(),
            cursor: cursor.clone(),
            limit: (load_count - result.items.len()).min(200) as u32,
            sort_by,
            sort_order,
            has_file: false,
            include_total: result.items.is_empty(),
        };
        let page = ivk
            .get_library_musics(GetLibraryMusicsInvoke {
                query,
                filter: filter.clone(),
            })
            .await?;
        anyhow::ensure!(
            !page.has_more || (!page.items.is_empty() && page.next_cursor.is_some() && page.next_cursor != cursor),
            "catalog batch made no progress"
        );
        if result.items.is_empty() {
            result.total = page.total;
        }
        result.items.extend(page.items);
        result.next_cursor = page.next_cursor;
        result.has_more = page.has_more;
        if !result.has_more || result.items.len() >= load_count || window.cursor.is_some() {
            break;
        }
        cursor = result.next_cursor.take();
    }
    let scope_total = result.total as usize;
    window.next_cursor = result.next_cursor.filter(|_| result.has_more);
    let music_metas = result.items;
    let fully_loaded = !result.has_more;
    let fetch_elapsed = start_time.elapsed();
    let total_count = music_metas.len();
    info!("[PERF] songs: fetched {} musics in {:?}", total_count, fetch_elapsed);

    let title_label = i18n.t(view.title());
    let empty_title = i18n.t("songs-empty-title");
    let empty_hint = i18n.t("songs-empty-hint");
    cq.push(move |world: &mut World| {
        if !token.is_current(world) {
            return;
        }
        let mut music_metas = music_metas;
        if window.cursor.is_some() {
            let mut previous: Vec<_> = std::mem::take(
                &mut world
                    .get_mut::<MusicListDataSource>(container_id)
                    .expect("mounted catalog owns source")
                    .items,
            )
            .into_iter()
            .map(|item| item.music)
            .collect();
            previous.append(&mut music_metas);
            music_metas = previous;
        }
        world.entity_mut(container_id).insert(catalog_refresh::CatalogBrowse {
            loaded: music_metas.len(),
            has_more: window.next_cursor.is_some(),
        });
        world.entity_mut(container_id).remove::<SongsRequestTarget>();
        world.entity_mut(container_id).insert((
            SongsCurrentSort {
                filter,
                sort_field: sort_by,
                sort_order,
            },
            window,
        ));
        if reset_scroll {
            catalog_refresh::reset_scroll(world, container_id);
        }
        if !initial {
            apply_songs(world, container_id, music_metas, scope_total, fully_loaded);
            return;
        }

        let icons = world.resource::<ResSvgIcons>();
        let icons_arc = icons.icons.clone();
        let play_icon = icons.icons.play_filled();

        let empty_state = total_count == 0;

        let mut data_source = MusicListDataSource::from_metas(music_metas);
        data_source.layout_loaded_only = true;
        data_source.total_count = scope_total;
        data_source.fully_loaded = fully_loaded;
        world.entity_mut(container_id).insert(data_source);

        // ── 工具栏 ──
        let toolbar = (
            Name::new("songs_toolbar"),
            super::music::catalog_header(),
            children![
                super::music::catalog_back(&i18n, &icons_arc),
                (
                    super::music::catalog_heading(),
                    children![
                        super::music::catalog_title(title_label.clone()),
                        (
                            SongsStatistics(scope_total),
                            Text::new(super::music::track_count(&i18n, scope_total as u64)),
                            ui_widget::ui_text_font(13.0),
                            bevy::text::LineHeight::RelativeToFont(1.5),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ),
                    ],
                ),
                (
                    Name::new("songs_play_all"),
                    super::music::CatalogPlayAll(container_id),
                    Node::default(),
                    catalog_play_button(i18n.t("play-all"), play_icon),
                    bevy::ui_widgets::observe({
                        move |_ev: On<TapActivate>,
                              mut commands: Commands,
                              data_source: Query<&MusicListDataSource>,
                              cache: Option<Res<PlayerStateCache>>,
                              q: Query<&SongsCurrentSort>| {
                            let ordered_music_ids =
                                ordered_music_ids_from_data_source(data_source.get(container_id).ok());
                            let Some(first_music_id) = ordered_music_ids.first().cloned() else {
                                return;
                            };
                            let Ok(sort) = q.get(container_id) else {
                                return;
                            };
                            let descriptor = sort.source(view.personal(), &ordered_music_ids);
                            play_tracks(
                                &mut commands,
                                cache.as_deref(),
                                first_music_id,
                                data_source
                                    .get(container_id)
                                    .ok()
                                    .and_then(|source| source.items.first())
                                    .map(|item| item.music.clone()),
                                ordered_music_ids,
                                descriptor,
                            );
                        }
                    })
                ),
            ],
        );
        let sort_button = (
            super::music::catalog_sort_button(&i18n, &icons_arc),
            bevy::ui_widgets::observe({
                let i18n = i18n.clone();
                move |ev: On<TapActivate>, mut commands: Commands, q: Query<&SongsCurrentSort>| {
                    let current = q.get(container_id).ok();
                    let options: Vec<SortDialogOption> = SONG_SORT_OPTIONS
                        .iter()
                        .map(|(field, order, key)| SortDialogOption {
                            label: i18n.t(key),
                            is_current: current.is_some_and(|c| c.sort_field == *field && c.sort_order == *order),
                        })
                        .collect();
                    commands.trigger(OpenSortDialog {
                        opener: ev.entity,
                        presentation: crate::ui::widget::sort_dialog::SortDialogPresentation::Catalog,
                        options,
                        page_tag: PAGE_TAG,
                    });
                }
            }),
        );
        let filter = mount_filter(world, container_id, &i18n, &icons_arc, empty_state);
        let content = SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            parent
                .spawn((
                    Name::new("songs_content"),
                    Node {
                        flex_direction: FlexDirection::Column,
                        width: Val::Percent(100.0),
                        height: Val::Percent(100.0),
                        ..default()
                    },
                ))
                .with_children(|builder| {
                    builder.spawn(toolbar).add_child(filter.opener).with_child(sort_button);
                    if !view.personal() {
                        builder.spawn(super::music::collected_tabs(&i18n, 0));
                    }
                    let content = builder.target_entity();
                    builder.world_mut().entity_mut(filter.row).insert(ChildOf(content));
                    builder.spawn((
                        ColumnHeader,
                        Node {
                            display: if empty_state { Display::None } else { Display::Flex },
                            flex_direction: FlexDirection::Column,
                            flex_shrink: 0.0,
                            ..default()
                        },
                        crate::ui::viewport::ViewportWidthLayout(|node, width, size| {
                            let inset = crate::ui::layout::ordinary_page_inset(width, size);
                            node.padding.left = Val::Px(inset);
                            node.padding.right = Val::Px(inset + 10.);
                        }),
                        children![crate::ui::widget::pooled_music_list::track_columns(&i18n)],
                    ));
                    {
                        builder.spawn((
                            CatalogEmptyState,
                            Name::new("songs_empty_state"),
                            (
                                Node {
                                    flex_direction: FlexDirection::Column,
                                    flex_grow: 1.0,
                                    flex_shrink: 1.0,
                                    flex_basis: Val::Percent(0.0),
                                    padding: UiRect::new(Val::Px(12.0), Val::Px(12.0), Val::ZERO, Val::Px(16.0)),
                                    ..default()
                                },
                                crate::ui::viewport::WidthLayout(|node, viewport| {
                                    node.padding.bottom = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                        Val::Px(24.0)
                                    } else {
                                        Val::Px(16.0)
                                    };
                                    node.padding.left = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                        Val::Px(40.0)
                                    } else {
                                        Val::Px(12.0)
                                    };
                                    node.padding.right = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                        Val::Px(40.0)
                                    } else {
                                        Val::Px(12.0)
                                    };
                                }),
                            ),
                            children![
                                (EmptyMessage(false), catalog_empty(empty_title, empty_hint)),
                                (
                                    EmptyMessage(true),
                                    Node {
                                        display: Display::None,
                                        ..default()
                                    },
                                    Text::new(i18n.t("search-no-results")),
                                    ui_widget::ui_text_font(14.0),
                                    ThemeTextColor(tokens::TEXT_MUTED)
                                )
                            ],
                        ));
                    }
                    {
                        let item_height = CATALOG_MUSIC_ITEM_HEIGHT;
                        let gap = CATALOG_MUSIC_ITEM_GAP;
                        let inner_content = (
                            Name::new("songs_list_inner"),
                            crate::ui::widget::pooled_music_list::PooledMusicListContent {
                                catalog: Some(crate::ui::widget::pooled_music_list::CatalogMusicList {
                                    hide_album: false,
                                }),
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
                            Name::new("songs_list"),
                            catalog_refresh::catalog_scroll(container_id),
                            ui_widget::SmoothScroll,
                            PooledListBundle::new(total_count, item_height, gap),
                            super::music::catalog_scroll_style(),
                            Children::spawn(Spawn(inner_content)),
                        );

                        builder.spawn((
                            CatalogResults,
                            ui_widget::scroll_viewport_frame(),
                            Children::spawn(SpawnWith(move |viewport: &mut ChildSpawner| {
                                let list_entity = viewport.spawn(list).id();
                                viewport.spawn(ui_widget::scrollbar(list_entity));
                            })),
                        ));
                    }
                });
        });

        let mut container = world.entity_mut(container_id);
        container.despawn_children().insert((filter, Children::spawn(content)));
        catalog_refresh::show_empty_state(world, container_id, empty_state);
        info!("Songs UI updated with pooled list ({} items)", total_count);
    });

    Ok(cq)
}

pub(crate) fn on_songs_sort_selected(
    ev: On<SortSelected>,
    mut commands: Commands,
    sort_query: Query<(Entity, &SongsCurrentSort)>,
    navigation: Res<PageNavigationState>,
    i18n: Res<crate::i18n::I18n>,
) {
    if ev.event().page_tag != PAGE_TAG {
        return;
    }
    let index = ev.event().index;
    let Some((field, order, _)) = SONG_SORT_OPTIONS.get(index) else {
        return;
    };
    let Some(page) = navigation.current().and_then(|page| page.instance()) else {
        return;
    };
    let Ok((entity, _)) = sort_query.get(page) else {
        return;
    };
    let field = *field;
    let order = *order;
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        request_songs_window(world, entity, i18n, field, order, SongsWindow::default(), true)
    });
}

#[derive(Component)]
struct SongsStatistics(usize);

fn refresh_songs(ev: On<RefreshCatalogView>, mut commands: Commands, i18n: Res<crate::i18n::I18n>) {
    let entity = ev.entity;
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| request_songs(world, entity, i18n));
}

fn request_songs(world: &mut World, entity: Entity, i18n: crate::i18n::I18n) {
    let Some(sort) = world.get::<SongsCurrentSort>(entity) else {
        return;
    };
    let (field, order) = (sort.sort_field, sort.sort_order);
    let window = SongsWindow::default();
    request_songs_window(world, entity, i18n, field, order, window, false);
}

fn request_songs_window(
    world: &mut World,
    entity: Entity,
    i18n: crate::i18n::I18n,
    field: SortField,
    order: SortOrder,
    window: SongsWindow,
    reset_scroll: bool,
) {
    let Some(mut state) = world.get_mut::<SongFilter>(entity) else {
        return;
    };
    state.request = Arc::new(());
    let current = Arc::downgrade(&state.request);
    let filter = state.keyword.clone();
    let initial = !catalog_refresh::has_results(world, entity);
    let load_count = if window.cursor.is_none() && !reset_scroll && !initial {
        world
            .get::<MusicListDataSource>(entity)
            .map_or(200, |source| source.len().max(200))
    } else {
        200
    };
    let Some(token) = catalog_refresh::begin(world, entity) else {
        return;
    };

    let view = world
        .get::<crate::ui::catalog_source::MusicView>(entity)
        .copied()
        .unwrap_or_default();
    world.entity_mut(entity).insert(SongsRequestTarget {
        field,
        order,
        window: window.clone(),
        reset_scroll,
    });
    world.commands().trigger(catalog_refresh::spawn(token, move |ivk| {
        build_songs(
            ivk,
            token,
            initial,
            i18n,
            field,
            order,
            window,
            reset_scroll,
            load_count,
            view,
            filter,
            current,
        )
    }));
}

fn apply_songs(
    world: &mut World,
    entity: Entity,
    metas: Vec<lianyin_share::structs::music::MusicMeta>,
    scope_total: usize,
    fully_loaded: bool,
) {
    let count = metas.len();
    let mut source = MusicListDataSource::from_metas(metas);
    source.layout_loaded_only = true;
    source.total_count = scope_total;
    source.fully_loaded = fully_loaded;
    let descendants = catalog_refresh::descendants(world, entity);
    let Some(list) = descendants
        .iter()
        .copied()
        .find(|&child| world.get::<ui_widget::PooledList>(child).is_some())
    else {
        return;
    };
    crate::ui::widget::pooled_music_list::replace_music_list_source(world, list, source);
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let filtered = world
        .get::<SongsCurrentSort>(entity)
        .is_some_and(|sort| !sort.filter.is_empty());
    if let Some(&field) = world.get::<TrackFilter>(entity) {
        if count == 0 && !filtered && world.get::<Node>(field.row).is_some_and(|n| n.display == Display::None) {
            world.entity_mut(field.opener).insert(bevy::ui::InteractionDisabled);
        } else {
            world.entity_mut(field.opener).remove::<bevy::ui::InteractionDisabled>();
        }
    }
    for child in descendants {
        if world.get::<ColumnHeader>(child).is_some()
            && let Some(mut node) = world.get_mut::<Node>(child)
        {
            node.display = if count == 0 { Display::None } else { Display::Flex };
        }
        if let Some(message) = world.get::<EmptyMessage>(child) {
            let visible = message.0 == filtered;
            if let Some(mut node) = world.get_mut::<Node>(child) {
                node.display = if visible { Display::Flex } else { Display::None };
            }
        }
        if world
            .get::<SongsStatistics>(child)
            .is_some_and(|stats| stats.0 != scope_total)
        {
            world.entity_mut(child).insert((
                SongsStatistics(scope_total),
                Text::new(super::music::track_count(&i18n, scope_total as u64)),
            ));
        }
    }
    catalog_refresh::show_empty_state(world, entity, count == 0);
}

#[derive(Component, Clone, Default)]
struct SongsWindow {
    cursor: Option<lianyin_share::structs::query::MusicCursor>,
    next_cursor: Option<lianyin_share::structs::query::MusicCursor>,
}

fn append_catalog(ev: On<catalog_refresh::AppendCatalog>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if world.get::<SongsRequestTarget>(entity).is_some() {
            return;
        }
        let Some(mut window) = world.get::<SongsWindow>(entity).cloned() else {
            return;
        };
        let Some(cursor) = window.next_cursor.take() else {
            return;
        };
        window.cursor = Some(cursor);
        let Some(sort) = world.get::<SongsCurrentSort>(entity) else {
            return;
        };
        let (field, order) = (sort.sort_field, sort.sort_order);
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        request_songs_window(world, entity, i18n, field, order, window, false);
    });
}

#[derive(Component, Clone)]
struct SongsRequestTarget {
    field: SortField,
    order: SortOrder,
    window: SongsWindow,
    reset_scroll: bool,
}

fn retry_window(ev: On<catalog_refresh::RetryCatalogWindow>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        let Some(target) = world.get::<SongsRequestTarget>(entity).cloned() else {
            return;
        };
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        request_songs_window(
            world,
            entity,
            i18n,
            target.field,
            target.order,
            target.window,
            target.reset_scroll,
        );
    });
}

#[derive(Component, Default)]
struct SongFilter {
    keyword: String,
    request: Arc<()>,
}

#[derive(Component)]
struct FilterInput {
    owner: Entity,
    clear: Entity,
}

#[derive(Component)]
struct ColumnHeader;

fn catalog_play_button(title: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let (button, hover, tab, mut classes, access) = ds::icon_button_root(title.clone(), ButtonKind::Primary);
    classes.add("catalog-play");
    (
        button,
        hover,
        tab,
        classes,
        access,
        children![ds::button_icon(icon), ds::button_label(title)],
    )
}

fn mount_filter(
    world: &mut World,
    owner: Entity,
    i18n: &crate::i18n::I18n,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    empty: bool,
) -> TrackFilter {
    let mut trigger = world.spawn((
        Name::new("songs_filter_toggle"),
        ds::icon_button_root(i18n.t("songs-filter"), ButtonKind::Ghost),
        Node::default(),
        children![ds::button_icon(icons.search())],
        bevy::ui_widgets::observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.queue(move |world: &mut World| {
                if let Some(field) = world.get::<TrackFilter>(owner).copied() {
                    field.toggle(world);
                }
            });
        }),
    ));
    if empty {
        trigger.insert(bevy::ui::InteractionDisabled);
    }
    let opener = trigger.id();
    let (mut node, layout) = super::music::catalog_tab_row();
    node.display = Display::None;
    node.align_items = AlignItems::Center;
    let row = world
        .spawn((
            Name::new("songs_filter"),
            node,
            layout,
            ClassList::new("catalog-filter"),
        ))
        .id();
    let clear = world
        .spawn((
            ds::icon_button_root(i18n.t("playlist-search-clear"), ButtonKind::Ghost),
            ZIndex(1),
            Node {
                display: Display::None,
                position_type: PositionType::Absolute,
                right: Val::ZERO,
                ..default()
            },
            children![ds::button_icon(icons.x())],
            bevy::ui_widgets::observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| {
                    if let Some(field) = world.get::<TrackFilter>(owner).copied() {
                        field.clear(world);
                    }
                });
            }),
        ))
        .id();
    let editor = world
        .spawn((
            FilterInput { owner, clear },
            ds::search_field(
                ui_widget::TextInputProps {
                    placeholder: i18n.t("home-search-placeholder"),
                    ..crate::ui::widget::user_text_input::search()
                },
                icons.search(),
            ),
        ))
        .id();
    world.entity_mut(row).add_child(clear);
    TrackFilter::attach(world, row, editor, opener)
}

fn sync_filter_back(
    pages: Query<(Entity, &TrackFilter), With<SongFilter>>,
    nav: Option<Res<PageNavigationState>>,
    rows: Query<(&Node, Has<ds::ForeignOverlay>)>,
    mut commands: Commands,
) {
    let active = nav
        .as_deref()
        .and_then(PageNavigationState::current)
        .and_then(|page| page.instance());
    for (owner, field) in &pages {
        field.sync_back(&mut commands, &rows, active == Some(owner));
    }
}

#[derive(Component)]
struct EmptyMessage(bool);

pub(super) fn install_controls(app: &mut App) {
    app.add_systems(
        Update,
        (
            watch_filter,
            update_column_labels,
            sync_filter_back.after(PageNavigationSet::Published),
        ),
    )
    .add_observer(sort_column);
}

fn watch_filter(
    inputs: Query<(&FilterInput, &ui_widget::TextInputValue), Changed<ui_widget::TextInputValue>>,
    mut nodes: Query<&mut Node>,
    mut commands: Commands,
) {
    for (input, value) in &inputs {
        if let Ok(mut clear) = nodes.get_mut(input.clear) {
            let display = if value.0.is_empty() {
                Display::None
            } else {
                Display::Flex
            };
            if clear.display != display {
                clear.display = display;
            }
        }
        let entity = input.owner;
        let keyword = value.0.trim().to_lowercase();
        commands.queue(move |world: &mut World| {
            let Some(mut filter) = world.get_mut::<SongFilter>(entity) else {
                return;
            };
            if keyword == filter.keyword {
                return;
            }
            filter.keyword = keyword;
            let Some(sort) = world.get::<SongsCurrentSort>(entity) else {
                return;
            };
            let (field, order) = world
                .get::<SongsRequestTarget>(entity)
                .map_or((sort.sort_field, sort.sort_order), |target| {
                    (target.field, target.order)
                });
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            request_songs_window(world, entity, i18n, field, order, SongsWindow::default(), true);
        });
    }
}

fn sort_column(
    ev: On<TapActivate>,
    columns: Query<&crate::ui::widget::pooled_music_list::TrackColumn>,
    pages: Query<&SongsCurrentSort>,
    nav: Res<PageNavigationState>,
    mut commands: Commands,
) {
    let Ok(column) = columns.get(ev.entity) else { return };
    let Some(sort) = nav
        .current()
        .and_then(|frame| frame.instance())
        .and_then(|root| pages.get(root).ok())
    else {
        return;
    };
    let order = if sort.sort_field == column.0 && sort.sort_order == SortOrder::Asc {
        SortOrder::Desc
    } else {
        SortOrder::Asc
    };
    if let Some(index) = SONG_SORT_OPTIONS
        .iter()
        .position(|(field, direction, _)| *field == column.0 && *direction == order)
    {
        commands.trigger(SortSelected {
            page_tag: PAGE_TAG,
            index,
        });
    }
}

fn update_column_labels(
    sorts: Query<(Entity, &SongsCurrentSort), Changed<SongsCurrentSort>>,
    columns: Query<(Entity, &crate::ui::widget::pooled_music_list::TrackColumn, &Children)>,
    parents: Query<&ChildOf>,
    mut labels: Query<&mut Text>,
) {
    for (owner, sort) in &sorts {
        for (entity, column, children) in &columns {
            if !parents
                .iter_ancestors::<ChildOf>(entity)
                .any(|ancestor| ancestor == owner)
            {
                continue;
            }
            let suffix = if column.0 != sort.sort_field {
                ""
            } else if sort.sort_order == SortOrder::Asc {
                " ↑"
            } else {
                " ↓"
            };
            for child in children.iter() {
                if let Ok(mut label) = labels.get_mut(child) {
                    let title = label.0.trim_end_matches(" ↑").trim_end_matches(" ↓");
                    let value = format!("{title}{suffix}");
                    label.set_if_neq(Text::new(value));
                    break;
                }
            }
        }
    }
}
