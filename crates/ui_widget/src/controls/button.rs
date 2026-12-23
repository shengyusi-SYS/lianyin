//! Native button input shared by every button presentation.

use bevy::{
    app::{App, Plugin},
    ecs::{
        lifecycle::Insert,
        observer::On,
        query::With,
        system::{Commands, Query},
    },
    ui::{InteractionDisabled, Pressed},
    ui_widgets::Button,
};

/// Disabling a button cancels its current press. The pinned Bevy button skips
/// release/cancel cleanup while disabled, including when Click disables it
/// before the same pointer's Release is dispatched.
fn clear_disabled_button_press(
    event: On<Insert<InteractionDisabled>>,
    pressed_buttons: Query<(), (With<Button>, With<Pressed>)>,
    mut commands: Commands,
) {
    if pressed_buttons.contains(event.entity) {
        commands.entity(event.entity).remove::<Pressed>();
    }
}

/// Finish native button input when an action disables its own control.
pub struct ButtonPlugin;

impl Plugin for ButtonPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(clear_disabled_button_press);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_click_cancels_press_when_the_button_is_disabled() {
        use crate::controls::drag_guard::{DragGuardPlugin, TapActivate};
        use bevy::{
            camera::NormalizedRenderTarget,
            picking::{
                backend::HitData,
                events::{Pointer, PointerClick, PointerPress, PointerRelease},
                pointer::{Location, PointerButton, PointerId},
            },
            prelude::{App, On, Vec2},
            window::WindowRef,
        };

        // T2/default: real headless button -> TapActivate -> disabled -> release.
        // No window, renderer, backend or real pointer is required.
        for pointer in [PointerId::Mouse, PointerId::Touch(1)] {
            let mut app = App::new();
            app.add_plugins((bevy::ui_widgets::ButtonPlugin, DragGuardPlugin, ButtonPlugin));
            let button = app.world_mut().spawn(Button).id();
            app.world_mut()
                .entity_mut(button)
                .observe(|ev: On<TapActivate>, mut commands: Commands| {
                    commands.entity(ev.entity).insert(InteractionDisabled);
                });
            app.update();
            let window = app.world_mut().spawn_empty().id();
            let location = Location {
                target: NormalizedRenderTarget::Window(WindowRef::Entity(window).normalize(None).unwrap()),
                position: Vec2::ZERO,
            };
            let hit = HitData::new(window, 0.0, None, None);
            app.world_mut().trigger(PointerPress {
                pointer: Pointer::new(pointer, location.clone()),
                entity: button,
                button: PointerButton::Primary,
                hit: hit.clone(),
                count: 1,
            });
            app.world_mut().flush();
            assert!(app.world().get::<Pressed>(button).is_some());
            // Picking dispatches Click before Release; the click starts an async operation.
            app.world_mut().trigger(PointerClick {
                pointer: Pointer::new(pointer, location.clone()),
                entity: button,
                button: PointerButton::Primary,
                hit: hit.clone(),
                count: 1,
                duration: std::time::Duration::ZERO,
            });
            app.world_mut().flush();
            assert!(app.world().get::<InteractionDisabled>(button).is_some());
            app.world_mut().trigger(PointerRelease {
                pointer: Pointer::new(pointer, location),
                entity: button,
                button: PointerButton::Primary,
                hit,
            });
            app.update();
            app.world_mut().entity_mut(button).remove::<InteractionDisabled>();
            app.update();
            assert!(
                app.world().get::<Pressed>(button).is_none(),
                "released async button kept Pressed"
            );
        }
    }
}
