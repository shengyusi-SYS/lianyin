use std::time::{Duration, Instant};

use bevy::{
    prelude::*,
    winit::{UpdateMode, WinitSettings},
};

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopWindowPowerState {
    VisibleInteractive,
    HiddenToTray,
}

#[derive(Resource, Debug, Clone, Copy, Default)]
pub struct DesktopWindowPowerTiming {
    pub hidden_entered_at: Option<Instant>,
}

const FOREGROUND_POLL_WAIT: Duration = Duration::from_nanos(1_000_000_000 / 30);
const FOREGROUND_IDLE_WAIT: Duration = Duration::from_secs(1);

pub fn foreground_reactive_baseline_wait() -> Duration {
    #[cfg(feature = "perf-probe")]
    {
        static OVERRIDE: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
        if let Some(wait) = *OVERRIDE.get_or_init(|| match std::env::var("LIANYIN_PERF_FOREGROUND_IDLE").as_deref() {
            Ok("30hz") => Some(FOREGROUND_POLL_WAIT),
            Ok("1hz") => Some(FOREGROUND_IDLE_WAIT),
            Ok(_) => {
                warn!("Ignoring invalid LIANYIN_PERF_FOREGROUND_IDLE; expected 30hz or 1hz");
                None
            }
            Err(_) => None,
        }) {
            return wait;
        }
    }
    FOREGROUND_IDLE_WAIT
}

pub(super) fn cursor_deadlines_enabled() -> bool {
    foreground_reactive_baseline_wait() == FOREGROUND_IDLE_WAIT
}

pub fn background_reactive_baseline_wait() -> Duration {
    Duration::from_secs(60)
}

pub fn desktop_winit_settings() -> WinitSettings {
    WinitSettings {
        focused_mode: UpdateMode::reactive(foreground_reactive_baseline_wait()),
        unfocused_mode: UpdateMode::reactive_low_power(background_reactive_baseline_wait()),
    }
}

pub fn tray_hidden_winit_settings() -> WinitSettings {
    WinitSettings {
        focused_mode: UpdateMode::reactive_low_power(background_reactive_baseline_wait()),
        unfocused_mode: UpdateMode::reactive_low_power(background_reactive_baseline_wait()),
    }
}

pub fn initial_desktop_window_power_state(start_hidden: bool) -> DesktopWindowPowerState {
    if start_hidden {
        DesktopWindowPowerState::HiddenToTray
    } else {
        DesktopWindowPowerState::VisibleInteractive
    }
}

pub fn initial_winit_settings(start_hidden: bool) -> WinitSettings {
    if start_hidden {
        tray_hidden_winit_settings()
    } else {
        desktop_winit_settings()
    }
}

/// The scene budget may require more frequent reactive ticks than the normal
/// foreground fallback. It never caps input or RequestRedraw, and does not
/// change background/tray waits or development Continuous mode.
pub(crate) fn sync_scene_wait(
    activity: Res<lianyin_player_scene::SceneActivity>,
    settings: Option<ResMut<WinitSettings>>,
    power: Option<Res<DesktopWindowPowerState>>,
    demand: Option<Res<ui_widget::UiUpdateDemand>>,
    focus: Option<Res<bevy::input_focus::InputFocus>>,
    text_inputs: Query<
        (&ComputedNode, &InheritedVisibility, Option<&bevy::text::TextLayoutInfo>),
        With<bevy::text::EditableText>,
    >,
) {
    if power.is_some_and(|power| *power == DesktopWindowPowerState::HiddenToTray) {
        return;
    }
    let Some(mut settings) = settings else { return };
    let mut wait = activity
        .frame_interval
        .map_or(foreground_reactive_baseline_wait(), |interval| {
            interval.min(foreground_reactive_baseline_wait())
        });
    if let Some(interval) = demand.and_then(|demand| demand.interval()) {
        wait = wait.min(interval);
    }
    // Preserve the cursor cadence when its owner has not published a deadline.
    if wait > FOREGROUND_POLL_WAIT
        && focus
            .and_then(|focus| focus.get())
            .and_then(|entity| text_inputs.get(entity).ok())
            .is_some_and(|(node, visibility, layout)| {
                visibility.get()
                    && node.size().min_element() > 0.0
                    && layout.is_none_or(|info| info.cursor_blink_remaining.is_none())
            })
    {
        wait = wait.min(FOREGROUND_POLL_WAIT);
    }
    if let UpdateMode::Reactive { wait: current, .. } = settings.focused_mode
        && current != wait
        && let UpdateMode::Reactive { wait: current, .. } = &mut settings.focused_mode
    {
        *current = wait;
    }
}

pub fn initial_desktop_window_power_timing(start_hidden: bool) -> DesktopWindowPowerTiming {
    DesktopWindowPowerTiming {
        hidden_entered_at: start_hidden.then(Instant::now),
    }
}

pub fn enter_tray_hidden_power_state(
    window: &mut Window,
    winit_settings: &mut WinitSettings,
    power_state: &mut DesktopWindowPowerState,
    timing: &mut DesktopWindowPowerTiming,
    reason: &'static str,
) {
    let old = *power_state;
    window.visible = false;
    *winit_settings = tray_hidden_winit_settings();
    *power_state = DesktopWindowPowerState::HiddenToTray;
    timing.hidden_entered_at = Some(Instant::now());
    tracing::info!(
        power_state_old = ?old,
        power_state_new = ?*power_state,
        reason,
        window_visible = window.visible,
        window_focused = window.focused,
        winit_focused_mode = ?winit_settings.focused_mode,
        winit_unfocused_mode = ?winit_settings.unfocused_mode,
        "desktop window power state changed"
    );
}

pub fn restore_visible_interactive_power_state(
    window: &mut Window,
    winit_settings: &mut WinitSettings,
    power_state: &mut DesktopWindowPowerState,
    timing: &mut DesktopWindowPowerTiming,
    reason: &'static str,
) -> Option<Duration> {
    let old = *power_state;
    let hidden_duration = timing.hidden_entered_at.take().map(|entered_at| entered_at.elapsed());
    *winit_settings = desktop_winit_settings();
    *power_state = DesktopWindowPowerState::VisibleInteractive;
    window.visible = true;
    window.set_minimized(false);
    window.focused = true;
    tracing::info!(
        power_state_old = ?old,
        power_state_new = ?*power_state,
        reason,
        window_visible = window.visible,
        window_focused = window.focused,
        winit_focused_mode = ?winit_settings.focused_mode,
        winit_unfocused_mode = ?winit_settings.unfocused_mode,
        "desktop window power state changed"
    );
    hidden_duration
}

#[derive(Resource, Debug)]
pub struct FrontendUpdateDiagnostics {
    window_started_at: Instant,
    updates: u32,
}

impl Default for FrontendUpdateDiagnostics {
    fn default() -> Self {
        Self {
            window_started_at: Instant::now(),
            updates: 0,
        }
    }
}

pub fn log_frontend_update_count_per_5s(
    mut diagnostics: ResMut<FrontendUpdateDiagnostics>,
    power_state: Res<DesktopWindowPowerState>,
    winit_settings: Res<WinitSettings>,
) {
    diagnostics.updates = diagnostics.updates.saturating_add(1);
    let elapsed = diagnostics.window_started_at.elapsed();
    if elapsed < Duration::from_secs(5) {
        return;
    }

    tracing::debug!(
        frontend_update_count_per_5s = diagnostics.updates,
        window_power_state = ?*power_state,
        winit_focused_mode = ?winit_settings.focused_mode,
        winit_unfocused_mode = ?winit_settings.unfocused_mode,
        "frontend update cadence sample"
    );
    diagnostics.updates = 0;
    diagnostics.window_started_at = Instant::now();
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use std::time::Duration;

    #[test]
    fn manual_scene_ticks_preserve_input_background_and_debug_modes() {
        let mut world = World::new();
        let interval = Duration::from_secs_f64(1.0 / 90.0);
        world.insert_resource(desktop_winit_settings());
        world.insert_resource(lianyin_player_scene::SceneActivity {
            frame_interval: Some(interval),
            ..default()
        });
        world.run_system_once(sync_scene_wait).unwrap();
        let settings = world.resource::<WinitSettings>();
        assert_eq!(settings.focused_mode, UpdateMode::reactive(interval));
        assert_eq!(settings.unfocused_mode, desktop_winit_settings().unfocused_mode);

        world
            .resource_mut::<lianyin_player_scene::SceneActivity>()
            .frame_interval = Some(Duration::from_secs(1));
        world.run_system_once(sync_scene_wait).unwrap();
        assert_eq!(
            world.resource::<WinitSettings>().focused_mode,
            desktop_winit_settings().focused_mode
        );

        world.insert_resource(DesktopWindowPowerState::HiddenToTray);
        world.insert_resource(tray_hidden_winit_settings());
        world.run_system_once(sync_scene_wait).unwrap();
        let settings = world.resource::<WinitSettings>();
        assert_eq!(settings.focused_mode, tray_hidden_winit_settings().focused_mode);
        assert_eq!(settings.unfocused_mode, tray_hidden_winit_settings().unfocused_mode);

        world.insert_resource(DesktopWindowPowerState::VisibleInteractive);
        world.resource_mut::<WinitSettings>().focused_mode = UpdateMode::Continuous;
        world.run_system_once(sync_scene_wait).unwrap();
        assert_eq!(world.resource::<WinitSettings>().focused_mode, UpdateMode::Continuous);
    }

    #[test]
    fn visible_cursor_polls_until_its_layout_publishes_a_deadline() {
        let mut world = World::new();
        world.insert_resource(desktop_winit_settings());
        world.init_resource::<lianyin_player_scene::SceneActivity>();
        let editor = world
            .spawn((
                bevy::text::EditableText::default(),
                ComputedNode {
                    size: Vec2::splat(100.0),
                    ..default()
                },
                InheritedVisibility::VISIBLE,
            ))
            .id();
        world.insert_resource(bevy::input_focus::InputFocus::from_entity(editor));
        world.run_system_once(sync_scene_wait).unwrap();
        assert_eq!(
            world.resource::<WinitSettings>().focused_mode,
            UpdateMode::reactive(FOREGROUND_POLL_WAIT)
        );

        world.entity_mut(editor).insert(bevy::text::TextLayoutInfo {
            cursor_blink_remaining: Some(Duration::from_millis(500)),
            ..default()
        });
        world.run_system_once(sync_scene_wait).unwrap();
        assert_eq!(
            world.resource::<WinitSettings>().focused_mode,
            desktop_winit_settings().focused_mode
        );
    }

    #[test]
    fn tray_hidden_winit_settings_low_power_for_focused_and_unfocused() {
        let settings = tray_hidden_winit_settings();

        assert_eq!(
            settings.focused_mode,
            bevy::winit::UpdateMode::reactive_low_power(Duration::from_secs(60))
        );
        assert_eq!(
            settings.unfocused_mode,
            bevy::winit::UpdateMode::reactive_low_power(Duration::from_secs(60))
        );
    }

    #[test]
    fn start_hidden_initial_power_state_is_hidden_to_tray() {
        assert_eq!(
            initial_desktop_window_power_state(true),
            DesktopWindowPowerState::HiddenToTray
        );
    }

    #[test]
    fn normal_start_initial_power_state_is_visible_interactive() {
        assert_eq!(
            initial_desktop_window_power_state(false),
            DesktopWindowPowerState::VisibleInteractive
        );
        let settings = initial_winit_settings(false);
        assert_eq!(
            settings.focused_mode,
            UpdateMode::reactive(foreground_reactive_baseline_wait())
        );
        assert_eq!(
            settings.unfocused_mode,
            UpdateMode::reactive_low_power(Duration::from_secs(60))
        );
    }

    #[test]
    fn hidden_timing_records_on_enter_and_clears_on_restore() {
        let mut window = Window::default();
        let mut settings = desktop_winit_settings();
        let mut power_state = DesktopWindowPowerState::VisibleInteractive;
        let mut timing = DesktopWindowPowerTiming::default();

        enter_tray_hidden_power_state(&mut window, &mut settings, &mut power_state, &mut timing, "test_hide");
        let entered_at = timing.hidden_entered_at;
        assert!(entered_at.is_some());

        let duration = restore_visible_interactive_power_state(
            &mut window,
            &mut settings,
            &mut power_state,
            &mut timing,
            "test_restore",
        );

        assert!(duration.is_some());
        assert!(timing.hidden_entered_at.is_none());
    }
}
