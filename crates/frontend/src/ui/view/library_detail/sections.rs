use crate::router_setup::*;
use crate::ui::view::catalog_header;
use crate::ui::view::catalog_sort;
use bevy::prelude::*;
use lianyin_share::structs::library::{Library, LibraryMeta};

use super::{LibraryDetailCurrentSort, PAGE_TAG};
use super::{LibraryDetailPageInstanceId, pending_play::RemoteLibraryAllSubtreePending};
use crate::plugin::svg_icon::SvgIconsArc;
use crate::router_setup::{R_LIBRARY, R_LIBRARY_DETAIL, ResLibraryDetailContext};
use crate::ui::catalog_refresh::CatalogResults;
use crate::ui::ui_component::UiPlayLibraryBtn;
use crate::ui::widget::pooled_card_grid::{CardItem, LibraryFolderCardItem, PooledCardGrid, RemoteCoverContext};
use crate::ui::widget::sort_dialog::OpenSortDialog;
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
        catalog_header::toolbar(),
        children![
            (
                Name::new("library_detail_back"),
                catalog_header::back_button(&i18n, &icons),
                bevy::ui_widgets::observe({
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
                catalog_header::heading(),
                children![
                    catalog_header::toolbar_title(title),
                    super::super::music::category_count_label(
                        &i18n,
                        library.stats.music_count as usize,
                        "music-index-track-count"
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
                        catalog_header::sort(&i18n, &icons),
                        bevy::ui_widgets::observe({
                            let i18n = i18n.clone();
                            move |ev: On<TapActivate>, mut commands: Commands, q: Query<&LibraryDetailCurrentSort>| {
                                let Ok(current) = q.get(container_id) else { return };
                                let options = catalog_sort::options(
                                    &i18n,
                                    catalog_sort::library(is_remote_sort),
                                    (current.sort_field, current.sort_order),
                                );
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
                        catalog_header::play_all(&i18n, &icons),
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
    let grid = (
        Name::new("library_detail_folders_grid"),
        LibraryDetailPart::FolderGrid,
        PooledCardGrid::folders(card_items, scroll_entity),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            ..default()
        },
    );

    (
        LibraryDetailPart::FolderPanel,
        Name::new("library_detail_folders"),
        ui_widget::CollapsiblePanel { expanded: true },
        ui_widget::focus::flex_node(
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::ZERO,
                // The following track heading already contributes 4 px of its own.
                margin: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(16.0), Val::Px(16.0)),
                flex_shrink: 0.0,
                ..default()
            },
            total_count > 0,
        ),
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
    (
        Name::new("library_detail_music_section"),
        LibraryDetailPart::Music,
        ui_widget::focus::flex_node(
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::ZERO,
                ..default()
            },
            effective_count > 0,
        ),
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
                        ds::labelled_button(
                            i18n.t("library-detail-play-current"),
                            ButtonKind::Primary,
                            Some(icons.play_filled())
                        ),
                        UiPlayLibraryBtn {
                            id: lib_id,
                            name: lib_name,
                            all: false,
                            endpoint_id
                        },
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
