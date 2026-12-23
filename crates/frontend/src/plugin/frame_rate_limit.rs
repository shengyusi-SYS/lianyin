use bevy::prelude::*;
use bevy::winit::{UpdateMode, WinitSettings};
use bevy_framepace::{FramepacePlugin, FramepaceSettings, Limiter};
use lianyin_share::structs::settings::FrameRateLimit;

use super::display_mode::DisplayPreferences;

#[derive(Resource, Default)]
struct ForegroundUpdateOverride {
    previous_settings: Option<WinitSettings>,
}

/// Visibility, rather than physical keyboard focus, defines a stress window.
/// Winit still owns mobile suspend/resume and native window destruction.
fn sync_foreground_updates(
    preferences: Res<DisplayPreferences>,
    settings: Option<ResMut<WinitSettings>>,
    power: Option<Res<super::window_power::DesktopWindowPowerState>>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut state: ResMut<ForegroundUpdateOverride>,
    #[cfg(feature = "perf-probe")] uncapped: Option<Res<crate::plugin::runtime_profile::UncappedProfile>>,
    _: bevy::ecs::system::NonSendMarker,
) {
    #[cfg(feature = "perf-probe")]
    if uncapped.is_some() {
        return;
    }
    let Some(mut settings) = settings else { return };
    let active = preferences.frame_rate_limit == FrameRateLimit::Unlimited
        && !power.is_some_and(|power| *power == super::window_power::DesktopWindowPowerState::HiddenToTray)
        // Reuse the existing visibility/power projection. Native minimize
        // queries may synchronously round-trip to the window server per frame.
        && windows.iter().any(|window| window.visible);
    if active {
        if state.previous_settings.is_none() {
            state.previous_settings = Some(settings.clone());
            info!("Unlimited frame rate: continuous visible-window updates, Framepace off, AutoNoVsync requested");
        }
        if settings.focused_mode != UpdateMode::Continuous {
            settings.focused_mode = UpdateMode::Continuous;
        }
        if settings.unfocused_mode != UpdateMode::Continuous {
            settings.unfocused_mode = UpdateMode::Continuous;
        }
    } else if let Some(previous) = state.previous_settings.take() {
        // Tray/lifecycle owners may already have installed a low-power mode.
        // Restore only the modes still owned by this temporary override.
        if settings.focused_mode == UpdateMode::Continuous {
            settings.focused_mode = previous.focused_mode;
        }
        if settings.unfocused_mode == UpdateMode::Continuous {
            settings.unfocused_mode = previous.unfocused_mode;
        }
        info!("Unlimited continuous-update override ended");
    }
}

pub struct FrameRateLimitPlugin(pub FrameRateLimit);

impl Plugin for FrameRateLimitPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(FramepacePlugin)
            .init_resource::<ForegroundUpdateOverride>()
            .insert_resource(FramepaceSettings::default().with_limiter(limiter(self.0)))
            .add_systems(Startup, apply_initial_present_mode)
            .add_systems(Last, sync_foreground_updates);
        #[cfg(target_os = "android")]
        {
            // Render completion is not a display clock. Once redraws are paced
            // by the host, sample UI motion at this main frame's actual start.
            app.insert_resource(bevy::time::TimeUpdateStrategy::ManualInstant(
                bevy::platform::time::Instant::now(),
            ))
            .add_systems(First, refresh_frame_time.before(bevy::time::TimeSystems))
            .add_systems(Last, sync_native_pacing);
        }
    }
}

#[cfg(target_os = "android")]
fn refresh_frame_time(mut strategy: ResMut<bevy::time::TimeUpdateStrategy>) {
    if let bevy::time::TimeUpdateStrategy::ManualInstant(instant) = strategy.as_mut() {
        *instant = bevy::platform::time::Instant::now();
    }
}

#[cfg(target_os = "android")]
fn sync_native_pacing(
    settings: Res<FramepaceSettings>,
    preferences: Res<DisplayPreferences>,
    windows: Query<Entity, With<Window>>,
    #[cfg(feature = "perf-probe")] uncapped: Option<Res<crate::plugin::runtime_profile::UncappedProfile>>,
    _: bevy::ecs::system::NonSendMarker,
) {
    use winit::platform::android::WindowExtAndroid;
    // Adaptive uses native display callbacks. Explicit caps keep the existing
    // framepace limiter; the host must not add a second wait on top of it.
    let enabled = preferences.frame_rate_limit == FrameRateLimit::Adaptive && matches!(settings.limiter, Limiter::Off);
    // A benchmark disables native pacing as well as Framepace. Product
    // Adaptive retains its normal Choreographer timing.
    #[cfg(feature = "perf-probe")]
    let enabled = enabled && uncapped.is_none();
    bevy::winit::WINIT_WINDOWS.with_borrow(|host| {
        for entity in &windows {
            if let Some(window) = host.get_window(entity) {
                window.set_native_frame_pacing(enabled);
            }
        }
    });
}

pub fn limiter(value: FrameRateLimit) -> Limiter {
    match value {
        FrameRateLimit::Adaptive | FrameRateLimit::Unlimited => Limiter::Off,
        FrameRateLimit::Fps90 => Limiter::from_framerate(90.0),
        FrameRateLimit::Fps60 => Limiter::from_framerate(60.0),
        FrameRateLimit::Fps30 => Limiter::from_framerate(30.0),
    }
}

fn present_mode(value: FrameRateLimit) -> bevy::window::PresentMode {
    if value == FrameRateLimit::Unlimited {
        bevy::window::PresentMode::AutoNoVsync
    } else {
        bevy::window::PresentMode::Fifo
    }
}

fn apply_initial_present_mode(
    preferences: Res<DisplayPreferences>,
    mut windows: Query<&mut Window, With<bevy::window::PrimaryWindow>>,
) {
    let mode = present_mode(preferences.frame_rate_limit);
    for mut window in &mut windows {
        if window.present_mode != mode {
            window.present_mode = mode;
        }
    }
}

pub fn apply(world: &mut World, value: FrameRateLimit) -> anyhow::Result<()> {
    let Some(mut settings) = world.get_resource_mut::<FramepaceSettings>() else {
        anyhow::bail!("frame rate limiter is unavailable");
    };
    settings.limiter = limiter(value);
    let mode = present_mode(value);
    for mut window in world
        .query_filtered::<&mut Window, With<bevy::window::PrimaryWindow>>()
        .iter_mut(world)
    {
        if window.present_mode != mode {
            window.present_mode = mode;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        ecs::system::RunSystemOnce,
        winit::{UpdateMode, WinitSettings},
    };
    use std::time::Duration;

    #[test]
    fn unlimited_foreground_updates_restore_after_setting_and_window_lifecycle_changes() {
        let mut world = World::new();
        world.insert_resource(FramepaceSettings::default());
        world.init_resource::<ForegroundUpdateOverride>();
        let normal = super::super::window_power::desktop_winit_settings();
        world.insert_resource(normal.clone());
        world.insert_resource(DisplayPreferences::from(
            &lianyin_share::structs::settings::FrontendSettings {
                frame_rate_limit: FrameRateLimit::Unlimited,
                ..default()
            },
        ));
        let primary = world.spawn((Window::default(), bevy::window::PrimaryWindow)).id();

        // First update also covers a saved Unlimited startup preference.
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, UpdateMode::Continuous);
        assert_eq!(world.resource::<WinitSettings>().unfocused_mode, UpdateMode::Continuous);
        world.get_mut::<Window>(primary).unwrap().focused = false;
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().unfocused_mode, UpdateMode::Continuous);

        world.get_mut::<Window>(primary).unwrap().visible = false;
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, normal.focused_mode);
        world.get_mut::<Window>(primary).unwrap().visible = true;
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, UpdateMode::Continuous);

        world.insert_resource(super::super::window_power::DesktopWindowPowerState::HiddenToTray);
        let hidden = super::super::window_power::tray_hidden_winit_settings();
        world.insert_resource(hidden.clone());
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, hidden.focused_mode);
        world.remove_resource::<super::super::window_power::DesktopWindowPowerState>();
        world.insert_resource(normal.clone());
        world.run_system_once(sync_foreground_updates).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, UpdateMode::Continuous);

        for value in [
            FrameRateLimit::Fps60,
            FrameRateLimit::Unlimited,
            FrameRateLimit::Adaptive,
        ] {
            world.resource_mut::<DisplayPreferences>().frame_rate_limit = value;
            apply(&mut world, value).unwrap();
            world.run_system_once(sync_foreground_updates).unwrap();
            assert_eq!(
                world.resource::<WinitSettings>().focused_mode,
                if value == FrameRateLimit::Unlimited {
                    UpdateMode::Continuous
                } else {
                    normal.focused_mode
                }
            );
            assert_eq!(
                world.resource::<WinitSettings>().unfocused_mode,
                if value == FrameRateLimit::Unlimited {
                    UpdateMode::Continuous
                } else {
                    normal.unfocused_mode
                }
            );
        }
    }

    #[test]
    fn frame_rate_limit_hot_switch_updates_existing_limiter_and_restores_adaptive() {
        let mut world = World::new();
        world.insert_resource(FramepaceSettings::default());
        for (value, fps) in [
            (FrameRateLimit::Fps90, 90.0),
            (FrameRateLimit::Fps60, 60.0),
            (FrameRateLimit::Fps30, 30.0),
        ] {
            apply(&mut world, value).unwrap();
            let Limiter::Manual(interval) = world.resource::<FramepaceSettings>().limiter else {
                panic!("fixed setting must select manual limiting");
            };
            assert_eq!(interval, Duration::from_secs_f64(1.0 / fps));
        }
        apply(&mut world, FrameRateLimit::Adaptive).unwrap();
        assert!(matches!(world.resource::<FramepaceSettings>().limiter, Limiter::Off));
    }

    #[test]
    fn frame_rate_limit_unlimited_disables_vsync_and_restores_it() {
        use bevy::{window::PresentMode, winit::WinitSettings};

        let mut world = World::new();
        world.insert_resource(FramepaceSettings::default());
        let idle = super::super::window_power::desktop_winit_settings();
        world.insert_resource(idle.clone());
        let primary = world.spawn((Window::default(), bevy::window::PrimaryWindow)).id();
        let secondary = world.spawn(Window::default()).id();
        for value in [
            FrameRateLimit::Unlimited,
            FrameRateLimit::Fps60,
            FrameRateLimit::Unlimited,
            FrameRateLimit::Adaptive,
        ] {
            apply(&mut world, value).unwrap();
            let expected = if value == FrameRateLimit::Unlimited {
                PresentMode::AutoNoVsync
            } else {
                PresentMode::Fifo
            };
            assert_eq!(world.get::<Window>(primary).unwrap().present_mode, expected);
        }
        assert_eq!(world.get::<Window>(secondary).unwrap().present_mode, PresentMode::Fifo);
        assert!(matches!(world.resource::<FramepaceSettings>().limiter, Limiter::Off));
        assert_eq!(world.resource::<WinitSettings>().focused_mode, idle.focused_mode);
        assert_eq!(world.resource::<WinitSettings>().unfocused_mode, idle.unfocused_mode);
    }
}
