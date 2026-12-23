//! 音乐库详情页面
//!
//! 参照原型 `LibraryDetailPage.tsx` 实现。
//!
//! 布局树:
//! ```text
//! LibraryDetailPage (flex-col gap-4 size-full)
//! ├── HeaderToolbar (back + actions)
//! ├── FolderGrid (grid — 子文件夹卡片)
//! └── MusicList (pooled_list — 当前目录音乐)
//! ```

use crate::router_setup::*;
use anyhow::Result;
use bevy::ecs::relationship::RelatedSpawner;
use bevy::ecs::world::CommandQueue;
use bevy::prelude::*;
use lianyin_share::structs::emit::{RemoteLibraryReadProgressMsg, RemoteLibraryReadStage};
use lianyin_share::structs::invoke::{InvokeSenderTrait, RemoteLibraryReadScope};
use lianyin_share::structs::library::LibraryScanScope;
use lianyin_share::structs::music_list::{SortField, SortOrder};
use ui_widget::design_system as ds;

use crate::invoke_sender::InvokeSender;
use crate::plugin::back_navigation::{BackOutcome, BackTarget, BackTargetFamily, BackTargetKind};
use crate::plugin::svg_icon::ResSvgIcons;
use crate::router_setup::{R_LIBRARY_DETAIL, ResLibraryDetailContext};
use crate::ui::catalog_refresh::{self, CatalogQueryState, CatalogQueryToken, RefreshCatalogView};
use crate::ui::widget::pooled_card_grid::replace_card_items;
use crate::ui::widget::pooled_music_list::{CATALOG_MUSIC_ITEM_GAP, CATALOG_MUSIC_ITEM_HEIGHT, MusicListDataSource};
use crate::ui::widget::sort_dialog::SortSelected;
use ui_widget::{ThemeTextColor, tokens};

#[path = "library_detail/loader.rs"]
mod loader;
#[path = "library_detail/pending_play.rs"]
pub(crate) mod pending_play;
#[path = "library_detail/read_session.rs"]
mod read_session;
#[path = "library_detail/sections.rs"]
mod sections;

use loader::load_library_detail_data;
use read_session::{
    LibraryDetailActiveRemoteReadScope, RemoteLibraryReadProgressState, active_scope_matches_container,
    build_remote_read_scope, progress_matches_active_scope, remote_read_progress_text,
    trigger_remote_read_invalidation,
};
use sections::{
    LibraryDetailBackTarget, LibraryDetailLoadingStatusText, LibraryDetailPart, build_library_detail_sort_options,
    empty_state_section, folder_card_items, folder_section, header_section, loading_section,
    music_section as build_music_section,
};
use uuid::Uuid;

const PAGE_TAG: &str = "library_detail";

/// 复用歌曲排序选项（与 songs 页一致）
const LIBRARY_DETAIL_SORT_OPTIONS: &[(SortField, SortOrder, &str)] = &[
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
    (SortField::FileModified, SortOrder::Asc, "sort-file-modified-asc"),
    (SortField::FileModified, SortOrder::Desc, "sort-file-modified-desc"),
];

#[derive(Component)]
pub(crate) struct LibraryDetailCurrentSort {
    pub(crate) sort_field: SortField,
    pub(crate) sort_order: SortOrder,
}

fn library_detail_music_data_source(
    music_metas: Vec<lianyin_share::structs::music::MusicMeta>,
    total_count: usize,
    fully_loaded: bool,
    endpoint_id: Option<&str>,
    library_id: &str,
) -> MusicListDataSource {
    let mut data_source = MusicListDataSource::from_search_metas(music_metas, endpoint_id.map(str::to_string));
    data_source.layout_loaded_only = endpoint_id.is_none();
    data_source.total_count = total_count;
    data_source.fully_loaded = fully_loaded;
    if let Some(endpoint_id) = endpoint_id {
        data_source.remote_context = Some(crate::ui::widget::pooled_music_list::RemoteContext {
            endpoint_id: endpoint_id.to_string(),
            library_id: library_id.to_string(),
        });
    }
    data_source
}

#[derive(Component, Clone)]
pub(crate) struct LibraryDetailBackState {
    target: LibraryDetailBackTarget,
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
#[component(on_remove = on_library_detail_leave)]
pub(crate) struct LibraryDetailPageInstanceId(pub String);

pub(crate) fn resolve_remote_library_all_subtree_back(
    world: &mut World,
    current_route: Option<&str>,
    current_frame: Option<Entity>,
) -> Option<BackTarget> {
    if current_route != Some(R_LIBRARY_DETAIL) {
        return None;
    }
    let page_entity = current_frame?;
    let page_id = world.get::<LibraryDetailPageInstanceId>(page_entity)?;
    let pending = world.get_resource::<pending_play::RemoteLibraryAllSubtreePending>()?;
    if !pending.is_active_for_page(&page_id.0) {
        return None;
    }
    Some(BackTarget {
        kind: BackTargetKind::Blocker,
        family: BackTargetFamily::RemoteLibraryAllSubtree,
    })
}

pub(crate) fn resolve_library_detail_back(
    world: &mut World,
    current_route: Option<&str>,
    current_frame: Option<Entity>,
) -> Option<BackTarget> {
    if current_route != Some(R_LIBRARY_DETAIL) {
        return None;
    }
    let page_entity = current_frame?;
    world.get::<LibraryDetailBackState>(page_entity)?;
    Some(BackTarget {
        kind: BackTargetKind::PagePrivate,
        family: BackTargetFamily::LibraryDetailPage,
    })
}

pub(crate) fn execute_library_detail_back(world: &mut World) -> BackOutcome {
    let Some(router) = world.get_resource::<PageNavigationState>() else {
        return BackOutcome::StaleIgnored;
    };
    let snapshot = router.stack_snapshot();
    if snapshot.current_route_id.as_deref() != Some(R_LIBRARY_DETAIL) {
        return BackOutcome::StaleIgnored;
    }
    let Some(page_entity) = snapshot.current_frame_entity else {
        return BackOutcome::StaleIgnored;
    };
    let Some(back_state) = world.get::<LibraryDetailBackState>(page_entity).cloned() else {
        return BackOutcome::StaleIgnored;
    };

    world.resource_scope(|world, mut ctx: Mut<ResLibraryDetailContext>| {
        with_page_navigation(world, |router| {
            sections::execute_library_detail_back(&back_state.target, ctx.as_mut(), router)
        });
    });
    BackOutcome::PagePrivateBack
}

pub fn build(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    // 读取桥接资源中的上下文；缺失时渲染错误占位并返回。
    let ctx = world.resource::<ResLibraryDetailContext>().clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let page_instance_id = Uuid::now_v7().to_string();
    let endpoint_id = ctx.endpoint_id.clone();
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("library_detail_page"),
            super::music::catalog_workspace(),
            LibraryDetailPageInstanceId(page_instance_id.clone()),
            LibraryDetailBackState {
                target: LibraryDetailBackTarget::HistoryOrLibrary,
            },
            LibraryDetailCurrentSort {
                sort_field: SortField::Title,
                sort_order: SortOrder::Asc,
            },
            LibraryDetailWindow::default(),
            catalog_refresh::CatalogBrowserRecovery,
            LibraryDetailActiveRemoteReadScope::default(),
            RemoteLibraryReadProgressState::default(),
            if endpoint_id.is_some() {
                CatalogQueryState::explicit_only()
            } else {
                CatalogQueryState::default()
            },
        ))
        .id();

    let Some(lib_meta) = ctx.meta else {
        warn!("library_detail: ResLibraryDetailContext 缺少 meta");
        world.entity_mut(container_id).insert(Children::spawn(Spawn((
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            children![(
                Text::new(i18n.t("library-detail-no-context")),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            )],
        ))));
        return container_id;
    };
    world
        .entity_mut(container_id)
        .insert(LibraryDetailQuery {
            lib_id: lib_meta.id,
            path: lib_meta.path,
            endpoint_id,
        })
        .observe(refresh_library_detail)
        .observe(retry_window)
        .observe(append_catalog);
    request_library_detail(world, container_id);
    container_id
}

#[derive(Component, Clone)]
pub(crate) struct LibraryDetailQuery {
    lib_id: String,
    path: String,
    endpoint_id: Option<String>,
}

impl LibraryDetailQuery {
    pub(crate) fn affected_by_scan(&self, scope: &LibraryScanScope) -> bool {
        self.endpoint_id.is_none() && scope.affects(&self.path)
    }
}

/// Retained local pages retain invalidations; their old requests cannot restore a hidden scope.
pub(crate) fn on_catalog_scope_changed(
    event: On<crate::ui::ui_event::CatalogScopeChanged>,
    router: Option<Res<PageNavigationState>>,
    mut pages: Query<(Entity, &LibraryDetailQuery, &mut CatalogQueryState)>,
    mut commands: Commands,
) {
    let active = router.as_deref().and_then(|router| router.current()?.instance());
    for (entity, query, mut state) in &mut pages {
        let invalidates = if let Some(scope) = &event.0.scan_scope {
            if !query.affected_by_scan(scope) {
                continue;
            }
            if !scope.invalidates(&query.path) {
                state.request_refresh();
                continue;
            }
            true
        } else {
            query.endpoint_id.is_none() && event.0.library_id.as_ref().is_none_or(|id| id == &query.lib_id)
        };
        if invalidates {
            state.invalidate_scope();
            if active == Some(entity) {
                commands.trigger(RefreshCatalogView { entity });
            }
        }
    }
}

fn refresh_library_detail(ev: On<RefreshCatalogView>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| request_library_detail(world, entity));
}

fn request_library_detail(world: &mut World, entity: Entity) {
    let Some(sort) = world.get::<LibraryDetailCurrentSort>(entity) else {
        return;
    };
    let (field, order) = (sort.sort_field, sort.sort_order);
    let window = LibraryDetailWindow::default();
    request_library_window(world, entity, field, order, window, false);
}

fn request_library_window(
    world: &mut World,
    entity: Entity,
    field: SortField,
    order: SortOrder,
    window: LibraryDetailWindow,
    reset_scroll: bool,
) {
    let Some(query) = world.get::<LibraryDetailQuery>(entity).cloned() else {
        return;
    };
    let Some(page) = world.get::<LibraryDetailPageInstanceId>(entity) else {
        return;
    };
    let page_id = page.0.clone();
    let old_scope = world
        .get::<LibraryDetailActiveRemoteReadScope>(entity)
        .and_then(|scope| scope.0.clone());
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

    world.entity_mut(entity).insert(LibraryDetailRequestTarget {
        field,
        order,
        window: window.clone(),
        reset_scroll,
    });
    let remote_scope = query.endpoint_id.as_ref().map(|endpoint| {
        build_remote_read_scope(
            page_id,
            token.revision(),
            endpoint.clone(),
            query.lib_id.clone(),
            field,
            order,
        )
    });
    let progress = remote_scope
        .clone()
        .map(RemoteLibraryReadProgressState::started)
        .unwrap_or_default();
    world.entity_mut(entity).insert((
        LibraryDetailActiveRemoteReadScope(remote_scope.clone()),
        progress.clone(),
    ));
    if let Some(scope) = old_scope {
        trigger_remote_read_invalidation(&mut world.commands(), scope);
    }
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    if initial {
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let text = if remote_scope.is_some() {
            remote_read_progress_text(&i18n, &progress)
        } else {
            i18n.t("loading")
        };
        world
            .entity_mut(entity)
            .despawn_children()
            .insert(Children::spawn(Spawn(loading_section(text, icons, entity))));
    }
    world
        .commands()
        .trigger(catalog_refresh::spawn(token, async move |ivk| {
            builder(
                ivk,
                query.lib_id,
                token,
                initial,
                query.endpoint_id,
                remote_scope.clone(),
                i18n.clone(),
                field,
                order,
                window,
                reset_scroll,
                load_count,
            )
            .await
        }));
}

async fn builder(
    ivk: InvokeSender,
    lib_id: String,
    token: CatalogQueryToken,
    initial: bool,
    endpoint_id: Option<String>,
    remote_scope: Option<RemoteLibraryReadScope>,
    i18n: crate::i18n::I18n,
    sort_by: SortField,
    sort_order: SortOrder,
    mut window: LibraryDetailWindow,
    reset_scroll: bool,
    load_count: usize,
) -> Result<CommandQueue> {
    let mut cq = CommandQueue::default();
    let container_id = token.entity();
    info!("current library: {}, endpoint: {:?}", lib_id, endpoint_id);

    let start_time = std::time::Instant::now();

    let mut loaded = load_library_detail_data(
        &ivk,
        &lib_id,
        endpoint_id.as_deref(),
        remote_scope.as_ref(),
        sort_by,
        sort_order,
        window.cursor.clone(),
    )
    .await?;
    anyhow::ensure!(
        loaded.next_cursor.is_none() || (!loaded.music_metas.is_empty() && loaded.next_cursor != window.cursor),
        "catalog batch made no progress"
    );
    while endpoint_id.is_none()
        && window.cursor.is_none()
        && loaded.next_cursor.is_some()
        && loaded.music_metas.len() < load_count
    {
        let cursor = loaded.next_cursor.clone();
        let next = ivk
            .get_library_musics(
                lianyin_share::structs::query::GetLibraryMusicsQuery {
                    personal: false,
                    library_id: lib_id.clone(),
                    cursor: cursor.clone(),
                    limit: (load_count - loaded.music_metas.len()).min(200) as u32,
                    sort_by,
                    sort_order,
                    has_file: false,
                    include_total: true,
                }
                .into(),
            )
            .await?;
        anyhow::ensure!(
            !next.has_more || (!next.items.is_empty() && next.next_cursor != cursor),
            "catalog batch made no progress"
        );
        loaded.next_cursor = next.next_cursor.filter(|_| next.has_more);
        loaded.fully_loaded = !next.has_more;
        loaded.total_count = next.total as usize;
        loaded.music_metas.extend(next.items);
    }
    let current_lib_opt = loaded.current_lib_opt;
    let back_parent_meta_opt = loaded.back_parent_meta_opt;
    let children_libs = loaded.children_libs;
    let music_metas = loaded.music_metas;
    let total_count = loaded.total_count;
    let fully_loaded = if endpoint_id.is_none() {
        loaded.next_cursor.is_none()
    } else {
        loaded.fully_loaded
    };
    window.next_cursor = loaded.next_cursor;

    if let Some(current_lib) = current_lib_opt {
        let music_count = music_metas.len();
        let libs = children_libs;

        let fetch_elapsed = start_time.elapsed();
        info!(
            "[PERF] library_detail: fetched {} libs + {} musics in {:?}",
            libs.len(),
            music_count,
            fetch_elapsed
        );

        let remote_scope = remote_scope.clone();
        cq.push(move |world: &mut World| {
            if !token.is_current(world) || !active_scope_matches_container(world, container_id, remote_scope.as_ref()) {
                info!("library_detail: stale remote result ignored before UI apply");
                return;
            }
            let mut music_metas = music_metas;
            if endpoint_id.is_none() && window.cursor.is_some() {
                let mut previous: Vec<_> = std::mem::take(&mut world.get_mut::<MusicListDataSource>(container_id).expect("mounted catalog owns source").items).into_iter().map(|item| item.music).collect();
                previous.append(&mut music_metas);
                music_metas = previous;
            }
            if endpoint_id.is_none() {
                world.entity_mut(container_id).insert(catalog_refresh::CatalogBrowse { loaded: music_metas.len(), has_more: window.next_cursor.is_some() });
            }
            world.entity_mut(container_id).remove::<LibraryDetailRequestTarget>();
            world.entity_mut(container_id).insert((LibraryDetailCurrentSort { sort_field: sort_by, sort_order }, window));
            if reset_scroll { catalog_refresh::reset_scroll(world, container_id); }

            let res_icons = world.resource::<ResSvgIcons>();
            let icons_arc = res_icons.icons.clone();

            let lib_count = libs.len();
            let data_source = library_detail_music_data_source(
                music_metas, total_count, fully_loaded, endpoint_id.as_deref(), &lib_id,
            );
            let effective_count = data_source.effective_count();
            let empty = lib_count == 0 && effective_count == 0;
            if !initial {
                let children = catalog_refresh::descendants(world, container_id);
                let find = |part| children.iter().copied().find(|entity| world.get::<LibraryDetailPart>(*entity) == Some(&part));
                let (Some(panel), Some(grid), Some(music)) = (
                    find(LibraryDetailPart::FolderPanel),
                    find(LibraryDetailPart::FolderGrid), find(LibraryDetailPart::Music),
                ) else { return; };
                let Some(list) = children.into_iter().find(|entity| world.get::<ui_widget::PooledList>(*entity).is_some()) else { return; };
                crate::ui::widget::pooled_music_list::replace_music_list_source(world, list, data_source);
                let folders = folder_card_items(&i18n, libs, endpoint_id.as_deref());
                let previous = world.get::<crate::ui::widget::pooled_card_grid::LocalCardItems>(grid);
                let same_folders = previous.is_some_and(|old| old.0.len() == folders.len() && old.0.iter().zip(&folders).all(|(old, new)| {
                    matches!((old, new), (crate::ui::widget::pooled_card_grid::CardItem::LibraryFolder(a), crate::ui::widget::pooled_card_grid::CardItem::LibraryFolder(b)) if a == b)
                }));
                if !same_folders { replace_card_items(world, grid, folders); }
                for (entity, show) in [(panel, lib_count > 0), (music, effective_count > 0)] {
                    let display = if show { Display::Flex } else { Display::None };
                    if let Some(mut node) = world.get_mut::<Node>(entity) && node.display != display {
                        node.display = display;
                    }
                }
                super::music::update_category_count(world, container_id, current_lib.stats.music_count as usize, "music-index-track-count");
                catalog_refresh::show_empty_state(world, container_id, empty);
                return;
            }
            let back_target = match back_parent_meta_opt.clone() {
                Some(parent_meta) => LibraryDetailBackTarget::Parent {
                    meta: parent_meta,
                    endpoint_id: endpoint_id.clone(),
                },
                None if current_lib.parent_id.is_some() => LibraryDetailBackTarget::HistoryOrLibrary,
                None => LibraryDetailBackTarget::LibraryList,
            };
            let header = header_section(
                i18n.clone(),
                current_lib.clone(),
                endpoint_id.clone(),
                icons_arc.clone(),
                container_id,
                back_target.clone(),
            );
            let folder_libs = libs;
            let folder_endpoint = endpoint_id.clone();
            let folder_icons = icons_arc.clone();
            let folder_i18n = i18n.clone();

            // ── 音乐列表（使用池化列表，仅音乐项） ──
            let music_section_data = {
                let item_height = CATALOG_MUSIC_ITEM_HEIGHT;
                let gap = CATALOG_MUSIC_ITEM_GAP;

        world.entity_mut(container_id).insert(data_source);

                let inner_content = (
                    Name::new("library_detail_list_inner"),
                    crate::ui::widget::pooled_music_list::PooledMusicListContent {
                            catalog: Some(crate::ui::widget::pooled_music_list::CatalogMusicList { hide_album: false }),
                            ..default()
                        },
                    Node {
                        position_type: PositionType::Relative,
                        width: Val::Percent(100.0),

                        flex_shrink: 0.0,
                        ..default()
                    },

                );

                (
                    effective_count,
                    item_height,
                    gap,
                    inner_content,
                    lib_id.clone(),
                    current_lib.meta.name.clone(),
                    endpoint_id.clone(),
                )
            };

            let empty_state = empty_state_section(i18n.clone(), icons_arc.clone());

            let content_spawner = SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
                parent.spawn(header);
                parent.spawn((
                    Node {
                        position_type: PositionType::Relative,
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: Val::Percent(0.0),
                        min_height: Val::Px(0.0),
                        ..default()
                    },
                    Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
                let mut scroll_content = parent.spawn((
                    Name::new("library_detail_content"),
                catalog_refresh::catalog_scroll(container_id),
                    super::music::catalog_scroll_style(),
                    ui_widget::SmoothScroll,
                    ScrollPosition(Vec2::ZERO),
                ));
                let scroll_entity = scroll_content.id();
                scroll_content.with_children(|builder| {
                        builder.spawn(folder_section(
                            folder_i18n,
                            folder_libs,
                            folder_endpoint,
                            folder_icons,
                            scroll_entity,
                        ));
                        let (
                            effective_count,
                            item_height,
                            gap,
                            inner_content,
                            lib_id_c,
                            lib_name_c,
                            endpoint_id_c,
                        ) = music_section_data;
                        {
                            builder.spawn(build_music_section(
                                effective_count,
                                item_height,
                                gap,
                                inner_content,
                                lib_id_c,
                                lib_name_c,
                                endpoint_id_c,
                                i18n.clone(),
                                icons_arc.clone(),
                                scroll_entity,
                            ));
                        }
                        builder.spawn(empty_state);
                    });
                parent.spawn(ui_widget::scrollbar(scroll_entity));
                    })),
                ));
            });

            let mut container = world.entity_mut(container_id);
            container.despawn_children();
            container.insert((
                LibraryDetailBackState {
                    target: back_target.clone(),
                },
                Children::spawn(content_spawner),
            ));
            catalog_refresh::show_empty_state(world, container_id, empty);
            debug!("Library detail UI updated");
        });

        return Ok(cq);
    }

    let remote_scope = remote_scope.clone();
    cq.push(move |world: &mut World| {
        if !token.is_current(world) || !active_scope_matches_container(world, container_id, remote_scope.as_ref()) {
            info!("library_detail: stale missing-context fallback ignored");
            return;
        }
        let mut container = world.entity_mut(container_id);
        container.remove::<(
            MusicListDataSource,
            catalog_refresh::CatalogBrowse,
            LibraryDetailWindow,
            LibraryDetailRequestTarget,
        )>();
        container.despawn_children();
        container.insert(Children::spawn(Spawn((
            Name::new("library_detail_missing_context"),
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                row_gap: Val::Px(16.0),
                column_gap: Val::Px(16.0),
                padding: UiRect::axes(Val::Px(20.0), Val::Px(64.0)),
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            children![
                (
                    Text::new(i18n.t("library-detail-unavailable")),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                ),
                (
                    Name::new("library_detail_missing_back"),
                    (
                        ds::labelled_button(i18n.t("library-detail-back"), ds::ButtonKind::Secondary, None),
                        bevy::ui_widgets::observe(|_: On<ui_widget::TapActivate>, mut commands: Commands| {
                            commands.queue(|world: &mut World| {
                                execute_library_detail_back(world);
                            });
                        })
                    ),
                ),
            ],
        ))));
        warn!("library_detail: resolved no current library; replaced loading shell with fallback state");
    });

    Ok(cq)
}

pub(crate) fn on_library_detail_sort_selected(
    ev: On<SortSelected>,
    mut commands: Commands,
    pages: Query<(Entity, &LibraryDetailQuery)>,
) {
    if ev.page_tag != PAGE_TAG {
        return;
    }
    let Ok((entity, query)) = pages.single() else {
        return;
    };
    let options = build_library_detail_sort_options(query.endpoint_id.is_some());
    let Some(option) = options.get(ev.index) else {
        return;
    };
    let (field, order) = (option.field, option.order);
    commands.queue(move |world: &mut World| {
        request_library_window(world, entity, field, order, LibraryDetailWindow::default(), true)
    });
}

fn on_library_detail_leave(mut world: bevy::ecs::world::DeferredWorld, context: bevy::ecs::lifecycle::HookContext) {
    let entity = context.entity;
    if let Some(scope) = world
        .get::<LibraryDetailActiveRemoteReadScope>(entity)
        .and_then(|active| active.0.clone())
    {
        let mut commands = world.commands();
        trigger_remote_read_invalidation(&mut commands, scope);
    }

    let page_instance_id = world
        .get::<LibraryDetailPageInstanceId>(entity)
        .map(|page| page.0.clone());
    let pending_attempt = world
        .get_resource::<pending_play::RemoteLibraryAllSubtreePending>()
        .and_then(|pending| pending.active.clone());
    if let (Some(page_instance_id), Some(attempt)) = (page_instance_id, pending_attempt)
        && attempt.page_instance_id == page_instance_id
    {
        world
            .commands()
            .trigger(crate::ui::ui_event::RemoteLibraryAllSubtreeAttemptFinished {
                page_instance_id,
                pending_attempt_seq: attempt.pending_attempt_seq,
                outcome: crate::ui::ui_event::RemoteLibraryAllSubtreeAttemptOutcome::ContextInvalidated,
            });
    }
}

pub(crate) fn on_remote_library_read_progress(
    ev: On<crate::ui::ui_event::RemoteLibraryReadProgressEvent>,
    mut page_query: Query<(
        Entity,
        &LibraryDetailActiveRemoteReadScope,
        &mut RemoteLibraryReadProgressState,
    )>,
    mut text_query: Query<(&LibraryDetailLoadingStatusText, &mut Text)>,
    i18n: Res<crate::i18n::I18n>,
) {
    let msg: RemoteLibraryReadProgressMsg = ev.0.clone();

    for (page_entity, active_scope, mut state) in &mut page_query {
        let Some(scope) = active_scope.0.as_ref() else {
            continue;
        };
        if !progress_matches_active_scope(scope, &msg) {
            continue;
        }
        if msg.stage == RemoteLibraryReadStage::ContextInvalidated {
            continue;
        }

        state.apply_progress(msg.clone());
        let new_text = remote_read_progress_text(&i18n, &state);
        for (marker, mut text) in &mut text_query {
            if marker.page_entity == page_entity {
                **text = new_text.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widget::music_item_menu::music_item_menu_target;
    use lianyin_share::structs::{
        invoke::{Ivk, RemoteLibraryMusicsResult},
        library::{Library, LibraryMeta},
        music::{MusicId, MusicMeta},
    };
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn shared_catalog_exact_read_unavailable_children_finish_before_track_paging() {
        let (ivk_tx, mut requests) = mpsc::channel(3);
        let invocation = tokio::spawn(async move {
            loader::load_library_detail_data(
                &InvokeSender { ivk_tx },
                "remote-library",
                Some("peer"),
                None,
                SortField::Title,
                SortOrder::Asc,
                None,
            )
            .await
        });
        let mut library = Library::empty("remote-library".into());
        library.parent_id = Some("upper-library".into());
        library.stats.children_count = 1;
        let Ivk::GetRemoteLibrary(reply, _) = requests.recv().await.unwrap() else {
            panic!("expected the current library");
        };
        reply.send(Ok(vec![("peer".into(), vec![library])])).unwrap();
        let Ivk::GetRemoteLibrary(reply, child_query) = requests.recv().await.unwrap() else {
            panic!("expected the child scope before paging tracks");
        };
        assert!(
            matches!(child_query.parent_filter, lianyin_share::structs::invoke::ParentFilter::ChildOf(id) if id == "remote-library")
        );
        reply
            .send(Err(
                lianyin_share::structs::invoke::RemoteLibraryScopeError::Unavailable.into(),
            ))
            .unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), invocation)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(result.current_lib_opt.is_none());
        assert!(requests.recv().await.is_none());
    }

    #[tokio::test]
    async fn remote_library_loader_projection_disables_local_add_target() {
        let music_id = MusicId::from(uuid::Uuid::from_u128(9001));
        let library = Library {
            meta: LibraryMeta {
                id: "remote-library".to_string(),
                name: "Remote Library".to_string(),
                ..default()
            },
            ..default()
        };
        let scope = RemoteLibraryReadScope {
            page_instance_id: "page-a".to_string(),
            request_generation: 1,
            endpoint_id: "endpoint-a".to_string(),
            library_id: library.meta.id.clone(),
            sort: lianyin_share::structs::invoke::SourceSortDescriptor {
                field: SortField::Title,
                order: SortOrder::Asc,
            },
        };
        let (ivk_tx, mut ivk_rx) = mpsc::channel(3);
        let scope_for_task = scope.clone();
        let invocation = tokio::spawn(async move {
            loader::load_library_detail_data(
                &InvokeSender { ivk_tx },
                "remote-library",
                Some("endpoint-a"),
                Some(&scope_for_task),
                SortField::Title,
                SortOrder::Asc,
                None,
            )
            .await
        });

        for _ in 0..2 {
            match ivk_rx.recv().await.expect("remote loader invoke") {
                Ivk::GetRemoteLibrary(reply, params) if params.ids.is_some() => {
                    reply
                        .send(Ok(vec![("endpoint-a".to_string(), vec![library.clone()])]))
                        .expect("reply current library");
                }
                Ivk::GetRemoteLibraryMusics(reply, params) => {
                    assert_eq!(params.scope, scope);
                    reply
                        .send(Ok(RemoteLibraryMusicsResult {
                            items: vec![MusicMeta {
                                id: music_id.clone(),
                                title: "Remote Song".to_string(),
                                ..default()
                            }],
                            raw_total_count: 1,
                            display_total_count: 1,
                            fully_loaded: true,
                        }))
                        .expect("reply remote musics");
                }
                _ => panic!("unexpected remote loader invoke"),
            }
        }
        let loaded = invocation
            .await
            .expect("loader does not panic")
            .expect("loader succeeds");
        let source = library_detail_music_data_source(
            loaded.music_metas,
            loaded.total_count,
            loaded.fully_loaded,
            Some("endpoint-a"),
            "remote-library",
        );
        let item = source.items.first().expect("remote row is projected");
        assert!(item.unmaterialized_remote);
        assert_eq!(source.remote_context.as_ref().unwrap().endpoint_id, "endpoint-a");
        let target = music_item_menu_target(item.music.id.clone(), None, None, item.unmaterialized_remote);
        assert!(!target.can_add_to_musiclist);
    }
}

#[derive(Component, Clone, Default)]
struct LibraryDetailWindow {
    cursor: Option<lianyin_share::structs::query::MusicCursor>,
    next_cursor: Option<lianyin_share::structs::query::MusicCursor>,
}

fn append_catalog(ev: On<catalog_refresh::AppendCatalog>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        let Some(mut window) = world.get::<LibraryDetailWindow>(entity).cloned() else {
            return;
        };
        let Some(cursor) = window.next_cursor.take() else {
            return;
        };
        window.cursor = Some(cursor);
        let Some(sort) = world.get::<LibraryDetailCurrentSort>(entity) else {
            return;
        };
        let (field, order) = (sort.sort_field, sort.sort_order);
        request_library_window(world, entity, field, order, window, false);
    });
}

#[derive(Component, Clone)]
struct LibraryDetailRequestTarget {
    field: SortField,
    order: SortOrder,
    window: LibraryDetailWindow,
    reset_scroll: bool,
}

fn retry_window(ev: On<catalog_refresh::RetryCatalogWindow>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        let Some(target) = world.get::<LibraryDetailRequestTarget>(entity).cloned() else {
            return;
        };

        request_library_window(
            world,
            entity,
            target.field,
            target.order,
            target.window,
            target.reset_scroll,
        );
    });
}
