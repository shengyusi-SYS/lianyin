//! 歌单列表页面
//!
//! 展示所有歌单的卡片网格，支持新建歌单弹窗。
//! 支持本地/收藏/远程 Tab 切换。
//!
use std::collections::HashSet;

pub(crate) mod card;
#[cfg(test)]
mod cover_contract_tests;
pub(crate) mod favorite_sync_projection;
mod import_batch;
mod import_dialog;
mod loaders;
mod observers;

use crate::plugin::{
    AsyncTask,
    back_navigation::{BackTarget, BackTargetFamily},
    svg_icon::ResSvgIcons,
};
use crate::router_setup::*;
use crate::ui::view::content_actions::{ContentActionOrigin, RequestMusiclistImport};
use crate::ui::view::musiclist_detail_dialog;
use crate::ui::viewport::{ViewportSize, WidthLayout};
use crate::ui::widget::card_grid::{CardGrid, CardGridResponsiveLayout, card_grid_container};
use bevy::prelude::*;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::CreateMusiclistImportDraftReturn;
use lianyin_share::structs::musiclist_display::MusicListDisplayMeta;
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind},
};

use loaders::load_local_musiclists_task;

const MUSICLIST_GRID_DESKTOP_MIN_WIDTH: f32 = 180.0;
const MUSICLIST_GRID_MOBILE_MIN_WIDTH: f32 = 150.0;
const MUSICLIST_GRID_DESKTOP_GAP: f32 = 20.0;
const MUSICLIST_GRID_MOBILE_GAP: f32 = 12.0;

const MUSICLIST_GRID_LAYOUT: CardGridResponsiveLayout = CardGridResponsiveLayout {
    desktop_min_width: MUSICLIST_GRID_DESKTOP_MIN_WIDTH,
    mobile_min_width: MUSICLIST_GRID_MOBILE_MIN_WIDTH,
    desktop_gap: MUSICLIST_GRID_DESKTOP_GAP,
    mobile_gap: MUSICLIST_GRID_MOBILE_GAP,
};

/// 歌单共享开关标记，附带 musiclist_id
#[derive(Component)]
pub struct MlShareSwitch(pub String);

/// 新建歌单事件
#[derive(Event)]
struct OpenCreateMusiclistDialog;

#[derive(Event)]
struct OpenMusiclistImportDialog;

/// 歌单 Tab 内容
#[derive(Component)]
struct MusiclistTabContent;

#[derive(PartialEq, Eq)]
enum MusiclistSection {
    Local,
    Favorites,
    Remote(String),
}

#[derive(Component)]
struct LoadedMusiclistSection(u64);

/// 缓存远程歌单数据
#[derive(Resource, Default)]
pub(super) struct RemoteMusiclistTabData {
    pub(super) tabs: Vec<(String, String, Vec<MusicListDisplayMeta>)>,
}

#[derive(Component)]
struct MusiclistsPageRoot;

#[derive(Resource, Default)]
pub(super) struct MusiclistImportState {
    batch: Option<import_batch::ImportBatch>,
    active_tab: usize,
    pending_draft: Option<CreateMusiclistImportDraftReturn>,
    local_load_generation: u64,
    favorited_load_generation: u64,
    import_dialog_open: bool,
    import_request_close_in_flight: bool,
    import_confirm_in_flight: bool,

    action_origin: Option<ContentActionOrigin>,
}

impl MusiclistImportState {
    /// Confirmation/cleanup and visible committed results belong to this operation,
    /// even if the control that opened the picker has since gone away.
    pub(super) fn owns_completion(&self, origin: ContentActionOrigin) -> bool {
        self.action_origin == Some(origin)
            && (self.import_confirm_in_flight
                || self.import_request_close_in_flight
                || self.batch.as_ref().is_some_and(|batch| batch.has_committed_result()))
    }

    fn bump_local_load_generation(&mut self) -> u64 {
        self.local_load_generation = self.local_load_generation.wrapping_add(1);
        self.local_load_generation
    }
}

#[derive(Resource, Default)]
struct FavoriteMusiclistManualSyncUiState {
    in_flight: HashSet<String>,
}

impl FavoriteMusiclistManualSyncUiState {
    fn reconcile_favorites<'a, I>(&mut self, favorites: I)
    where
        I: IntoIterator<Item = &'a str>,
    {
        let current_ids: HashSet<String> = favorites.into_iter().map(ToOwned::to_owned).collect();

        self.in_flight.retain(|id| current_ids.contains(id));
    }
}

pub(crate) struct MusiclistsBackQueries {
    create: QueryState<Entity, With<observers::CreateMusiclistDialogOverlay>>,
    import: QueryState<Entity, With<import_dialog::MusiclistImportDialogOverlay>>,
}

impl FromWorld for MusiclistsBackQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            create: world.query_filtered(),
            import: world.query_filtered(),
        }
    }
}

impl MusiclistsBackQueries {
    pub(crate) fn resolve(&mut self, world: &World) -> [Option<BackTarget>; 2] {
        [
            BackTarget::from_private(
                BackTargetFamily::CreateMusiclistDialog,
                observers::resolve_create_musiclist_private_back_with_query(world, &mut self.create),
            ),
            BackTarget::from_private(
                BackTargetFamily::ImportMusiclistDialog,
                import_dialog::resolve_import_musiclist_private_back_with_query(world, &mut self.import),
            ),
        ]
    }
}

pub(crate) fn trigger_musiclists_private_back(world: &mut World, family: BackTargetFamily) -> bool {
    match family {
        BackTargetFamily::CreateMusiclistDialog => {
            observers::trigger_create_musiclist_private_back(world);
            true
        }
        BackTargetFamily::ImportMusiclistDialog => {
            import_dialog::trigger_import_musiclist_private_back(world);
            true
        }
        _ => false,
    }
}

#[derive(Resource, Default)]
pub(crate) struct MusiclistRows(pub bool);

fn view_action(
    rows: bool,
    i18n: &crate::i18n::I18n,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
) -> (String, bevy_resvg::prelude::UiSvg) {
    if rows {
        (i18n.t("musiclist-view-covers"), icons.layout_grid())
    } else {
        (i18n.t("musiclist-view-list"), icons.list())
    }
}

fn switch_display(
    event: On<TapActivate>,
    mut pages: Query<&mut ClassList, With<MusiclistsPageRoot>>,
    mut saved: ResMut<MusiclistRows>,
    i18n: Res<crate::i18n::I18n>,
    icons: Res<ResSvgIcons>,
    mut buttons: Query<(&Children, &mut bevy::a11y::AccessibilityNode)>,
    mut commands: Commands,
) {
    use lianyin_share::structs::invoke::SetFrontendSettingsInvoke;

    let Ok((children, mut accessible)) = buttons.get_mut(event.entity) else {
        return;
    };
    let rows = !saved.0;
    saved.0 = rows;
    let (label, icon) = view_action(rows, &i18n, &icons.icons);
    accessible.set_label(label);
    commands.entity(children[0]).insert(icon);
    for mut classes in &mut pages {
        if rows {
            classes.add("musiclist-rows");
        } else {
            classes.remove("musiclist-rows");
        }
    }
    commands.trigger(super::settings::remember_layout(
        SetFrontendSettingsInvoke::MusiclistRows(rows),
    ));
}

pub struct MusiclistsPlugin;
impl Plugin for MusiclistsPlugin {
    fn build(&self, app: &mut App) {
        super::browse_refresh::install(app);
        app.init_resource::<MusiclistRows>()
            .init_resource::<RemoteMusiclistTabData>()
            .init_resource::<MusiclistImportState>()
            .init_resource::<FavoriteMusiclistManualSyncUiState>()
            .init_resource::<observers::CreateMusiclistDialogState>()
            .init_resource::<observers::RemoteMusiclistCardActionState>()
            .init_resource::<musiclist_detail_dialog::MusiclistDetailDialogState>()
            .init_resource::<musiclist_detail_dialog::FavoritedDetailReadState>()
            .init_resource::<musiclist_detail_dialog::MusiclistDetailSaveState>()
            .init_resource::<musiclist_detail_dialog::MusiclistDetailActionState>()
            .add_observer(observers::open_create_dialog)
            .add_observer(observers::on_musiclist_card_click)
            .add_observer(observers::on_remote_musiclist_card_click)
            .add_observer(observers::block_musiclist_card_control_press)
            .add_observer(observers::block_musiclist_card_control_click)
            .add_observer(observers::block_musiclist_card_control_release)
            .add_observer(observers::dismiss_create_dialog)
            .add_observer(import_batch::on_directory_selected)
            .add_systems(Update, import_batch::sync_dialog)
            .add_observer(import_dialog::open_import_dialog)
            .add_observer(import_dialog::request_close_import_dialog)
            .add_observer(import_dialog::close_import_dialog_for_destroyed_owner)
            .add_observer(import_dialog::dismiss_import_dialog)
            .add_observer(observers::on_remote_musiclists_changed)
            .add_observer(observers::on_musiclist_tab_changed)
            .add_observer(observers::on_musiclist_changed)
            .add_observer(observers::on_favorited_content_changed)
            .add_observer(musiclist_detail_dialog::on_open_musiclist_detail_dialog)
            .add_observer(musiclist_detail_dialog::on_favorited_detail_changed)
            .add_observer(musiclist_detail_dialog::on_musiclist_detail_tab_changed)
            .add_observer(musiclist_detail_dialog::on_export_directory_selected)
            .add_observer(musiclist_detail_dialog::on_musiclist_cover_selected)
            .add_observer(observers::on_import_file_selected)
            .add_observer(crate::ui::view::musiclist_detail_dialog::on_ml_share_toggle);
    }
}

pub(crate) fn musiclist_card_grid_container(is_mobile: bool) -> impl Bundle {
    card_grid_container(MUSICLIST_GRID_LAYOUT, is_mobile)
}

fn catalog_musiclist_columns(node: &mut Node, compact: bool) {
    node.grid_template_columns = if compact {
        vec![RepeatedGridTrack::flex(2, 1.0)]
    } else {
        vec![RepeatedGridTrack::minmax(
            GridTrackRepetition::AutoFill,
            MinTrackSizingFunction::Px(144.0),
            MaxTrackSizingFunction::Fraction(1.0),
        )]
    };
    node.row_gap = Val::Px(if compact { 20.0 } else { 24.0 });
    node.column_gap = Val::Px(if compact { 12.0 } else { 16.0 });
}

fn musiclist_grid(is_mobile: bool) -> impl Bundle {
    let mut node = Node {
        display: Display::Grid,
        align_content: AlignContent::Start,
        align_items: AlignItems::Start,
        width: Val::Percent(100.0),
        flex_shrink: 0.0,
        ..default()
    };
    catalog_musiclist_columns(&mut node, is_mobile);
    (
        CardGrid,
        Name::new("card_grid"),
        ClassList::new("musiclist-grid"),
        node,
        WidthLayout(|node, viewport| catalog_musiclist_columns(node, viewport < ViewportSize::Small)),
    )
}

fn musiclist_viewport() -> impl Bundle {
    (
        MusiclistTabContent,
        super::music::catalog_scroll_style(),
        crate::ui::layout::ShellScrollEnd(24.0),
        ui_widget::SmoothScroll,
        ScrollPosition::default(),
        bevy_ui_router::prelude::RouteScroll::new("body")
            .with_restore_policy(bevy_ui_router::prelude::RouteScrollRestorePolicy::Explicit),
    )
}

pub(super) fn refresh_scope(world: &World) -> Option<super::browse_refresh::LocalScope> {
    match world.resource::<MusiclistImportState>().active_tab {
        0 => Some(super::browse_refresh::LocalScope::Musiclists),
        1 => Some(super::browse_refresh::LocalScope::Favorites),
        _ => None,
    }
}

pub(super) fn remote_endpoint(world: &World) -> Option<String> {
    let index = world
        .get_resource::<MusiclistImportState>()?
        .active_tab
        .checked_sub(2)?;
    world
        .get_resource::<RemoteMusiclistTabData>()?
        .tabs
        .get(index)
        .map(|(id, _, _)| id.clone())
}

pub(super) fn refresh_version(world: &World, scope: super::browse_refresh::LocalScope) -> u64 {
    let state = world.resource::<MusiclistImportState>();
    match scope {
        super::browse_refresh::LocalScope::Musiclists => state.local_load_generation,
        super::browse_refresh::LocalScope::Favorites => state.favorited_load_generation,
        super::browse_refresh::LocalScope::Library | super::browse_refresh::LocalScope::LibraryFavorites => {
            unreachable!("musiclists local scope")
        }
    }
}

pub(super) fn refresh_task(world: &mut World, scope: super::browse_refresh::LocalScope) -> AsyncTask {
    let mut state = world.resource_mut::<MusiclistImportState>();
    match scope {
        super::browse_refresh::LocalScope::Musiclists => load_local_musiclists_task(state.bump_local_load_generation()),
        super::browse_refresh::LocalScope::Favorites => {
            state.favorited_load_generation = state.favorited_load_generation.wrapping_add(1);
            loaders::load_favorited_musiclists_task(state.favorited_load_generation)
        }
        super::browse_refresh::LocalScope::Library | super::browse_refresh::LocalScope::LibraryFavorites => {
            unreachable!("musiclists local scope")
        }
    }
}

/// 歌单 Tab 栏容器
#[derive(Component)]
pub(super) struct MusiclistTabBar;

pub fn build(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    info!("Navigated to Musiclists View");
    let icons_arc = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let rows = world.get_resource::<MusiclistRows>().is_some_and(|mode| mode.0);
    let container_id = world
        .spawn((
            ChildOf(parent),
            MusiclistsPageRoot,
            Name::new("musiclists_page"),
            if rows {
                ClassList::new("musiclist-rows")
            } else {
                ClassList::default()
            },
            super::music::catalog_workspace(),
        ))
        .id();
    let mut commands = world.commands();

    let (switch_label, switch_icon) = view_action(rows, &i18n, &icons_arc);
    let title = i18n.t("musiclist-title");
    let import_label = i18n.t("button-import");
    let new_label = i18n.t("musiclist-create");
    let local_tab = i18n.t("library-tab-local");
    let favorites_tab = i18n.t("musiclist-tab-favorites");

    let content = (
        Name::new("musiclists_content"),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            min_height: Val::Px(0.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            parent.spawn((
                Name::new("musiclists_header"),
                super::music::catalog_header(),
                children![
                    super::music::catalog_back(&i18n, &icons_arc),
                    (
                        super::music::catalog_heading(),
                        children![super::music::catalog_title(title)],
                    ),
                    (
                        Node::default(),
                        ClassList::new("ordinary-catalog-toolbar"),
                        children![
                            (
                                ds::labelled_button(
                                    import_label,
                                    ButtonKind::Secondary,
                                    Some(icons_arc.folder_open()),
                                ),
                                bevy::ui_widgets::observe(|ev: On<TapActivate>, mut commands: Commands| {
                                    commands.trigger(RequestMusiclistImport {
                                        owner: ev.event_target(),
                                    });
                                }),
                            ),
                            (
                                ds::labelled_button(new_label, ButtonKind::Primary, Some(icons_arc.plus())),
                                bevy::ui_widgets::observe(|_: On<TapActivate>, mut commands: Commands| {
                                    commands.trigger(OpenCreateMusiclistDialog);
                                }),
                            ),
                        ],
                    ),
                ],
            ));
            parent.spawn((
                super::music::catalog_tab_row(),
                ClassList::new("musiclist-tabs"),
                children![
                    (
                        MusiclistTabBar,
                        Node {
                            min_width: Val::ZERO,
                            ..default()
                        },
                        children![ui_widget::compact_tab_bar(
                            &[local_tab.as_str(), favorites_tab.as_str()],
                            0
                        )],
                    ),
                    (
                        Name::new("musiclist-view-toggle"),
                        ds::icon_button_root(switch_label, ButtonKind::Ghost),
                        Node::default(),
                        children![ds::button_icon(switch_icon)],
                        bevy::ui_widgets::observe(switch_display),
                    ),
                ],
            ));

            let frame = parent.spawn(ui_widget::scroll_viewport_frame()).id();
            let viewport = parent
                .world_mut()
                .spawn((
                    ChildOf(frame),
                    musiclist_viewport(),
                    super::browse_refresh::RefreshOwner(container_id),
                ))
                .id();
            parent
                .world_mut()
                .spawn((ChildOf(frame), ui_widget::scrollbar(viewport)));
            super::browse_refresh::indicator(parent.world_mut(), container_id, frame, viewport);
        })),
    );

    commands.entity(container_id).insert(Children::spawn(Spawn(content)));

    // 每次通过导航进入页面都从本地 Tab 开始，并等待本次入页请求重建远程 Tab。
    drop(commands);
    {
        let mut import_state = world.resource_mut::<MusiclistImportState>();
        import_state.active_tab = 0;
    }
    world.resource_mut::<RemoteMusiclistTabData>().tabs.clear();

    super::browse_refresh::attach(world, container_id, super::browse_refresh::BrowseKind::Musiclists);
    container_id
}

#[cfg(test)]
mod manual_sync_state_tests {
    use super::FavoriteMusiclistManualSyncUiState;

    #[test]
    fn manual_sync_state_reconcile_prunes_missing_favorites() {
        let mut state = FavoriteMusiclistManualSyncUiState::default();
        state.in_flight.insert("gone".to_string());
        state.in_flight.insert("kept".to_string());

        let current = ["kept"];
        state.reconcile_favorites(current);

        assert!(!state.in_flight.contains("gone"));
        assert!(state.in_flight.contains("kept"));
    }

    #[test]
    fn manual_sync_state_reconcile_keeps_current_favorites_in_flight() {
        let mut state = FavoriteMusiclistManualSyncUiState::default();
        state.in_flight.insert("favorite".to_string());

        state.reconcile_favorites(["favorite"]);

        assert!(state.in_flight.contains("favorite"));
    }
}

#[cfg(test)]
mod tests {
    use crate::router_setup::PageArgs;
    use bevy::{asset::AssetPlugin, prelude::*};

    use super::{
        MUSICLIST_GRID_DESKTOP_GAP, MUSICLIST_GRID_MOBILE_GAP, MUSICLIST_GRID_MOBILE_MIN_WIDTH, MusiclistImportState,
        MusiclistsPlugin, RemoteMusiclistTabData, build, musiclist_card_grid_container,
    };
    use crate::{i18n::build_i18n, plugin::svg_icon::SvgIconPlugin};

    #[tokio::test]
    async fn shared_catalog_refresh_musiclists_projects_sources_before_selected_catalog_read() {
        // T2: production builder, relationship observer and Tab activation; only Invoke IO is synthetic.
        use crate::{invoke_sender::InvokeSender, plugin::AsyncTask};
        use lianyin_share::structs::invoke::{DiscoveredClientInfo, Ivk, RemoteBrowseAvailability};
        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            SvgIconPlugin,
            MusiclistsPlugin,
        ))
        .insert_resource(build_i18n("en"))
        .insert_resource(crate::ui::viewport::ViewportSize::Medium)
        .init_resource::<Tasks>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            if let Some(job) = event.0.take() {
                tasks.0.push(AsyncTask(Some(job)));
            }
        });
        let parent = app.world_mut().spawn_empty().id();
        let owner = build(app.world_mut(), parent, &PageArgs::new());
        app.world_mut().flush();
        let mut initial = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(initial.len(), 1, "unselected sources never read directories");
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let local = tokio::spawn(initial.remove(0).0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetMusiclistsMeta(reply) = rx.recv().await.unwrap() else {
            panic!("local list");
        };
        reply.send(Ok(Vec::new())).unwrap();
        local.await.unwrap().unwrap().apply(app.world_mut());
        let mut info: DiscoveredClientInfo = serde_json::from_value(serde_json::json!({
            "endpoint_id": "new-source", "display_name": "Source", "device_type": "Desktop", "is_reachable": true
        }))
        .unwrap();
        info.browse_availability = RemoteBrowseAvailability::Ready { publication: 1 };
        info.relationship_view.facts.effective_remote_permissions =
            Some(lianyin_share::structs::permission::Permissions::LIB_READ_META);
        let publish = |app: &mut App, info: DiscoveredClientInfo| {
            app.world_mut()
                .trigger(crate::ui::ui_event::NetworkRelationshipsRefreshed {
                    clients: vec![info].into(),
                    refresh_pending: false,
                    read: Default::default(),
                });
            app.world_mut().flush();
        };
        publish(&mut app, info.clone());
        assert_eq!(app.world().resource::<RemoteMusiclistTabData>().tabs[0].0, "new-source");
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "new source publishes its entry without a directory request"
        );
        let bar = app
            .world_mut()
            .query_filtered::<&Children, With<super::MusiclistTabBar>>()
            .single(app.world())
            .unwrap()[0];
        app.world_mut().trigger(ui_widget::TabChanged {
            tab_bar_entity: bar,
            index: 2,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let pending = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetRemoteSharedMusiclists(reply, params) = rx.recv().await.unwrap() else {
            panic!("selected catalogue");
        };
        assert_eq!(params.endpoint_id.as_deref(), Some("new-source"));
        info.display_name = "Renamed".into();
        publish(&mut app, info.clone());
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "a name change only updates the label"
        );
        info.browse_availability = RemoteBrowseAvailability::Offline;
        publish(&mut app, info);
        assert!(app.world().resource::<RemoteMusiclistTabData>().tabs.is_empty());
        reply
            .send(Ok(vec![lianyin_share::structs::emit::RemoteEndpointContent {
                endpoint_id: "new-source".into(),
                display_name: "Stale name".into(),
                items: Ok(Vec::new()),
            }]))
            .unwrap();
        pending.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world().resource::<RemoteMusiclistTabData>().tabs.is_empty(),
            "late content cannot restore a removed source"
        );
        assert_eq!(app.world().resource::<MusiclistImportState>().active_tab, 0);
        assert!(
            app.world()
                .get::<super::super::browse_refresh::BrowseRefresh>(owner)
                .is_some()
        );
    }

    #[test]
    fn musiclist_grid_container_uses_mobile_contract() {
        let mut world = World::default();
        let entity = world.spawn(musiclist_card_grid_container(true)).id();

        let node = world.entity(entity).get::<Node>().expect("musiclist grid node");
        assert_eq!(node.overflow, Overflow::scroll_y());
        assert_eq!(node.row_gap, Val::Px(MUSICLIST_GRID_MOBILE_GAP));
        assert_eq!(node.column_gap, Val::Px(MUSICLIST_GRID_MOBILE_GAP));
        assert_eq!(
            node.grid_template_columns,
            vec![RepeatedGridTrack::minmax(
                GridTrackRepetition::AutoFill,
                MinTrackSizingFunction::Px(MUSICLIST_GRID_MOBILE_MIN_WIDTH),
                MaxTrackSizingFunction::Fraction(1.0),
            )],
        );
    }

    #[test]
    fn musiclist_grid_container_keeps_desktop_gap() {
        let mut world = World::default();
        let entity = world.spawn(musiclist_card_grid_container(false)).id();

        let node = world.entity(entity).get::<Node>().expect("musiclist grid node");
        assert_eq!(node.row_gap, Val::Px(MUSICLIST_GRID_DESKTOP_GAP));
        assert_eq!(node.column_gap, Val::Px(MUSICLIST_GRID_DESKTOP_GAP));
    }

    // T2: route build、资源状态与异步任务触发必须协作，无法只用纯状态转换覆盖。
    #[test]
    fn remote_musiclist_tab_lifecycle_route_entry_resets_previous_remote_session() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(bevy::scene::ScenePlugin)
            .add_plugins(SvgIconPlugin)
            .add_plugins(MusiclistsPlugin)
            .insert_resource(build_i18n("en"));

        app.world_mut().resource_mut::<MusiclistImportState>().active_tab = 2;
        app.world_mut().resource_mut::<RemoteMusiclistTabData>().tabs =
            vec![("endpoint-a".to_string(), "Endpoint A".to_string(), Vec::new())];
        let parent = app.world_mut().spawn_empty().id();
        build(app.world_mut(), parent, &PageArgs::new());

        assert_eq!(app.world().resource::<MusiclistImportState>().active_tab, 0);
        assert!(app.world().resource::<RemoteMusiclistTabData>().tabs.is_empty());
    }
}

mod retained_cards;
