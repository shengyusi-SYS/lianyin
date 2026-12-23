//! Completes the pinned native slider's pointer lifecycle after native observers
//! have emitted their values. Native widgets retain all input and value math.
use bevy::{
    picking::{
        PickingSystems,
        events::{PointerCancel, PointerDragEnd, PointerDragStart, PointerPress, PointerRelease},
        hover::PointerCaptureMap,
        pointer::{PointerButton, PointerId},
    },
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Slider, SliderDragState, ValueChange},
};

/// Emitted after the final value, or after cancellation without a final value.
/// Consumers release their per-gesture state here, including on disabled release.
#[derive(EntityEvent)]
pub struct SliderInteractionEnd {
    pub entity: Entity,
}

#[derive(Component, Default)]
pub(crate) struct PointerInteraction(Option<Gesture>);

struct Gesture {
    pointer: PointerId,
    original: bevy::picking::events::Pointer,
    hit: bevy::picking::backend::HitData,
    button: PointerButton,
    dragged: bool,
    ended: bool,
    cancelled: bool,
    final_seen: bool,
    preview: Option<f32>,
}

pub(crate) fn install(app: &mut App) {
    if !app.is_plugin_added::<SliderInputPlugin>() {
        app.add_plugins(SliderInputPlugin);
    }
}

struct SliderInputPlugin;
impl Plugin for SliderInputPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(press)
            .add_observer(drag_start)
            .add_observer(release)
            .add_observer(drag_end)
            .add_observer(cancel)
            .add_observer(value_changed)
            // Complete native pointer input before Update consumers normalize and
            // project its value; a late final must not restore the raw preview.
            .add_systems(
                PreUpdate,
                finish
                    .after(PickingSystems::Last)
                    .after(crate::controls::pointer_policy::cleanup),
            );
    }
}

fn press(event: On<PointerPress>, mut sliders: Query<(&mut PointerInteraction, Has<InteractionDisabled>)>) {
    let Ok((mut interaction, disabled)) = sliders.get_mut(event.entity) else {
        return;
    };
    if disabled || interaction.0.is_some() {
        return;
    }
    interaction.0 = Some(Gesture {
        pointer: event.pointer.id,
        original: event.pointer.clone(),
        hit: event.hit.clone(),
        button: event.button,
        dragged: false,
        ended: false,
        cancelled: false,
        final_seen: false,
        preview: None,
    });
}

fn drag_start(event: On<PointerDragStart>, mut sliders: Query<&mut PointerInteraction>) {
    if let Ok(mut interaction) = sliders.get_mut(event.entity)
        && let Some(gesture) = interaction.0.as_mut()
        && gesture.pointer == event.pointer.id
        && gesture.button == event.button
    {
        gesture.dragged = true;
    }
}

fn release(event: On<PointerRelease>, mut sliders: Query<&mut PointerInteraction>) {
    if let Ok(mut interaction) = sliders.get_mut(event.entity)
        && let Some(gesture) = interaction.0.as_mut()
        && gesture.pointer == event.pointer.id
        && gesture.button == event.button
    {
        gesture.ended = true;
    }
}

fn drag_end(event: On<PointerDragEnd>, mut sliders: Query<&mut PointerInteraction>) {
    if let Ok(mut interaction) = sliders.get_mut(event.entity)
        && let Some(gesture) = interaction.0.as_mut()
        && gesture.pointer == event.pointer.id
        && gesture.button == event.button
    {
        gesture.ended = true;
    }
}

fn cancel(
    event: On<PointerCancel>,
    mut sliders: Query<(Option<&mut PointerInteraction>, &mut SliderDragState), With<Slider>>,
    mut captures: ResMut<PointerCaptureMap>,
) {
    let Ok((interaction, mut drag)) = sliders.get_mut(event.entity) else {
        return;
    };
    if let Some(mut interaction) = interaction {
        if let Some(gesture) = interaction.0.as_mut() {
            if gesture.pointer != event.pointer.id || gesture.original.target != event.pointer.target {
                return;
            }
            gesture.ended = true;
            gesture.cancelled = true;
        }
    }
    // The pinned native Cancel only removes Pressed; it never emits DragEnd.
    // Repair terminal input state here for both skins, without a final value.
    if captures
        .0
        .iter()
        .any(|(pointer, (owner, _))| *owner == event.entity && *pointer != event.pointer.id)
    {
        return;
    }
    if drag.dragging {
        drag.dragging = false;
    }
    if captures
        .0
        .get(&event.pointer.id)
        .is_some_and(|(owner, _)| *owner == event.entity)
    {
        captures.release(event.pointer.id);
    }
}

fn value_changed(event: On<ValueChange<f32>>, mut sliders: Query<&mut PointerInteraction>) {
    if let Ok(mut interaction) = sliders.get_mut(event.source)
        && let Some(gesture) = interaction.0.as_mut()
    {
        gesture.preview = Some(event.value);
        gesture.final_seen |= event.is_final;
    }
}

fn finish(mut sliders: Query<(Entity, &mut PointerInteraction, Has<InteractionDisabled>)>, mut commands: Commands) {
    for (entity, mut interaction, disabled) in &mut sliders {
        if !interaction.0.as_ref().is_some_and(|gesture| gesture.ended) {
            continue;
        }
        let Some(gesture) = interaction.0.take() else { continue };
        // Snap track presses emit a preview even when no drag ever starts.
        // A native drag already emits its final value before this schedule runs.
        if !gesture.dragged
            && !gesture.cancelled
            && !gesture.final_seen
            && !disabled
            && let Some(value) = gesture.preview
        {
            commands.trigger(ValueChange {
                source: entity,
                value,
                is_final: true,
            });
        }
        commands.trigger(SliderInteractionEnd { entity });
    }
}

/// End one actual slider's pointer interaction without a final value. This also
/// covers the native controls shared by the legacy skin. Other targets survive.
pub fn cancel_slider_interaction(world: &mut World, entity: Entity) {
    use bevy::picking::{
        events::{Pointer, PointerState},
        hover::PointerCaptureMap,
    };
    use bevy::ui::Pressed;
    use bevy::ui_widgets::SliderDragState;
    let mut pointers = world
        .get_resource::<PointerState>()
        .map(|state| {
            state
                .pointer_buttons
                .iter()
                .filter_map(|((pointer, _), state)| {
                    state
                        .pressing
                        .get(&entity)
                        .map(|(location, _, hit)| (*pointer, location.clone(), hit.clone()))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(gesture) = world
        .get::<PointerInteraction>(entity)
        .and_then(|interaction| interaction.0.as_ref())
        && !pointers.iter().any(|(pointer, _, _)| *pointer == gesture.pointer)
    {
        pointers.push((gesture.pointer, gesture.original.location(), gesture.hit.clone()));
    }
    for (pointer, location, hit) in pointers {
        world.trigger(PointerCancel {
            entity,
            pointer: Pointer::new(pointer, location),
            hit,
        });
    }
    if let Some(mut captures) = world.get_resource_mut::<PointerCaptureMap>() {
        let pointers = captures
            .0
            .iter()
            .filter_map(|(pointer, (target, _))| (*target == entity).then_some(*pointer))
            .collect::<Vec<_>>();
        for pointer in pointers {
            captures.release(pointer);
        }
    }
    if let Some(mut state) = world.get_resource_mut::<PointerState>() {
        for state in state.pointer_buttons.values_mut() {
            state.pressing.remove(&entity);
            state.dragging.remove(&entity);
            state.dragging_over.remove(&entity);
            state.clicking.remove(&entity);
        }
    }
    if let Some(mut drag) = world.get_mut::<SliderDragState>(entity) {
        drag.dragging = false;
    }
    if let Some(mut interaction) = world.get_mut::<PointerInteraction>(entity) {
        interaction.0 = None;
    }
    if let Ok(mut target) = world.get_entity_mut(entity) {
        target.remove::<Pressed>();
    }
    world.trigger(SliderInteractionEnd { entity });
}
