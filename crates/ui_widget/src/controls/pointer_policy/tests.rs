//! T2: real picking and native widget observers, with only hit testing supplied in memory.
use crate::controls::{DragGuardPlugin, TapActivate};
use bevy::{
    input::{
        ButtonState, InputPlugin,
        keyboard::{Key, KeyboardInput},
    },
    input_focus::{FocusedInput, InputFocusPlugin},
    picking::{
        DefaultPickingPlugins, PickingSettings, PickingSystems,
        backend::{HitData, PointerHits},
        pointer::{Location, PointerAction, PointerButton, PointerId, PointerInput, PointerLocation, PointerMap},
    },
    prelude::*,
    ui_widgets::{Activate, Button, Checkbox, MenuAction, MenuEvent, MenuItem, ValueChange},
    window::{PrimaryWindow, WindowPlugin, WindowRef},
};

#[derive(Resource, Default)]
struct Hits(std::collections::HashMap<PointerId, Entity>);
#[derive(Resource, Default)]
struct Actions {
    activated: usize,
    changed: usize,
    closed: usize,
    taps: usize,
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((
        InputPlugin,
        WindowPlugin::default(),
        DefaultPickingPlugins,
        InputFocusPlugin,
        bevy::ui_widgets::ButtonPlugin,
        bevy::ui_widgets::CheckboxPlugin,
        bevy::ui_widgets::MenuPlugin,
        DragGuardPlugin,
    ));
    app.world_mut()
        .resource_mut::<PickingSettings>()
        .is_window_picking_enabled = false;
    app.init_resource::<Hits>().init_resource::<Actions>();
    app.add_systems(
        PreUpdate,
        (|pointers: Query<(&PointerId, &PointerLocation)>, hits: Res<Hits>, mut output: MessageWriter<PointerHits>| {
            for (pointer, location) in &pointers {
                if location.location.is_some()
                    && let Some(&entity) = hits.0.get(pointer)
                {
                    output.write(PointerHits::new(
                        *pointer,
                        vec![(entity, HitData::new(entity, 0., None, None))],
                        0.,
                    ));
                }
            }
        })
        .in_set(PickingSystems::Backend),
    );
    app.add_observer(|_: On<Activate>, mut count: ResMut<Actions>| count.activated += 1);
    app.add_observer(|_: On<ValueChange<bool>>, mut count: ResMut<Actions>| count.changed += 1);
    app.add_observer(|_: On<TapActivate>, mut count: ResMut<Actions>| count.taps += 1);
    app.add_observer(|event: On<MenuEvent>, mut count: ResMut<Actions>| {
        if matches!(event.action, MenuAction::CloseAll) {
            count.closed += 1;
        }
    });
    app.update();
    app
}

fn send(app: &mut App, pointer: PointerId, action: PointerAction, x: f32, hit: Option<Entity>) {
    let window = app
        .world_mut()
        .query_filtered::<Entity, With<PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    let location = Location {
        target: bevy::camera::RenderTarget::Window(WindowRef::Entity(window))
            .normalize(None)
            .unwrap(),
        position: Vec2::new(x, 20.),
    };
    if let Some(entity) = app.world().resource::<PointerMap>().get_entity(pointer) {
        // Press does not set the initially absent mouse position. Supply only
        // the hit-test boundary's initial cursor location, as the OS would.
        if app.world().get::<PointerLocation>(entity).unwrap().location.is_none() {
            app.world_mut()
                .entity_mut(entity)
                .insert(PointerLocation::new(location.clone()));
        }
    } else {
        app.world_mut().spawn((pointer, PointerLocation::new(location.clone())));
    }
    let mut hits = app.world_mut().resource_mut::<Hits>();
    if let Some(hit) = hit {
        hits.0.insert(pointer, hit);
    } else {
        hits.0.remove(&pointer);
    }
    app.world_mut()
        .write_message(PointerInput::new(pointer, location, action));
}
fn frame(app: &mut App, pointer: PointerId, action: PointerAction, x: f32, hit: Option<Entity>) {
    send(app, pointer, action, x, hit);
    app.update();
}

#[test]
fn pointer_policy_blocks_native_actions_and_menu_close_after_drag() {
    for kind in 0..3 {
        let mut app = app();
        let target = match kind {
            0 => app.world_mut().spawn(Button).id(),
            1 => app.world_mut().spawn(Checkbox).id(),
            _ => app.world_mut().spawn(MenuItem).id(),
        };
        let pointer = PointerId::Mouse;
        frame(
            &mut app,
            pointer,
            PointerAction::Press(PointerButton::Primary),
            20.,
            Some(target),
        );
        frame(
            &mut app,
            pointer,
            PointerAction::Move {
                delta: Vec2::new(40., 0.),
            },
            60.,
            Some(target),
        );
        frame(
            &mut app,
            pointer,
            PointerAction::Release(PointerButton::Primary),
            60.,
            Some(target),
        );
        let count = app.world().resource::<Actions>();
        assert_eq!((count.activated, count.changed, count.closed), (0, 0, 0), "kind={kind}");
        // Rejection must not leave the next normal click disabled.
        send(
            &mut app,
            pointer,
            PointerAction::Press(PointerButton::Primary),
            20.,
            Some(target),
        );
        send(
            &mut app,
            pointer,
            PointerAction::Release(PointerButton::Primary),
            20.,
            Some(target),
        );
        app.update();
        let count = app.world().resource::<Actions>();
        assert_eq!(count.activated + count.changed, 1, "kind={kind}");
        assert_eq!(count.closed, usize::from(kind == 2));
    }
}

#[test]
fn tab_press_ends_on_drag_without_stealing_selection() {
    let mut app = app();
    app.add_plugins((bevy::ui_widgets::TabPlugin, crate::TabBarPlugin));
    let bar = app
        .world_mut()
        .spawn(crate::compact_tab_bar(&["Local", "Remote"], 0))
        .id();
    let tab = crate::tab_button(app.world(), bar, 1).unwrap();
    let pointer = PointerId::Mouse;
    let primary = PointerButton::Primary;
    frame(&mut app, pointer, PointerAction::Press(primary), 20., Some(tab));
    assert!(app.world().get::<bevy::ui::Pressed>(tab).is_some());
    frame(
        &mut app,
        pointer,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(tab),
    );
    assert!(app.world().get::<bevy::ui::Pressed>(tab).is_none());
    frame(&mut app, pointer, PointerAction::Release(primary), 60., Some(tab));
    assert_eq!(app.world().get::<crate::TabBar>(bar).unwrap().active_index, 0);
    frame(&mut app, pointer, PointerAction::Press(primary), 60., Some(tab));
    frame(&mut app, pointer, PointerAction::Release(primary), 60., Some(tab));
    assert_eq!(app.world().get::<crate::TabBar>(bar).unwrap().active_index, 1);
    assert!(app.world().get::<bevy::ui::Pressed>(tab).is_none());
}

#[test]
fn pointer_policy_allows_small_motion_and_keyboard_during_another_drag() {
    let mut app = app();
    let first = app.world_mut().spawn(Button).id();
    let second = app.world_mut().spawn(Button).id();
    let pointer = PointerId::Mouse;
    send(
        &mut app,
        pointer,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(first),
    );
    send(
        &mut app,
        pointer,
        PointerAction::Move { delta: Vec2::X * 2. },
        22.,
        Some(first),
    );
    send(
        &mut app,
        pointer,
        PointerAction::Release(PointerButton::Primary),
        22.,
        Some(first),
    );
    app.update();
    assert_eq!(app.world().resource::<Actions>().taps, 1);

    frame(
        &mut app,
        pointer,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(first),
    );
    frame(
        &mut app,
        pointer,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(first),
    );
    let window = app
        .world_mut()
        .query_filtered::<Entity, With<PrimaryWindow>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(FocusedInput::new(
        second,
        KeyboardInput {
            key_code: KeyCode::Enter,
            logical_key: Key::Enter,
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window,
        },
        window,
    ));
    app.world_mut().flush();
    assert_eq!(app.world().resource::<Actions>().taps, 2);
}

#[test]
fn pointer_policy_tracks_maximum_excursion_and_final_release_position() {
    for returned_to_start in [false, true] {
        let mut app = app();
        let target = app.world_mut().spawn(Button).id();
        frame(
            &mut app,
            PointerId::Mouse,
            PointerAction::Press(PointerButton::Primary),
            20.,
            Some(target),
        );
        if returned_to_start {
            send(
                &mut app,
                PointerId::Mouse,
                PointerAction::Move { delta: Vec2::X * 40. },
                60.,
                Some(target),
            );
            send(
                &mut app,
                PointerId::Mouse,
                PointerAction::Move { delta: -Vec2::X * 40. },
                20.,
                Some(target),
            );
        }
        // A touch release can carry a new location without a preceding Move.
        send(
            &mut app,
            PointerId::Mouse,
            PointerAction::Release(PointerButton::Primary),
            if returned_to_start { 20. } else { 60. },
            Some(target),
        );
        app.update();
        assert_eq!(app.world().resource::<Actions>().activated, 0);
    }
}

#[test]
fn pointer_policy_isolates_other_pointers_and_same_frame_repress() {
    let mut app = app();
    let first = app.world_mut().spawn(Button).id();
    let second = app.world_mut().spawn(Button).id();
    let a = PointerId::Touch(11);
    let b = PointerId::Touch(12);
    for (pointer, target) in [(a, first), (b, second)] {
        frame(
            &mut app,
            pointer,
            PointerAction::Press(PointerButton::Primary),
            20.,
            Some(target),
        );
        frame(
            &mut app,
            pointer,
            PointerAction::Move { delta: Vec2::X * 40. },
            60.,
            Some(target),
        );
    }
    frame(&mut app, b, PointerAction::Cancel, 60., Some(second));
    frame(
        &mut app,
        a,
        PointerAction::Release(PointerButton::Primary),
        60.,
        Some(first),
    );
    assert_eq!(app.world().resource::<Actions>().activated, 0);
    // The old release must not erase a new press arriving in the same frame.
    for action in [
        PointerAction::Press(PointerButton::Primary),
        PointerAction::Release(PointerButton::Primary),
        PointerAction::Press(PointerButton::Primary),
    ] {
        send(&mut app, a, action, 20., Some(first));
    }
    app.update();
    assert_eq!(app.world().resource::<Actions>().activated, 1);
    send(
        &mut app,
        a,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(first),
    );
    send(
        &mut app,
        a,
        PointerAction::Release(PointerButton::Primary),
        60.,
        Some(first),
    );
    app.update();
    assert_eq!(app.world().resource::<Actions>().activated, 1);
}

#[test]
fn pointer_policy_resolves_child_owner_and_preserves_text_input_clicks() {
    let mut app = app();
    let parent = app.world_mut().spawn(Button).id();
    let label = app.world_mut().spawn(ChildOf(parent)).id();
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(label),
    );
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(label),
    );
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Release(PointerButton::Primary),
        60.,
        Some(label),
    );
    assert_eq!(app.world().resource::<Actions>().activated, 0);
    let input = app
        .world_mut()
        .spawn((bevy::ui_widgets::TextInput, ChildOf(parent)))
        .observe(
            |mut click: On<bevy::picking::events::PointerClick>, mut count: ResMut<Actions>| {
                click.propagate(false);
                count.changed += 1;
            },
        )
        .id();
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(input),
    );
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(input),
    );
    frame(
        &mut app,
        PointerId::Mouse,
        PointerAction::Release(PointerButton::Primary),
        60.,
        Some(input),
    );
    assert_eq!(
        app.world().resource::<Actions>().changed,
        1,
        "native text selection keeps its click stream"
    );
}

#[test]
fn pointer_policy_empty_hover_cancel_restores_owner_and_next_click() {
    let mut app = app();
    let first = app.world_mut().spawn(Button).id();
    let next = app.world_mut().spawn(Button).id();
    let pointer = PointerId::Mouse;
    frame(
        &mut app,
        pointer,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(first),
    );
    frame(
        &mut app,
        pointer,
        PointerAction::Move { delta: Vec2::X * 40. },
        60.,
        Some(first),
    );
    frame(&mut app, pointer, PointerAction::Cancel, 60., None);
    assert!(app.world().get::<bevy::ui::Pressed>(first).is_none());
    send(
        &mut app,
        pointer,
        PointerAction::Press(PointerButton::Primary),
        20.,
        Some(next),
    );
    send(
        &mut app,
        pointer,
        PointerAction::Release(PointerButton::Primary),
        20.,
        Some(next),
    );
    app.update();
    assert_eq!(app.world().resource::<Actions>().taps, 1);
}
