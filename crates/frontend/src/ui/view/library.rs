//! 音乐库目录与本地、收藏及远端来源的列表生命周期。

use crate::router_setup::*;
use crate::ui::viewport::{ViewportSize, ViewportWidthLayout, WidthLayout};
use crate::{
    plugin::AsyncTask,
    plugin::svg_icon::ResSvgIcons,
    ui::view::content_actions::{
        AddLibraryPathSelected, ReportAddLibraryActionFailed, ReportAddLibraryActionSucceeded,
        add_library_origin_is_current,
    },
    ui::widget::lib_item::WidgetLibItem,
};
use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::{
    AddLibraryInvoke, GetLibraryInvoke, GetLocalRootLibraryScanSnapshotsReturn, InvokeSenderTrait, ParentFilter,
    RescanAllLibrariesInvoke,
};
use lianyin_share::structs::library::Library;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{TapActivate, ThemeTextColor, tokens};

#[cfg(target_os = "ios")]
pub(crate) mod ios_import;

mod overview;
pub(super) mod shared_status;

pub(super) const LIVE_TAB: usize = 1;
pub(super) const FAVORITES_TAB: usize = 2;
pub(super) const SHARED_TAB: usize = 3;
pub(super) const CACHE_TAB: usize = 4;

#[derive(Component)]
struct LibraryLocations;

#[derive(Resource, Default)]
pub(super) struct ActiveLibraryTab {
    pub index: usize,
}

/// Successful catalog writes/notifications invalidate older ordinary reads.
#[derive(Resource, Default)]
struct LocalLibraryWriteVersion(u64);

fn invalidate_local_library_reads(world: &mut World) {
    world.init_resource::<LocalLibraryWriteVersion>();
    let mut version = world.resource_mut::<LocalLibraryWriteVersion>();
    version.0 = version.0.saturating_add(1);
}

#[cfg(test)]
mod page_scan_tests;
pub(crate) mod root_scan_controls;
pub(crate) mod settings_controls;
pub(crate) mod tab_handlers;

use tab_handlers::{
    RootLibraryStatsCache, build_scan_summary_warning_event, on_catalog_library_changed, on_confirm_delete_library,
    on_lib_scrape_ready_changed, on_library_scrape_stats_progress, on_library_tab_changed,
    on_open_delete_library_dialog, on_open_local_library_actions_dialog, on_remote_libs_changed, refresh_scan_buttons,
    replace_root_stats, root_stats_for_library,
};

pub struct LibraryPlugin;
impl Plugin for LibraryPlugin {
    fn build(&self, app: &mut App) {
        super::browse_refresh::install(app);
        super::music::cache::install_summaries(app);
        app.init_resource::<RemoteLibraryTabData>()
            .init_resource::<RootLibraryStatsCache>()
            .init_resource::<ActiveLibraryTab>()
            .init_resource::<super::resources::SharedRadioCatalog>()
            .init_resource::<LocalLibraryWriteVersion>()
            .add_observer(on_folder_selected)
            .add_observer(on_remote_libs_changed)
            .add_observer(on_library_tab_changed)
            .add_observer(on_lib_scrape_ready_changed)
            .add_observer(on_catalog_library_changed)
            .add_observer(tab_handlers::on_catalog_scope_changed)
            .add_observer(super::library_detail::on_catalog_scope_changed)
            .add_observer(on_library_scrape_stats_progress)
            .add_observer(root_scan_controls::on_activity_changed)
            .add_observer(root_scan_controls::on_progress)
            .add_observer(on_open_local_library_actions_dialog)
            .add_observer(on_open_delete_library_dialog)
            .add_observer(on_confirm_delete_library);
        app.add_systems(Update, (root_scan_controls::read_status, root_scan_controls::sync));
        app.add_systems(
            Update,
            (select_requested_location, overview::sync_layout)
                .chain()
                .after(PageNavigationSet::Published),
        )
        .add_observer(overview::on_audio_sources_changed);
        info!("LibraryPlugin initialized");
    }
}

#[derive(Component)]
struct UiLibList;

/// 音乐库 Tab 内容区域
#[derive(Component)]
struct LibraryTabContent;

/// Tab 栏容器
#[derive(Component)]
pub(super) struct LibraryTabBar;

#[derive(Component, Clone, Copy, Default)]
pub(super) struct LibraryScanButton;

/// 缓存远程库数据：(endpoint_id, display_name, libs)
#[derive(Resource, Default)]
pub(super) struct RemoteLibraryTabData {
    pub(super) tabs: Vec<(String, String, Vec<Library>)>,
    pub(super) confirmed_empty: std::collections::HashSet<String>,
    pub(super) offline: std::collections::HashSet<String>,
    pub(super) read_failed: std::collections::HashSet<String>,
}

#[derive(Component)]
struct LocalLibraryList;
#[derive(Component)]
struct LibraryBody(Entity);
#[derive(Component)]
struct LibraryRows(Entity);

#[derive(PartialEq, Eq)]
enum LibrarySection {
    Local,
    Favorites,
    Live,
    Remote(String),
}

impl LibrarySection {
    fn saved(favorites: bool) -> Self {
        if favorites { Self::Favorites } else { Self::Local }
    }
}

#[derive(Component)]
struct LocalLibraryEmpty;

pub(crate) fn libs_command(mut cq: CommandQueue, libs: Vec<Library>) -> CommandQueue {
    cq.push(move |world: &mut World| {
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let default_path_label = i18n.t("library-default-path");
        let favorites = world
            .get_resource::<ActiveLibraryTab>()
            .is_some_and(|tab| tab.index == FAVORITES_TAB);
        overview::render_local(world, &libs, &i18n);
        let libs: Vec<_> =
            libs.into_iter()
                .filter(|library| {
                    library.private.source.as_ref().is_some_and(|source| {
                        source.mode == lianyin_share::structs::sharing::SharedContentMode::Favorited
                    }) == favorites
                })
                .collect();
        let roots: Vec<_> = world.query_filtered::<Entity, With<UiLibList>>().iter(world).collect();
        for root in roots {
            let viewport = ensure_viewport(world, root);
            let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
                world,
                viewport,
                LibrarySection::saved(favorites),
                root,
            );
            let rows = library_rows(world, section, if favorites { FAVORITES_TAB } else { 0 });
            if libs.is_empty() {
                if world.get::<LocalLibraryEmpty>(rows).is_some() {
                    continue;
                }
                let icons = world.resource::<ResSvgIcons>().icons.clone();
                world.entity_mut(rows).despawn_children().insert((
                    LocalLibraryEmpty,
                    children![(
                        Node {
                            flex_direction: FlexDirection::Column,
                            width: Val::Percent(100.0),
                            justify_content: JustifyContent::Center,
                            align_items: AlignItems::Center,
                            row_gap: Val::Px(16.0),
                            column_gap: Val::Px(16.0),
                            padding: UiRect::axes(Val::Px(20.0), Val::Px(64.0),),
                            ..default()
                        },
                        children![
                            (
                                icons.music(),
                                Node {
                                    width: Val::Px(56.0),
                                    height: Val::Px(56.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED)
                            ),
                            (
                                Text::new(i18n.t(if favorites {
                                    "library-favorites-empty-title"
                                } else {
                                    "library-empty-title"
                                })),
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(14.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED)
                            ),
                            (
                                Text::new(i18n.t(if favorites {
                                    "library-favorites-empty-hint"
                                } else {
                                    "library-empty-hint"
                                })),
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(12.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_TERTIARY)
                            ),
                        ],
                    )],
                ));
                continue;
            }
            sync_library_cards(world, rows, &libs, |world, lib, existing| {
                let stats = world
                    .get_resource::<RootLibraryStatsCache>()
                    .and_then(|cache| root_stats_for_library(cache, &lib.meta.id));
                if let Some(card) = existing {
                    crate::ui::widget::lib_item::patch_local_library_card(
                        world,
                        card,
                        lib,
                        &default_path_label,
                        &i18n,
                        stats.as_ref(),
                    );
                    card
                } else {
                    let bundle =
                        world
                            .resource::<WidgetLibItem>()
                            .new_local(lib.clone(), &default_path_label, &i18n, stats);
                    world.spawn((ChildOf(rows), bundle)).id()
                }
            });
        }
    });
    cq
}

fn sync_library_cards(
    world: &mut World,
    rows: Entity,
    libs: &[Library],
    mut render: impl FnMut(&mut World, &Library, Option<Entity>) -> Entity,
) {
    if world.get::<LocalLibraryEmpty>(rows).is_some() {
        world.entity_mut(rows).despawn_children().remove::<LocalLibraryEmpty>();
    }
    let mut existing: std::collections::HashMap<_, _> = world
        .get::<Children>(rows)
        .into_iter()
        .flat_map(|children| children.iter())
        .filter_map(|child| {
            world
                .get::<crate::ui::widget::lib_item::UiLibraryItem>(child)
                .map(|item| (item.meta.id.clone(), child))
        })
        .collect();
    let mut ordered = Vec::with_capacity(libs.len());
    for lib in libs {
        let card = render(world, lib, existing.remove(&lib.meta.id));
        ordered.push(card);
    }
    for card in existing.into_values() {
        world.entity_mut(card).despawn();
    }
    if world
        .get::<Children>(rows)
        .is_none_or(|children| children.as_ref() != ordered.as_slice())
    {
        world.entity_mut(rows).replace_children(&ordered);
    }
}

/// 打开文件夹浏览器 overlay（跨平台统一入口）
fn select_folder(_ev: On<TapActivate>, mut commands: Commands) {
    commands.trigger(crate::ui::widget::external_library_dialog::ChooseLibrarySource {
        owner: _ev.event_target(),
    });
}

/// Follow an add only while the originating page is still current. Setup owns its own transition.
pub(crate) fn show_added_library(world: &mut World, opener: Entity) {
    let Some(nav) = world.get_resource::<PageNavigationState>() else {
        return;
    };
    let Some(page) = nav.current() else { return };
    if nav.has_pending() || !matches!(page.route_id.as_str(), R_HOME | R_LIBRARY) {
        return;
    }
    let Some(root) = page.instance() else { return };
    if !std::iter::successors(Some(opener), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .any(|id| id == root)
    {
        return;
    }
    let target = page_location(R_LIBRARY, PageArgs::from([("view", "local")]));
    if page.route_id == R_HOME {
        with_page_navigation(world, |router| router.push(target));
    } else if page.params.raw("view") != Some("local") {
        with_page_navigation(world, |router| router.replace(target));
    }
}

/// 处理文件夹选择完成事件：添加音乐库并刷新列表
fn on_folder_selected(ev: On<AddLibraryPathSelected>, mut commands: Commands) {
    commands.trigger(add_library_task(ev.path.clone(), ev.origin, ev.network_mount));
}

fn add_library_task(
    folder_path: String,
    origin: crate::ui::view::content_actions::ContentActionOrigin,
    network_mount: bool,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let failure = |error: anyhow::Error| {
            tracing::warn!(error = %error.root_cause(), "Add library request failed");
            let reason = error.root_cause().to_string();
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                if !add_library_origin_is_current(world, origin) {
                    return;
                }
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("reason", reason);
                let text = world
                    .resource::<crate::i18n::I18n>()
                    .t_args("library-add-failed", &args);
                world.trigger(ui_widget::ShowToast::danger(text));
                world.commands().trigger(ReportAddLibraryActionFailed(origin));
            });
            Ok(cq)
        };

        let added = match ivk
            .add_library(AddLibraryInvoke {
                folder_path,
                network_mount,
            })
            .await
        {
            Ok(added) => added,
            Err(error) => return failure(error),
        };
        let mut refresh_cq = refresh_local_libraries(&ivk).await;

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !add_library_origin_is_current(world, origin) {
                return;
            }
            if added.initial_scan == lianyin_share::structs::invoke::LibraryInitialScan::StartFailed {
                world.trigger(crate::ui::ui_event::WarningEvent {
                    i18n_key: "library-initial-scan-failed".into(),
                    args: Default::default(),
                });
            }
            invalidate_local_library_reads(world);
            if world.entities().contains(origin.owner) {
                show_added_library(world, origin.owner);
                refresh_cq.apply(world);
            }
            world.commands().trigger(ReportAddLibraryActionSucceeded(origin));
        });
        Ok(cq)
    })
}

async fn refresh_local_libraries(ivk: &crate::invoke_sender::InvokeSender) -> CommandQueue {
    let libs = match ivk
        .get_library(GetLibraryInvoke {
            ids: None,
            parent_filter: ParentFilter::Root,
        })
        .await
    {
        Ok(libs) => Some(libs),
        Err(_) => {
            tracing::warn!("Library added but list refresh failed");
            None
        }
    };
    let snapshots = match ivk.get_local_root_library_scan_snapshots().await {
        Ok(snapshots) => Some(snapshots),
        Err(_) => {
            tracing::warn!("Library added but scan status refresh failed");
            None
        }
    };

    let mut refresh_cq = CommandQueue::default();
    if let Some(snapshots) = snapshots {
        refresh_cq.push(move |world: &mut World| replace_root_stats(world, snapshots));
    }
    if let Some(libs) = libs {
        refresh_cq = libs_command(refresh_cq, libs);
    }

    refresh_cq
}

#[cfg(test)]
mod content_action_tests {
    use bevy::prelude::*;
    use lianyin_share::structs::invoke::{AddLibraryReturn, Ivk, LibraryInitialScan};

    use super::{
        ActiveLibraryTab, Library, ResSvgIcons, RootLibraryStatsCache, UiLibList, WidgetLibItem, add_library_task,
        init_library_ui_task, on_folder_selected,
    };
    use crate::{
        invoke_sender::InvokeSender,
        plugin::AsyncTask,
        ui::{
            view::content_actions::{
                AddLibraryActionSucceeded, AddLibraryPathSelected, ContentActionOrigin, ContentActionsPlugin,
                RequestAddLibrary,
            },
            widget::folder_browser::{BrowserSelected, OpenPathBrowser, PathBrowserPurpose},
        },
    };

    #[derive(Resource, Default)]
    struct AsyncTaskCount(usize);

    #[derive(Resource, Default)]
    struct AddSignals {
        origin: Option<ContentActionOrigin>,
        accepted: usize,
        errors: Vec<String>,
    }

    #[derive(Resource, Default)]
    struct AddPickerOpenCount(usize);

    fn active_add_app() -> App {
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("zh-CN"));
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<AddSignals>()
            .add_observer(|ev: On<AddLibraryPathSelected>, mut signals: ResMut<AddSignals>| {
                signals.origin = Some(ev.origin);
            })
            .add_observer(|_: On<AddLibraryActionSucceeded>, mut signals: ResMut<AddSignals>| {
                signals.accepted += 1;
            })
            .add_observer(|event: On<ui_widget::ShowToast>, mut signals: ResMut<AddSignals>| {
                signals.errors.push(event.message.clone());
            });
        app.update();
        app
    }

    fn begin_add(app: &mut App) -> (Entity, ContentActionOrigin) {
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestAddLibrary {
            owner,
            network_mount: false,
        });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::AddLibrary,
            path: "synthetic-library".to_string(),
        });
        app.update();
        let origin = app.world().resource::<AddSignals>().origin.expect("add origin");
        (owner, origin)
    }

    #[test]
    fn content_action_coordinator_add_library_handler_does_not_require_library_page_host() {
        let mut app = App::new();
        let owner = app.world_mut().spawn_empty().id();
        app.init_resource::<AsyncTaskCount>()
            .add_observer(on_folder_selected)
            .add_observer(|_: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| count.0 += 1);
        app.world_mut().trigger(AddLibraryPathSelected {
            network_mount: true,
            origin: ContentActionOrigin { owner, generation: 1 },
            path: "synthetic-library".to_string(),
        });
        app.update();

        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
    }

    #[tokio::test]
    async fn content_action_coordinator_add_success_survives_projection_refresh_failure() {
        let mut app = active_add_app();
        let (owner, origin) = begin_add(&mut app);
        app.world_mut().despawn(owner);
        app.update();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(3);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("add invoke") {
                Ivk::AddLibrary(reply, _) => assert!(
                    reply
                        .send(Ok(AddLibraryReturn {
                            msg: "ok".to_string(),
                            library_id: "added-library".into(),
                            initial_scan: LibraryInitialScan::Started,
                            scan: None,
                        }))
                        .is_ok(),
                    "reply add"
                ),
                _ => panic!("expected AddLibrary"),
            }
            match ivk_rx.recv().await.expect("library refresh invoke") {
                Ivk::GetLibrary(reply, _) => drop(reply),
                _ => panic!("expected GetLibrary"),
            }
            match ivk_rx.recv().await.expect("scan refresh invoke") {
                Ivk::GetLocalRootLibraryScanSnapshots(reply) => drop(reply),
                _ => panic!("expected GetLocalRootLibraryScanSnapshots"),
            }
        });
        let mut task = add_library_task("synthetic-library".to_string(), origin, false);
        let run = task.0.take().expect("add task body");
        let mut cq = run(InvokeSender { ivk_tx }).await.expect("add command queue");
        responder.await.expect("invoke responder");
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(app.world().resource::<AddSignals>().accepted, 1);
    }

    #[tokio::test]
    async fn content_action_coordinator_add_failure_is_retryable_and_never_reports_success() {
        let mut app = active_add_app();
        app.init_resource::<AddPickerOpenCount>()
            .add_observer(|_: On<OpenPathBrowser>, mut count: ResMut<AddPickerOpenCount>| count.0 += 1);
        let (_, origin) = begin_add(&mut app);
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("add invoke") {
                Ivk::AddLibrary(reply, _) => {
                    let _ = reply.send(Err(anyhow::anyhow!("所选文件夹无法读取")));
                }
                _ => panic!("expected AddLibrary"),
            }
        });
        let mut task = add_library_task("synthetic-library".to_string(), origin, false);
        let run = task.0.take().expect("add task body");
        let mut cq = run(InvokeSender { ivk_tx }).await.expect("add failure command queue");
        responder.await.expect("invoke responder");
        cq.apply(app.world_mut());
        app.update();

        let retry_owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestAddLibrary {
            owner: retry_owner,
            network_mount: false,
        });
        app.update();

        assert_eq!(app.world().resource::<AddSignals>().accepted, 0);
        let errors = &app.world().resource::<AddSignals>().errors;
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("无法添加音乐库"));
        assert!(errors[0].contains("所选文件夹无法读取"));
        assert_eq!(app.world().resource::<AddPickerOpenCount>().0, 2);
    }

    #[tokio::test]
    async fn content_action_coordinator_stale_add_refresh_does_not_modify_new_ui() {
        let mut app = active_add_app();
        let (owner, origin) = begin_add(&mut app);
        let list = app.world_mut().spawn(UiLibList).id();
        let sentinel = app.world_mut().spawn(ChildOf(list)).id();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(3);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("add invoke") {
                Ivk::AddLibrary(reply, _) => assert!(
                    reply
                        .send(Ok(AddLibraryReturn {
                            msg: "ok".to_string(),
                            library_id: "added-library".into(),
                            initial_scan: LibraryInitialScan::Started,
                            scan: None,
                        }))
                        .is_ok(),
                    "reply add"
                ),
                _ => panic!("expected AddLibrary"),
            }
            match ivk_rx.recv().await.expect("library refresh invoke") {
                Ivk::GetLibrary(reply, _) => reply.send(Ok(Vec::new())).expect("reply libraries"),
                _ => panic!("expected GetLibrary"),
            }
            match ivk_rx.recv().await.expect("scan refresh invoke") {
                Ivk::GetLocalRootLibraryScanSnapshots(reply) => reply.send(Ok(Vec::new())).expect("reply snapshots"),
                _ => panic!("expected GetLocalRootLibraryScanSnapshots"),
            }
        });
        let mut task = add_library_task("synthetic-library".to_string(), origin, false);
        let run = task.0.take().expect("add task body");
        let mut cq = run(InvokeSender { ivk_tx }).await.expect("add command queue");
        responder.await.expect("invoke responder");
        app.world_mut().entity_mut(owner).despawn();
        app.update();
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(app.world().resource::<AddSignals>().accepted, 1);
        assert!(
            app.world()
                .get::<Children>(list)
                .is_some_and(|children| children.contains(&sentinel))
        );
    }

    #[tokio::test]
    async fn library_add_success_is_not_overwritten_by_an_older_initial_read() {
        // T2: actual initial/add tasks, typed Invoke replies, coordinator and rendered library cards.
        let mut app = active_add_app();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<ActiveLibraryTab>()
            .init_resource::<RootLibraryStatsCache>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(WidgetLibItem::for_test(icons.clone()));
        app.insert_resource(ResSvgIcons { icons });
        let owner = app.world_mut().spawn(UiLibList).id();
        let mut initial = init_library_ui_task(Some(owner), 0);
        let run = initial.0.take().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let initial_invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let initial_reply = match ivk_rx.recv().await.unwrap() {
            Ivk::GetLibrary(reply, _) => reply,
            _ => panic!("initial library read"),
        };
        let (_, origin) = begin_add(&mut app);
        let mut add = add_library_task("/fixture".into(), origin, false);
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(add.0.take().unwrap()(InvokeSender { ivk_tx }));
        match ivk_rx.recv().await.unwrap() {
            Ivk::AddLibrary(reply, _) => assert!(
                reply
                    .send(Ok(AddLibraryReturn {
                        msg: "ok".into(),
                        library_id: "added-library".into(),
                        initial_scan: LibraryInitialScan::Started,
                        scan: None,
                    }))
                    .is_ok()
            ),
            _ => panic!("add directory"),
        }
        match ivk_rx.recv().await.unwrap() {
            Ivk::GetLibrary(reply, _) => assert!(
                reply
                    .send(Ok(vec![Library {
                        meta: lianyin_share::structs::library::LibraryMeta {
                            id: "added-library".into(),
                            name: "Added fixture library".into(),
                            path: "/fixture".into(),
                            ..default()
                        },
                        ..default()
                    }]))
                    .is_ok()
            ),
            _ => panic!("read added library"),
        }
        match ivk_rx.recv().await.unwrap() {
            Ivk::GetLocalRootLibraryScanSnapshots(reply) => reply.send(Ok(Vec::new())).unwrap(),
            _ => panic!("refresh added library stats"),
        }
        let mut added_cq = invocation.await.unwrap().unwrap();
        added_cq.apply(app.world_mut());
        app.update();
        assert_eq!(app.world().resource::<AddSignals>().accepted, 1);
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Added fixture library")
        );
        initial_reply.send(Ok(Vec::new())).unwrap();
        let mut old_cq = initial_invocation.await.unwrap().unwrap();
        old_cq.apply(app.world_mut());
        app.update();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Added fixture library"),
            "an earlier initial snapshot cannot erase the successful addition"
        );
    }
}

fn load_local_library_ui_task(owner: Option<Entity>, fetch_initial_root_stats: bool, read_version: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let libs = ivk
            .get_library(GetLibraryInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
            })
            .await?;
        let mut cq = libs_command(CommandQueue::default(), libs);
        cq.push(refresh_scan_buttons);
        let mut guarded = CommandQueue::default();
        guarded.push(move |world: &mut World| {
            if local_library_read_is_current(world, owner, read_version) {
                cq.apply(world);
                if fetch_initial_root_stats {
                    world.commands().trigger(initial_root_stats_task(owner, read_version));
                }
            }
        });
        Ok(guarded)
    })
}

fn local_library_read_is_current(world: &World, owner: Option<Entity>, read_version: u64) -> bool {
    owner.is_none_or(|entity| world.get_entity(entity).is_ok()) && refresh_version(world) == read_version
}

fn initial_root_stats_task(owner: Option<Entity>, read_version: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut snapshots: GetLocalRootLibraryScanSnapshotsReturn = ivk.get_local_root_library_scan_snapshots().await?;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !local_library_read_is_current(world, owner, read_version) {
                return;
            }
            // Scan progress can arrive while the initial read is in flight.
            if let Some(cache) = world.get_resource::<RootLibraryStatsCache>() {
                for snapshot in &mut snapshots {
                    if let Some(current) = cache.0.get(&snapshot.root_library_id) {
                        snapshot.clone_from(current);
                    }
                }
            }
            replace_root_stats(world, snapshots);
        });
        Ok(cq)
    })
}

fn init_library_ui_task(owner: Option<Entity>, read_version: u64) -> AsyncTask {
    info!("Library UI initialized");
    load_local_library_ui_task(owner, true, read_version)
}

fn on_scan_all_libraries(_ev: On<TapActivate>, mut commands: Commands, active_tab: Res<ActiveLibraryTab>) {
    if active_tab.index != 0 {
        return;
    }

    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.rescan_all_libraries(RescanAllLibrariesInvoke).await?;
        let libs = ivk
            .get_library(GetLibraryInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
            })
            .await?;
        let snapshots = ivk.get_local_root_library_scan_snapshots().await?;

        let mut cq = CommandQueue::default();
        cq.push(invalidate_local_library_reads);
        cq.push(move |world: &mut World| replace_root_stats(world, snapshots));
        cq = libs_command(cq, libs);
        if let Some(event) = build_scan_summary_warning_event(&result) {
            cq.push(move |world: &mut World| {
                world.commands().trigger(event.clone());
            });
        }
        Ok(cq)
    }));
}

fn ensure_viewport(world: &mut World, frame: Entity) -> Entity {
    if let Some(body) = world.get::<LibraryBody>(frame) {
        return body.0;
    }
    let (node, _) = super::music::catalog_scroll_style();
    let viewport = world
        .spawn((
            ChildOf(frame),
            LocalLibraryList,
            Name::new("library_content"),
            crate::ui::layout::ShellScrollEnd(16.),
            node,
            library_content_insets(),
            ClassList::new("ordinary-library-scroll"),
            ui_widget::SmoothScroll,
            ScrollPosition::default(),
            bevy_ui_router::prelude::RouteScroll::new("body")
                .with_restore_policy(bevy_ui_router::prelude::RouteScrollRestorePolicy::Explicit),
        ))
        .id();
    world.spawn((ChildOf(frame), ui_widget::scrollbar(viewport)));
    world.entity_mut(frame).insert(LibraryBody(viewport));
    viewport
}

pub(super) fn library_content_insets() -> ViewportWidthLayout {
    ViewportWidthLayout(|node, width, size| {
        let inset = crate::ui::layout::ordinary_page_inset(width, size);
        node.padding.left = px(if size < ViewportSize::Medium {
            inset
        } else {
            (width * 0.02).clamp(16.0, 32.0) + 8.0
        });
        node.padding.right = px(inset + 10.0);
    })
}

fn library_rows(world: &mut World, viewport: Entity, index: usize) -> Entity {
    if let Some(rows) = world.get::<Children>(viewport).and_then(|children| {
        children
            .iter()
            .find_map(|child| world.get::<LibraryRows>(child).map(|rows| rows.0))
    }) {
        return rows;
    }
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let label = match index {
        0 => "library-section-local",
        FAVORITES_TAB => "library-section-favorites",
        _ => "library-section-shared",
    };
    let section = world
        .spawn((
            ChildOf(viewport),
            Name::new("library-catalog-section"),
            ClassList::new("ordinary-library-section"),
            Node::default(),
        ))
        .id();
    let header = world
        .spawn((
            ChildOf(section),
            ClassList::new("ordinary-library-section-heading"),
            Node::default(),
            children![(
                Text::new(i18n.t(label)),
                ClassList::new("ordinary-library-section-title")
            )],
        ))
        .id();
    if index == 0 {
        world.spawn((
            ChildOf(header),
            ClassList::new("ordinary-catalog-toolbar"),
            Node::default(),
            children![
                (
                    LibraryScanButton,
                    Name::new("library-scan-toolbar-action"),
                    InteractionDisabled,
                    ds::labelled_button(i18n.t("library-refresh"), ButtonKind::Ghost, Some(icons.folder_sync())),
                    observe(on_scan_all_libraries),
                ),
                crate::ui::widget::catalog_update_dialog::metadata_updates_menu_button(
                    icons.clone(),
                    &i18n,
                    bsn! {
                        @ds::menu_item(bsn_list! {
                            @ds::svg_icon(icons.folder_sync()) ClassList::new("button-icon")
                            -- @ds::label(i18n.t("library-refresh"), false) ClassList::new("button-label")
                        })
                        LibraryScanButton InteractionDisabled
                        ClassList::new("menu-item library-scan-menu-option") on(on_scan_all_libraries)
                    }
                ),
            ],
        ));
    }
    let rows = world
        .spawn((
            ChildOf(section),
            Name::new("library-catalog-rows"),
            ClassList::new("ordinary-library-rows"),
            Node::default(),
        ))
        .id();
    world.entity_mut(section).insert(LibraryRows(rows));
    rows
}

pub(super) fn refresh_scope(world: &World) -> Option<super::browse_refresh::LocalScope> {
    match world.get_resource::<ActiveLibraryTab>().map_or(0, |tab| tab.index) {
        0 => Some(super::browse_refresh::LocalScope::Library),
        FAVORITES_TAB => Some(super::browse_refresh::LocalScope::LibraryFavorites),
        _ => None,
    }
}

pub(super) fn active_view(world: &World) -> Option<&str> {
    world
        .get_resource::<PageNavigationState>()?
        .current()
        .filter(|page| page.route_id == R_LIBRARY)?
        .params
        .raw("view")
}

pub(super) fn peer_view(view: Option<&str>) -> Option<&str> {
    view.filter(|view| !matches!(*view, "local" | "live" | "favorites" | "shared"))
}

pub(crate) fn showing_sharing(world: &World) -> bool {
    tab_index(active_view(world)) == SHARED_TAB
}

pub(super) fn remote_endpoint(world: &World) -> Option<String> {
    let endpoint = peer_view(active_view(world))?;
    world
        .get_resource::<RemoteLibraryTabData>()?
        .tabs
        .iter()
        .any(|(id, _, _)| id == endpoint)
        .then(|| endpoint.to_owned())
}

fn tab_index(view: Option<&str>) -> usize {
    match view {
        Some("live") => LIVE_TAB,
        Some("favorites") => FAVORITES_TAB,
        None | Some("local") => 0,
        Some(_) => SHARED_TAB,
    }
}

pub(super) fn refresh_version(world: &World) -> u64 {
    world
        .get_resource::<LocalLibraryWriteVersion>()
        .map_or(0, |version| version.0)
}

pub(super) fn refresh_task(world: &mut World, owner: Entity, initial: bool) -> AsyncTask {
    let version = refresh_version(world);
    let fetch_stats = initial
        || world
            .get_resource::<RootLibraryStatsCache>()
            .is_none_or(tab_handlers::should_fetch_initial_root_stats);
    load_local_library_ui_task(Some(owner), fetch_stats, version)
}

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    info!("Navigated to Library View");
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let index = tab_index(params.raw("view"));
    world.resource_mut::<ActiveLibraryTab>().index = index;
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("library_page"),
            super::music::catalog_workspace(),
        ))
        .id();
    world.spawn((
        ChildOf(container_id),
        Name::new("library_page_header"),
        super::music::catalog_header(),
        children![
            super::music::catalog_back(&i18n, &icons),
            (
                super::music::catalog_heading(),
                children![(
                    overview::LocationTitle,
                    super::music::catalog_title(i18n.t("library-title"))
                )],
            ),
            (
                overview::Layout::FileAdd,
                ClassList::new("ordinary-catalog-toolbar"),
                Node {
                    display: if index == LIVE_TAB {
                        Display::None
                    } else {
                        Display::Flex
                    },
                    ..default()
                },
                children![(
                    ds::labelled_button(i18n.t("library-add"), ButtonKind::Primary, Some(icons.plus())),
                    observe(select_folder),
                ),],
            ),
            (
                overview::Layout::LiveAdd,
                ClassList::new("ordinary-catalog-toolbar"),
                Node {
                    display: Display::None,
                    ..default()
                },
                children![super::resources::live_add_button(&i18n, icons.plus())],
            ),
        ],
    ));
    let layout = world
        .spawn((
            ChildOf(container_id),
            overview::Layout::Content,
            Node {
                width: percent(100),
                flex_grow: 1.0,
                min_height: Val::ZERO,
                ..default()
            },
            WidthLayout(|node, width| {
                node.flex_direction = if width >= ViewportSize::Medium {
                    FlexDirection::Row
                } else {
                    FlexDirection::Column
                };
            }),
        ))
        .id();
    let tabs = spawn_sidebar(world, layout, index, &i18n, &icons);
    world.entity_mut(tabs).insert(LibraryTabBar);
    let frame = world
        .spawn((
            ChildOf(layout),
            LibraryTabContent,
            overview::Layout::Body,
            ui_widget::scroll_viewport_frame(),
            WidthLayout(|node, width| {
                node.width = if width >= ViewportSize::Medium {
                    Val::Auto
                } else {
                    percent(100)
                };
                node.flex_grow = 1.0;
                node.min_width = Val::ZERO;
            }),
        ))
        .id();
    overview::spawn(world, container_id, layout, &icons, &i18n);
    let viewport = ensure_viewport(world, frame);
    world
        .entity_mut(viewport)
        .insert(super::browse_refresh::RefreshOwner(container_id));
    super::browse_refresh::indicator(world, container_id, frame, viewport);
    super::browse_refresh::attach(world, container_id, super::browse_refresh::BrowseKind::Library);
    if index == LIVE_TAB {
        let (section, _) =
            crate::ui::widget::section_tabs::show_retained_section(world, viewport, LibrarySection::Live, frame);
        super::resources::mount_live(world, section);
    } else if index < SHARED_TAB {
        world.entity_mut(frame).insert(UiLibList);
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
            world,
            viewport,
            LibrarySection::saved(index == FAVORITES_TAB),
            frame,
        );
        library_rows(world, section, index);
    }
    container_id
}

fn select_requested_location(
    navigation: Res<PageNavigationState>,
    data: Res<RemoteLibraryTabData>,
    radio: Res<super::resources::SharedRadioCatalog>,
    mut handled: Local<Option<(Entity, Option<String>)>>,
    tabs: Query<&Children, With<LibraryTabBar>>,
    frames: Query<Entity, With<LibraryTabContent>>,
    mut bars: Query<&mut ui_widget::TabBar>,
    mut commands: Commands,
) {
    let Some(page) = navigation.current().filter(|page| page.route_id == R_LIBRARY) else {
        *handled = None;
        return;
    };
    let Some(instance) = page.instance() else { return };
    let view = page.params.raw("view");
    let route_changed = handled
        .as_ref()
        .is_none_or(|(previous, requested)| *previous != instance || requested.as_deref() != view);
    let index = tab_index(view);
    if !route_changed && (index != SHARED_TAB || (!data.is_changed() && !radio.is_changed())) {
        return;
    }
    let (Ok(children), Ok(frame)) = (tabs.single(), frames.single()) else {
        return;
    };
    let Some(bar) = children.iter().find(|entity| bars.get(*entity).is_ok()) else {
        return;
    };
    let mut selected = bars.get_mut(bar).unwrap();
    if selected.active_index != index {
        selected.active_index = index;
    }
    let from = handled.replace((instance, view.map(str::to_owned)));
    commands.queue(move |world: &mut World| {
        tab_handlers::display_location(world, frame, bar, index, route_changed);
        if route_changed {
            let shared_tab = crate::ui::widget::section_tabs::indexed_tab_focus(world, bar, SHARED_TAB);
            if peer_view(active_view(world)).is_some() {
                world.entity_mut(shared_tab).insert(PageLink::replace(page_location(
                    R_LIBRARY,
                    PageArgs::from([("view", "shared")]),
                )));
            } else {
                world.entity_mut(shared_tab).remove::<PageLink>();
            }
        }
        if route_changed && index == SHARED_TAB {
            let endpoint = peer_view(active_view(world));
            let from_directory = from.as_ref().is_some_and(|(_, view)| view.as_deref() == Some("shared"));
            if endpoint.is_none() || !from_directory {
                super::resources::refresh_shared_radio(world, endpoint.and_then(|id| id.parse().ok()));
            }
        }
        if route_changed
            && active_view(world) == Some("shared")
            && let Some((_, from)) = from
            && let Some(endpoint) = peer_view(from.as_deref())
        {
            overview::focus_device(world, endpoint);
        }
    });
}

pub(super) fn spawn_sidebar(
    world: &mut World,
    layout: Entity,
    index: usize,
    i18n: &crate::i18n::I18n,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
) -> Entity {
    let tabs = world
        .spawn((
            ChildOf(layout),
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                row_gap: px(8),
                ..default()
            },
            ViewportWidthLayout(|node, width, size| {
                node.display = if size < ViewportSize::Medium {
                    Display::None
                } else {
                    Display::Flex
                };
                let inset = crate::ui::layout::ordinary_page_inset(width, size);
                node.width = px(inset + (width * 0.16).clamp(154.0, 192.0));
                node.padding.left = px(inset);
            }),
        ))
        .id();
    world.spawn((
        ChildOf(tabs),
        Text::new(i18n.t("library-browse")),
        ClassList::new("ordinary-library-location-caption"),
    ));
    spawn_library_locations(&mut world.commands(), tabs, index, i18n, icons);
    tabs
}

fn spawn_library_locations(
    commands: &mut Commands,
    parent: Entity,
    index: usize,
    i18n: &crate::i18n::I18n,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
) -> Entity {
    let entries = [
        (i18n.t("library-location-local"), Some(icons.hard_drive())),
        (i18n.t("library-tab-live"), Some(icons.radio())),
        (i18n.t("library-tab-favorites"), Some(icons.bookmark())),
        (i18n.t("library-location-shared"), Some(icons.monitor())),
        (i18n.t("settings-data-audio-cache"), Some(icons.download())),
    ];
    commands
        .spawn((
            ChildOf(parent),
            LibraryLocations,
            crate::ui::layout::ShellScrollEnd(16.),
            ui_widget::compact_icon_tab_bar(entries.into_iter().collect(), index),
            ClassList::new("ordinary-library-locations"),
            WidthLayout(|node, _| {
                node.flex_direction = FlexDirection::Column;
                node.align_items = AlignItems::Stretch;
                node.row_gap = px(4);
                node.width = percent(100);
                node.overflow = Overflow::scroll_y();
            }),
        ))
        .id()
}

#[cfg(test)]
mod retained_list_tests;
