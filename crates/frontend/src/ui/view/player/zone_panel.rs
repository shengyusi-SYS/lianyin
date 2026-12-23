//! Native Zone quick surface; all playback and membership state stays in widgets.
use super::*;
use crate::router_setup::{PageNavigationSet, R_CONNECTION, R_CONNECTION_OUTPUTS, with_page_navigation};
use crate::ui::{
    layout::ShellRoot,
    widget::zone_popup::{self, NativeZoneSurface},
};
use bevy::{
    ecs::schedule::common_conditions::any_with_component,
    input_focus::{FocusCause, InputFocus, InputFocusVisible, tab_navigation::TabGroup},
    ui_widgets::RequestClose,
};
use bevy_flair::prelude::*;
use bevy_ui_router::prelude::RouterInputGate;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component, Clone, Default)]
struct Close;

#[derive(Component)]
struct CompactZonePanelBody;

#[derive(Component)]
pub(super) struct PlayerZonePanel(pub Entity);

#[derive(Component)]
struct ReturnFromOutputs(usize);

pub(super) fn install(app: &mut App) {
    app.add_observer(open)
        .add_observer(close)
        .add_observer(dismiss)
        .add_systems(
            Update,
            (
                close_ordinary_when_leaving.after(crate::ui::layout::update_bottom_bar_visibility),
                sync_compact_panel_insets.run_if(any_with_component::<CompactZonePanelBody>),
                restore_outputs_opener
                    .after(PageNavigationSet::Published)
                    .run_if(any_with_component::<ReturnFromOutputs>),
            ),
        );
}
fn open(event: On<chrome::PanelRequested>, focus: Res<InputFocusVisible>, mut commands: Commands) {
    if event.action != chrome::Action::Zone {
        return;
    }
    let opener = event.opener;
    let keyboard = focus.0;
    commands.queue(move |world: &mut World| {
        if !zone_popup::surface::shown(world, opener) { return; }
        let ordinary_anchor = world.get::<OrdinaryZoneAnchor>(opener);
        let ordinary = ordinary_anchor.is_some();
        let compact = matches!(ordinary_anchor, Some(OrdinaryZoneAnchor::Compact));
        let ancestors = || std::iter::successors(Some(opener), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent));
        let compact_root = if compact {
            let Some(shell) = ancestors().find(|entity| world.get::<ShellRoot>(*entity).is_some()) else { return };
            Some(shell)
        } else {
            None
        };
        let host = if ordinary {
            opener
        } else {
            let Some(host) = ancestors().find(|entity| world.get::<PlayerPageRoot>(*entity).is_some()) else { return };
            if let Some(navigation) = world.get_resource::<PageNavigationState>() {
                let active = navigation.current().filter(|page| page.route_id == R_PLAYER).and_then(|page| page.instance());
                if !active.is_some_and(|instance| std::iter::successors(Some(host), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent)).any(|entity| entity == instance)) { return; }
            }
            host
        };
        let existing = world.get::<PlayerZonePanel>(host).map(|panel| panel.0).filter(|panel| world.get::<NativeZoneSurface>(*panel).is_some());
        if let Some(top) = world.resource::<ds::OpenOverlays>().top() {
            let same = existing == Some(top);
            world.trigger(RequestClose { source: top });
            if same { return; }
        }
        if let Some(panel) = existing {
            if !ordinary { panel_host::rebind(world, panel, host, opener); }
            if ds::reopen_popover(world, panel, opener, keyboard) { zone_popup::native::refresh(world, panel); }
            return;
        }
        let i18n = world.resource::<I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let (route, label) = if ordinary {
            (R_CONNECTION, "nav-connection")
        } else {
            (R_CONNECTION_OUTPUTS, "connection-outputs")
        };
        let root = match world.spawn_scene(ds::popover(i18n.t("zone-title"), opener, panel_host::placement(), keyboard, bsn_list! {
            Node::default() ClassList::new("zone-panel-heading") Children [
                Text({i18n.t("zone-title")}) ClassList::new("zone-panel-title")
                -- @ds::icon_button(i18n.t(label),bsn_list!{@ds::svg_icon(icons.settings_2())},ButtonKind::Ghost)
                Name::new("zone-open-audio")
                on(move |event: On<ui_widget::TapActivate>,
                         parents: Query<&ChildOf>,
                         panels: Query<(), With<NativeZoneSurface>>,
                         overlays: Res<ds::OpenOverlays>,
                         navigation: Res<PageNavigationState>,
                         mut commands: Commands| {
                    let Some(source) = panels_for_button(event.entity, &parents, &panels) else { return };
                    let Some(page) = navigation.current().and_then(|page| page.instance()) else { return };
                    if overlays.top() != Some(source) || navigation.has_pending() { return; }
                    commands.trigger(RequestClose { source });
                    // Let the overlay close before the router deactivates the player.
                    commands.trigger(crate::plugin::DeferredTask::next(move |commands| {
                        commands.queue(move |world: &mut World| {
                            if world.get::<Visibility>(source) != Some(&Visibility::Hidden)
                                || world.resource::<ds::OpenOverlays>().top().is_some()
                            {
                                return;
                            }
                            match with_page_navigation(world, |navigation| {
                                if navigation.has_pending()
                                    || navigation.current().and_then(|page| page.instance()) != Some(page)
                                {
                                    return Ok(None);
                                }
                                let depth = navigation.depth();
                                navigation.push(page_location(route, PageArgs::new())).map(|_| Some(depth))
                            }) {
                                Some(Ok(Some(depth))) if !ordinary => {
                                    if let Some(opener) = world.get::<ds::DismissiblePopover>(source)
                                        .map(|popover| popover.return_focus)
                                        && let Ok(mut opener) = world.get_entity_mut(opener)
                                    {
                                        opener.insert(ReturnFromOutputs(depth));
                                    }
                                }
                                Some(Err(error)) => warn!(?error, "Zone settings navigation rejected"),
                                _ => {}
                            }
                        });
                    }));
                })
                -- @ds::icon_button(i18n.t("close"),bsn_list!{@ds::svg_icon(icons.x())},ButtonKind::Ghost) Close ClassList::new("button icon-button ghost zone-mobile-close")
            ]
        })) {
            Ok(entity) => entity.id(),
            Err(error) => { error!(?error, "could not mount Zone panel"); return; }
        };
        let Some(body) = world.get::<ds::PopoverParts>(root).map(|p| p.body) else { return };
        let mut classes = ClassList::new(if ordinary { "ly-popover player-zone-panel ordinary-zone-panel" } else { "ly-popover player-zone-panel" });
        if compact { classes.add("is-fullscreen"); }
        let name = if ordinary { "ordinary-zone-panel" } else { "player-zone-panel" };
        world.entity_mut(root).insert((ds::RetainedPopover, ds::PopoverOnClose(prepare_close), NativeZoneSurface, ChildOf(compact_root.unwrap_or(opener)), classes, Name::new(name)));
        world.entity_mut(host).insert(PlayerZonePanel(root));
        if compact {
            world.entity_mut(root).remove::<ds::AnchoredPlacement>().insert(TabGroup::modal());
            let insets = world.get_resource::<ds::OverlayViewportInsets>().copied().unwrap_or_default();
            world.entity_mut(body).insert((CompactZonePanelBody, compact_panel_style(insets)));
        } else if !ordinary {
            world.entity_mut(root).insert(panel_host::PanelHost::new(host, opener));
            panel_host::rebind(world, root, host, opener);
        }
        zone_popup::native::mount(world, root, body);
    });
}

fn compact_panel_style(insets: ds::OverlayViewportInsets) -> InlineStyle {
    let ds::OverlayViewportInsets {
        top,
        right,
        bottom,
        left,
    } = insets;
    let mut style = InlineStyle::default();
    style.set("padding", format!("{top}px {right}px {bottom}px {left}px"));
    style
}

fn sync_compact_panel_insets(
    insets: Option<Res<ds::OverlayViewportInsets>>,
    mut bodies: Query<&mut InlineStyle, With<CompactZonePanelBody>>,
) {
    let Some(insets) = insets.filter(|insets| insets.is_changed()) else {
        return;
    };
    let style = compact_panel_style(*insets);
    for mut body in &mut bodies {
        *body = style.clone();
    }
}

fn restore_outputs_opener(
    navigation: Res<PageNavigationState>,
    gate: Res<RouterInputGate>,
    openers: Query<(Entity, &ReturnFromOutputs)>,
    mut focus: ResMut<InputFocus>,
    mut commands: Commands,
) {
    if navigation.has_pending() {
        return;
    }
    let Some(page) = navigation.current() else { return };
    let depth = navigation.depth();
    for (opener, ReturnFromOutputs(origin_depth)) in &openers {
        if depth > *origin_depth {
            continue;
        }
        if depth == *origin_depth && page.route_id == R_PLAYER {
            if !gate.allows_keyboard(opener) {
                continue;
            }
            focus.set(opener, FocusCause::Navigated);
        }
        commands.entity(opener).remove::<ReturnFromOutputs>();
    }
}
fn prepare_close(world: &mut World, panel: Entity) {
    zone_popup::surface::cancel_input(world, panel);
    if world.get::<panel_host::PanelHost>(panel).is_some() {
        panel_host::prepare_close(world, panel);
    }
}
fn close(
    event: On<ui_widget::TapActivate>,
    buttons: Query<(), With<Close>>,
    parents: Query<&ChildOf>,
    panels: Query<(), With<NativeZoneSurface>>,
    mut commands: Commands,
) {
    if buttons.contains(event.entity)
        && let Some(source) = panels_for_button(event.entity, &parents, &panels)
    {
        commands.trigger(RequestClose { source });
    }
}

fn panels_for_button(
    entity: Entity,
    parents: &Query<&ChildOf>,
    panels: &Query<(), With<NativeZoneSurface>>,
) -> Option<Entity> {
    parents.iter_ancestors(entity).find(|entity| panels.contains(*entity))
}
fn dismiss(
    _: On<zone_popup::DismissZonePopupFamily>,
    panels: Query<(Entity, &Visibility), With<NativeZoneSurface>>,
    mut commands: Commands,
) {
    for (source, visible) in &panels {
        if *visible != Visibility::Hidden {
            commands.trigger(RequestClose { source });
        }
    }
}

fn close_ordinary_when_leaving(
    layout: Option<Res<crate::ui::viewport::ViewportSize>>,
    navigation: Option<Res<PageNavigationState>>,
    anchors: Query<(&OrdinaryZoneAnchor, &PlayerZonePanel)>,
    panels: Query<&Visibility, With<NativeZoneSurface>>,
    mut commands: Commands,
) {
    let (Some(layout), Some(navigation)) = (layout, navigation) else {
        return;
    };
    if !layout.is_changed() && !navigation.is_changed() {
        return;
    }
    let compact = *layout < crate::ui::viewport::ViewportSize::Medium;
    let ordinary_page = navigation.current().is_some_and(|page| page.route_id != R_PLAYER);
    for (anchor, &PlayerZonePanel(source)) in &anchors {
        let anchor_visible = ordinary_page && matches!(anchor, OrdinaryZoneAnchor::Compact) == compact;
        if !anchor_visible && panels.get(source).is_ok_and(|visible| *visible != Visibility::Hidden) {
            commands.trigger(RequestClose { source });
        }
    }
}
