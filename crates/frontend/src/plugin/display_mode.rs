#[cfg(not(any(target_os = "android", target_os = "ios")))]
use bevy::ecs::system::NonSendMarker;
use bevy::prelude::*;
use lianyin_share::structs::settings::{DisplayMode, FrameRateLimit, FrontendSettings, UiScalePreference};

/// Saved preferences are independent of temporary native window state.
/// The per-setting write gates survive settings-page navigation until each save completes.
#[derive(Resource)]
pub struct DisplayPreferences {
    pub display_mode: DisplayMode,
    pub frame_rate_limit: FrameRateLimit,
    pub ui_scale: UiScalePreference,
    pub saving_display_mode: bool,
    pub saving_frame_rate_limit: bool,
    pub saving_ui_scale: bool,
}

impl From<&FrontendSettings> for DisplayPreferences {
    fn from(settings: &FrontendSettings) -> Self {
        Self {
            display_mode: settings.display_mode,
            frame_rate_limit: settings.frame_rate_limit,
            ui_scale: settings.ui_scale,
            saving_display_mode: false,
            saving_frame_rate_limit: false,
            saving_ui_scale: false,
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn window_mode(mode: DisplayMode) -> bevy::window::WindowMode {
    use bevy::window::{MonitorSelection, WindowMode};
    match mode {
        DisplayMode::Normal => WindowMode::Windowed,
        DisplayMode::Fullscreen => WindowMode::BorderlessFullscreen(MonitorSelection::Current),
    }
}

pub fn apply(world: &mut World, mode: DisplayMode) -> anyhow::Result<()> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let mut query = world.query_filtered::<&mut Window, With<bevy::window::PrimaryWindow>>();
        let mut window = query.single_mut(world)?;
        window.mode = window_mode(mode);
        world.insert_resource(NativeModeRequest(mode));
    }
    #[cfg(target_os = "android")]
    android::request(world, mode)?;
    #[cfg(target_os = "ios")]
    ios::request(world, mode)?;
    Ok(())
}

pub struct DisplayModePlugin;

impl Plugin for DisplayModePlugin {
    fn build(&self, app: &mut App) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        app.add_systems(Update, toggle_fullscreen_shortcut)
            .add_systems(Last, apply_native_request);
        #[cfg(target_os = "android")]
        app.add_systems(Startup, |world: &mut World| {
            let mode = world.resource::<DisplayPreferences>().display_mode;
            if let Err(error) = apply(world, mode) {
                warn!(%error, "could not apply initial display mode");
                application_failed(world);
            }
        })
        .add_systems(Update, android::observe_request);
        #[cfg(target_os = "ios")]
        app.add_systems(Update, ios::apply_initial_mode);
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use winit::platform::ios::WindowExtIOS;

    fn set_mode(entity: Entity, mode: DisplayMode) -> bool {
        bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
            let Some(window) = windows.get_window(entity) else {
                return false;
            };
            let fullscreen = mode == DisplayMode::Fullscreen;
            window.set_prefers_status_bar_hidden(fullscreen);
            window.set_prefers_home_indicator_hidden(fullscreen);
            true
        })
    }

    pub(super) fn request(world: &mut World, mode: DisplayMode) -> anyhow::Result<()> {
        let entity = world
            .query_filtered::<Entity, With<bevy::window::PrimaryWindow>>()
            .single(world)?;
        anyhow::ensure!(set_mode(entity, mode), "iOS window is not ready");
        Ok(())
    }

    pub(super) fn apply_initial_mode(
        _main_thread: bevy::ecs::system::NonSendMarker,
        windows: Query<Entity, With<bevy::window::PrimaryWindow>>,
        preferences: Res<DisplayPreferences>,
        mut applied: Local<Option<Entity>>,
    ) {
        let Ok(entity) = windows.single() else { return };
        if *applied != Some(entity) && set_mode(entity, preferences.display_mode) {
            *applied = Some(entity);
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Resource)]
struct NativeModeRequest(DisplayMode);

/// Temporary window commands never change the saved startup preference.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn toggle_fullscreen_shortcut(
    _main_thread: NonSendMarker,
    mut input: MessageReader<bevy::input::keyboard::KeyboardInput>,
    keys: Res<ButtonInput<KeyCode>>,
    windows: Query<(Entity, &Window), With<bevy::window::PrimaryWindow>>,
    mut commands: Commands,
) {
    let primary = windows.single().ok();
    for event in input.read() {
        let Some((entity, window)) = primary else {
            continue;
        };
        if event.window != entity || !window.focused || !event.state.is_pressed() || event.repeat {
            continue;
        }
        let control = keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]);
        let super_key = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight]);
        let alt = keys.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
        let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
        let f11 = event.key_code == KeyCode::F11 && !control && !super_key && !alt && !shift;
        let mac_shortcut =
            cfg!(target_os = "macos") && event.key_code == KeyCode::KeyF && control && super_key && !alt && !shift;
        if !f11 && !mac_shortcut {
            continue;
        }
        let mode = bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
            windows.get_window(entity).map(|window| {
                if window.fullscreen().is_some() {
                    DisplayMode::Normal
                } else {
                    DisplayMode::Fullscreen
                }
            })
        });
        if let Some(mode) = mode {
            commands.queue(move |world: &mut World| {
                if let Err(error) = apply(world, mode) {
                    warn!(%error, "could not toggle fullscreen");
                    application_failed(world);
                }
            });
        } else {
            commands.queue(application_failed);
        }
    }
}

/// Bevy's window cache does not observe native fullscreen exits. A user request
/// must reach winit even if the ECS mode still equals its cached value.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn apply_native_request(
    _main_thread: NonSendMarker,
    request: Option<Res<NativeModeRequest>>,
    windows: Query<Entity, With<bevy::window::PrimaryWindow>>,
    mut commands: Commands,
) {
    let Some(request) = request else {
        return;
    };
    let applied = windows.single().ok().is_some_and(|entity| {
        bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
            let Some(window) = windows.get_window(entity) else {
                return false;
            };
            let fullscreen = match request.0 {
                DisplayMode::Normal => None,
                DisplayMode::Fullscreen => Some(winit::window::Fullscreen::Borderless(window.current_monitor())),
            };
            window.set_fullscreen(fullscreen);
            true
        })
    });
    commands.remove_resource::<NativeModeRequest>();
    if !applied {
        commands.queue(application_failed);
    }
}

pub fn application_failed(world: &mut World) {
    world.trigger(crate::ui::ui_event::WarningEvent {
        i18n_key: "settings-general-display-apply-failed".into(),
        args: Default::default(),
    });
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod tests {
    use super::*;

    #[test]
    fn display_mode_same_preference_reapplies_after_temporary_exit() {
        let mut world = World::new();
        let settings = FrontendSettings {
            display_mode: DisplayMode::Fullscreen,
            frame_rate_limit: FrameRateLimit::Fps60,
            ..Default::default()
        };
        world.insert_resource(DisplayPreferences::from(&settings));
        let window = world.spawn((Window::default(), bevy::window::PrimaryWindow)).id();
        apply(&mut world, DisplayMode::Fullscreen).unwrap();
        world.remove_resource::<NativeModeRequest>();
        // A native exit need not update the Bevy component/cache. Repeating the
        // same preference must still enqueue a native request in that case.
        apply(&mut world, DisplayMode::Fullscreen).unwrap();
        assert!(matches!(
            world.resource::<NativeModeRequest>().0,
            DisplayMode::Fullscreen
        ));
        world.get_mut::<Window>(window).unwrap().mode = bevy::window::WindowMode::Windowed;
        assert_eq!(
            world.resource::<DisplayPreferences>().display_mode,
            DisplayMode::Fullscreen
        );
        apply(&mut world, DisplayMode::Fullscreen).unwrap();
        assert_eq!(
            world.get::<Window>(window).unwrap().mode,
            window_mode(DisplayMode::Fullscreen)
        );
        assert_eq!(
            world.resource::<DisplayPreferences>().frame_rate_limit,
            FrameRateLimit::Fps60
        );
        apply(&mut world, DisplayMode::Normal).unwrap();
        assert_eq!(
            world.get::<Window>(window).unwrap().mode,
            bevy::window::WindowMode::Windowed
        );
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::{JavaVM, jni_sig, jni_str, objects::JObject};
    use std::time::{Duration, Instant};

    #[derive(Resource)]
    pub(super) struct PendingVisibility {
        id: i32,
        started: Instant,
    }

    pub(super) fn request(world: &mut World, mode: DisplayMode) -> anyhow::Result<()> {
        let app = anyhow::Context::context(bevy::android::ANDROID_APP.get(), "no android app")?;
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        let id = vm.attach_current_thread(|env| -> jni::errors::Result<i32> {
            let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) };
            env.call_method(
                &activity,
                jni_str!("requestSystemBarVisibility"),
                jni_sig!((fullscreen: boolean) -> int),
                &[(mode == DisplayMode::Fullscreen).into()],
            )?
            .i()
        })?;
        world.insert_resource(PendingVisibility {
            id,
            started: Instant::now(),
        });
        Ok(())
    }

    pub(super) fn observe_request(world: &mut World) {
        let Some(pending) = world.get_resource::<PendingVisibility>() else {
            return;
        };
        let id = pending.id;
        let timed_out = pending.started.elapsed() > Duration::from_secs(5);
        let state = (|| -> anyhow::Result<i32> {
            let app = anyhow::Context::context(bevy::android::ANDROID_APP.get(), "no android app")?;
            let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
            Ok(vm.attach_current_thread(|env| -> jni::errors::Result<i32> {
                let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) };
                env.call_method(
                    &activity,
                    jni_str!("getSystemBarVisibilityRequestState"),
                    jni_sig!((request_id: int) -> int),
                    &[id.into()],
                )?
                .i()
            })?)
        })();
        match state {
            Ok(0) if !timed_out => return,
            Ok(1) => {}
            other => {
                warn!(?other, "system bar visibility request failed or timed out");
                application_failed(world);
            }
        }
        world.remove_resource::<PendingVisibility>();
    }
}
