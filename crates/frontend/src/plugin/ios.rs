//! UIKit geometry belongs to the main-thread window, not the audio/backend thread.
use std::{marker::PhantomData, rc::Rc};

use bevy::{prelude::*, window::RawHandleWrapper};
use lianyin_device_name::SafeAreaInsetPixels;
use objc2_ui_kit::{UITraitEnvironment, UIUserInterfaceStyle, UIView};
use raw_window_handle::RawWindowHandle;

pub(crate) fn system_dark(handle: &RawHandleWrapper) -> Option<bool> {
    let RawWindowHandle::UiKit(handle) = handle.get_window_handle() else {
        return None;
    };
    // The caller is on the main thread, and the wrapper retains the UIKit view.
    let view = unsafe { handle.ui_view.cast::<UIView>().as_ref() };
    match unsafe { view.traitCollection().userInterfaceStyle() } {
        UIUserInterfaceStyle::Dark => Some(true),
        UIUserInterfaceStyle::Light => Some(false),
        _ => None,
    }
}

/// winit owns its UIViewController and the native appearance invalidation.
/// Include window identity so a late/recreated window receives the current style.
pub(crate) fn sync_appearance(
    _main_thread: bevy::ecs::system::NonSendMarker,
    theme: Res<ui_widget::UiTheme>,
    navigation: Option<Res<crate::router_setup::PageNavigationState>>,
    appearances: Query<&crate::ui::view::player::PlayerAppearance>,
    windows: Query<Entity, With<bevy::window::PrimaryWindow>>,
    mut applied: Local<Option<(winit::window::WindowId, ui_widget::ThemeId)>>,
) {
    use winit::platform::ios::{StatusBarStyle, WindowExtIOS};
    let Ok(entity) = windows.single() else {
        return;
    };
    let frame = navigation.as_ref().and_then(|navigation| navigation.current());
    let route = frame.map(|frame| frame.route_id.as_str());
    let player_theme = frame
        .and_then(|frame| frame.instance())
        .and_then(|owner| appearances.get(owner).ok())
        .map(crate::ui::view::player::PlayerAppearance::system_bar_theme);
    let effective = super::android_system_bars::effective_theme_for_route(theme.id(), route, player_theme);
    bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
        let Some(window) = windows.get_window(entity) else {
            return;
        };
        if *applied == Some((window.id(), effective)) {
            return;
        }
        let style = match effective {
            ui_widget::ThemeId::DarkFlat => StatusBarStyle::LightContent,
            ui_widget::ThemeId::LightFlat => StatusBarStyle::DarkContent,
        };
        window.set_preferred_status_bar_style(style);
        *applied = Some((window.id(), effective));
    });
}

#[derive(Default)]
pub(super) struct IosMainThread {
    window: Option<Entity>,
    generation: u64,
    _main_thread: PhantomData<Rc<()>>,
}

pub(super) fn safe_area(
    state: &mut IosMainThread,
    entity: Entity,
    window: &Window,
    handle: &RawHandleWrapper,
) -> SafeAreaInsetPixels {
    if state.window != Some(entity) {
        state.window = Some(entity);
        state.generation += 1;
    }
    let generation = state.generation;
    let RawWindowHandle::UiKit(handle) = handle.get_window_handle() else {
        return SafeAreaInsetPixels {
            generation,
            ..Default::default()
        };
    };
    // SAFETY: the caller's NonSendMut system runs on the UIKit main thread. The
    // queried RawHandleWrapper retains its window and its UIView for this call.
    let view = unsafe { handle.ui_view.cast::<UIView>().as_ref() };
    let insets = view.safeAreaInsets();
    let scale = window.scale_factor();
    // UIKit expresses both rectangles in the owning view's points. The guide
    // falls back to the bottom safe area when the software keyboard is hidden.
    let keyboard = view.keyboardLayoutGuide().layoutFrame();
    let bounds = view.bounds();
    let keyboard_bottom =
        ((bounds.origin.y + bounds.size.height - keyboard.origin.y).clamp(0.0, bounds.size.height) as f32) * scale;
    SafeAreaInsetPixels {
        structural_top: insets.top as f32 * scale,
        structural_right: insets.right as f32 * scale,
        structural_bottom: insets.bottom as f32 * scale,
        structural_left: insets.left as f32 * scale,
        keyboard_bottom,
        generation,
        observed: true,
        ..Default::default()
    }
}
