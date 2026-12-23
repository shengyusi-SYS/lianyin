//! Router-retained ordinary shell. The full-window player is a sibling route.
//! The shared bottom chrome sits after the content and before the overlays.

use crate::plugin::safe_area::ToastAnchor;
use crate::router_setup::*;
use crate::ui::viewport::ViewportSize;
use bevy::{input_focus::tab_navigation::TabGroup, prelude::*, scene::Scene, window::RequestRedraw};
use bevy_flair::prelude::{ClassList, InlineStyle, Styled};
use ui_widget::{
    StopScroll, ThemeBackgroundColor,
    design_system::{ButtonKind, button_icon, button_label, button_root},
    tokens,
};

mod chrome;
mod toolbar;
use chrome::ShellControls;
pub(crate) use chrome::{ShellToolbarMetrics, update_bottom_bar_visibility};
pub(crate) use toolbar::{QueueToolbar, ShellScrollStart, floating_toolbar};
mod navigation_motion;
mod navigation_scrub;
use navigation_motion::NavCapsulePose;
pub(crate) use navigation_motion::{ShellMotion, ShellTransitionDriver};
pub(crate) use navigation_scrub::cancel_navigation_preview;

use crate::{
    lifecycle::GuiLifecycleState,
    plugin::safe_area::{
        SafeAreaFrame, SafeAreaFrameInsetSource, SafeAreaInsets, SafeAreaObservationGate, safe_area_bottom_spacer,
        safe_area_top_spacer,
    },
    plugin::svg_icon::ResSvgIcons,
    ui::widget::control_bar::build_control_bar,
};

/// Maximum workspace width, including gutters, for the ordinary pages.
pub(crate) const ORDINARY_CONTENT_WIDTH: f32 = 1088.0;
const ORDINARY_WIDE_GUTTER: f32 = 24.0;
const ORDINARY_COMPACT_GUTTER: f32 = 16.0;

pub(crate) fn ordinary_page_gutter(viewport: ViewportSize) -> f32 {
    if viewport >= ViewportSize::Medium {
        ORDINARY_WIDE_GUTTER
    } else {
        ORDINARY_COMPACT_GUTTER
    }
}

pub(crate) fn ordinary_page_inset(width: f32, viewport: ViewportSize) -> f32 {
    (width - ORDINARY_CONTENT_WIDTH).max(0.0) / 2.0 + ordinary_page_gutter(viewport)
}

pub struct UiLayoutPlugin;
impl Plugin for UiLayoutPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ChromeScrollInset>()
            .init_resource::<ShellToolbarMetrics>()
            .init_resource::<ShellMotion>()
            .init_resource::<navigation_scrub::ShellScrub>()
            .add_message::<RequestRedraw>()
            .add_message::<bevy::picking::pointer::PointerInput>()
            .add_observer(apply_scroll_inset_on_mount)
            .add_systems(OnEnter(GuiLifecycleState::Activated), spawn_router_host)
            .add_systems(
                Update,
                (
                    layout.run_if(|roots: Query<(), With<ShellNeedsWidgets>>| !roots.is_empty()),
                    sync_ordinary_skin.after(layout),
                    update_shell_navigation_visuals.after(layout),
                    navigation_scrub::cancel_unhovered_pointer.before(navigation_scrub::apply),
                    navigation_scrub::apply
                        .after(update_shell_navigation_visuals)
                        .run_if(|scrub: Res<navigation_scrub::ShellScrub>| scrub.is_tracking()),
                    navigation_motion::animate_shell_transition.after(update_shell_navigation_visuals),
                    stop_hidden_shell_scrolling,
                    chrome::measure.before(update_bottom_bar_visibility),
                    update_bottom_bar_visibility.after(layout),
                    sync_shell_safe_area
                        .after(update_bottom_bar_visibility)
                        .before(crate::plugin::safe_area::apply_safe_area_layout),
                    sync_scroll_insets
                        .after(sync_shell_safe_area)
                        .run_if(resource_changed::<ChromeScrollInset>),
                )
                    // Route publication now happens in Update. Apply the shell
                    // before this frame's layout instead of showing the old shell.
                    .after(PageNavigationSet::Published),
            )
            .add_systems(
                PostUpdate,
                (
                    navigation_motion::apply_capsule_pose.in_set(bevy::ui::UiSystems::Prepare),
                    toolbar::layout_insets.in_set(bevy::ui::UiSystems::Prepare),
                    toolbar::project.in_set(bevy::ui::UiSystems::Prepare),
                    trace_first_business_layout.after(bevy::ui::UiSystems::Layout),
                ),
            );
        info!("UiLayoutPlugin initialized");
    }
}

// ─── Layout Components ─────────────────────────────────────────────────────

fn trace_first_business_layout(
    bodies: Query<(&ComputedNode, &InheritedVisibility), With<ShellMainArea>>,
    mut recorded: Local<bool>,
) {
    if !*recorded
        && bodies
            .iter()
            .any(|(node, visibility)| visibility.get() && node.size().min_element() > 0.0)
    {
        lianyin_share::startup_diagnostics::trace_startup_milestone(
            lianyin_share::startup_diagnostics::StartupPhase::FrontendBusinessLayoutReady,
            lianyin_share::startup_diagnostics::StartupOutcomeClass::Ok,
        );
        *recorded = true;
    }
}

#[derive(Component, Default, Clone)]
struct ShellSafeAreaTop;

#[derive(Component, Default, Clone)]
#[require(OrdinarySkinScope)]
pub(crate) struct ShellRoot;

/// An ordinary style root, including a modal attached outside the shell tree.
#[derive(Component, Default)]
pub(crate) struct OrdinarySkinScope;

#[derive(Component, Default, Clone)]
struct ShellNeedsWidgets;

fn sync_ordinary_skin(
    mut commands: Commands,
    assets: Option<Res<AssetServer>>,
    stylesheets: Option<Res<Assets<bevy_flair::prelude::StyleSheet>>>,
    theme: Option<Res<ui_widget::UiTheme>>,
    scopes: Query<(Entity, Option<&Styled>, Option<&ClassList>), With<OrdinarySkinScope>>,
) {
    let (Some(assets), Some(_), Some(theme)) = (assets, stylesheets, theme) else {
        return;
    };
    for (scope, style, classes) in &scopes {
        let installed = matches!(style, Some(Styled::StyleSheet(_)));
        if !installed {
            let mut classes = classes.cloned().unwrap_or_default();
            classes.add("ly-ordinary");
            commands
                .entity(scope)
                .insert((Styled::new(assets.load("native-ui/ordinary.css")), classes));
        }
        if !installed || theme.is_changed() {
            commands.entity(scope).insert(ordinary_theme_style(&theme));
        }
    }
}

pub(crate) fn ordinary_theme_style(theme: &ui_widget::UiTheme) -> InlineStyle {
    use bevy::color::Mix;
    let mut roles = InlineStyle::default();
    let mut set_color = |name, color: bevy::color::Srgba| {
        roles.set(
            name,
            format!(
                "rgb({:.3} {:.3} {:.3} / {:.4})",
                color.red * 255.0,
                color.green * 255.0,
                color.blue * 255.0,
                color.alpha
            ),
        );
    };
    for (name, token) in [
        ("--ly-paper", tokens::WINDOW_BG),
        ("--ly-surface", tokens::BG_CARD),
        ("--ly-ink", tokens::TEXT_PRIMARY),
        ("--ly-muted", tokens::TEXT_MUTED),
        ("--ly-accent", tokens::BUTTON_PRIMARY_BG),
        ("--ly-on-accent", tokens::BUTTON_PRIMARY_TEXT),
        ("--ly-border", tokens::BORDER),
        ("--ly-panel", tokens::BG_CARD_HOVER),
        ("--ly-track-hover", tokens::SURFACE_HOVER),
        ("--ly-track-current", tokens::BG_TERTIARY),
        ("--ly-track-accent", tokens::BUTTON_ACCENT_TEXT),
        ("--ly-danger", tokens::ORDINARY_DANGER),
        ("--ly-warning", tokens::ZONE_WARNING),
    ] {
        set_color(name, theme.color(&token).to_srgba());
    }
    set_color(
        "--ly-switch-off",
        theme
            .color(&tokens::TEXT_MUTED)
            .to_srgba()
            .mix(&theme.color(&tokens::BG_CARD_HOVER).to_srgba(), 0.33),
    );
    set_color(
        "--ly-accent-soft",
        theme
            .color(&tokens::BG_CARD)
            .to_srgba()
            .mix(&theme.color(&tokens::BUTTON_PRIMARY_BG).to_srgba(), 0.11),
    );
    let ink = theme.color(&tokens::TEXT_PRIMARY).to_srgba();
    let control = theme.color(&tokens::BG_CARD_HOVER).to_srgba();
    set_color("--ly-control-hover", control.mix(&ink, 0.10));
    set_color("--ly-control-pressed", control.mix(&ink, 0.18));
    let accent = theme.color(&tokens::BUTTON_PRIMARY_BG).to_srgba();
    let contrast = if theme.id() == ui_widget::ThemeId::DarkFlat {
        bevy::color::Srgba::WHITE
    } else {
        bevy::color::Srgba::BLACK
    };
    set_color("--ly-accent-hover", accent.mix(&contrast, 0.12));
    set_color("--ly-accent-pressed", accent.mix(&contrast, 0.24));
    #[cfg(any(target_os = "android", target_os = "ios"))]
    roles.set("--ly-compact-action-height", "44px");
    roles.set("--ly-page-width", format!("{ORDINARY_CONTENT_WIDTH}px"));
    roles.set("--ly-wide-gutter", format!("{ORDINARY_WIDE_GUTTER}px"));
    roles.set("--ly-compact-gutter", format!("{ORDINARY_COMPACT_GUTTER}px"));
    roles
}

#[derive(Component, Default, Clone)]
pub(crate) struct ShellSafeAreaFrame;

#[derive(Component, Default, Clone)]
struct ShellMainArea;

#[derive(Component, Default, Clone)]
pub(crate) struct ShellNavigationBar;

#[derive(Component, Default, Clone)]
struct ShellPlayback;

/// A glass surface in the ordinary shell. The same camera is reused by Player.
#[derive(Component, Clone, Copy)]
pub(crate) enum ShellGlassPane {
    Navigation,
    Playback,
}

pub(crate) const NAVIGATION_HEIGHT: f32 = 58.0;
const CHROME_GAP: f32 = 6.0;
const CHROME_BOTTOM_GAP: f32 = 10.0;
const MOBILE_PLAYER_HEIGHT: f32 = 60.0;

#[derive(Resource, Default, PartialEq)]
struct ChromeScrollInset(f32);

/// Additional padding only on an ordinary page's actual scroll owner.
#[derive(Component)]
pub(crate) struct ShellScrollEnd(pub f32);

fn apply_scroll_inset_on_mount(
    event: On<Insert<ShellScrollEnd>>,
    inset: Res<ChromeScrollInset>,
    mut scroll: Query<(&ShellScrollEnd, &mut Node)>,
) {
    if let Ok((end, mut node)) = scroll.get_mut(event.entity) {
        set_scroll_bottom(end, &inset, &mut node);
    }
}

fn sync_scroll_insets(inset: Res<ChromeScrollInset>, mut scroll: Query<(&ShellScrollEnd, &mut Node)>) {
    for (end, mut node) in &mut scroll {
        set_scroll_bottom(end, &inset, &mut node);
    }
}

fn set_scroll_bottom(end: &ShellScrollEnd, inset: &ChromeScrollInset, node: &mut Mut<Node>) {
    let bottom = Val::Px(end.0 + inset.0);
    if node.padding.bottom != bottom {
        node.padding.bottom = bottom;
    }
}

#[cfg(test)]
pub(crate) fn mobile_chrome_height() -> f32 {
    MOBILE_PLAYER_HEIGHT + CHROME_GAP + NAVIGATION_HEIGHT + CHROME_BOTTOM_GAP
}

#[derive(Component, Default, Clone)]
struct ShellSafeAreaBottom;

/// 导航项标记（用于高亮当前选中）
#[derive(Component)]
struct NavItem {
    slot: u8,
}

const NAV_SECTIONS: [&str; 4] = [R_HOME, R_MUSIC, R_PLAYLISTS, R_CONNECTION];

/// Project the published route onto the tabs. The router transition owns motion.
fn update_shell_navigation_visuals(
    router: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    scrub: Res<navigation_scrub::ShellScrub>,
    mut nav_items: Query<(&NavItem, &mut ClassList)>,
    new_items: Query<(), Added<NavItem>>,
    mut indicator: Query<&mut NavCapsulePose>,
    mut selected: Local<Option<u8>>,
) {
    let current = router
        .current()
        .and_then(|page| navigation_motion::nav_slot(&page.route_id));
    if !motion.moves_capsule()
        && !scrub.is_moving()
        && let Ok(mut pose) = indicator.single_mut()
        && (pose.destination, pose.slot) != (current, f32::from(current.unwrap_or(0)))
    {
        pose.select(current);
    }
    if *selected == current && new_items.is_empty() {
        return;
    }
    *selected = current;
    for (item, mut classes) in &mut nav_items {
        match (current == Some(item.slot), classes.contains("current")) {
            (true, false) => classes.add("current"),
            (false, true) => classes.remove("current"),
            _ => {}
        }
    }
}

// A retained route has zero computed geometry while hidden. Stop the framework's
// motion so it does not overwrite the retained page position.
fn stop_hidden_shell_scrolling(
    navigation: Res<PageNavigationState>,
    shells: Query<(), With<ShellRoot>>,
    scrolls: Query<Entity, With<ui_widget::EnhancedScroll>>,
    parents: Query<&ChildOf>,
    mut was_player: Local<bool>,
    mut commands: Commands,
) {
    let player = navigation.current().is_some_and(|page| page.route_id == R_PLAYER);
    if player && !*was_player {
        for entity in &scrolls {
            if std::iter::successors(Some(entity), |entity| parents.get(*entity).ok().map(ChildOf::parent))
                .any(|entity| shells.contains(entity))
            {
                commands.trigger(StopScroll { entity });
            }
        }
    }
    *was_player = player;
}

// The main shell owns its normal insets independently of the player route.
fn sync_shell_safe_area(
    #[cfg(target_os = "ios")] preferences: Option<Res<crate::plugin::display_mode::DisplayPreferences>>,
    insets: Res<SafeAreaInsets>,
    mut spacers: Query<&mut Node, Or<(With<ShellSafeAreaTop>, With<ShellSafeAreaBottom>)>>,
    metrics: Res<ShellToolbarMetrics>,
    mut chrome: Query<
        &mut Node,
        (
            With<ShellControls>,
            Without<ShellSafeAreaTop>,
            Without<ShellSafeAreaBottom>,
        ),
    >,
    mut scroll_inset: ResMut<ChromeScrollInset>,
    mut frames: Query<&mut SafeAreaFrameInsetSource, With<ShellSafeAreaFrame>>,
) {
    #[cfg(target_os = "ios")]
    let edge_to_edge = preferences
        .as_ref()
        .is_some_and(|prefs| prefs.display_mode == lianyin_share::structs::settings::DisplayMode::Fullscreen);
    #[cfg(not(target_os = "ios"))]
    let edge_to_edge = false;
    let display = if edge_to_edge { Display::None } else { Display::Flex };
    for mut node in &mut spacers {
        if node.display != display {
            node.display = display;
        }
    }
    let structural_reserve = if edge_to_edge { 0.0 } else { insets.structural_bottom };
    let nav_offset = CHROME_BOTTOM_GAP + insets.navigation_bottom.max(insets.structural_bottom) - structural_reserve;
    let end = nav_offset + metrics.controls_height();
    for mut node in &mut chrome {
        if node.bottom != px(nav_offset) {
            node.bottom = px(nav_offset);
        }
    }
    scroll_inset.set_if_neq(ChromeScrollInset(end + 8.0));
    let source = if edge_to_edge {
        SafeAreaFrameInsetSource::ContentManaged
    } else {
        SafeAreaFrameInsetSource::StructuralAndNavigationSides
    };
    for mut current in &mut frames {
        if *current != source {
            *current = source;
        }
    }
}

// ─── Builders ───────────────────────────────────────────────────────────────

#[cfg(test)]
pub(crate) fn main_safe_area_frame(insets: SafeAreaInsets) -> impl Bundle {
    (
        Name::new("main_safe_area_frame"),
        SafeAreaFrame,
        SafeAreaFrameInsetSource::StructuralAndNavigationSides,
        SafeAreaObservationGate,
        main_safe_area_frame_node(insets),
        main_safe_area_frame_visibility(insets),
    )
}

fn main_safe_area_frame_node(insets: SafeAreaInsets) -> Node {
    let left = insets.structural_left.max(insets.navigation_left);
    let right = insets.structural_right.max(insets.navigation_right);
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        flex_grow: 1.0,
        min_height: Val::Px(0.0),
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        overflow: Overflow::clip(),
        padding: UiRect {
            left: Val::Px(left),
            right: Val::Px(right),
            top: Val::Px(0.0),
            bottom: Val::Px(0.0),
        },
        ..default()
    }
}

fn main_safe_area_frame_visibility(insets: SafeAreaInsets) -> Visibility {
    if insets.initialized {
        Visibility::Visible
    } else {
        Visibility::Hidden
    }
}

fn main_area_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        min_height: Val::ZERO,
        flex_grow: 1.0,
        flex_basis: Val::ZERO,
        flex_direction: FlexDirection::Column,
        overflow: Overflow::clip(),
        ..default()
    }
}

fn nav_button_builder(name: &str, route_id: &'static str, slot: u8, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(ButtonKind::Ghost);
    classes.add("ordinary-nav-item");
    (
        button,
        hovered,
        tab,
        classes,
        NavItem { slot },
        Name::new(format!("nav-{route_id}")),
        Node::default(),
        PageLink::push(page_location(route_id, PageArgs::new())),
        bevy::ui_widgets::observe(navigation_scrub::start),
        bevy::ui_widgets::observe(navigation_scrub::drag),
        bevy::ui_widgets::observe(navigation_scrub::end),
        bevy::ui_widgets::observe(navigation_scrub::cancel),
        bevy::ui_widgets::observe(navigation_scrub::remember_pointer_focus),
        children![
            button_icon(icon),
            (button_label(name.to_owned()), TextLayout::no_wrap())
        ],
    )
}

// ─── Main Layout ────────────────────────────────────────────────────────────

/// Creates the stable shell hierarchy. Runtime widgets are attached to these
/// scene-created entities by `layout` after the scene command is applied.
pub(crate) fn shell_scene(insets: SafeAreaInsets) -> impl Scene {
    let safe_frame = main_safe_area_frame_node(insets);
    let main_area = main_area_node();
    let controls = Node {
        position_type: PositionType::Absolute,
        max_width: px(1040),
        align_self: AlignSelf::Center,
        align_items: AlignItems::Center,
        flex_shrink: 0.,
        row_gap: px(CHROME_GAP),
        ..default()
    };
    let nav_bar = Node {
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        flex_shrink: 0.,
        ..default()
    };
    bsn! {
        #ui_root ShellRoot ShellNeedsWidgets PageTabScope
        Node {
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            // Content must scroll or clip inside the viewport in both axes.
            min_width: Val::ZERO,
            min_height: Val::ZERO,
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            overflow: Overflow::clip(),
        }
        Children [
            #safe_area_top ShellSafeAreaTop
            --
            #main_safe_area_frame
            ShellSafeAreaFrame
            safe_frame
            Children [
                #main_area ShellMainArea PageHost bevy_ui_router::prelude::DefaultOutlet main_area
                --
                #shell_controls ShellControls controls Children [
                    #control_bar ShellPlayback
                    --
                    #bottom_navigation ShellNavigationBar nav_bar
                ]
            ]
            --
            #safe_area_bottom ShellSafeAreaBottom
        ]
    }
}

fn shell_entity<T: Component>(world: &mut World) -> Option<Entity> {
    let mut query = world.query_filtered::<Entity, With<T>>();
    query.single(world).ok()
}

fn spawn_router_host(mut commands: Commands, hosts: Query<(), With<PageRouterHost>>) {
    if hosts.is_empty() {
        commands.spawn((
            PageRouterHost,
            Name::new("page_router_host"),
            TabGroup::default(),
            Node {
                width: percent(100),
                height: percent(100),
                min_width: Val::ZERO,
                min_height: Val::ZERO,
                overflow: Overflow::clip(),
                ..default()
            },
        ));
    }
}

fn layout(
    roots: Query<Entity, With<ShellNeedsWidgets>>,
    mut commands: Commands,
    res_svgs: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    insets: Res<SafeAreaInsets>,
) {
    let Ok(ui_root) = roots.single() else {
        return;
    };
    info!("Setting up UI layout...");
    let initial_insets = *insets;
    let svgs = res_svgs.icons.clone();
    let nav_items = (
        Name::new("nav_items"),
        TabGroup::default(),
        Node {
            width: Val::Percent(100.0),
            max_width: Val::Px(448.0),
            ..default()
        },
        children![
            (
                Name::new("nav-selection"),
                NavCapsulePose::default(),
                Node::default(),
                bevy::picking::Pickable::IGNORE,
                ClassList::new("ordinary-nav-selection"),
            ),
            nav_button_builder(&i18n.t("nav-home"), R_HOME, 0, svgs.house()),
            nav_button_builder(&i18n.t("nav-songs"), R_MUSIC, 1, svgs.music()),
            nav_button_builder(&i18n.t("nav-queue"), R_PLAYLISTS, 2, svgs.list_music()),
            nav_button_builder(&i18n.t("nav-connection"), R_CONNECTION, 3, svgs.link_2()),
        ],
    );

    let control_bar = build_control_bar(&svgs, &i18n);
    let i18n = i18n.clone();
    let safe_area_top = (
        Name::new("safe_area_top"),
        safe_area_top_spacer(insets.structural_top),
        ThemeBackgroundColor(tokens::SYSTEM_BAR_SAFE_AREA_TOP_BG),
    );
    let safe_area_bottom = (
        Name::new("safe_area_bottom"),
        safe_area_bottom_spacer(insets.structural_bottom),
        ThemeBackgroundColor(tokens::BG_SECONDARY),
    );
    commands
        .entity(ui_root)
        .remove::<ShellNeedsWidgets>()
        .insert(ThemeBackgroundColor(tokens::WINDOW_BG));

    commands.queue(move |world: &mut World| {
        let Some(safe_top) = shell_entity::<ShellSafeAreaTop>(world) else {
            error!("scene-created safe-area top target is missing");
            return;
        };
        let Some(safe_frame) = shell_entity::<ShellSafeAreaFrame>(world) else {
            error!("scene-created safe-area frame target is missing");
            return;
        };
        let Some(main_area) = shell_entity::<ShellMainArea>(world) else {
            error!("scene-created main-area target is missing");
            return;
        };
        let Some(controls) = shell_entity::<ShellControls>(world) else {
            return;
        };
        let Some(bar) = shell_entity::<ShellPlayback>(world) else {
            return;
        };
        let Some(nav) = shell_entity::<ShellNavigationBar>(world) else {
            error!("scene-created navigation target is missing");
            return;
        };
        let Some(safe_bottom) = shell_entity::<ShellSafeAreaBottom>(world) else {
            error!("scene-created safe-area bottom target is missing");
            return;
        };
        toolbar::mount(world, safe_frame, &svgs, &i18n);
        world.entity_mut(safe_top).insert(safe_area_top);
        world.entity_mut(safe_frame).insert((
            main_safe_area_frame_node(initial_insets),
            SafeAreaFrame,
            SafeAreaFrameInsetSource::StructuralAndNavigationSides,
            SafeAreaObservationGate,
            main_safe_area_frame_visibility(initial_insets),
        ));
        world
            .entity_mut(main_area)
            .insert(ThemeBackgroundColor(tokens::BG_SECONDARY));
        world
            .entity_mut(controls)
            .insert((ToastAnchor::Shell, ZIndex(10), Pickable::IGNORE));
        world
            .entity_mut(nav)
            .insert(ClassList::new("ordinary-nav"))
            .with_child(nav_items)
            .with_child((
                ClassList::new("ordinary-nav-divider"),
                Node::default(),
                Pickable::IGNORE,
            ));
        world.entity_mut(bar).insert(control_bar);
        world.entity_mut(safe_bottom).insert(safe_area_bottom);
        crate::ui::widget::control_bar::handlers::hydrate_mounted_control_bars(world);
    });

    crate::trace_startup_entity(
        lianyin_share::startup_diagnostics::StartupPhase::FrontendUiRootCreated,
        ui_root,
        "ui_root",
        "ui_root",
    );

    // 前端设置（主题等）已在 lib.rs run_inner() 中同步加载，无需异步获取

    debug!("UI layout initialized");
}

#[cfg(test)]
mod tests {
    use crate::router_setup::{page_location, register_page_fixture, with_page_navigation};
    use std::sync::{Arc, Mutex};

    use crate::router_setup::PageNavigationState;
    use crate::ui::viewport::{ViewportPlugin, ViewportSize};
    use bevy::asset::AssetPlugin;
    use bevy::image::Image;
    use bevy::prelude::*;
    use bevy::state::app::StatesPlugin;
    use bevy::ui::Display;
    use bevy_resvg::prelude::SvgPlugin;
    use lianyin_device_name::SafeAreaInsetPixels;
    use lianyin_share::structs::player_state::{
        PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
    };

    use super::main_safe_area_frame;
    use crate::plugin::{
        safe_area::{
            SafeAreaBottomSpacer, SafeAreaFrame, SafeAreaFrameInsetSource, SafeAreaInsets, SafeAreaProvider,
            SafeAreaTopSpacer,
        },
        svg_icon::{Icons, ResSvgIcons},
    };
    use crate::ui::{
        player_state_cache::PlayerStateCache,
        widget::{
            control_bar::{
                ControlBarCoverState, ControlBarZoneId, CurrentPlayingPlaylistEntry, CurrentPlayingTrack,
                UiControlBarTitle,
            },
            zone_popup::{MobileZonePanel, ZonePopupOverlay},
        },
    };

    #[test]
    fn player_round_trip_preserves_shell_layout() {
        for breakpoint in [ViewportSize::Compact, ViewportSize::Medium] {
            assert_player_round_trip_preserves_shell(breakpoint);
        }
    }

    fn assert_player_round_trip_preserves_shell(breakpoint: ViewportSize) {
        use crate::plugin::safe_area::{SafeAreaObservationState, SafeAreaObservationStatus, apply_safe_area_layout};
        use crate::router_setup::{PageArgs, TestNavigationPlugin};
        let mut app = App::new();
        // T2: the regression is between router publication and the production
        // shell schedule; a settled World cannot detect a one-frame flash.
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin))
            .init_state::<super::GuiLifecycleState>()
            .insert_resource(breakpoint)
            .add_plugins((TestNavigationPlugin::default(), super::UiLayoutPlugin));
        app.insert_resource(SafeAreaInsets {
            structural_top: 28.0,
            structural_bottom: 8.0,
            structural_left: 6.0,
            navigation_right: 18.0,
            initialized: true,
            ..default()
        });
        app.insert_resource(SafeAreaObservationState {
            status: SafeAreaObservationStatus::Current,
            ..default()
        });
        app.add_systems(Update, apply_safe_area_layout);
        let nav = app.world_mut().spawn((super::ShellNavigationBar, Node::default())).id();
        let top = app
            .world_mut()
            .spawn((super::ShellSafeAreaTop, SafeAreaTopSpacer, Node::default()))
            .id();
        let bottom = app
            .world_mut()
            .spawn((super::ShellSafeAreaBottom, SafeAreaBottomSpacer, Node::default()))
            .id();
        let frame = app
            .world_mut()
            .spawn((
                super::ShellSafeAreaFrame,
                SafeAreaFrame,
                SafeAreaFrameInsetSource::StructuralAndNavigationSides,
                Node::default(),
            ))
            .id();
        for route in [super::R_HOME, super::R_PLAYER] {
            register_page_fixture(&mut app, route, |world: &mut World, parent: Entity, _: &PageArgs| {
                world.spawn((Node::default(), ChildOf(parent))).id()
            });
        }
        for route in [super::R_HOME, super::R_PLAYER, super::R_HOME] {
            with_page_navigation(app.world_mut(), |navigation| {
                if navigation
                    .current()
                    .is_some_and(|page| page.route_id == super::R_PLAYER)
                {
                    assert!(navigation.back());
                } else {
                    navigation.push(page_location(route, PageArgs::new())).unwrap();
                }
            })
            .expect("navigation resources");
            let mut published = false;
            for _ in 0..12 {
                app.update();
                let navigation = app.world().resource::<PageNavigationState>();
                if navigation.current().is_some_and(|page| page.route_id == route) && !navigation.has_pending() {
                    published = true;
                    break;
                }
            }
            assert!(published, "route {route} must publish within the frame budget");
            for entity in [top, bottom, nav] {
                assert_eq!(
                    app.world().get::<Node>(entity).unwrap().display,
                    Display::Flex,
                    "shell entity {entity} must match {route} in its first published frame"
                );
            }
            let node = app.world().get::<Node>(frame).unwrap();
            assert_eq!(node.padding.left, Val::Px(6.0));
            assert_eq!(node.padding.right, Val::Px(18.0));
            assert_eq!(
                app.world().resource::<SafeAreaInsets>().structural_top,
                28.0,
                "full bleed must not erase the content's safe-area observation"
            );
        }
    }

    #[test]
    fn player_outlet_restores_page_scroll_without_relayout() {
        use crate::router_setup::test_support::{normal_ui_shell_layout_app, push_page_fixture, settle_navigation};
        use bevy::{
            camera::RenderTarget, input_focus::tab_navigation::TabNavigationDisabled, time::TimeUpdateStrategy,
        };
        let mut app = normal_ui_shell_layout_app();
        app.init_state::<super::GuiLifecycleState>()
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(16)))
            .insert_resource(ViewportSize::Compact)
            .insert_resource(SafeAreaInsets {
                structural_top: 59.0,
                structural_bottom: 34.0,
                initialized: true,
                ..default()
            })
            .insert_resource(crate::plugin::safe_area::SafeAreaObservationState {
                status: crate::plugin::safe_area::SafeAreaObservationStatus::Current,
                ..default()
            })
            .insert_resource(crate::i18n::build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .add_plugins(super::UiLayoutPlugin)
            .add_systems(Update, crate::plugin::safe_area::apply_safe_area_layout);
        let camera = app
            .world_mut()
            .query_filtered::<Entity, With<Camera>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(camera).insert(RenderTarget::None {
            size: UVec2::new(393, 852),
        });
        let host = app
            .world_mut()
            .query_filtered::<Entity, With<super::PageRouterHost>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<Node>(host).unwrap().width = px(393);
        app.world_mut().get_mut::<Node>(host).unwrap().height = px(852);
        app.finish();
        app.cleanup();
        register_page_fixture(&mut app, super::R_HOME, |world, parent, _| {
            let content = world
                .spawn((
                    ChildOf(parent),
                    Node {
                        width: percent(100),
                        height: percent(100),
                        min_height: Val::ZERO,
                        flex_direction: FlexDirection::Column,
                        overflow: Overflow::scroll_y(),
                        ..default()
                    },
                    ui_widget::EnhancedScroll,
                    ScrollPosition::default(),
                ))
                .id();
            world.spawn((
                ChildOf(content),
                Node {
                    width: percent(100),
                    height: px(2000),
                    flex_shrink: 0.0,
                    ..default()
                },
            ));
            content
        });
        register_page_fixture(&mut app, super::R_PLAYER, |world, parent, _| {
            world
                .spawn((
                    ChildOf(parent),
                    Node {
                        width: percent(100),
                        height: percent(100),
                        ..default()
                    },
                ))
                .id()
        });
        // The paused snapshot is already published before the shell exists;
        // constructing controls must consume it without waiting for another Emit.
        app.init_resource::<PlayerStateCache>()
            .init_resource::<ControlBarCoverState>()
            .init_resource::<CurrentPlayingTrack>()
            .init_resource::<CurrentPlayingPlaylistEntry>()
            .init_resource::<crate::ui::widget::control_bar::PlaybackModeInvokeGate>()
            .insert_resource(ControlBarZoneId("zone-a".into()));
        crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
            facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-a"),
                },
                summaries: vec![],
            });
            facts.states_by_zone.insert(
                "zone-a".into(),
                PlayerState {
                    zone_id: "zone-a".into(),
                    control_authority_revision: Some(1),
                    title: Some("Mounted paused song".into()),
                    playback_state: Some(PlaybackState::Paused),
                    ..default()
                },
            );
        });
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
        push_page_fixture(app.world_mut(), super::R_HOME, crate::router_setup::PageArgs::new());
        settle_navigation(&mut app);
        let titles: Vec<_> = app
            .world_mut()
            .query_filtered::<&Text, With<UiControlBarTitle>>()
            .iter(app.world())
            .map(|text| text.as_str().to_owned())
            .collect();
        assert_eq!(
            titles,
            ["Mounted paused song"],
            "the single adaptive bar must render the existing paused projection"
        );
        let home = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let main = super::shell_entity::<super::ShellMainArea>(app.world_mut()).unwrap();
        let shell = super::shell_entity::<super::ShellRoot>(app.world_mut()).unwrap();
        app.world_mut().get_mut::<ScrollPosition>(home).unwrap().y = 210.0;
        app.update();
        let viewport = app.world().get::<ComputedNode>(main).unwrap().size();
        assert_eq!(app.world().get::<ComputedNode>(home).unwrap().scroll_position.y, 210.0);

        push_page_fixture(app.world_mut(), super::R_PLAYER, crate::router_setup::PageArgs::new());
        settle_navigation(&mut app);
        let player = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        assert_eq!(
            app.world().get::<ComputedNode>(player).unwrap().size(),
            Vec2::new(393.0, 852.0)
        );
        assert!(app.world().get::<TabNavigationDisabled>(shell).unwrap().0);
        let popup = app
            .world_mut()
            .query_filtered::<Entity, With<crate::ui::popup::PopupLayer>>()
            .single(app.world())
            .unwrap();
        assert!(app.world().get::<InheritedVisibility>(popup).unwrap().get());

        with_page_navigation(app.world_mut(), |nav| assert!(nav.back())).unwrap();
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(home)
        );
        assert_eq!(app.world().get::<ComputedNode>(home).unwrap().scroll_position.y, 210.0);
        assert_eq!(app.world().get::<ComputedNode>(main).unwrap().size(), viewport);
        assert!(!app.world().get::<TabNavigationDisabled>(shell).unwrap().0);
    }

    #[test]
    fn main_safe_area_frame_uses_initial_insets_and_visibility_gate() {
        let mut world = World::new();
        let frame = world
            .spawn(main_safe_area_frame(SafeAreaInsets {
                structural_top: 11.0,
                structural_right: 22.0,
                structural_bottom: 33.0,
                structural_left: 44.0,
                generation: 1,
                initialized: true,
                ..default()
            }))
            .id();

        let node = world.get::<Node>(frame).expect("main safe area frame node");
        assert_eq!(node.width, Val::Percent(100.0));
        assert_eq!(node.flex_grow, 1.0);
        assert_eq!(node.min_height, Val::Px(0.0));
        assert_eq!(node.display, Display::Flex);
        assert_eq!(node.flex_direction, FlexDirection::Column);
        assert_eq!(node.overflow, Overflow::clip());
        assert_eq!(node.padding.left, Val::Px(44.0));
        assert_eq!(node.padding.right, Val::Px(22.0));
        assert_eq!(node.padding.top, Val::Px(0.0));
        assert_eq!(node.padding.bottom, Val::Px(0.0));
        assert!(world.get::<SafeAreaFrame>(frame).is_some());
        assert_eq!(world.get::<Visibility>(frame).copied(), Some(Visibility::Visible));
    }

    #[test]
    fn main_safe_area_frame_uses_navigation_side_insets_without_navigation_bottom() {
        let mut world = World::new();
        let frame = world
            .spawn(main_safe_area_frame(SafeAreaInsets {
                structural_top: 11.0,
                structural_right: 22.0,
                structural_bottom: 33.0,
                structural_left: 44.0,
                navigation_right: 55.0,
                navigation_bottom: 99.0,
                navigation_left: 66.0,
                generation: 1,
                initialized: true,
                ..default()
            }))
            .id();

        let node = world.get::<Node>(frame).expect("main safe area frame node");
        assert_eq!(node.padding.left, Val::Px(66.0));
        assert_eq!(node.padding.right, Val::Px(55.0));
        assert_eq!(node.padding.top, Val::Px(0.0));
        assert_eq!(node.padding.bottom, Val::Px(0.0));
        assert_eq!(
            world.get::<SafeAreaFrameInsetSource>(frame).copied(),
            Some(SafeAreaFrameInsetSource::StructuralAndNavigationSides)
        );
    }

    #[test]
    fn main_safe_area_frame_is_hidden_until_safe_area_initialized() {
        let mut world = World::new();
        let frame = world
            .spawn(main_safe_area_frame(SafeAreaInsets {
                generation: 0,
                initialized: false,
                ..default()
            }))
            .id();

        assert_eq!(world.get::<Visibility>(frame).copied(), Some(Visibility::Hidden));
    }

    fn layout_plugin_test_app(insets: SafeAreaInsets) -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            StatesPlugin,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            SvgPlugin,
            ViewportPlugin,
        ));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.world_mut().insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.init_resource::<Assets<Image>>();
        app.insert_resource(crate::i18n::build_i18n("zh-CN"));
        app.insert_resource(insets);
        app.insert_resource(ViewportSize::Compact);
        app.init_state::<crate::lifecycle::GuiLifecycleState>();
        app.add_plugins((
            crate::router_setup::test_support::MainShellNavigationPlugin,
            super::UiLayoutPlugin,
        ));
        app.update();
        crate::router_setup::test_support::push_page_fixture(
            app.world_mut(),
            super::R_HOME,
            crate::router_setup::PageArgs::new(),
        );
        crate::router_setup::test_support::settle_navigation(&mut app);
        app
    }

    #[test]
    fn bottom_navigation_slides_page_only_and_stops_on_fullscreen() {
        use crate::router_setup::{PageArgs, PageNavigationState, R_MUSIC, R_PLAYER, test_support::*};

        let mut app = layout_plugin_test_app(SafeAreaInsets::default());
        app.insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
            std::time::Duration::from_millis(16),
        ));
        let area = super::shell_entity::<super::ShellMainArea>(app.world_mut()).unwrap();
        let nav = super::shell_entity::<super::ShellNavigationBar>(app.world_mut()).unwrap();
        let initial_nav_transform = *app.world().get::<UiTransform>(nav).unwrap();
        let page_surface = |world: &World| {
            let content = world
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance()
                .unwrap();
            let mount = world.get::<ChildOf>(content).unwrap().parent();
            world.get::<ChildOf>(mount).unwrap().parent()
        };
        let leaving = page_surface(app.world());
        let mut redraws = app
            .world()
            .resource::<Messages<bevy::window::RequestRedraw>>()
            .get_cursor_current();

        push_page_fixture(app.world_mut(), R_MUSIC, PageArgs::new());
        for _ in 0..12 {
            app.update();
            if app
                .world()
                .resource::<PageNavigationState>()
                .current()
                .is_some_and(|page| page.route_id == R_MUSIC)
            {
                break;
            }
        }

        app.update();
        let entering = page_surface(app.world());
        let offset = |app: &App, entity| app.world().get::<UiTransform>(entity).unwrap().translation.x;
        assert!(matches!(offset(&app, entering), Val::Percent(x) if x > 0.0 && x < 100.0));
        assert!(matches!(offset(&app, leaving), Val::Percent(x) if x < 0.0 && x > -100.0));
        assert_eq!(offset(&app, area), Val::ZERO);
        assert_eq!(*app.world().get::<UiTransform>(nav).unwrap(), initial_nav_transform);
        assert!(!app.world().resource::<PageNavigationState>().has_pending());
        assert!(
            redraws
                .read(app.world().resource::<Messages<bevy::window::RequestRedraw>>())
                .next()
                .is_some()
        );

        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        assert_eq!(offset(&app, entering), Val::ZERO);
        assert_eq!(offset(&app, area), Val::ZERO);
    }

    // T2: run the production shell through Bevy/Taffy; style-value assertions
    // miss automatic minimum sizing expanding the root beyond the viewport.
    #[test]
    fn shell_root_stays_within_viewport_when_content_is_tall() {
        use bevy::{camera::RenderTarget, scene::WorldSceneExt};
        let mut app = crate::router_setup::test_support::normal_ui_layout_app();
        let camera = app
            .world_mut()
            .query_filtered::<Entity, With<Camera>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(camera).insert(RenderTarget::None {
            size: UVec2::new(1280, 720),
        });
        let root = app
            .world_mut()
            .spawn_scene(super::shell_scene(SafeAreaInsets::default()))
            .unwrap()
            .id();
        let main = super::shell_entity::<super::ShellMainArea>(app.world_mut()).unwrap();
        app.world_mut().spawn((
            ChildOf(main),
            Node {
                height: Val::Px(2000.0),
                flex_shrink: 0.0,
                ..default()
            },
        ));
        app.world_mut().entity_mut(root).insert(UiTargetCamera(camera));
        app.finish();
        app.cleanup();
        app.update();
        app.update();
        assert_eq!(
            app.world().get::<ComputedNode>(root).unwrap().size(),
            Vec2::new(1280.0, 720.0),
            "long content must scroll inside the viewport"
        );
    }

    // T2: an oversized descendant must not enlarge the application viewport.
    #[test]
    fn shell_root_stays_within_viewport_when_content_is_wide() {
        use bevy::{camera::RenderTarget, scene::WorldSceneExt};
        let mut app = crate::router_setup::test_support::normal_ui_layout_app();
        let camera = app
            .world_mut()
            .query_filtered::<Entity, With<Camera>>()
            .single(app.world())
            .unwrap();
        app.world_mut().entity_mut(camera).insert(RenderTarget::None {
            size: UVec2::new(384, 854),
        });
        let root = app
            .world_mut()
            .spawn_scene(super::shell_scene(SafeAreaInsets::default()))
            .unwrap()
            .id();
        let main = super::shell_entity::<super::ShellMainArea>(app.world_mut()).unwrap();
        app.world_mut().spawn((
            ChildOf(main),
            Node {
                min_width: Val::Px(800.0),
                height: Val::Px(100.0),
                flex_shrink: 0.0,
                ..default()
            },
        ));
        app.world_mut().entity_mut(root).insert(UiTargetCamera(camera));
        app.finish();
        app.cleanup();
        app.update();
        app.update();
        assert_eq!(
            app.world().get::<ComputedNode>(root).unwrap().size(),
            Vec2::new(384.0, 854.0),
            "wide content must stay inside the application viewport"
        );
        for entity in [
            super::shell_entity::<super::ShellSafeAreaFrame>(app.world_mut()).unwrap(),
            main,
        ] {
            assert_eq!(app.world().get::<ComputedNode>(entity).unwrap().size().x, 384.0);
        }
    }

    fn queued_safe_area_provider(values: Vec<SafeAreaInsetPixels>) -> SafeAreaProvider {
        let values = Arc::new(Mutex::new(values));
        let last = Arc::new(Mutex::new(SafeAreaInsetPixels::default()));
        let provider_values = values.clone();
        let provider_last = last.clone();
        SafeAreaProvider::new(move || {
            let mut values = provider_values.lock().expect("safe area values lock");
            if let Some(next) = values.first().copied() {
                values.remove(0);
                *provider_last.lock().expect("safe area last lock") = next;
                next
            } else {
                *provider_last.lock().expect("safe area last lock")
            }
        })
    }

    fn main_layout_root(world: &mut World) -> Entity {
        let mut anchors = world.query_filtered::<Entity, With<super::ShellSafeAreaTop>>();
        let top = anchors.single(world).expect("shell safe-area anchor");
        world.get::<ChildOf>(top).expect("shell anchor parent").parent()
    }

    fn main_layout_entities(app: &mut App) -> (Entity, Entity, Entity) {
        let root = main_layout_root(app.world_mut());
        let root_children = app.world().get::<Children>(root).expect("ui root children");
        (root_children[0], root_children[1], root_children[2])
    }

    #[test]
    fn activated_layout_uses_current_safe_area_and_mounts_zone_on_demand() {
        let mut app = layout_plugin_test_app(SafeAreaInsets {
            structural_top: 11.0,
            structural_right: 22.0,
            structural_bottom: 33.0,
            structural_left: 44.0,
            generation: 1,
            initialized: true,
            ..default()
        });

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();

        let root = main_layout_root(app.world_mut());
        let root_children = app.world().get::<Children>(root).expect("ui root children");
        assert_eq!(root_children.len(), 3);

        let top = root_children[0];
        let frame = root_children[1];
        let bottom = root_children[2];

        assert!(app.world().get::<SafeAreaTopSpacer>(top).is_some());
        assert_eq!(
            app.world().get::<Node>(top).map(|node| node.height),
            Some(Val::Px(11.0))
        );
        assert!(app.world().get::<SafeAreaFrame>(frame).is_some());
        let frame_node = app.world().get::<Node>(frame).expect("main safe area frame node");
        assert_eq!(frame_node.padding.left, Val::Px(44.0));
        assert_eq!(frame_node.padding.right, Val::Px(22.0));
        assert_eq!(app.world().get::<Visibility>(frame).copied(), Some(Visibility::Visible));
        assert!(app.world().get::<SafeAreaBottomSpacer>(bottom).is_some());
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(33.0))
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ZonePopupOverlay>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<MobileZonePanel>>()
                .iter(app.world())
                .count(),
            0
        );

        let frame_children = app.world().get::<Children>(frame).expect("main safe frame children");

        let main_area_node = app.world().get::<Node>(frame_children[0]).expect("main area");
        assert_eq!(main_area_node.width, Val::Percent(100.0));
        assert_eq!(main_area_node.min_width, Val::ZERO);
        let nav = super::shell_entity::<super::ShellNavigationBar>(app.world_mut()).unwrap();
        let nav_items = app.world().get::<Children>(nav).unwrap()[0];
        let buttons = app
            .world()
            .get::<Children>(nav_items)
            .unwrap()
            .iter()
            .filter(|entity| app.world().get::<super::NavItem>(*entity).is_some())
            .count();
        assert_eq!(buttons, 4);
    }

    #[test]
    fn main_layout_root_bottom_spacer_ignores_navigation_bar_bottom() {
        let mut app = layout_plugin_test_app(SafeAreaInsets {
            structural_top: 11.0,
            structural_bottom: 7.0,
            navigation_bottom: 48.0,
            generation: 1,
            initialized: true,
            ..default()
        });

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();

        let (_, _, bottom) = main_layout_entities(&mut app);
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(7.0))
        );
    }

    #[test]
    fn navigation_bar_consumes_only_unreserved_bottom_inset() {
        let mut app = layout_plugin_test_app(SafeAreaInsets {
            structural_bottom: 7.0,
            navigation_bottom: 48.0,
            generation: 1,
            initialized: true,
            ..default()
        });

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();

        let (_, _, bottom) = main_layout_entities(&mut app);
        let nav = super::shell_entity::<super::ShellControls>(app.world_mut()).unwrap();
        assert_eq!(app.world().get::<Node>(nav).unwrap().bottom, Val::Px(51.0));
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(7.0))
        );
    }

    #[test]
    fn main_safe_area_frame_becomes_visible_after_platform_observation() {
        let mut app = layout_plugin_test_app(SafeAreaInsets::default());
        app.insert_resource(queued_safe_area_provider(vec![
            SafeAreaInsetPixels {
                generation: 1,
                observed: false,
                ..Default::default()
            },
            SafeAreaInsetPixels {
                structural_top: 11.0,
                structural_right: 22.0,
                structural_bottom: 33.0,
                structural_left: 44.0,
                generation: 1,
                observed: true,
                ..Default::default()
            },
        ]));
        app.add_plugins(crate::plugin::safe_area::SafeAreaPlugin);

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();

        let (top, frame, bottom) = main_layout_entities(&mut app);

        assert!(app.world().get::<SafeAreaTopSpacer>(top).is_some());
        assert!(app.world().get::<SafeAreaFrame>(frame).is_some());
        assert!(
            app.world_mut()
                .get::<crate::plugin::safe_area::SafeAreaObservationGate>(frame)
                .is_some()
        );
        assert!(app.world().get::<SafeAreaBottomSpacer>(bottom).is_some());
        assert_eq!(app.world().get::<Visibility>(frame).copied(), Some(Visibility::Hidden));
        assert_eq!(app.world().get::<Node>(top).map(|node| node.height), Some(Val::Px(0.0)));
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(0.0))
        );

        app.update();

        assert_eq!(
            app.world().get::<Visibility>(frame).copied(),
            Some(Visibility::Inherited)
        );
        let frame_node = app.world().get::<Node>(frame).expect("main safe area frame node");
        assert_eq!(frame_node.padding.left, Val::Px(44.0));
        assert_eq!(frame_node.padding.right, Val::Px(22.0));
        assert_eq!(
            app.world().get::<Node>(top).map(|node| node.height),
            Some(Val::Px(11.0))
        );
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(33.0))
        );
    }

    #[test]
    fn main_safe_area_frame_keeps_navigation_side_insets_after_safe_area_updater() {
        let mut app = layout_plugin_test_app(SafeAreaInsets::default());
        app.insert_resource(queued_safe_area_provider(vec![
            SafeAreaInsetPixels {
                generation: 1,
                observed: false,
                ..Default::default()
            },
            SafeAreaInsetPixels {
                structural_right: 22.0,
                structural_bottom: 7.0,
                structural_left: 44.0,
                navigation_right: 55.0,
                navigation_bottom: 48.0,
                navigation_left: 66.0,
                generation: 1,
                observed: true,
                ..Default::default()
            },
        ]));
        app.add_plugins(crate::plugin::safe_area::SafeAreaPlugin);

        app.world_mut()
            .resource_mut::<NextState<crate::lifecycle::GuiLifecycleState>>()
            .set(crate::lifecycle::GuiLifecycleState::Activated);
        app.update();
        app.update();

        let (_, frame, bottom) = main_layout_entities(&mut app);
        let frame_node = app.world().get::<Node>(frame).expect("main safe area frame node");
        assert_eq!(frame_node.padding.left, Val::Px(66.0));
        assert_eq!(frame_node.padding.right, Val::Px(55.0));
        assert_eq!(frame_node.padding.bottom, Val::Px(0.0));
        assert_eq!(
            app.world().get::<Node>(bottom).map(|node| node.height),
            Some(Val::Px(7.0))
        );
    }
}
