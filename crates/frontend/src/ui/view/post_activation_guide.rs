//! Activated 后的一次性使用向导宿主。
//!
//! 本模块只持有会话内意图、步骤 reducer 与根 UI host。它不改变 SetupHost、
//! Activated 生命周期或主页路由，也不持久化任何完成状态。

pub(crate) mod state;

use super::pending_requests::{PendingRead, PendingReads};
use crate::router_setup::*;

use crate::router_setup::PageNavigationState;
use crate::ui::viewport::ViewportSize;
use bevy::{
    ecs::{spawn::Spawn, world::CommandQueue},
    input_focus::{AutoFocus, InputFocus, tab_navigation::TabGroup},
    prelude::*,
};
use lianyin_share::structs::{
    commercial_authorization::CommercialAccessView,
    invoke::{GetLibraryInvoke, InvokeSenderTrait, ParentFilter},
    library::Library,
    musiclist_display::MusicListDisplayMeta,
};
use tracing::warn;
use ui_widget::{TapActivate, ThemeTextColor, ThemedText, tokens};

use crate::{
    lifecycle::{GuiLifecycleState, SetupPhaseResource},
    plugin::{AsyncTask, safe_area::SafeAreaFrame},
    router_setup::R_HOME,
    ui::{
        ui_event::{NetworkRelationshipsRefreshed, PendingRequestsChanged},
        view::{
            content_actions::{
                AddLibraryActionSucceeded, MusiclistImportActionSucceeded, RequestAddLibrary, RequestMusiclistImport,
            },
            musiclists::{
                card::{MusiclistCardDisplayData, musiclist_card_display_data, onboarding_local_musiclist_card_bundle},
                musiclist_card_grid_container,
            },
            settings,
        },
        widget::lib_item::WidgetLibItem,
    },
};

use self::state::{GuideStep, PostActivationGuideState};
use super::setup::frame::{self, SetupStep};

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PostActivationGuideRequested {
    pub(crate) activation_generation: u64,
}

#[derive(Component, Debug)]
pub(crate) struct PostActivationGuideHost;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
struct PostActivationGuidePage {
    step: GuideStep,
    generation: u64,
}

#[derive(Component)]
struct GuideCommercialTarget;

#[derive(Component)]
struct GuideRemoteClientsTarget;

#[derive(Component)]
struct GuideLibraryListTarget;

#[derive(Component)]
struct GuideMusiclistsListTarget;

#[derive(Component)]
struct GuideDevicesViewport;

#[derive(Component)]
enum GuideActivationElement {
    LocalActivation,
    PairingStatus,
    RemoteTitle,
}

#[derive(Component)]
struct GuideContentAction;

#[derive(Component)]
struct GuideCompleteAction;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
enum GuideContentLoadStatus {
    Loading,
    Ready,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuideContentLoadApplication {
    RenderReady,
    RenderInitialError,
    PreserveReady,
}

#[derive(Component, Default)]
struct GuideRefreshGeneration {
    value: u64,
    in_flight: Option<u64>,
    dirty: bool,
    confirmed_clients: Option<(
        crate::ui::ui_event::ClientSnapshot,
        crate::display_invalidation::DisplayRead,
    )>,
}

impl GuideRefreshGeneration {
    fn advance(&mut self) -> u64 {
        self.value = self.value.wrapping_add(1);
        self.value
    }

    fn is_current(&self, generation: u64) -> bool {
        self.value == generation
    }
}

#[derive(Component)]
struct GuideRemoteHostGeneration(u64);

#[derive(Event)]
struct ReloadGuideLibraries;

#[derive(Event)]
struct ReloadGuideMusiclists;

fn should_preserve_ready_remote_failure(preserve_ready: bool, clients_failed: bool, current_ready: bool) -> bool {
    preserve_ready && clients_failed && current_ready
}

#[derive(Resource, Default)]
struct PostActivationGuideSession {
    render_generation: u64,
}

pub(crate) struct PostActivationGuidePlugin;

impl Plugin for PostActivationGuidePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PostActivationGuideSession>()
            .add_systems(
                Update,
                (
                    sync_post_activation_guide_host,
                    sync_post_activation_guide_content,
                    sync_guide_activation_view,
                )
                    .chain()
                    .after(PageNavigationSet::Published),
            )
            .add_observer(on_reload_guide_libraries)
            .add_observer(on_reload_guide_musiclists)
            .add_observer(on_pending_requests_changed_guide::<PendingRequestsChanged>)
            .add_observer(on_pending_requests_changed_guide::<settings::RefreshPendingArea>)
            .add_observer(on_reload_remote_clients_guide)
            .add_observer(on_guide_add_library_succeeded)
            .add_observer(on_guide_musiclist_import_succeeded)
            .add_systems(OnEnter(GuiLifecycleState::ShuttingDown), clear_post_activation_guide)
            .add_observer(on_network_relationships_refreshed_guide)
            .add_observer(on_post_activation_guide_host_removed);
    }
}

fn sync_post_activation_guide_host(
    lifecycle: Res<State<GuiLifecycleState>>,
    requested: Option<Res<PostActivationGuideRequested>>,
    setup_phase: Res<SetupPhaseResource>,
    router: Res<PageNavigationState>,
    safe_frames: Query<Entity, (With<crate::ui::layout::ShellSafeAreaFrame>, With<SafeAreaFrame>)>,
    hosts: Query<Entity, With<PostActivationGuideHost>>,
    mut commands: Commands,
) {
    let Some(requested) = requested else {
        for host in &hosts {
            commands.entity(host).despawn();
        }
        commands.remove_resource::<PostActivationGuideState>();
        return;
    };

    let ready = *lifecycle.get() == GuiLifecycleState::Activated
        && requested.activation_generation == setup_phase.generation
        && router.current().is_some_and(|frame| frame.route_id == R_HOME);
    if !ready {
        if !hosts.is_empty() {
            for host in &hosts {
                commands.entity(host).despawn();
            }
            commands.remove_resource::<PostActivationGuideRequested>();
            commands.remove_resource::<PostActivationGuideState>();
        }
        return;
    }
    if !hosts.is_empty() {
        return;
    }

    let Ok(safe_frame) = safe_frames.single() else {
        return;
    };

    commands.insert_resource(PostActivationGuideState::start_with_music());
    commands.insert_resource(PostActivationGuideSession::default());
    commands.spawn((
        ChildOf(safe_frame),
        PostActivationGuideHost,
        Name::new("post_activation_guide"),
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        GlobalZIndex(40),
        TabGroup::modal(),
        ui_widget::ThemeBackgroundColor(ui_widget::tokens::WINDOW_BG),
        ui_widget::ThemeFontColor(ui_widget::tokens::TEXT_PRIMARY),
    ));
}

fn sync_post_activation_guide_content(
    world: &mut World,
    mut hosts: Local<QueryState<Entity, With<PostActivationGuideHost>>>,
    mut pages: Local<QueryState<&'static PostActivationGuidePage, With<ChildOf>>>,
) {
    let Ok(host) = hosts.single(world) else {
        return;
    };
    if !world.contains_resource::<crate::i18n::I18n>()
        || !world.contains_resource::<crate::plugin::svg_icon::ResSvgIcons>()
        || !settings::onboarding_hosts_ready(world)
    {
        return;
    }

    let step = world.resource::<PostActivationGuideState>().current();
    if step == GuideStep::Devices {
        ensure_guide_remote_host(world);
    }
    let rendered_step = pages.iter(world).find(|page| page.step == step).map(|page| page.step);
    if rendered_step == Some(step) {
        return;
    }

    teardown_guide_page(world);
    let generation = {
        let mut session = world.resource_mut::<PostActivationGuideSession>();
        session.render_generation = session.render_generation.wrapping_add(1);
        session.render_generation
    };
    spawn_guide_page(world, host, step, generation);
}

#[derive(Clone, Copy, PartialEq)]
struct GuideActivationView {
    local_activation: Display,
    pairing_status: Display,
    remote_title_key: &'static str,
}

fn guide_activation_view(world: &World) -> GuideActivationView {
    let active = settings::onboarding_commercial_access(world) == Some(CommercialAccessView::Active);
    GuideActivationView {
        local_activation: guide_display(!active),
        pairing_status: guide_display(active),
        remote_title_key: if active {
            "post-guide-pairing"
        } else {
            "settings-network-remote-clients"
        },
    }
}

fn sync_guide_activation_view(
    world: &mut World,
    mut elements: Local<QueryState<(&GuideActivationElement, &mut Node, Option<&mut Text>)>>,
    mut previous: Local<Option<GuideActivationView>>,
) {
    let view = guide_activation_view(world);
    if *previous == Some(view) {
        return;
    }
    let Some(i18n) = world.get_resource::<crate::i18n::I18n>().cloned() else {
        return;
    };
    *previous = Some(view);
    for (element, mut node, title) in elements.iter_mut(world) {
        let display = match element {
            GuideActivationElement::LocalActivation => view.local_activation,
            GuideActivationElement::PairingStatus => view.pairing_status,
            GuideActivationElement::RemoteTitle => {
                if let Some(mut title) = title {
                    title.set_if_neq(Text::new(i18n.t(view.remote_title_key)));
                }
                continue;
            }
        };
        if node.display != display {
            node.display = display;
        }
    }
}

fn guide_display(visible: bool) -> Display {
    if visible { Display::Flex } else { Display::None }
}

fn teardown_guide_page(world: &mut World) {
    let commercial_targets = world
        .query_filtered::<Entity, With<GuideCommercialTarget>>()
        .iter(world)
        .collect::<Vec<_>>();
    for target in commercial_targets {
        settings::deactivate_onboarding_commercial_target(world, target);
    }
    let remote_targets = world
        .query_filtered::<Entity, With<GuideRemoteClientsTarget>>()
        .iter(world)
        .collect::<Vec<_>>();
    for target in remote_targets {
        settings::deactivate_onboarding_remote_clients_host(world, target);
    }
    let hosts = world
        .query_filtered::<Entity, With<PostActivationGuideHost>>()
        .iter(world)
        .collect::<Vec<_>>();
    for host in hosts {
        if let Ok(mut entity) = world.get_entity_mut(host) {
            entity.despawn_children();
        }
    }
}

fn spawn_guide_page(world: &mut World, host: Entity, step: GuideStep, generation: u64) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let workflow_step = match step {
        GuideStep::Library => SetupStep::Music,
        GuideStep::Devices => SetupStep::Devices,
    };
    let frame = frame::spawn(world, host, &i18n, workflow_step);
    let page = frame.page;
    world.entity_mut(page).insert((
        PostActivationGuidePage { step, generation },
        Name::new("post_activation_guide_page"),
    ));
    let body_parent = if step == GuideStep::Devices {
        world
            .spawn((
                ChildOf(page),
                GuideDevicesViewport,
                ui_widget::scroll_viewport_frame(),
                crate::ui::viewport::WidthLayout(|node, _| {
                    node.flex_grow = 0.0;
                }),
            ))
            .id()
    } else {
        page
    };
    let body = world
        .spawn((
            ChildOf(body_parent),
            Name::new("post_activation_guide_body"),
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 1.0,
                min_height: Val::Px(0.0),
                overflow: Overflow::hidden(),
                ..default()
            },
        ))
        .id();
    let footer = world
        .spawn((
            ChildOf(page),
            Name::new("post_activation_guide_footer"),
            frame::footer(if step == GuideStep::Library {
                JustifyContent::FlexEnd
            } else {
                JustifyContent::SpaceBetween
            }),
        ))
        .id();

    match step {
        GuideStep::Devices => spawn_devices_page(world, body, footer, generation, icons, i18n),
        GuideStep::Library => {
            spawn_guide_exit_button(world, frame.actions, i18n.t("post-guide-enter-home"), false);
            spawn_library_page(world, page, body, footer, generation, icons, i18n);
        }
    }
}

fn spawn_content_action(
    world: &mut World,
    body: Entity,
    owner: Entity,
    icon: bevy_resvg::prelude::UiSvg,
    label: String,
    request: fn(&mut World, Entity),
) {
    let button = world
        .spawn((
            ChildOf(body),
            AutoFocus,
            (
                ui_widget::design_system::touch_button(
                    (label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    Some(icon),
                ),
                GuideContentAction,
            ),
        ))
        .id();
    world
        .entity_mut(button)
        .observe(move |_trigger: On<TapActivate>, mut commands: Commands| {
            commands.queue(move |world: &mut World| request(world, owner));
        });
}

fn request_add_library(world: &mut World, owner: Entity) {
    world.commands().trigger(RequestAddLibrary {
        owner,
        network_mount: false,
    });
}

fn request_musiclist_import(world: &mut World, owner: Entity) {
    world.commands().trigger(RequestMusiclistImport { owner });
}

#[derive(Component)]
struct GuideImportSection;

#[derive(Component)]
struct GuideImportNeedsLibrary;

fn spawn_library_page(
    world: &mut World,
    page: Entity,
    body: Entity,
    footer: Entity,
    generation: u64,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    world.entity_mut(body).insert((
        Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 1.0,
            min_height: Val::Px(0.0),
            row_gap: px(20),
            padding: UiRect::all(px(4)),
            overflow: Overflow {
                y: OverflowAxis::Scroll,
                ..default()
            },
            ..default()
        },
        ui_widget::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
    ));
    let library_section = world
        .spawn((
            ChildOf(body),
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                row_gap: px(12),
                ..default()
            },
        ))
        .id();
    let library_header = spawn_music_section_header(
        world,
        library_section,
        i18n.t(if cfg!(target_os = "ios") {
            "post-guide-music-sources"
        } else {
            "post-guide-library-heading"
        }),
    );
    #[cfg(target_os = "ios")]
    let library_actions = world
        .spawn((
            ChildOf(library_header),
            bevy_flair::prelude::ClassList::new("guide-source-actions"),
            Node {
                align_items: AlignItems::Center,
                column_gap: Val::Px(8.0),
                ..default()
            },
            crate::ui::viewport::WidthLayout(|node, viewport| {
                node.width = if viewport < ViewportSize::Medium {
                    Val::Percent(100.0)
                } else {
                    Val::Auto
                };
            }),
        ))
        .id();
    #[cfg(not(target_os = "ios"))]
    let library_actions = library_header;
    spawn_content_action(
        world,
        library_actions,
        page,
        icons.folder_plus(),
        i18n.t("home-action-add-library"),
        request_add_library,
    );
    #[cfg(target_os = "ios")]
    spawn_content_action(
        world,
        library_actions,
        page,
        icons.upload(),
        i18n.t("ios-import-files"),
        |world, owner| {
            world.trigger(super::content_actions::RequestImportAudio { owner });
        },
    );
    world.spawn((
        ChildOf(library_section),
        GuideLibraryListTarget,
        GuideRefreshGeneration::default(),
        GuideContentLoadStatus::Loading,
        PostActivationGuidePage {
            step: GuideStep::Library,
            generation,
        },
        Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            ..default()
        },
        children![(
            Text::new(i18n.t("loading")),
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
        )],
    ));
    let import = world
        .spawn((
            ChildOf(body),
            GuideImportSection,
            Node {
                display: Display::None,
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                row_gap: Val::Px(12.0),
                ..default()
            },
        ))
        .id();
    let import_header = spawn_music_section_header(world, import, i18n.t("post-guide-playlists-heading"));
    spawn_content_action(
        world,
        import_header,
        page,
        icons.upload(),
        i18n.t("home-action-import-musiclist"),
        request_musiclist_import,
    );
    let is_mobile = world
        .get_resource::<ViewportSize>()
        .is_some_and(|breakpoint| *breakpoint < ViewportSize::Medium);
    world.spawn((
        ChildOf(import),
        GuideMusiclistsListTarget,
        GuideRefreshGeneration::default(),
        GuideContentLoadStatus::Loading,
        PostActivationGuidePage {
            step: GuideStep::Library,
            generation,
        },
        musiclist_card_grid_container(is_mobile),
    ));
    world.spawn((
        ChildOf(library_section),
        GuideImportNeedsLibrary,
        Node {
            display: Display::None,
            ..default()
        },
        Text::new(i18n.t("post-guide-import-needs-library")),
        ThemedText,
        TextFont {
            font_size: bevy::text::FontSize::Px(13.0),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_MUTED),
    ));
    world.commands().trigger(ReloadGuideLibraries);
    world.commands().trigger(ReloadGuideMusiclists);

    world
        .spawn((
            ChildOf(footer),
            ui_widget::design_system::touch_button(
                (i18n.t("post-guide-devices-title")).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                Some(icons.chevron_right()),
            ),
        ))
        .observe(|_: On<TapActivate>, mut commands: Commands| {
            commands.queue(|world: &mut World| {
                if let Some(mut state) = world.get_resource_mut::<PostActivationGuideState>() {
                    state.enter_devices();
                }
            });
        });
}

fn spawn_music_section_header(world: &mut World, parent: Entity, title: String) -> Entity {
    world
        .spawn((
            ChildOf(parent),
            Node {
                flex_shrink: 0.0,
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                ..default()
            },
            children![(
                Text::new(title),
                ThemedText,
                TextFont {
                    font_size: bevy::text::FontSize::Px(16.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                }
            )],
        ))
        .id()
}

fn spawn_guide_exit_button(world: &mut World, parent: Entity, label: String, primary: bool) {
    use ui_widget::design_system::ButtonKind;
    let kind = if primary {
        ButtonKind::Primary
    } else {
        ButtonKind::Secondary
    };
    let mut button = world.spawn((
        ChildOf(parent),
        ui_widget::design_system::touch_button(label, kind, None),
        GuideCompleteAction,
    ));
    if primary && let Some(mut classes) = button.get_mut::<bevy_flair::prelude::ClassList>() {
        classes.add("ordinary-guide-finish");
    }
    button.observe(|_: On<TapActivate>, mut commands: Commands| {
        commands.queue(finish_post_activation_guide);
    });
}

fn spawn_back_to_music(world: &mut World, footer: Entity, i18n: &crate::i18n::I18n) {
    let icon = world
        .resource::<crate::plugin::svg_icon::ResSvgIcons>()
        .icons
        .chevron_left();
    world
        .spawn((
            ChildOf(footer),
            ui_widget::design_system::touch_button(
                (i18n.t("post-guide-back-to-music")).into(),
                ui_widget::design_system::ButtonKind::Ghost,
                Some(icon),
            ),
        ))
        .observe(|_: On<TapActivate>, mut state: ResMut<PostActivationGuideState>| {
            state.return_to_music();
        });
}

fn finish_post_activation_guide(world: &mut World) {
    world.remove_resource::<PostActivationGuideRequested>();
    world.remove_resource::<PostActivationGuideState>();
    world.insert_resource(PostActivationGuideSession::default());
    let hosts = world
        .query_filtered::<Entity, With<PostActivationGuideHost>>()
        .iter(world)
        .collect::<Vec<_>>();
    for host in hosts {
        world.entity_mut(host).despawn();
    }
}

fn on_guide_add_library_succeeded(
    event: On<AddLibraryActionSucceeded>,
    state: Option<Res<PostActivationGuideState>>,
    pages: Query<&PostActivationGuidePage>,
    mut commands: Commands,
) {
    if state.is_some_and(|state| state.current() == GuideStep::Library)
        && pages
            .get(event.0.owner)
            .is_ok_and(|page| page.step == GuideStep::Library)
    {
        commands.trigger(ReloadGuideLibraries);
    }
}

fn on_guide_musiclist_import_succeeded(
    event: On<MusiclistImportActionSucceeded>,
    state: Option<Res<PostActivationGuideState>>,
    pages: Query<&PostActivationGuidePage>,
    mut commands: Commands,
) {
    if state.is_some_and(|state| state.current() == GuideStep::Library)
        && pages
            .get(event.0.owner)
            .is_ok_and(|page| page.step == GuideStep::Library)
    {
        commands.trigger(ReloadGuideMusiclists);
    }
}

fn guide_content_result_is_current(
    world: &World,
    target: Entity,
    step: GuideStep,
    generation: u64,
    refresh: u64,
) -> bool {
    world
        .get::<PostActivationGuidePage>(target)
        .is_some_and(|page| page.step == step && page.generation == generation)
        && world
            .get::<GuideRefreshGeneration>(target)
            .is_some_and(|current| current.is_current(refresh))
}

#[derive(Component)]
struct GuideLibraryCard(Library);

impl PartialEq for GuideLibraryCard {
    fn eq(&self, other: &Self) -> bool {
        let left = &self.0;
        let right = &other.0;
        left.meta == right.meta
            && left.stats.music_count == right.stats.music_count
            && left.stats.children_count == right.stats.children_count
            && left.private.is_default == right.private.is_default
            && left.private.is_scanning == right.private.is_scanning
            && left.private.source == right.private.source
            && left.private.external == right.private.external
    }
}

#[derive(Component, PartialEq)]
struct GuideMusiclistCard {
    data: MusiclistCardDisplayData,
    is_mobile: bool,
}

fn reconcile_guide_cards<C: Component + PartialEq>(
    world: &mut World,
    target: Entity,
    items: impl IntoIterator<Item = C>,
    id: impl Fn(&C) -> &str,
    mut spawn_card: impl FnMut(&mut World, &C) -> Entity,
) {
    let previous: Vec<_> = world
        .get::<Children>(target)
        .into_iter()
        .flat_map(Children::iter)
        .collect();
    let mut existing: std::collections::HashMap<_, _> = previous
        .iter()
        .filter_map(|&row| Some((id(world.get::<C>(row)?).to_owned(), row)))
        .collect();
    let ordered: Vec<_> = items
        .into_iter()
        .map(|item| {
            if let Some(row) = existing.remove(id(&item))
                && world.get::<C>(row) == Some(&item)
            {
                return row;
            }
            let row = spawn_card(world, &item);
            world.entity_mut(row).insert((item, ChildOf(target)));
            row
        })
        .collect();
    if previous != ordered {
        let retained: std::collections::HashSet<_> = ordered.iter().copied().collect();
        for row in previous.into_iter().filter(|row| !retained.contains(row)) {
            world.despawn(row);
        }
        world.entity_mut(target).replace_children(&ordered);
    }
}

fn render_guide_library_projection(world: &mut World, target: Entity, libraries: Vec<Library>) {
    // Hiding the internal main library must not prevent importing against tracks it already holds.
    let can_import = libraries
        .iter()
        .any(|library| !library.private.is_default || library.stats.music_count != 0);
    if let Some(section) = world.get::<ChildOf>(target).map(ChildOf::parent) {
        let elements = [
            (
                guide_child::<GuideImportNeedsLibrary>(world, section),
                guide_display(!can_import),
            ),
            (
                world
                    .get::<ChildOf>(section)
                    .and_then(|parent| guide_child::<GuideImportSection>(world, parent.parent())),
                guide_display(can_import || cfg!(target_os = "ios")),
            ),
        ];
        for (child, display) in elements {
            if let Some(child) = child {
                set_guide_content_display(world, child, display);
            }
        }
    }
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let default_path_label = i18n.t("library-default-path");
    let rows = libraries.into_iter().filter(|library| !library.private.is_default);
    reconcile_guide_cards(
        world,
        target,
        rows.map(GuideLibraryCard),
        |row| &row.0.meta.id,
        |world, row| {
            let item = world
                .resource::<WidgetLibItem>()
                .new_readonly(&row.0, &default_path_label, &i18n);
            world.spawn(item).id()
        },
    );
    let has_rows = world
        .get::<Children>(target)
        .is_some_and(|children| !children.is_empty());
    set_guide_content_display(world, target, guide_display(has_rows));
}

fn guide_child<T: Component>(world: &World, parent: Entity) -> Option<Entity> {
    world
        .get::<Children>(parent)?
        .iter()
        .find(|&child| world.get::<T>(child).is_some())
}

fn set_guide_content_display(world: &mut World, entity: Entity, display: Display) {
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != display
    {
        node.display = display;
    }
}

fn render_guide_musiclists_projection(
    world: &mut World,
    target: Entity,
    musiclists: Vec<MusicListDisplayMeta>,
    owner: Option<&str>,
) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let has_musiclists = !musiclists.is_empty();
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let is_mobile = world
        .get_resource::<ViewportSize>()
        .is_some_and(|breakpoint| *breakpoint < ViewportSize::Medium);
    let cards = musiclists.iter().map(|meta| GuideMusiclistCard {
        data: musiclist_card_display_data(meta, &i18n, owner.map(|owner| (owner, meta.music_list.id.as_str()))),
        is_mobile,
    });
    reconcile_guide_cards(
        world,
        target,
        cards,
        |row| &row.data.musiclist_id,
        |world, row| {
            world
                .spawn(onboarding_local_musiclist_card_bundle(
                    row.data.clone(),
                    row.is_mobile,
                    icons.clone(),
                ))
                .id()
        },
    );
    set_guide_content_display(world, target, guide_display(has_musiclists));
}

fn render_guide_content_load_error(world: &mut World, target: Entity) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    set_guide_content_display(world, target, Display::Flex);
    let Ok(mut entity) = world.get_entity_mut(target) else {
        return;
    };
    entity.despawn_children();
    entity.with_children(|parent| {
        parent.spawn((
            Text::new(i18n.t("post-guide-content-load-failed")),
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
        ));
    });
}

fn decide_guide_content_load_application(
    status: GuideContentLoadStatus,
    succeeded: bool,
) -> GuideContentLoadApplication {
    if succeeded {
        GuideContentLoadApplication::RenderReady
    } else if status == GuideContentLoadStatus::Ready {
        GuideContentLoadApplication::PreserveReady
    } else {
        GuideContentLoadApplication::RenderInitialError
    }
}

fn prepare_guide_content_load_application(
    world: &mut World,
    target: Entity,
    succeeded: bool,
) -> Option<GuideContentLoadApplication> {
    let mut status = world.get_mut::<GuideContentLoadStatus>(target)?;
    let application = decide_guide_content_load_application(*status, succeeded);
    match application {
        GuideContentLoadApplication::RenderReady => *status = GuideContentLoadStatus::Ready,
        GuideContentLoadApplication::RenderInitialError => *status = GuideContentLoadStatus::Error,
        GuideContentLoadApplication::PreserveReady => {}
    }
    Some(application)
}

fn apply_guide_library_projection_result(world: &mut World, target: Entity, libraries: Option<Vec<Library>>) {
    let Some(application) = prepare_guide_content_load_application(world, target, libraries.is_some()) else {
        return;
    };
    match application {
        GuideContentLoadApplication::RenderReady => {
            render_guide_library_projection(world, target, libraries.unwrap_or_default());
        }
        GuideContentLoadApplication::RenderInitialError => render_guide_content_load_error(world, target),
        GuideContentLoadApplication::PreserveReady => {}
    }
}

fn apply_guide_musiclists_projection_result(
    world: &mut World,
    target: Entity,
    musiclists: Option<Vec<MusicListDisplayMeta>>,
    owner: Option<&str>,
) {
    let Some(application) = prepare_guide_content_load_application(world, target, musiclists.is_some()) else {
        return;
    };
    match application {
        GuideContentLoadApplication::RenderReady => {
            render_guide_musiclists_projection(world, target, musiclists.unwrap_or_default(), owner);
        }
        GuideContentLoadApplication::RenderInitialError => render_guide_content_load_error(world, target),
        GuideContentLoadApplication::PreserveReady => {}
    }
}

fn load_guide_libraries(target: Entity, generation: u64, refresh: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_library(GetLibraryInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !guide_content_result_is_current(world, target, GuideStep::Library, generation, refresh) {
                return;
            }
            match result {
                Ok(libraries) => apply_guide_library_projection_result(world, target, Some(libraries)),
                Err(error) => {
                    warn!(%error, "Usage guide: failed to load music libraries");
                    apply_guide_library_projection_result(world, target, None);
                }
            }
        });
        Ok(queue)
    })
}

fn load_guide_musiclists(target: Entity, generation: u64, refresh: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result: Result<Vec<MusicListDisplayMeta>, _> = ivk.get_musiclists_meta().await;
        let identity = if result.as_ref().is_ok_and(|lists| {
            lists
                .iter()
                .any(|meta| crate::ui::display_name::needs_local_name_identity(&meta.music_list))
        }) {
            ivk.get_local_identity().await.ok()
        } else {
            None
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !guide_content_result_is_current(world, target, GuideStep::Library, generation, refresh) {
                return;
            }
            match result {
                Ok(musiclists) => apply_guide_musiclists_projection_result(
                    world,
                    target,
                    Some(musiclists),
                    identity.as_ref().map(|identity| identity.public_key.as_str()),
                ),
                Err(error) => {
                    warn!(%error, "Usage guide: failed to load local musiclists");
                    apply_guide_musiclists_projection_result(world, target, None, None);
                }
            }
        });
        Ok(queue)
    })
}

fn on_reload_guide_libraries(
    _event: On<ReloadGuideLibraries>,
    state: Option<Res<PostActivationGuideState>>,
    mut target: Query<(Entity, &PostActivationGuidePage, &mut GuideRefreshGeneration), With<GuideLibraryListTarget>>,
    mut commands: Commands,
) {
    if !state.is_some_and(|state| state.current() == GuideStep::Library) {
        return;
    }
    let Ok((target, page, mut refresh)) = target.single_mut() else {
        return;
    };
    let refresh = refresh.advance();
    commands.trigger(load_guide_libraries(target, page.generation, refresh));
}

fn on_reload_guide_musiclists(
    _event: On<ReloadGuideMusiclists>,
    state: Option<Res<PostActivationGuideState>>,
    mut target: Query<(Entity, &PostActivationGuidePage, &mut GuideRefreshGeneration), With<GuideMusiclistsListTarget>>,
    mut commands: Commands,
) {
    if !state.is_some_and(|state| state.current() == GuideStep::Library) {
        return;
    }
    let Ok((target, page, mut refresh)) = target.single_mut() else {
        return;
    };
    let refresh = refresh.advance();
    commands.trigger(load_guide_musiclists(target, page.generation, refresh));
}

fn spawn_devices_page(
    world: &mut World,
    body: Entity,
    footer: Entity,
    generation: u64,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    use bevy_flair::prelude::ClassList;
    let view = guide_activation_view(world);
    world.entity_mut(body).insert((
        Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 1.0,
            min_height: Val::ZERO,
            row_gap: Val::Px(16.0),
            overflow: Overflow::scroll_y(),
            ..default()
        },
        ui_widget::EnhancedScroll,
        ScrollPosition::default(),
    ));
    let commercial = world
        .spawn((
            ChildOf(body),
            GuideCommercialTarget,
            GuideActivationElement::LocalActivation,
            Name::new("post_activation_guide_local_activation"),
            ClassList::new("ordinary-guide-activation"),
            Node {
                display: view.local_activation,
                ..default()
            },
        ))
        .id();
    settings::activate_onboarding_commercial_target(world, commercial);
    settings::render_onboarding_commercial_target(world);

    let remote = world
        .spawn((
            ChildOf(body),
            Name::new("post_activation_guide_devices"),
            ClassList::new("ly-network-remote-column"),
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                min_width: Val::ZERO,
                ..default()
            },
        ))
        .id();
    world.spawn((
        ChildOf(remote),
        ClassList::new("ly-network-remote-heading ordinary-guide-remote-heading"),
        Node {
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(10.0),
            ..default()
        },
        children![
            (
                Node {
                    min_width: Val::ZERO,
                    flex_wrap: FlexWrap::Wrap,
                    align_items: AlignItems::Center,
                    column_gap: Val::Px(8.0),
                    ..default()
                },
                children![
                    (
                        GuideActivationElement::RemoteTitle,
                        Text::new(i18n.t(view.remote_title_key)),
                        ui_widget::ui_text_font(16.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    (
                        GuideActivationElement::PairingStatus,
                        Node {
                            display: view.pairing_status,
                            align_items: AlignItems::Center,
                            column_gap: Val::Px(4.0),
                            ..default()
                        },
                        children![
                            (
                                icons.check(),
                                Node {
                                    width: Val::Px(14.0),
                                    height: Val::Px(14.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED),
                            ),
                            (
                                Text::new(i18n.t("post-guide-device-active")),
                                ui_widget::ui_text_font(12.0),
                                ThemeTextColor(tokens::TEXT_MUTED)
                            ),
                        ],
                    ),
                ],
            ),
            settings::device_pairing_actions(icons, i18n.clone(), Some(body)),
        ],
    ));
    let target = world
        .spawn((
            ChildOf(remote),
            GuideRemoteClientsTarget,
            GuideRefreshGeneration::default(),
            PendingReads::default(),
            PostActivationGuidePage {
                step: GuideStep::Devices,
                generation,
            },
            Node {
                flex_direction: FlexDirection::Column,
                min_width: Val::ZERO,
                ..default()
            },
            children![(
                Text::new(i18n.t("loading")),
                ui_widget::ui_text_font(14.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            )],
        ))
        .id();
    activate_guide_remote_host(world, target);
    if let Some(parent) = world.get::<ChildOf>(body).map(ChildOf::parent) {
        world.spawn((ChildOf(parent), ui_widget::scrollbar(body)));
    }

    spawn_back_to_music(world, footer, &i18n);
    spawn_guide_exit_button(world, footer, i18n.t("post-guide-finish"), true);
}

#[cfg(test)]
pub(crate) fn spawn_authorization_page_for_test(world: &mut World, host: Entity) {
    spawn_guide_page(world, host, GuideStep::Devices, 1);
}

fn activate_guide_remote_host(world: &mut World, target: Entity) {
    if world.get::<GuideRemoteHostGeneration>(target).is_some() {
        return;
    }
    let Some(host_generation) = settings::activate_onboarding_remote_clients_host(world, target) else {
        return;
    };
    world
        .entity_mut(target)
        .insert(GuideRemoteHostGeneration(host_generation));
    world
        .commands()
        .trigger(settings::ReloadNetworkTab { preserve_ready: false });
}

fn ensure_guide_remote_host(world: &mut World) {
    let target = world
        .query_filtered::<Entity, (With<GuideRemoteClientsTarget>, Without<GuideRemoteHostGeneration>)>()
        .single(world)
        .ok();
    if let Some(target) = target {
        activate_guide_remote_host(world, target);
    }
}

fn load_remote_clients(
    target: Entity,
    pending_read: PendingRead,
    generation: u64,
    host_generation: u64,
    refresh: u64,
    preserve_ready: bool,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    confirmed: Option<crate::ui::ui_event::ClientSnapshot>,
    read: crate::display_invalidation::DisplayRead,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let clients = match confirmed {
            Some(clients) => Ok(clients),
            None => ivk.get_discovered_clients().await.map(Into::into),
        };
        let candidates = ivk.get_discovery_candidates().await.unwrap_or_default();
        let commercial_access = ivk
            .get_commercial_authorization()
            .await
            .map(|view| view.access)
            .unwrap_or(CommercialAccessView::LocalOnly);
        let pending = ivk.get_pending_requests().await.map(|value| value.requests);
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Some(mut owner) = world.get_mut::<GuideRefreshGeneration>(target) else {
                return;
            };
            if owner.in_flight != Some(refresh) {
                return;
            }
            owner.in_flight = None;
            let follow_up = std::mem::take(&mut owner.dirty);
            drop(owner);
            if follow_up {
                world
                    .commands()
                    .trigger(settings::ReloadNetworkTab { preserve_ready: true });
                return;
            }
            if !read.is_current() {
                return;
            }
            let current = world
                .get::<PostActivationGuidePage>(target)
                .is_some_and(|page| page.step == GuideStep::Devices && page.generation == generation)
                && world
                    .get::<GuideRefreshGeneration>(target)
                    .is_some_and(|current| current.is_current(refresh))
                && settings::onboarding_remote_clients_host_matches(world, target, host_generation);
            if !current {
                return;
            }
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let pending = pending_read.is_current(world).then_some(pending);
            if should_preserve_ready_remote_failure(
                preserve_ready,
                clients.is_err(),
                settings::onboarding_remote_clients_ready(world),
            ) {
                if let Some(pending) = pending {
                    settings::apply_onboarding_pending_request_snapshot(world, pending.ok(), icons, i18n);
                }
                return;
            }
            let pending_failed = pending.as_ref().is_some_and(Result::is_err);
            let commercial_access = settings::onboarding_commercial_access(world).unwrap_or(commercial_access);
            let pending = settings::DeviceListState::for_guide_reload(world, target, pending, commercial_access);
            let network_running = settings::onboarding_network_running(world);
            if let Ok(mut entity) = world.get_entity_mut(target) {
                entity.despawn_children();
                match clients {
                    Ok(clients) => {
                        entity.insert(Children::spawn(Spawn(settings::onboarding_remote_clients_region(
                            clients.to_vec(),
                            candidates,
                            commercial_access,
                            pending,
                            network_running,
                            icons.clone(),
                            i18n.clone(),
                        ))));
                    }
                    Err(error) => {
                        warn!(%error, "Usage guide: get_discovered_clients failed during remote clients reload");
                        entity.insert(Children::spawn(Spawn(
                            settings::onboarding_remote_clients_error_region(
                                candidates,
                                commercial_access,
                                pending,
                                network_running,
                                icons.clone(),
                                i18n.clone(),
                            ),
                        )));
                    }
                }
            }
            if pending_failed {
                settings::apply_onboarding_pending_request_snapshot(world, None, icons, i18n);
            }
        });
        Ok(queue)
    })
}

fn on_pending_requests_changed_guide<E: Event>(
    _event: On<E>,
    state: Option<Res<PostActivationGuideState>>,
    mut target: Query<
        (
            Entity,
            &PostActivationGuidePage,
            &GuideRemoteHostGeneration,
            &mut PendingReads,
        ),
        With<GuideRemoteClientsTarget>,
    >,
    regions: Query<&ChildOf, With<settings::RemoteClientsRegion>>,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    mut commands: Commands,
) {
    if !state.is_some_and(|state| state.current() == GuideStep::Devices) {
        return;
    }
    let Ok((target, page, host, mut refresh)) = target.single_mut() else {
        return;
    };
    if page.step != GuideStep::Devices {
        return;
    }
    // Until the first list mounts there is no area to patch. The existing
    // in-flight reload coalesces notifications and reads the latest snapshot.
    if !regions.iter().any(|parent| parent.parent() == target) {
        commands.trigger(settings::ReloadNetworkTab { preserve_ready: true });
        return;
    }
    let page_generation = page.generation;
    let host_generation = host.0;
    let icons = icons.icons.clone();
    commands.queue(settings::onboarding_pending_retry_loading);
    commands.trigger(refresh.advance(target).task(move |world, pending| {
        if world
            .get::<PostActivationGuidePage>(target)
            .is_some_and(|page| page.step == GuideStep::Devices && page.generation == page_generation)
            && settings::onboarding_remote_clients_host_matches(world, target, host_generation)
        {
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            settings::apply_onboarding_pending_request_snapshot(world, pending, icons, i18n);
        }
    }));
}

fn on_reload_remote_clients_guide(
    event: On<settings::ReloadNetworkTab>,
    state: Option<Res<PostActivationGuideState>>,
    mut target: Query<
        (
            Entity,
            &PostActivationGuidePage,
            &GuideRemoteHostGeneration,
            &mut GuideRefreshGeneration,
            &PendingReads,
        ),
        With<GuideRemoteClientsTarget>,
    >,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    mut commands: Commands,
    source: Option<Res<crate::display_invalidation::DisplayInvalidation>>,
) {
    if !state.is_some_and(|state| state.current() == GuideStep::Devices) {
        return;
    }
    let Ok((target, page, host, mut refresh, pending)) = target.single_mut() else {
        return;
    };
    let generation = refresh.advance();
    if refresh.in_flight.is_some() {
        refresh.dirty = true;
        return;
    }
    refresh.in_flight = Some(generation);
    let (confirmed, cached_read) = refresh
        .confirmed_clients
        .take()
        .filter(|(_, proof)| proof.is_current())
        .unzip();
    let read = cached_read.unwrap_or_else(|| {
        source
            .as_deref()
            .map(crate::display_invalidation::DisplayInvalidation::client_read)
            .unwrap_or_default()
    });
    commands.trigger(load_remote_clients(
        target,
        pending.current(target),
        page.generation,
        host.0,
        generation,
        event.preserve_ready,
        icons.icons.clone(),
        confirmed,
        read,
    ));
}

fn on_network_relationships_refreshed_guide(
    event: On<NetworkRelationshipsRefreshed>,
    mut targets: Query<&mut GuideRefreshGeneration, With<GuideRemoteClientsTarget>>,
) {
    if !event.read.is_current() {
        return;
    }
    for mut owner in &mut targets {
        owner.advance();
        owner.confirmed_clients = Some((event.clients.clone(), event.read.clone()));
    }
}

fn clear_post_activation_guide(mut commands: Commands, hosts: Query<Entity, With<PostActivationGuideHost>>) {
    commands.remove_resource::<PostActivationGuideRequested>();
    commands.remove_resource::<PostActivationGuideState>();
    commands.insert_resource(PostActivationGuideSession::default());
    for host in &hosts {
        commands.entity(host).despawn();
    }
}

fn on_post_activation_guide_host_removed(
    _removed: On<Remove<PostActivationGuideHost>>,
    commercial_targets: Query<Entity, With<GuideCommercialTarget>>,
    remote_targets: Query<Entity, With<GuideRemoteClientsTarget>>,
    focus: Option<ResMut<InputFocus>>,
    mut commands: Commands,
) {
    if let Some(mut focus) = focus {
        focus.clear();
    }
    for target in &commercial_targets {
        commands.queue(move |world: &mut World| {
            settings::deactivate_onboarding_commercial_target(world, target);
        });
    }
    for target in &remote_targets {
        commands.queue(move |world: &mut World| {
            settings::deactivate_onboarding_remote_clients_host(world, target);
        });
    }
    commands.remove_resource::<PostActivationGuideRequested>();
    commands.remove_resource::<PostActivationGuideState>();
    commands.insert_resource(PostActivationGuideSession::default());
}

#[cfg(test)]
mod tests {
    use crate::router_setup::{PageArgs, TestNavigationPlugin};
    use crate::ui::viewport::ViewportPlugin;
    use bevy::asset::{AssetApp, AssetPlugin};
    use bevy::state::app::StatesPlugin;
    use bevy::ui::OverflowAxis;
    use bevy::ui_widgets::Scrollbar;
    use bevy_resvg::prelude::{SvgAsset, SvgPlugin};
    use lianyin_share::structs::invoke::{Ivk, PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind};

    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        ui::{popup::PopupLayer, view::content_actions::ContentActionOrigin},
    };

    const R_OTHER: &str = "test_other";

    #[derive(Resource, Default)]
    struct CapturedGuideAsyncTasks(Vec<AsyncTask>);

    fn capture_guide_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedGuideAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn pairing_request(endpoint_id: &str) -> PendingRequestInfo {
        PendingRequestInfo {
            request_id: uuid::Uuid::nil(),
            endpoint_id: endpoint_id.to_string(),
            counterparty_display: PendingCounterpartyDisplay::Resolving,
            message: None,
            elapsed_secs: 0,
            kind: PendingRequestKind::PairingInitiator {
                comparison: lianyin_share::structs::invoke::PairingComparisonView {
                    code: Some("024164".into()),
                    status: lianyin_share::structs::invoke::PairingStatus::CompareCodes,
                    locally_confirmed: false,
                },
                pairing_session_id: uuid::Uuid::nil(),
            },
        }
    }

    fn guide_projection_test_app(state: PostActivationGuideState) -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin))
            .init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(ViewportSize::Medium)
            .insert_resource(state)
            .init_resource::<PostActivationGuideSession>()
            .init_resource::<CapturedGuideAsyncTasks>()
            .add_observer(on_guide_add_library_succeeded)
            .add_observer(on_guide_musiclist_import_succeeded)
            .add_observer(on_reload_guide_libraries)
            .add_observer(on_reload_guide_musiclists)
            .add_observer(capture_guide_async_task);
        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
        app.insert_resource(WidgetLibItem::for_test(icons));
        app
    }

    fn guide_pairing_event_test_app(state: PostActivationGuideState) -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            SvgPlugin,
            ViewportPlugin,
            StatesPlugin,
            TestNavigationPlugin::default(),
        ))
        .init_state::<GuiLifecycleState>()
        .init_resource::<Assets<Image>>()
        .init_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .init_resource::<ui_widget::design_system::OpenOverlays>()
        .init_resource::<ui_widget::UiUpdateDemand>()
        .init_asset::<SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .insert_resource(ViewportSize::Medium)
        .insert_resource(SetupPhaseResource::default())
        .insert_resource(PostActivationGuideRequested {
            activation_generation: 0,
        })
        .insert_resource(state)
        .init_resource::<CapturedGuideAsyncTasks>()
        .add_plugins((settings::SettingsPlugin, PostActivationGuidePlugin))
        .add_observer(capture_guide_async_task);
        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
        app.insert_resource(WidgetLibItem::for_test(icons));
        app
    }

    fn guide_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, StatesPlugin, TestNavigationPlugin::default()))
            .init_state::<GuiLifecycleState>()
            .insert_resource(SetupPhaseResource::default())
            .add_plugins(PostActivationGuidePlugin);
        app.update();
        app
    }

    fn count_hosts(world: &mut World) -> usize {
        world
            .query_filtered::<Entity, With<PostActivationGuideHost>>()
            .iter(world)
            .count()
    }

    fn navigate_home(mut app: &mut App) {
        register_page_fixture(
            &mut app,
            R_HOME,
            |world: &mut World, parent: Entity, _params: &PageArgs| {
                world.spawn((ChildOf(parent), Name::new("test_home"))).id()
            },
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.replace(page_location(R_HOME, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("home navigation");
        crate::router_setup::test_support::settle_navigation(&mut app);
    }

    fn navigate_other(mut app: &mut App) {
        register_page_fixture(
            &mut app,
            R_OTHER,
            |world: &mut World, parent: Entity, _params: &PageArgs| {
                world.spawn((ChildOf(parent), Name::new("test_other"))).id()
            },
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.replace(page_location(R_OTHER, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("other navigation");
        crate::router_setup::test_support::settle_navigation(&mut app);
    }

    #[test]
    fn post_activation_guide_music_page_offers_home_or_devices() {
        let mut app = guide_projection_test_app(PostActivationGuideState::start_with_music());
        let host = app.world_mut().spawn_empty().id();
        spawn_guide_page(app.world_mut(), host, GuideStep::Library, 1);

        let world = app.world_mut();
        let mut button_query = world.query_filtered::<(Entity, &Children), With<bevy::ui_widgets::Button>>();
        let view = &*world;
        let buttons: Vec<_> = button_query
            .iter(view)
            .flat_map(|(button, children)| {
                children
                    .iter()
                    .filter_map(move |child| view.get::<Text>(child).map(|text| (button, text.0.clone())))
            })
            .collect();
        let text = world.resource::<crate::i18n::I18n>();
        assert!(
            buttons
                .iter()
                .any(|(_, label)| *label == text.t("post-guide-enter-home"))
        );
        assert!(
            !buttons
                .iter()
                .any(|(_, label)| { *label == text.t("setup-back") || *label == text.t("post-guide-back-to-music") })
        );
        let devices = buttons
            .iter()
            .find(|(_, label)| *label == text.t("post-guide-devices-title"))
            .map(|(button, _)| *button)
            .expect("local music offers the next step");
        world.trigger(TapActivate { entity: devices });
        world.flush();
        assert_eq!(
            world.resource::<PostActivationGuideState>().current(),
            GuideStep::Devices
        );
    }

    #[test]
    fn post_activation_guide_devices_has_one_scroll_owner_and_two_sections() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin))
            .init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>()
            .add_plugins(settings::SettingsPlugin)
            .insert_resource(PostActivationGuideSession::default())
            .insert_resource(ViewportSize::Large);
        app.insert_resource(crate::i18n::build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
        let host = app.world_mut().spawn_empty().id();
        spawn_authorization_page_for_test(app.world_mut(), host);
        let page = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "post_activation_guide_page").then_some(entity))
            .expect("authorization page");
        let body = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "post_activation_guide_body").then_some(entity))
            .expect("authorization body");
        let footer = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "post_activation_guide_footer").then_some(entity))
            .expect("authorization footer");
        let viewport = app
            .world_mut()
            .query_filtered::<Entity, With<GuideDevicesViewport>>()
            .iter(app.world())
            .next()
            .expect("authorization viewport");

        let descendants = app
            .world_mut()
            .query::<&Children>()
            .query(app.world())
            .iter_descendants::<Children>(page)
            .collect::<Vec<_>>();
        assert_eq!(
            descendants
                .iter()
                .filter(|entity| {
                    app.world()
                        .get::<Node>(**entity)
                        .is_some_and(|node| node.overflow.y == OverflowAxis::Scroll)
                })
                .count(),
            1
        );

        let sections = app.world().get::<Children>(body).expect("guide sections");
        assert_eq!(sections.len(), 2);
        assert!(app.world().get::<GuideCommercialTarget>(sections[0]).is_some());
        assert_eq!(
            app.world().get::<Node>(body).unwrap().flex_direction,
            FlexDirection::Column
        );
        assert_eq!(app.world().get::<Node>(body).unwrap().overflow.y, OverflowAxis::Scroll);
        assert_ne!(
            app.world().get::<Node>(viewport).unwrap().overflow.y,
            OverflowAxis::Scroll
        );
        assert_eq!(app.world().get::<ChildOf>(body).map(ChildOf::parent), Some(viewport));
        let scrollbar = descendants
            .iter()
            .find(|entity| app.world().get::<Scrollbar>(**entity).is_some())
            .copied()
            .expect("authorization scrollbar");
        assert_eq!(
            app.world().get::<ChildOf>(scrollbar).map(ChildOf::parent),
            Some(viewport)
        );
        assert_eq!(app.world().get::<ChildOf>(viewport).map(ChildOf::parent), Some(page));
        assert_eq!(app.world().get::<ChildOf>(footer).map(ChildOf::parent), Some(page));
        assert_ne!(footer, viewport);
        let heading = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("post-guide-devices-title");
        let title = descendants
            .into_iter()
            .find(|entity| app.world().get::<Text>(*entity).is_some_and(|text| text.0 == heading))
            .expect("authorization title");
        assert!(
            !app.world_mut()
                .query::<&Children>()
                .query(app.world())
                .iter_descendants::<Children>(viewport)
                .any(|entity| entity == title)
        );
    }

    #[test]
    fn post_activation_guide_preserve_ready_ignores_transient_reload_failure_only() {
        assert!(should_preserve_ready_remote_failure(true, true, true));
        assert!(!should_preserve_ready_remote_failure(false, true, true));
        assert!(!should_preserve_ready_remote_failure(true, false, true));
        assert!(!should_preserve_ready_remote_failure(true, true, false));
    }

    #[test]
    fn onboarding_content_step_complete_removes_only_the_guide_overlay_and_memory() {
        let mut world = World::new();
        let home = world.spawn(Name::new("existing_home")).id();
        let host = world.spawn(PostActivationGuideHost).id();
        world.insert_resource(PostActivationGuideRequested {
            activation_generation: 4,
        });
        world.insert_resource(PostActivationGuideState::start_with_music());
        world.insert_resource(PostActivationGuideSession { ..default() });

        finish_post_activation_guide(&mut world);

        assert!(world.get_entity(home).is_ok());
        assert!(world.get_entity(host).is_err());
        assert!(!world.contains_resource::<PostActivationGuideRequested>());
        assert!(!world.contains_resource::<PostActivationGuideState>());
    }

    #[test]
    fn post_activation_guide_refresh_generation_rejects_late_projection_results() {
        let mut refresh = GuideRefreshGeneration::default();
        let first = refresh.advance();
        let second = refresh.advance();

        assert!(!refresh.is_current(first));
        assert!(refresh.is_current(second));
    }

    #[tokio::test]
    async fn pending_requests_changed_refreshes_pairing_guide_in_place_without_resetting_tab() {
        let mut state = PostActivationGuideState::start_with_music();
        state.enter_devices();
        let mut app = guide_pairing_event_test_app(state);
        let target = app
            .world_mut()
            .spawn((
                GuideRemoteClientsTarget,
                GuideRefreshGeneration::default(),
                PendingReads::default(),
                PostActivationGuidePage {
                    step: GuideStep::Devices,
                    generation: 4,
                },
            ))
            .id();
        let host_generation = settings::activate_onboarding_remote_clients_host(app.world_mut(), target)
            .expect("guide remote host activation");
        app.world_mut()
            .entity_mut(target)
            .insert(GuideRemoteHostGeneration(host_generation));
        let icons = app
            .world()
            .resource::<crate::plugin::svg_icon::ResSvgIcons>()
            .icons
            .clone();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        app.world_mut()
            .entity_mut(target)
            .insert(Children::spawn(Spawn(settings::onboarding_remote_clients_region(
                Vec::new(),
                Vec::new(),
                CommercialAccessView::LocalOnly,
                settings::DeviceListState {
                    active_tab: 0,
                    pending: Some(Vec::new()),
                },
                true,
                icons,
                i18n,
            ))));
        app.update();

        app.world_mut()
            .query::<&mut ui_widget::TabBar>()
            .single_mut(app.world_mut())
            .expect("guide trust tab bar")
            .active_index = 3;

        app.world_mut()
            .trigger(crate::ui::ui_event::PendingRequestsChanged { count: 1 });
        app.update();
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedGuideAsyncTasks>()
            .0
            .pop()
            .expect("guide pending refresh task");
        let run = task.0.take().expect("guide pending refresh task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("get pending requests invoke") {
                Ivk::GetPendingRequests(reply) => reply
                    .send(Ok(lianyin_share::structs::invoke::GetPendingRequestsReturn {
                        requests: vec![pairing_request("peer-a")],
                    }))
                    .expect("reply pending requests"),
                _ => panic!("expected GetPendingRequests"),
            }
        });
        let mut queue = run(InvokeSender { ivk_tx })
            .await
            .expect("guide pending refresh command queue");
        responder.await.expect("guide pending refresh responder");
        queue.apply(app.world_mut());
        app.update();

        assert_eq!(
            app.world_mut()
                .query::<&ui_widget::TabBar>()
                .single(app.world())
                .expect("refreshed guide trust tab bar")
                .active_index,
            3
        );
        assert!(
            app.world_mut()
                .query::<&Name>()
                .iter(app.world())
                .any(|name| name.as_str() == "pending_request_card")
        );
    }

    #[tokio::test]
    async fn onboarding_content_step_success_reloads_through_exact_invokes_and_renders_in_place() {
        let mut app = guide_projection_test_app(PostActivationGuideState::start_with_music());
        let library_owner = app
            .world_mut()
            .spawn(PostActivationGuidePage {
                step: GuideStep::Library,
                generation: 4,
            })
            .id();
        let library_target = app
            .world_mut()
            .spawn((
                GuideLibraryListTarget,
                GuideRefreshGeneration::default(),
                GuideContentLoadStatus::Loading,
                PostActivationGuidePage {
                    step: GuideStep::Library,
                    generation: 4,
                },
            ))
            .id();

        app.world_mut().trigger(AddLibraryActionSucceeded(ContentActionOrigin {
            owner: library_owner,
            generation: 1,
        }));
        app.update();
        let mut library_task = app
            .world_mut()
            .resource_mut::<CapturedGuideAsyncTasks>()
            .0
            .pop()
            .expect("library reload task");
        let run_library = library_task.0.take().expect("library task body");
        let (library_tx, mut library_rx) = tokio::sync::mpsc::channel(1);
        let library_responder = tokio::spawn(async move {
            match library_rx.recv().await.expect("get library invoke") {
                Ivk::GetLibrary(reply, params) => {
                    assert_eq!(params.ids, None);
                    assert!(matches!(params.parent_filter, ParentFilter::Root));
                    let mut library = Library::empty("library-1".to_string());
                    library.meta.name = "Existing library".to_string();
                    reply.send(Ok(vec![library])).expect("reply libraries");
                }
                _ => panic!("expected GetLibrary"),
            }
        });
        let mut library_queue = run_library(InvokeSender { ivk_tx: library_tx })
            .await
            .expect("library command queue");
        library_responder.await.expect("library responder");
        library_queue.apply(app.world_mut());
        app.update();
        assert_eq!(
            app.world().get::<GuideContentLoadStatus>(library_target),
            Some(&GuideContentLoadStatus::Ready)
        );
        assert!(
            app.world_mut()
                .query::<&Name>()
                .iter(app.world())
                .any(|name| name.as_str() == "lib_item_readonly")
        );

        let import_target = app
            .world_mut()
            .spawn((
                GuideMusiclistsListTarget,
                GuideRefreshGeneration::default(),
                GuideContentLoadStatus::Loading,
                PostActivationGuidePage {
                    step: GuideStep::Library,
                    generation: 5,
                },
            ))
            .id();

        app.world_mut()
            .trigger(MusiclistImportActionSucceeded(ContentActionOrigin {
                owner: library_owner,
                generation: 2,
            }));
        app.update();
        let mut musiclists_task = app
            .world_mut()
            .resource_mut::<CapturedGuideAsyncTasks>()
            .0
            .pop()
            .expect("musiclists reload task");
        let run_musiclists = musiclists_task.0.take().expect("musiclists task body");
        let (musiclists_tx, mut musiclists_rx) = tokio::sync::mpsc::channel(1);
        let musiclists_responder = tokio::spawn(async move {
            match musiclists_rx.recv().await.expect("get musiclists invoke") {
                Ivk::GetMusiclistsMeta(reply) => {
                    let mut musiclist = MusicListDisplayMeta::default();
                    musiclist.music_list.id = "musiclist-1".to_string();
                    musiclist.music_list.name = "Existing musiclist".to_string();
                    reply.send(Ok(vec![musiclist])).expect("reply musiclists");
                }
                _ => panic!("expected GetMusiclistsMeta"),
            }
        });
        let mut musiclists_queue = run_musiclists(InvokeSender { ivk_tx: musiclists_tx })
            .await
            .expect("musiclists command queue");
        musiclists_responder.await.expect("musiclists responder");
        musiclists_queue.apply(app.world_mut());
        app.update();
        assert_eq!(
            app.world().get::<GuideContentLoadStatus>(import_target),
            Some(&GuideContentLoadStatus::Ready)
        );
        assert!(
            app.world_mut()
                .query_filtered::<Entity, With<crate::ui::widget::card_grid::CardGridItem>>()
                .iter(app.world())
                .any(|entity| app.world().get::<bevy::ui_widgets::Button>(entity).is_none())
        );
    }

    #[test]
    fn onboarding_music_hides_the_main_library_without_blocking_existing_tracks() {
        let mut app = guide_projection_test_app(PostActivationGuideState::start_with_music());
        let world = app.world_mut();
        let body = world.spawn_empty().id();
        let section = world.spawn(ChildOf(body)).id();
        let target = world.spawn((ChildOf(section), Node::default())).id();
        let note = world
            .spawn((ChildOf(section), GuideImportNeedsLibrary, Node::default()))
            .id();
        let import = world.spawn((ChildOf(body), GuideImportSection, Node::default())).id();
        let mut main = Library::empty("internal".into());
        main.private.is_default = true;
        render_guide_library_projection(world, target, vec![main.clone()]);
        assert_eq!(world.get::<Node>(target).unwrap().display, Display::None);
        assert_eq!(world.get::<Node>(note).unwrap().display, Display::Flex);
        assert_eq!(
            world.get::<Node>(import).unwrap().display,
            guide_display(cfg!(target_os = "ios"))
        );

        main.stats.music_count = 1;
        render_guide_library_projection(world, target, vec![main.clone()]);
        assert_eq!(world.get::<Node>(target).unwrap().display, Display::None);
        assert_eq!(world.get::<Node>(note).unwrap().display, Display::None);
        assert_eq!(world.get::<Node>(import).unwrap().display, Display::Flex);

        render_guide_library_projection(world, target, vec![main, Library::empty("folder".into())]);
        assert_eq!(world.get::<Node>(target).unwrap().display, Display::Flex);
        let rows = world.get::<Children>(target).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(world.get::<GuideLibraryCard>(rows[0]).unwrap().0.meta.id, "folder");
    }

    #[test]
    fn onboarding_content_step_projection_failures_show_initial_error_and_preserve_ready_snapshots() {
        let mut world = World::new();
        world.insert_resource(crate::i18n::build_i18n("en"));

        let mut library_initial_child = Entity::PLACEHOLDER;
        let library_initial = world
            .spawn(GuideContentLoadStatus::Loading)
            .with_children(|parent| library_initial_child = parent.spawn(Name::new("library_loading")).id())
            .id();
        apply_guide_library_projection_result(&mut world, library_initial, None);
        assert_eq!(
            world.get::<GuideContentLoadStatus>(library_initial),
            Some(&GuideContentLoadStatus::Error)
        );
        assert!(world.get_entity(library_initial_child).is_err());

        let mut library_snapshot = Entity::PLACEHOLDER;
        let library_ready = world
            .spawn(GuideContentLoadStatus::Ready)
            .with_children(|parent| library_snapshot = parent.spawn(Name::new("library_snapshot")).id())
            .id();
        apply_guide_library_projection_result(&mut world, library_ready, None);
        assert!(world.get_entity(library_snapshot).is_ok());

        let mut musiclists_initial_child = Entity::PLACEHOLDER;
        let musiclists_initial = world
            .spawn(GuideContentLoadStatus::Loading)
            .with_children(|parent| {
                musiclists_initial_child = parent.spawn(Name::new("musiclists_loading")).id();
            })
            .id();
        apply_guide_musiclists_projection_result(&mut world, musiclists_initial, None, None);
        assert_eq!(
            world.get::<GuideContentLoadStatus>(musiclists_initial),
            Some(&GuideContentLoadStatus::Error)
        );
        assert!(world.get_entity(musiclists_initial_child).is_err());

        let mut musiclists_snapshot = Entity::PLACEHOLDER;
        let musiclists_ready = world
            .spawn(GuideContentLoadStatus::Ready)
            .with_children(|parent| {
                musiclists_snapshot = parent.spawn(Name::new("musiclists_snapshot")).id();
            })
            .id();
        apply_guide_musiclists_projection_result(&mut world, musiclists_ready, None, None);
        assert!(world.get_entity(musiclists_snapshot).is_ok());
    }

    #[test]
    fn onboarding_content_step_rejects_stale_page_or_refresh_results() {
        let mut world = World::new();
        let target = world
            .spawn((
                PostActivationGuidePage {
                    step: GuideStep::Library,
                    generation: 7,
                },
                GuideRefreshGeneration {
                    value: 3,
                    ..Default::default()
                },
            ))
            .id();

        assert!(guide_content_result_is_current(
            &world,
            target,
            GuideStep::Library,
            7,
            3
        ));
        assert!(!guide_content_result_is_current(
            &world,
            target,
            GuideStep::Library,
            6,
            3
        ));
        assert!(!guide_content_result_is_current(
            &world,
            target,
            GuideStep::Library,
            7,
            2
        ));
    }

    #[test]
    fn onboarding_content_step_renders_existing_library_and_musiclist_cards_readonly() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin))
            .init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.insert_resource(ViewportSize::Medium);
        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
        app.insert_resource(WidgetLibItem::for_test(icons));

        let library_target = app.world_mut().spawn_empty().id();
        let mut library = Library::empty("library-1".to_string());
        library.meta.name = "Existing library".to_string();
        render_guide_library_projection(app.world_mut(), library_target, vec![library.clone()]);
        let library_card = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "lib_item_readonly").then_some(entity))
            .expect("existing library card");
        assert!(app.world().get::<bevy::ui_widgets::Button>(library_card).is_none());
        library.stats.total_size += 1;
        render_guide_library_projection(app.world_mut(), library_target, vec![library]);
        assert_eq!(app.world().get::<Children>(library_target).unwrap()[0], library_card);
        assert!(
            app.world()
                .get::<crate::ui::widget::lib_item::UiLibraryItem>(library_card)
                .is_none()
        );
        assert!(
            app.world()
                .get::<bevy::input_focus::tab_navigation::TabIndex>(library_card)
                .is_none()
        );

        let musiclists_target = app.world_mut().spawn_empty().id();
        let mut musiclist = MusicListDisplayMeta::default();
        musiclist.music_list.id = "musiclist-1".to_string();
        musiclist.music_list.name = "Existing musiclist".to_string();
        render_guide_musiclists_projection(app.world_mut(), musiclists_target, vec![musiclist.clone()], None);
        let musiclist_card = app
            .world_mut()
            .query_filtered::<Entity, With<crate::ui::widget::card_grid::CardGridItem>>()
            .iter(app.world())
            .next()
            .expect("existing musiclist card");
        assert!(app.world().get::<bevy::ui_widgets::Button>(musiclist_card).is_none());
        render_guide_musiclists_projection(app.world_mut(), musiclists_target, vec![musiclist], None);
        assert_eq!(
            app.world().get::<Children>(musiclists_target).unwrap()[0],
            musiclist_card
        );
    }

    #[test]
    fn post_activation_guide_lifecycle_waits_for_activated_generation_home_and_layout() {
        let mut app = guide_test_app();
        app.world_mut().resource_mut::<SetupPhaseResource>().generation = 8;
        app.world_mut().insert_resource(PostActivationGuideRequested {
            activation_generation: 7,
        });

        app.update();
        assert_eq!(count_hosts(app.world_mut()), 0, "SetupHost must not mount guide");

        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        app.update();
        assert_eq!(count_hosts(app.world_mut()), 0, "stale generation must not mount guide");

        app.world_mut().resource_mut::<SetupPhaseResource>().generation = 7;
        let ui_root = app.world_mut().spawn(Name::new("test_ui_root")).id();
        let safe_frame = app
            .world_mut()
            .spawn((
                ChildOf(ui_root),
                crate::plugin::safe_area::SafeAreaFrame,
                crate::ui::layout::ShellSafeAreaFrame,
                Node::default(),
            ))
            .id();
        app.update();
        assert_eq!(count_hosts(app.world_mut()), 0, "home route must be committed first");

        navigate_home(&mut app);
        app.update();
        let popup = app
            .world_mut()
            .query_filtered::<Entity, With<PopupLayer>>()
            .single(app.world())
            .unwrap();
        assert_ne!(
            app.world().get::<ChildOf>(popup).map(ChildOf::parent),
            Some(ui_root),
            "the global popup lives outside the retained main shell"
        );
        assert_eq!(count_hosts(app.world_mut()), 1);

        app.update();
        assert_eq!(count_hosts(app.world_mut()), 1, "guide host must mount only once");
        let host = app
            .world_mut()
            .query_filtered::<Entity, With<PostActivationGuideHost>>()
            .single(app.world())
            .expect("single guide host");
        assert_eq!(app.world().get::<ChildOf>(host).map(ChildOf::parent), Some(safe_frame));
        assert_ne!(host, popup);
        assert_eq!(app.world().get::<GlobalZIndex>(host), Some(&GlobalZIndex(40)));
        assert!(
            app.world()
                .get::<bevy::input_focus::tab_navigation::TabGroup>(host)
                .is_some_and(|group| group.modal),
            "guide host must trap keyboard focus above the covered home surface"
        );
        assert!(app.world().contains_resource::<PostActivationGuideState>());
    }

    #[test]
    fn post_activation_guide_lifecycle_absent_marker_and_fresh_app_do_not_restore() {
        let mut app = guide_test_app();
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        navigate_home(&mut app);
        let ui_root = app.world_mut().spawn(Name::new("test_ui_root")).id();
        app.world_mut().spawn((
            ChildOf(ui_root),
            crate::plugin::safe_area::SafeAreaFrame,
            crate::ui::layout::ShellSafeAreaFrame,
            Node::default(),
        ));
        app.update();

        assert_eq!(count_hosts(app.world_mut()), 0);
        assert!(!app.world().contains_resource::<PostActivationGuideState>());

        let fresh_app = guide_test_app();
        assert!(!fresh_app.world().contains_resource::<PostActivationGuideRequested>());
        assert!(!fresh_app.world().contains_resource::<PostActivationGuideState>());
    }

    #[test]
    fn post_activation_guide_lifecycle_host_removal_and_shutdown_clear_session_state() {
        let mut app = guide_test_app();
        app.world_mut().resource_mut::<SetupPhaseResource>().generation = 3;
        app.world_mut().insert_resource(PostActivationGuideRequested {
            activation_generation: 3,
        });
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        navigate_home(&mut app);
        let ui_root = app.world_mut().spawn(Name::new("test_ui_root")).id();
        app.world_mut().spawn((
            ChildOf(ui_root),
            crate::plugin::safe_area::SafeAreaFrame,
            crate::ui::layout::ShellSafeAreaFrame,
            Node::default(),
        ));
        app.update();
        let host = app
            .world_mut()
            .query_filtered::<Entity, With<PostActivationGuideHost>>()
            .single(app.world())
            .expect("guide host");
        let focused_child = app.world_mut().spawn(ChildOf(host)).id();
        app.world_mut().insert_resource(InputFocus::from_entity(focused_child));

        app.world_mut()
            .resource_mut::<PostActivationGuideSession>()
            .render_generation = 3;

        app.world_mut().despawn(host);
        app.update();
        assert_eq!(app.world().resource::<InputFocus>().get(), None);
        assert!(!app.world().contains_resource::<PostActivationGuideRequested>());
        assert!(!app.world().contains_resource::<PostActivationGuideState>());
        let session = app.world().resource::<PostActivationGuideSession>();
        assert_eq!(session.render_generation, 0);

        app.world_mut().insert_resource(PostActivationGuideRequested {
            activation_generation: 3,
        });
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::ShuttingDown);
        app.update();
        assert_eq!(count_hosts(app.world_mut()), 0);
        assert!(!app.world().contains_resource::<PostActivationGuideRequested>());
        assert!(!app.world().contains_resource::<PostActivationGuideState>());
    }

    #[test]
    fn post_activation_guide_lifecycle_route_change_closes_instead_of_creating_two_business_surfaces() {
        let mut app = guide_test_app();
        app.world_mut().resource_mut::<SetupPhaseResource>().generation = 4;
        app.world_mut().insert_resource(PostActivationGuideRequested {
            activation_generation: 4,
        });
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        navigate_home(&mut app);
        let ui_root = app.world_mut().spawn(Name::new("test_ui_root")).id();
        app.world_mut().spawn((
            ChildOf(ui_root),
            crate::plugin::safe_area::SafeAreaFrame,
            crate::ui::layout::ShellSafeAreaFrame,
            Node::default(),
        ));
        app.update();
        assert_eq!(count_hosts(app.world_mut()), 1);

        navigate_other(&mut app);
        app.update();

        assert_eq!(count_hosts(app.world_mut()), 0);
        assert!(!app.world().contains_resource::<PostActivationGuideRequested>());
        assert!(!app.world().contains_resource::<PostActivationGuideState>());
    }
}
