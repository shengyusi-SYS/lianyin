use crate::router_setup::*;
use bevy::prelude::*;
use lianyin_share::structs::invoke::remote_library_sort_is_supported;
use lianyin_share::structs::library::{Library, LibraryMeta};
use lianyin_share::structs::music_list::{SortField, SortOrder};

use super::{LIBRARY_DETAIL_SORT_OPTIONS, LibraryDetailCurrentSort, PAGE_TAG};
use super::{LibraryDetailPageInstanceId, pending_play::RemoteLibraryAllSubtreePending};
use crate::plugin::svg_icon::SvgIconsArc;
use crate::router_setup::{R_LIBRARY, R_LIBRARY_DETAIL, ResLibraryDetailContext};
use crate::ui::catalog_refresh::{CatalogCountText, CatalogEmptyState, CatalogResults};
use crate::ui::ui_component::UiPlayLibraryBtn;
use crate::ui::widget::pooled_card_grid::{
    CardItem, LibraryFolderCardItem, LocalCardItems, PooledCardGridBundle, PooledCardGridInner, RemoteCoverContext,
    card_grid_content_height, library_folder_layout,
};
use crate::ui::widget::sort_dialog::{OpenSortDialog, SortDialogOption};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{PooledListBundle, TapActivate, ThemeTextColor, tokens};

#[derive(Clone, Debug)]
pub(super) enum LibraryDetailBackTarget {
    LibraryList,
    Parent {
        meta: LibraryMeta,
        endpoint_id: Option<String>,
    },
    HistoryOrLibrary,
}

#[derive(Component)]
pub(crate) struct LibraryDetailLoadingStatusText {
    pub page_entity: Entity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LibraryDetailSortOptionMeta {
    pub field: SortField,
    pub order: SortOrder,
    pub label_key: &'static str,
}

pub(crate) fn build_library_detail_sort_options(is_remote: bool) -> Vec<LibraryDetailSortOptionMeta> {
    LIBRARY_DETAIL_SORT_OPTIONS
        .iter()
        .filter(|(field, _, _)| !is_remote || remote_library_sort_is_supported(*field))
        .map(|(field, order, label_key)| LibraryDetailSortOptionMeta {
            field: *field,
            order: *order,
            label_key,
        })
        .collect()
}

pub(crate) fn execute_library_detail_back(
    back_target: &LibraryDetailBackTarget,
    ctx: &mut ResLibraryDetailContext,
    router: &mut PageNavigator,
) {
    match back_target {
        LibraryDetailBackTarget::LibraryList => {
            ctx.meta = None;
            ctx.endpoint_id = None;
            let target = page_location(R_LIBRARY, PageArgs::new());
            let previous_matches = router
                .previous_location()
                .is_some_and(|previous| previous.path() == target.path());
            if previous_matches && router.back() {
                return;
            }
            if let Err(err) = router.replace(target) {
                error!(?err, "library detail back to list failed");
            }
        }
        LibraryDetailBackTarget::Parent { meta, endpoint_id } => {
            ctx.meta = Some(meta.clone());
            ctx.endpoint_id = endpoint_id.clone();
            let params = library_detail_args(meta, endpoint_id.as_deref());
            let target = page_location(R_LIBRARY_DETAIL, params);
            let previous_matches = router.previous_location().is_some_and(|previous| {
                let args = PageArgs::from_location(previous);
                previous.path() == target.path()
                    && args.raw("lib_id") == Some(meta.id.as_str())
                    && args.raw("endpoint_id") == endpoint_id.as_deref()
            });
            if previous_matches && router.back() {
                return;
            }
            if let Err(err) = router.replace(target) {
                error!(?err, "library detail back to parent failed");
            }
        }
        LibraryDetailBackTarget::HistoryOrLibrary => {
            if !router.back()
                && let Err(err) = router.replace(page_location(R_LIBRARY, PageArgs::new()))
            {
                error!(?err, "library detail fallback back failed");
            }
        }
    }
}

pub(super) fn header_section(
    i18n: crate::i18n::I18n,
    library: Library,
    endpoint_id: Option<String>,
    icons: SvgIconsArc,
    container_id: Entity,
    back_target: LibraryDetailBackTarget,
) -> impl Bundle {
    let is_remote_sort = endpoint_id.is_some();
    let title = crate::ui::display_name::library_display_name(&i18n, &library);
    (
        Name::new("library_detail_header"),
        ClassList::new("ordinary-library-detail-header"),
        super::super::music::catalog_header(),
        children![
            (
                Name::new("library_detail_back"),
                ds::icon_button_root(i18n.t("library-detail-back"), ButtonKind::Ghost),
                Node {
                    margin: UiRect::left(Val::Px(-8.0)),
                    ..default()
                },
                children![(
                    icons.chevron_left(),
                    Node {
                        width: Val::Px(20.0),
                        height: Val::Px(20.0),
                        ..default()
                    },
                    TextColor::default(),
                    Pickable::IGNORE
                )],
                bevy::ui_widgets::observe({
                    let back_target = back_target.clone();
                    move |_ev: On<TapActivate>,
                          mut ctx: ResMut<ResLibraryDetailContext>,
                          mut router: PageNavigator,
                          pending: Res<RemoteLibraryAllSubtreePending>,
                          page_ids: Query<&LibraryDetailPageInstanceId>| {
                        if let Ok(page_id) = page_ids.get(container_id)
                            && pending.is_active_for_page(&page_id.0)
                        {
                            info!(page_instance_id = %page_id.0, "remote allsubtree pending active; header back blocked");
                            return;
                        }
                        execute_library_detail_back(&back_target, ctx.as_mut(), &mut router);
                    }
                }),
            ),
            (
                super::super::music::catalog_heading(),
                children![
                    super::super::music::catalog_title(title),
                    (
                        CatalogCountText,
                        Text::new(super::super::music::track_count(&i18n, library.stats.music_count)),
                        ui_widget::ui_text_font(13.0),
                        bevy::text::LineHeight::RelativeToFont(1.5),
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ),
                ],
            ),
            (
                Node {
                    align_items: AlignItems::Center,
                    column_gap: Val::Px(4.0),
                    flex_shrink: 0.0,
                    ..default()
                },
                children![
                    crate::ui::widget::catalog_update_dialog::library_details_button(
                        library.clone(),
                        endpoint_id.clone(),
                        icons.clone(),
                        i18n.clone()
                    ),
                    (
                        Name::new("library_detail_sort"),
                        crate::ui::view::music::catalog_sort_button(&i18n, &icons),
                        bevy::ui_widgets::observe({
                            let i18n = i18n.clone();
                            move |ev: On<TapActivate>, mut commands: Commands, q: Query<&LibraryDetailCurrentSort>| {
                                let current = q.get(container_id).ok();
                                let options: Vec<SortDialogOption> = build_library_detail_sort_options(is_remote_sort)
                                    .into_iter()
                                    .map(|option| SortDialogOption {
                                        label: i18n.t(option.label_key),
                                        is_current: current.is_some_and(|c| {
                                            c.sort_field == option.field && c.sort_order == option.order
                                        }),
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
                    ),
                    (
                        ds::icon_button_root(i18n.t("library-detail-play-all"), ButtonKind::Primary),
                        Node::default(),
                        children![ds::button_icon(icons.play_filled())],
                        UiPlayLibraryBtn {
                            id: library.meta.id,
                            name: library.meta.name,
                            all: true,
                            endpoint_id
                        },
                    ),
                ],
            ),
        ],
    )
}

pub(super) fn loading_section(status_text: String, icons: SvgIconsArc, container_id: Entity) -> impl Bundle {
    (
        Name::new("library_detail_loading"),
        Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            row_gap: Val::Px(16.0),
            column_gap: Val::Px(16.0),
            ..default()
        },
        children![
            (
                Name::new("library_detail_loading_icon"),
                icons.refresh_cw(),
                Node {
                    width: Val::Px(40.0),
                    height: Val::Px(40.0),
                    ..default()
                },
            ),
            (
                Text::new(status_text),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                LibraryDetailLoadingStatusText {
                    page_entity: container_id
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
        ],
    )
}

#[derive(Component, PartialEq, Eq)]
pub(super) enum LibraryDetailPart {
    FolderPanel,
    FolderGrid,
    Music,
}

pub(super) fn folder_card_items(
    i18n: &crate::i18n::I18n,
    libs: Vec<Library>,
    endpoint_id: Option<&str>,
) -> Vec<CardItem> {
    libs.into_iter()
        .map(|lib| {
            let remote_context = endpoint_id.map(|eid| RemoteCoverContext {
                endpoint_id: eid.to_string(),
                remote_library_id: lib.meta.id.clone(),
            });
            let display_name = crate::ui::display_name::library_display_name(i18n, &lib);
            CardItem::LibraryFolder(LibraryFolderCardItem {
                library_id: lib.meta.id,
                name: display_name,
                path: lib.meta.path,
                cover_hash: lib.meta.cover_hash,
                music_count: lib.stats.music_count as usize,
                children_count: lib.stats.children_count as usize,
                remote_context,
            })
        })
        .collect()
}

pub(super) fn folder_section(
    i18n: crate::i18n::I18n,
    libs: Vec<Library>,
    endpoint_id: Option<String>,
    icons: SvgIconsArc,
    scroll_entity: Entity,
) -> impl Bundle {
    let folder_title = i18n.t("library-stat-folders");
    let card_items = folder_card_items(&i18n, libs, endpoint_id.as_deref());
    let total_count = card_items.len();
    let crate::ui::widget::pooled_card_grid::ResolvedCardLayout { columns, dims } =
        library_folder_layout(800.0, total_count);
    let content_height = card_grid_content_height(total_count, columns, &dims);

    let grid_inner = (
        Name::new("library_detail_folders_inner"),
        PooledCardGridInner,
        Node {
            position_type: PositionType::Relative,
            width: Val::Percent(100.0),
            height: Val::Px(content_height),
            min_height: Val::Px(content_height),
            flex_shrink: 0.0,
            ..default()
        },
    );

    let grid = (
        Name::new("library_detail_folders_grid"),
        LibraryDetailPart::FolderGrid,
        PooledCardGridBundle::external(total_count, columns, dims, scroll_entity, scroll_entity),
        LocalCardItems::new(card_items),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            ..default()
        },
        Children::spawn(Spawn(grid_inner)),
    );

    (
        LibraryDetailPart::FolderPanel,
        Name::new("library_detail_folders"),
        ui_widget::CollapsiblePanel { expanded: true },
        Node {
            display: if total_count == 0 { Display::None } else { Display::Flex },
            flex_direction: FlexDirection::Column,
            row_gap: Val::ZERO,
            // The following track heading already contributes 4 px of its own.
            margin: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(16.0), Val::Px(16.0)),
            flex_shrink: 0.0,
            ..default()
        },
        children![
            super::super::music::catalog_related_header(folder_title, &icons),
            (
                ui_widget::CollapsibleContent,
                bevy_flair::prelude::ClassList::new("ordinary-catalog-folder-content"),
                Node {
                    flex_direction: FlexDirection::Column,
                    width: Val::Percent(100.0),
                    ..default()
                },
                Children::spawn(Spawn(grid)),
            ),
        ],
    )
}

pub(super) fn music_section<B: Bundle + 'static>(
    effective_count: usize,
    item_height: f32,
    gap: f32,
    inner_content: B,
    lib_id: String,
    lib_name: String,
    endpoint_id: Option<String>,
    i18n: crate::i18n::I18n,
    icons: SvgIconsArc,
    scroll_entity: Entity,
) -> impl Bundle {
    let play_icon = icons.play_filled();
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Primary);
    classes.add("ordinary-library-play-current");

    (
        Name::new("library_detail_music_section"),
        LibraryDetailPart::Music,
        Node {
            display: if effective_count == 0 {
                Display::None
            } else {
                Display::Flex
            },
            flex_direction: FlexDirection::Column,
            row_gap: Val::ZERO,
            ..default()
        },
        Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            spawner.spawn((
                Node {
                    min_height: Val::Px(44.0),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    margin: UiRect::vertical(Val::Px(4.0)),
                    ..default()
                },
                children![
                    (
                        Node {
                            align_items: AlignItems::Center,
                            row_gap: Val::Px(8.0),
                            column_gap: Val::Px(8.0),
                            ..default()
                        },
                        children![(
                            Text::new(i18n.t("library-detail-tracks")),
                            TextFont {
                                font_size: bevy::text::FontSize::Px(16.0),
                                weight: bevy::text::FontWeight::SEMIBOLD,
                                ..default()
                            },
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                        ),],
                    ),
                    (
                        button,
                        hovered,
                        tab,
                        classes,
                        Node::default(),
                        UiPlayLibraryBtn {
                            id: lib_id,
                            name: lib_name,
                            all: false,
                            endpoint_id
                        },
                        children![
                            ds::button_icon(play_icon),
                            ds::button_label(i18n.t("library-detail-play-current"))
                        ],
                    ),
                ],
            ));

            spawner.spawn((
                Name::new("library_detail_list"),
                CatalogResults,
                PooledListBundle::external(effective_count, item_height, gap, scroll_entity, scroll_entity),
                Node {
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
                Children::spawn(Spawn(inner_content)),
            ));
        })),
    )
}

pub(super) fn empty_state_section(i18n: crate::i18n::I18n, icons: SvgIconsArc) -> impl Bundle {
    (
        CatalogEmptyState,
        Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            row_gap: Val::Px(16.0),
            column_gap: Val::Px(16.0),
            padding: UiRect::axes(Val::Px(20.0), Val::Px(64.0)),
            ..default()
        },
        children![
            (
                icons.folder_open(),
                Node {
                    width: Val::Px(56.0),
                    height: Val::Px(56.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            (
                Text::new(i18n.t("library-detail-empty-folder")),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_detail_remote_read_sort_options_hide_local_only_fields() {
        let remote = build_library_detail_sort_options(true);

        assert!(remote.iter().all(|opt| opt.label_key != "sort-date-added-asc"));
        assert!(remote.iter().all(|opt| opt.label_key != "sort-date-added-desc"));
    }

    #[test]
    fn library_detail_file_modified_sort_options_are_local_only_with_exact_labels() {
        let local = build_library_detail_sort_options(false);
        let remote = build_library_detail_sort_options(true);
        let expected = [
            LibraryDetailSortOptionMeta {
                field: SortField::FileModified,
                order: SortOrder::Asc,
                label_key: "sort-file-modified-asc",
            },
            LibraryDetailSortOptionMeta {
                field: SortField::FileModified,
                order: SortOrder::Desc,
                label_key: "sort-file-modified-desc",
            },
        ];

        for option in expected {
            assert!(local.contains(&option), "local detail must expose {option:?}");
            assert!(!remote.contains(&option), "remote detail must hide {option:?}");
        }
    }

    #[test]
    fn library_detail_file_modified_sort_options_locales_use_file_semantics() {
        let zh = include_str!("../../../../assets/locales/zh-CN/common.ftl");
        let en = include_str!("../../../../assets/locales/en/common.ftl");

        assert!(zh.contains("sort-file-modified-asc = 文件修改时间升序"));
        assert!(zh.contains("sort-file-modified-desc = 文件修改时间降序"));
        assert!(en.contains("sort-file-modified-asc = File modified ascending"));
        assert!(en.contains("sort-file-modified-desc = File modified descending"));
    }
}

#[cfg(test)]
mod back_tests {
    use super::*;
    use crate::router_setup::{
        PageNavigationState, TestNavigationPlugin, push_page_fixture, test_support::settle_navigation,
    };
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn library_parent_back_reuses_the_previous_visit_even_when_metadata_changed() {
        // T2: public router history and production folder-return policy, no IO.
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TestNavigationPlugin))
            .init_resource::<ResLibraryDetailContext>();
        app.update();
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        settle_navigation(&mut app);
        let original = LibraryMeta {
            id: "parent".into(),
            name: "Before".into(),
            ..default()
        };
        push_page_fixture(
            app.world_mut(),
            R_LIBRARY_DETAIL,
            library_detail_args(&original, Some("peer")),
        );
        settle_navigation(&mut app);
        let parent_args = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .clone();
        let child = LibraryMeta {
            id: "child".into(),
            ..default()
        };
        push_page_fixture(
            app.world_mut(),
            R_LIBRARY_DETAIL,
            library_detail_args(&child, Some("peer")),
        );
        settle_navigation(&mut app);
        let target = LibraryDetailBackTarget::Parent {
            meta: LibraryMeta {
                name: "After".into(),
                ..original
            },
            endpoint_id: Some("peer".into()),
        };
        app.world_mut()
            .run_system_once(
                move |mut ctx: ResMut<ResLibraryDetailContext>, mut router: PageNavigator| {
                    execute_library_detail_back(&target, &mut ctx, &mut router);
                },
            )
            .unwrap();
        settle_navigation(&mut app);
        let navigation = app.world().resource::<PageNavigationState>();
        assert_eq!(navigation.depth(), 2);
        assert_eq!(navigation.current().unwrap().params, parent_args);
        app.world_mut()
            .run_system_once(|mut ctx: ResMut<ResLibraryDetailContext>, mut router: PageNavigator| {
                execute_library_detail_back(&LibraryDetailBackTarget::LibraryList, &mut ctx, &mut router);
            })
            .unwrap();
        settle_navigation(&mut app);
        assert_eq!(app.world().resource::<PageNavigationState>().depth(), 1);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_LIBRARY
        );
    }
}
