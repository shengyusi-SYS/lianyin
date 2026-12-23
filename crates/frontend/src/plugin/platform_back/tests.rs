use super::*;
use crate::plugin::{back_navigation::BackNavigationPlugin, ui_redraw_burst::UiRedrawBurstPlugin};
use crate::router_setup::{
    PageArgs, PageNavigationState, R_HOME, R_SONGS, TestNavigationPlugin, push_page_fixture,
    test_support::settle_navigation,
};
use bevy::input::{ButtonState, mouse::MouseButtonInput};

fn fixture() -> (App, Entity) {
    // T2: real Bevy mouse messages -> upstream platform adapter -> existing
    // application Back policy -> production router publication.
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        TestNavigationPlugin,
        UiRedrawBurstPlugin,
        BackNavigationPlugin,
        PlatformBackPlugin,
    ));
    let window = app
        .world_mut()
        .spawn((
            Window {
                focused: true,
                ..default()
            },
            PrimaryWindow,
        ))
        .id();
    app.update(); // Publish the real router host before the first request.
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    settle_navigation(&mut app);
    push_page_fixture(app.world_mut(), R_SONGS, PageArgs::new());
    settle_navigation(&mut app);
    (app, window)
}

fn input(app: &mut App, window: Entity, button: MouseButton, state: ButtonState) {
    app.world_mut()
        .write_message(MouseButtonInput { window, button, state });
}

fn back(app: &mut App, window: Entity) {
    input(app, window, MouseButton::Back, ButtonState::Pressed);
    input(app, window, MouseButton::Back, ButtonState::Released);
}

#[test]
fn desktop_mouse_back_closes_dialog_then_navigates_once_per_frame_and_keeps_root_window() {
    let (mut app, window) = fixture();
    push_page_fixture(app.world_mut(), "detail", PageArgs::new());
    settle_navigation(&mut app);
    let dialog = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
    back(&mut app, window);
    settle_navigation(&mut app);
    assert!(app.world().get_entity(dialog).is_err());
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 3);

    back(&mut app, window);
    back(&mut app, window);
    settle_navigation(&mut app);
    let navigation = app.world().resource::<PageNavigationState>();
    assert_eq!(navigation.depth(), 2);
    assert_eq!(navigation.current().unwrap().route_id, R_SONGS);

    back(&mut app, window);
    settle_navigation(&mut app);
    back(&mut app, window);
    settle_navigation(&mut app);
    let navigation = app.world().resource::<PageNavigationState>();
    assert_eq!(navigation.depth(), 1);
    assert_eq!(navigation.current().unwrap().route_id, R_HOME);
    assert!(app.world().get::<Window>(window).is_some());
}

#[test]
fn desktop_mouse_back_ignores_release_forward_other_window_and_unfocused_input() {
    let (mut app, window) = fixture();
    let other_window = app.world_mut().spawn(Window::default()).id();
    input(&mut app, window, MouseButton::Back, ButtonState::Released);
    input(&mut app, window, MouseButton::Forward, ButtonState::Pressed);
    back(&mut app, other_window);
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);

    app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
    back(&mut app, window);
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);
}

fn keyboard(app: &mut App, window: Entity, logical_key: bevy::input::keyboard::Key, state: ButtonState, repeat: bool) {
    use bevy::input::keyboard::{KeyCode, KeyboardInput, NativeKeyCode};
    app.world_mut().write_message(KeyboardInput {
        window,
        logical_key,
        key_code: KeyCode::Unidentified(NativeKeyCode::Unidentified),
        state,
        repeat,
        text: None,
    });
}

#[test]
fn android_keys_close_dialog_then_return_through_history_and_ignore_repeats() {
    use bevy::input::keyboard::Key;
    let (mut app, window) = fixture();
    let dialog = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
    keyboard(&mut app, window, Key::BrowserBack, ButtonState::Pressed, true);
    keyboard(&mut app, window, Key::BrowserBack, ButtonState::Released, false);
    keyboard(&mut app, window, Key::Escape, ButtonState::Pressed, false);
    settle_navigation(&mut app);
    assert!(app.world().get_entity(dialog).is_ok());
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);
    keyboard(&mut app, window, Key::BrowserBack, ButtonState::Pressed, false);
    settle_navigation(&mut app);
    assert!(app.world().get_entity(dialog).is_err());
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);
    keyboard(&mut app, window, Key::GoBack, ButtonState::Pressed, false);
    settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 1);
    let root = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance();
    for _ in 0..3 {
        keyboard(&mut app, window, Key::BrowserBack, ButtonState::Pressed, false);
        settle_navigation(&mut app);
        let navigation = app.world().resource::<PageNavigationState>();
        assert_eq!(navigation.depth(), 1);
        assert_eq!(navigation.current().unwrap().instance(), root);
        assert!(app.world().get::<Window>(window).is_some());
    }
}

#[test]
fn android_and_desktop_inputs_share_one_action_and_reject_other_or_unfocused_windows() {
    use bevy::input::keyboard::Key;
    let (mut app, window) = fixture();
    push_page_fixture(app.world_mut(), "detail", PageArgs::new());
    settle_navigation(&mut app);
    keyboard(&mut app, window, Key::BrowserBack, ButtonState::Pressed, false);
    back(&mut app, window);
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);
    let other = app.world_mut().spawn(Window::default()).id();
    keyboard(&mut app, other, Key::GoBack, ButtonState::Pressed, false);
    app.world_mut().get_mut::<Window>(window).unwrap().focused = false;
    keyboard(&mut app, window, Key::GoBack, ButtonState::Pressed, false);
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 2);
}
