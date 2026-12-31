//! Four stable tab targets. The router owns publication and history, the lens
//! owns pointer motion, and the toolbar sees only the actual on-screen shares.
mod input;
mod lens;
mod motion;
mod preview;

use bevy::{
    input_focus::{FocusCause, InputFocus, tab_navigation::TabGroup},
    prelude::*,
    window::SystemCursorIcon,
};
use bevy_flair::prelude::ClassList;
use ui_widget::{
    cursor::EntityCursor,
    design_system::{ButtonKind, button_icon, button_label, button_root, set_class},
};

use super::ShellToolbarMetrics;
use super::glass::LensLight;
use crate::router_setup::{PageNavigationSet, PageNavigationState, R_CONNECTION, R_HOME, R_MUSIC, R_PLAYLISTS};
pub(crate) use input::cancel_navigation_preview;
pub(crate) use motion::{ShellMotion, ShellTransitionDriver};
use preview::Gesture;

const NAV_SECTIONS: [&str; 4] = [R_HOME, R_MUSIC, R_PLAYLISTS, R_CONNECTION];

#[derive(Component)]
pub(super) struct NavItem {
    slot: u8,
}

pub(super) fn install(app: &mut App) {
    app.init_resource::<ShellMotion>()
        .init_resource::<Gesture>()
        .init_resource::<lens::Lens>()
        .init_resource::<ToolbarBlend>()
        .add_message::<bevy::window::WindowFocused>()
        .add_message::<bevy::picking::pointer::PointerInput>()
        .add_systems(
            Update,
            (
                input::collect,
                motion::animate_shell_transition,
                lens::animate,
                // Read the published selection before retiring its preview.
                update_tabs,
                preview::apply.run_if(preview::needs_update),
                update_toolbar,
            )
                .chain()
                .after(PageNavigationSet::Published)
                .after(super::layout)
                .after(super::chrome::measure),
        )
        .add_systems(PostUpdate, lens::project.in_set(bevy::ui::UiSystems::Prepare));
}

#[derive(Resource, Default, PartialEq)]
pub(super) struct ToolbarBlend {
    pub moving: bool,
    pub search_share: f32,
    pub settings_amount: f32,
    pub queue_x: f32,
}

fn update_toolbar(
    navigation: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    scrub: Res<Gesture>,
    mut blend: ResMut<ToolbarBlend>,
) {
    if !navigation.is_changed() && !motion.is_changed() && !scrub.is_changed() {
        return;
    }
    let route = navigation
        .current()
        .map(|page| page.route_id.as_str())
        .unwrap_or_default();
    let slot = motion::toolbar_slot(route);
    let offset = |index| {
        scrub
            .toolbar_offset(index)
            .or_else(|| motion.toolbar_offset(index))
            .unwrap_or(if slot == Some(index) { 0. } else { 1. })
    };
    let share = |index| (1. - offset(index).abs()).max(0.);
    let search_share = (share(0) + share(1)).min(1.);
    blend.set_if_neq(ToolbarBlend {
        moving: motion.is_active() || scrub.is_moving(),
        search_share,
        settings_amount: (search_share + share(3) - share(2)).clamp(0., 1.),
        queue_x: offset(2),
    });
}

#[derive(Default, PartialEq)]
struct TabState {
    selected: Option<u8>,
    held: bool,
    moving: bool,
}

fn update_tabs(
    navigation: Res<PageNavigationState>,
    motion: Res<ShellMotion>,
    scrub: Res<Gesture>,
    lens: Res<lens::Lens>,
    mut previous: Local<TabState>,
    mut items: Query<(Entity, &NavItem, &mut ClassList, Option<&mut EntityCursor>)>,
    new_items: Query<(), Added<NavItem>>,
    mut focus: Option<ResMut<InputFocus>>,
) {
    if !navigation.is_changed()
        && !motion.is_changed()
        && !scrub.is_changed()
        && !lens.is_changed()
        && new_items.is_empty()
    {
        return;
    }
    let next = TabState {
        selected: navigation.current().and_then(|page| motion::nav_slot(&page.route_id)),
        held: scrub.aim().is_some_and(|aim| aim.held),
        moving: lens.is_active() || motion.is_active() || scrub.is_moving(),
    };
    if *previous == next && new_items.is_empty() {
        return;
    }
    let switched = previous.selected != next.selected;
    let rail_focused = focus
        .as_ref()
        .and_then(|focus| focus.get())
        .is_some_and(|entity| items.contains(entity));
    for (entity, item, mut classes, cursor) in &mut items {
        let active = next.selected == Some(item.slot);
        set_class(&mut classes, "nav-hoverable", !active && !next.held && !next.moving);
        if let Some(mut cursor) = cursor {
            cursor.set_if_neq(EntityCursor::System(if next.held {
                SystemCursorIcon::Grabbing
            } else if active {
                SystemCursorIcon::Grab
            } else {
                SystemCursorIcon::Pointer
            }));
        }
        if switched
            && active
            && (rail_focused || scrub.submitted().is_some())
            && let Some(focus) = &mut focus
            && focus.get() != Some(entity)
        {
            focus.set(entity, FocusCause::Navigated);
        }
    }
    *previous = next;
}

fn tab(name: String, slot: u8, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let route_id = NAV_SECTIONS[usize::from(slot)];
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
        bevy::ui_widgets::ActivateOnPress,
        bevy::ui_widgets::observe(input::capture),
        bevy::ui_widgets::observe(input::activate),
        children![button_icon(icon), (button_label(name), TextLayout::no_wrap())],
    )
}

pub(super) fn rail(svgs: &crate::plugin::svg_icon::SvgIconsArc, i18n: &crate::i18n::I18n) -> impl Bundle + use<> {
    (
        Name::new("nav_items"),
        TabGroup::default(),
        Node {
            width: Val::Percent(100.0),
            max_width: Val::Px(448.0),
            ..default()
        },
        children![
            tab(i18n.t("nav-home"), 0, svgs.house()),
            tab(i18n.t("nav-songs"), 1, svgs.music()),
            tab(i18n.t("nav-queue"), 2, svgs.list_music()),
            tab(i18n.t("nav-connection"), 3, svgs.link_2()),
            // Capture the finished bar, including glyphs. Hits still go to the four tabs.
            (
                Name::new("nav-selection"),
                LensLight::default(),
                bevy_liquid_glass::GlassLayer(1),
                super::ShellGlassPane::Navigation,
                Node::default(),
                bevy::picking::Pickable::IGNORE,
                ClassList::new("ordinary-nav-selection"),
            ),
        ],
    )
}
