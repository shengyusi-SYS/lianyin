//! Eligibility before native widget side effects. Picking owns input sequencing;
//! only currently active policy-bearing presses are recorded.
use bevy::{
    camera::NormalizedRenderTarget,
    ecs::system::SystemParam,
    picking::{
        PickingSystems,
        backend::HitData,
        events::{
            Pointer, PointerCancel, PointerClick, PointerClickFilter, PointerDrag, PointerDragEnd, PointerPress,
            PointerRelease, PointerState,
        },
        hover::PointerCaptureMap,
        pointer::{PointerButton, PointerId},
    },
    prelude::*,
    ui::{InteractionDisabled, Pressed},
    ui_widgets::{ActivateOnPress, SliderDragState, Tab},
};
use std::collections::HashMap;

/// Nearest policy wins. Native boundaries preserve text/continuous input inside
/// clickable parents. Tap distances use window-logical pixels, independent of UI scale.
#[derive(Component, Default, Clone, Copy, PartialEq, Eq)]
pub enum PointerPolicy {
    #[default]
    Tap,
    Native,
}
const TAP_DISTANCE: f32 = 8.0;
const TAP_DISTANCE_SQUARED: f32 = TAP_DISTANCE * TAP_DISTANCE;
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PressKey {
    pointer: PointerId,
    button: PointerButton,
    hit: Entity,
}
struct Press {
    owner: Entity,
    start: Vec2,
    target: NormalizedRenderTarget,
    maximum_squared: f32,
    invalid: bool,
    ended: bool,
    pointer: Pointer,
    hit: HitData,
}
/// Active pointer state, retaining its historical public name without a global
/// activation flag. This resource never blocks unrelated keyboard input.
#[derive(Resource, Default)]
pub struct DragGuard {
    presses: HashMap<PressKey, Press>,
}
impl DragGuard {
    pub fn is_dragging(&self) -> bool {
        self.presses
            .values()
            .any(|press| press.maximum_squared > 0.0 && !press.ended)
    }
}
#[derive(SystemParam)]
pub(crate) struct Targets<'w, 's> {
    policies: Query<'w, 's, &'static PointerPolicy>,
    parents: Query<'w, 's, &'static ChildOf>,
    early: Query<'w, 's, (), With<ActivateOnPress>>,
    shown: Query<'w, 's, (Option<&'static Node>, Option<&'static Visibility>)>,
}
fn resolve(
    mut entity: Entity,
    mut lookup: impl FnMut(Entity) -> (Option<PointerPolicy>, Option<Entity>, bool),
) -> Option<(Entity, PointerPolicy)> {
    loop {
        let (policy, parent, early) = lookup(entity);
        if early {
            return Some((entity, PointerPolicy::Native));
        }
        if let Some(policy) = policy {
            return Some((entity, policy));
        }
        entity = parent?;
    }
}
fn visible(mut entity: Entity, mut lookup: impl FnMut(Entity) -> Option<(Option<Entity>, bool)>) -> bool {
    loop {
        let Some((parent, shown)) = lookup(entity) else {
            return false;
        };
        if !shown {
            return false;
        }
        let Some(parent) = parent else { return true };
        entity = parent;
    }
}
fn shown(node: Option<&Node>, visibility: Option<&Visibility>) -> bool {
    node.is_none_or(|node| node.display != Display::None) && visibility != Some(&Visibility::Hidden)
}
fn focused(target: &NormalizedRenderTarget, lookup: impl FnOnce(Entity) -> Option<bool>) -> bool {
    match target {
        NormalizedRenderTarget::Window(window) => lookup(window.entity()).unwrap_or(false),
        _ => true,
    }
}
pub(super) fn install(app: &mut App) {
    use bevy::ui_widgets as native;
    app.register_required_components::<native::Button, PointerPolicy>()
        .register_required_components::<native::Checkbox, PointerPolicy>()
        .register_required_components::<native::RadioButton, PointerPolicy>()
        .register_required_components::<native::Tab, PointerPolicy>()
        .register_required_components::<native::MenuItem, PointerPolicy>()
        .register_required_components::<native::ListItem, PointerPolicy>()
        .register_required_components::<super::select::Select, PointerPolicy>()
        .register_required_components_with::<native::TextInput, PointerPolicy>(|| PointerPolicy::Native)
        .register_required_components_with::<native::Slider, PointerPolicy>(|| PointerPolicy::Native)
        .register_required_components_with::<native::Scrollbar, PointerPolicy>(|| PointerPolicy::Native)
        .register_required_components_with::<native::ScrollbarThumb, PointerPolicy>(|| PointerPolicy::Native)
        .register_required_components_with::<native::MenuButton, PointerPolicy>(|| PointerPolicy::Native)
        .init_resource::<DragGuard>()
        .insert_resource(PointerClickFilter(eligible))
        .add_observer(press)
        .add_observer(drag)
        .add_observer(release)
        .add_observer(drag_end)
        .add_observer(cancel)
        .add_systems(PreUpdate, (ApplyDeferred, cleanup).chain().after(PickingSystems::Last));
}
fn press(event: On<PointerPress>, targets: Targets, mut guard: ResMut<DragGuard>) {
    if event.entity != event.original_event_target() {
        return;
    }
    let Some((owner, _)) = resolve(event.entity, |entity| {
        (
            targets.policies.get(entity).ok().copied(),
            targets.parents.get(entity).ok().map(ChildOf::parent),
            targets.early.contains(entity),
        )
    }) else {
        return;
    };
    guard.presses.insert(
        PressKey {
            pointer: event.pointer.id,
            button: event.button,
            hit: event.entity,
        },
        Press {
            owner,
            start: event.pointer.position,
            target: event.pointer.target.clone(),
            maximum_squared: 0.0,
            invalid: false,
            ended: false,
            pointer: event.pointer.clone(),
            hit: event.hit.clone(),
        },
    );
}
fn drag(event: On<PointerDrag>, mut guard: ResMut<DragGuard>) {
    if event.entity != event.original_event_target() {
        return;
    }
    if let Some(press) = guard.presses.get_mut(&PressKey {
        pointer: event.pointer.id,
        button: event.button,
        hit: event.entity,
    }) {
        press.invalid |= press.target != event.pointer.target;
        if !press.invalid {
            press.maximum_squared = press
                .maximum_squared
                .max(press.start.distance_squared(event.pointer.position));
        }
        press.pointer = event.pointer.clone();
    }
}
fn release(event: On<PointerRelease>, mut guard: ResMut<DragGuard>) {
    for (key, press) in &mut guard.presses {
        if key.pointer == event.pointer.id && key.button == event.button {
            press.ended = true;
        }
    }
}
fn drag_end(event: On<PointerDragEnd>, mut guard: ResMut<DragGuard>) {
    for (key, press) in &mut guard.presses {
        if key.pointer == event.pointer.id && key.button == event.button {
            press.ended = true;
        }
    }
}
fn cancel(event: On<PointerCancel>, mut guard: ResMut<DragGuard>) {
    for (key, press) in &mut guard.presses {
        if key.pointer == event.pointer.id && press.target == event.pointer.target {
            press.invalid = true;
            press.ended = true;
        }
    }
}
fn eligible(world: &World, event: &PointerClick) -> bool {
    let Some((owner, policy)) = resolve(event.entity, |entity| {
        (
            world.get::<PointerPolicy>(entity).copied(),
            world.get::<ChildOf>(entity).map(ChildOf::parent),
            world.get::<ActivateOnPress>(entity).is_some(),
        )
    }) else {
        return true;
    };
    if policy == PointerPolicy::Native {
        return true;
    }
    if !visible(owner, |entity| {
        world.get_entity(entity).ok().map(|_| {
            (
                world.get::<ChildOf>(entity).map(ChildOf::parent),
                shown(world.get::<Node>(entity), world.get::<Visibility>(entity)),
            )
        })
    }) || !focused(&event.pointer.target, |entity| {
        world.get::<Window>(entity).map(|window| window.focused)
    }) {
        return false;
    }
    let Some(press) = world.get_resource::<DragGuard>().and_then(|guard| {
        guard.presses.get(&PressKey {
            pointer: event.pointer.id,
            button: event.button,
            hit: event.entity,
        })
    }) else {
        return false;
    };
    press.owner == owner
        && !press.invalid
        && press.target == event.pointer.target
        && press
            .maximum_squared
            .max(press.start.distance_squared(event.pointer.position))
            <= TAP_DISTANCE_SQUARED
}
pub(crate) fn cleanup(
    mut guard: ResMut<DragGuard>,
    state: Option<Res<PointerState>>,
    targets: Targets,
    windows: Query<&Window>,
    pressed: Query<(), With<Pressed>>,
    tabs: Query<&ChildOf, With<Tab>>,
    disabled: Query<(), With<InteractionDisabled>>,
    sliders: Query<&SliderDragState>,
    mut captures: Option<ResMut<PointerCaptureMap>>,
    mut commands: Commands,
) {
    if guard.presses.is_empty() {
        return;
    }
    let expired = guard
        .presses
        .iter()
        .filter_map(|(key, press)| {
            let active = state.as_ref().map_or(!press.ended, |state| {
                state
                    .get(key.pointer, key.button)
                    .is_some_and(|state| state.pressing.contains_key(&key.hit))
            });
            let shown = visible(press.owner, |entity| {
                targets.shown.get(entity).ok().map(|(node, visibility)| {
                    (
                        targets.parents.get(entity).ok().map(ChildOf::parent),
                        shown(node, visibility),
                    )
                })
            });
            let active = active
                && targets.shown.contains(key.hit)
                && !press.invalid
                && shown
                && focused(&press.target, |entity| {
                    windows.get(entity).ok().map(|window| window.focused)
                });
            // Bevy tabs select on click and don't set Pressed. Derive only their
            // visual feedback from the same pointer lifetime and tap threshold.
            if active
                && key.button == PointerButton::Primary
                && let Ok(parent) = tabs.get(press.owner)
            {
                let down = press.maximum_squared <= TAP_DISTANCE_SQUARED
                    && !disabled.contains(press.owner)
                    && !disabled.contains(parent.parent());
                if down != pressed.contains(press.owner) {
                    if down {
                        commands.entity(press.owner).insert(Pressed);
                    } else {
                        commands.entity(press.owner).remove::<Pressed>();
                    }
                }
            }
            (!active).then(|| (*key, press.owner, press.pointer.clone(), press.hit.clone()))
        })
        .collect::<Vec<_>>();
    if expired.is_empty() {
        return;
    }
    for (key, _, _, _) in &expired {
        guard.presses.remove(key);
    }
    for (key, owner, pointer, hit) in expired {
        if guard.presses.values().any(|press| press.owner == owner) {
            continue;
        }
        let pointer_still_active = guard.presses.keys().any(|active| active.pointer == key.pointer);
        if !pointer_still_active
            && !tabs.contains(owner)
            && (pressed.contains(owner) || sliders.get(owner).is_ok_and(|drag| drag.dragging))
        {
            commands.trigger(PointerCancel {
                entity: owner,
                pointer,
                hit,
            });
        }
        if pressed.contains(owner) {
            commands.entity(owner).remove::<Pressed>();
        }
        if let Some(captures) = captures.as_mut()
            && captures
                .get(&key.pointer)
                .is_some_and(|(entity, _)| entity == owner || entity == key.hit)
        {
            captures.release(key.pointer);
        }
    }
}
#[cfg(test)]
mod tests;
