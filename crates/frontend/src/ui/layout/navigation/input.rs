//! Pointer lifetime belongs to the rail, even when the finger leaves a button.
//! The native button supplies press activation, keyboard and accessibility.

use super::{
    NAV_SECTIONS, NavItem, ShellToolbarMetrics,
    lens::{Aim, Lens},
    motion::{nav_slot, reduce_motion},
    preview::Gesture,
};
use crate::{
    plugin::haptic::trigger_haptic_click,
    router_setup::{PageArgs, PageNavigationState, PageNavigator, page_location},
};
use bevy::{
    input_focus::{FocusCause, InputFocus, InputFocusVisible},
    picking::{
        events::PointerPress,
        pointer::{PointerAction, PointerButton, PointerId, PointerInput},
    },
    prelude::*,
    ui::{InteractionDisabled, Pressed},
    window::{PrimaryWindow, WindowFocused},
};
use bevy_ui_router::prelude::NavigationRequestId;

const DRAG_THRESHOLD: f32 = 8.;

pub(super) struct Press {
    pointer: PointerId,
    button: Entity,
    start: Vec2,
    centers: [f32; NAV_SECTIONS.len()],
    pub anchor: u8,
    pub opened: Option<NavigationRequestId>,
    pub aim: Aim,
    pub cancelled: bool,
    pub reduced: bool,
}

impl Press {
    pub(super) fn position(&self, lens: &Lens) -> f32 {
        if self.reduced {
            self.aim.slot.round()
        } else {
            lens.slot()
        }
    }

    /// Report a change of the tab under the finger, independent of the spring.
    fn move_to(&mut self, x: f32) -> bool {
        if !self.aim.follow && (x - self.start.x).abs() < DRAG_THRESHOLD {
            return false;
        }
        let index = self
            .centers
            .partition_point(|center| *center <= x)
            .saturating_sub(1)
            .min(self.centers.len() - 2);
        let interval = self.centers[index + 1] - self.centers[index];
        let slot = index as f32 + ((x - self.centers[index]) / interval).clamp(0., 1.);
        let changed = self.aim.slot.round() != slot.round();
        let overflow = x - x.clamp(self.centers[0], self.centers[self.centers.len() - 1]);
        self.aim.follow = true;
        self.aim.slot = slot;
        self.aim.pull = 5. * (overflow / 48.).tanh();
        changed
    }

    fn release(&mut self, cancel: bool) {
        self.cancelled = cancel;
        self.aim.held = false;
        self.aim.slot = if cancel {
            f32::from(self.anchor)
        } else {
            self.aim.slot.round()
        };
        self.aim.pull = 0.;
    }
}

// The framework focuses buttons on press. A press on the selected tab may
// become a cancelled preview. Restore the editor in the same picking pass,
// before it loses the IME or the keyboard changes the viewport.
fn retain_page_focus(button: Entity, previous: Option<Entity>, visible: bool) -> impl FnOnce(&mut World) {
    move |world| {
        if world.resource::<InputFocus>().get() != Some(button) {
            return;
        }
        if let Some(entity) = previous.filter(|entity| world.get_entity(*entity).is_ok()) {
            world.resource_mut::<InputFocus>().set(entity, FocusCause::Navigated);
        } else {
            world.resource_mut::<InputFocus>().clear();
        }
        world.resource_mut::<InputFocusVisible>().0 = visible;
    }
}

pub(super) fn capture(
    event: On<PointerPress>,
    nodes: Query<(&NavItem, &UiGlobalTransform), Without<InteractionDisabled>>,
    window: Query<&Window, With<PrimaryWindow>>,
    navigation: Res<PageNavigationState>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    focus: Res<InputFocus>,
    visible: Res<InputFocusVisible>,
    mut scene: ResMut<Gesture>,
    mut lens: ResMut<Lens>,
    mut commands: Commands,
) {
    let Ok((item, _)) = nodes.get(event.entity) else { return };
    let Some(page) = navigation.current() else { return };
    if event.button != PointerButton::Primary
        || scene.aim().is_some_and(|aim| aim.held)
        || keys.is_some_and(|keys| {
            keys.any_pressed([
                KeyCode::ControlLeft,
                KeyCode::ControlRight,
                KeyCode::AltLeft,
                KeyCode::AltRight,
                KeyCode::SuperLeft,
                KeyCode::SuperRight,
                KeyCode::ShiftLeft,
                KeyCode::ShiftRight,
            ])
        })
    {
        return;
    }
    let scale = window.single().map_or(1., Window::scale_factor);
    let mut centers = [0.; NAV_SECTIONS.len()];
    for (item, transform) in &nodes {
        centers[usize::from(item.slot)] = transform.translation.x / scale;
    }
    if !centers.windows(2).all(|pair| pair[0] < pair[1]) {
        return;
    }
    let current = nav_slot(&page.route_id);
    if current == Some(item.slot) {
        commands.queue(retain_page_focus(event.entity, focus.get(), visible.0));
    }
    let reduced = reduce_motion();
    if !reduced {
        lens.press(current.unwrap_or(item.slot));
    } else if lens.is_active() {
        *lens = Lens::default();
    }
    scene.begin(
        Press {
            pointer: event.pointer.id,
            button: event.entity,
            start: event.pointer.position,
            centers,
            anchor: item.slot,
            opened: None,
            aim: Aim {
                slot: f32::from(item.slot),
                pull: 0.,
                follow: false,
                held: true,
            },
            cancelled: false,
            reduced,
        },
        &mut commands,
    );
}

pub(super) fn activate(
    event: On<ui_widget::TapActivate>,
    items: Query<(&NavItem, Has<Pressed>)>,
    mut navigation: PageNavigator,
    mut scene: ResMut<Gesture>,
) {
    let Ok((item, pointer_down)) = items.get(event.entity) else {
        return;
    };
    let route = NAV_SECTIONS[usize::from(item.slot)];
    let current = navigation.current().and_then(|page| nav_slot(&page.route_id));
    let press = if pointer_down {
        let Some(press) = scene.press.as_mut().filter(|press| press.button == event.entity) else {
            return;
        };
        // A selected tab may own a detail screen. Keep it mounted until we
        // know whether this is a tap to return to the root or a drag.
        if current == Some(item.slot) {
            return;
        }
        Some(press)
    } else {
        if navigation.current().is_some_and(|page| page.route_id == route) {
            return;
        }
        None
    };
    match navigation.push(page_location(route, PageArgs::new())) {
        Ok(request) => {
            if current.is_some_and(|slot| slot != item.slot) {
                trigger_haptic_click();
            }
            if let Some(press) = press {
                press.opened = Some(request);
            }
        }
        Err(error) => {
            scene.press = None;
            warn!(%error, route, "cannot open navigation tab");
        }
    }
}

pub(super) fn collect(
    mut inputs: MessageReader<PointerInput>,
    mut focus: MessageReader<WindowFocused>,
    keys: Option<Res<ButtonInput<KeyCode>>>,
    metrics: Res<ShellToolbarMetrics>,
    mut scene: ResMut<Gesture>,
    mut navigation: PageNavigator,
) {
    let lost_focus = focus.read().any(|event| !event.focused);
    let Some(pointer) = scene
        .press
        .as_ref()
        .filter(|press| press.aim.held)
        .map(|press| press.pointer)
    else {
        inputs.clear();
        return;
    };
    if lost_focus || metrics.is_changed() || keys.is_some_and(|keys| keys.just_pressed(KeyCode::Escape)) {
        if let Some(press) = &mut scene.press {
            press.release(true);
        }
        inputs.clear();
        return;
    }
    for input in inputs.read().filter(|event| event.pointer_id == pointer) {
        let Some(press) = &mut scene.press else { break };
        let released = match input.action {
            PointerAction::Move { .. } => false,
            PointerAction::Release(PointerButton::Primary) => true,
            PointerAction::Cancel => {
                press.release(true);
                break;
            }
            _ => continue,
        };
        // The last position can arrive on release. Tick once for each input
        // crossing, even when several moves are delivered in the same frame.
        if press.move_to(input.location.position.x) {
            trigger_haptic_click();
        }
        if !released {
            continue;
        }
        let root = NAV_SECTIONS[usize::from(press.anchor)];
        if !press.aim.follow
            && press.opened.is_none()
            && (input.location.position - press.start).length() < DRAG_THRESHOLD
            && navigation
                .current()
                .is_some_and(|page| page.route_id != root && nav_slot(&page.route_id) == Some(press.anchor))
            && let Err(error) = navigation.push(page_location(root, PageArgs::new()))
        {
            warn!(%error, root, "cannot return to tab root");
        }
        press.release(false);
        break;
    }
}

pub(crate) fn cancel_navigation_preview(world: &mut World) -> bool {
    let Some(mut scene) = world.get_resource_mut::<Gesture>() else {
        return false;
    };
    let Some(press) = scene.press.as_mut().filter(|press| press.aim.held) else {
        return false;
    };
    press.release(true);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_ticks_once_per_entered_tab_in_both_directions() {
        let mut press = Press {
            pointer: PointerId::Touch(1),
            button: Entity::PLACEHOLDER,
            start: Vec2::new(98., 0.),
            centers: [50., 150., 250., 350.],
            anchor: 0,
            opened: None,
            aim: Aim {
                slot: 0.,
                pull: 0.,
                follow: false,
                held: true,
            },
            cancelled: false,
            reduced: false,
        };
        // A press near the boundary can wobble before the drag starts.
        let ticks = [101., 112., 170., 200., 320., 420., 270., 160., 60., 60.].map(|x| press.move_to(x));
        assert_eq!(ticks, [false, true, false, true, true, false, true, true, true, false]);
    }
}
