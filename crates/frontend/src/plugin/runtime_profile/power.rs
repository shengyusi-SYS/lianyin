//! Cumulative numeric observations. Reporting never requests an update or redraw.
use bevy::{
    prelude::*,
    render::{Render, RenderApp, RenderSystems, renderer::render_system, view::window::ExtractedWindow},
    window::PrimaryWindow,
    winit::{UpdateMode, WinitSettings},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Counts {
    render_iterations: AtomicU64,
    presents: AtomicU64,
}
#[derive(Resource, Clone, Default)]
struct SharedCounts(Arc<Counts>);

#[derive(Resource)]
struct ReportEvery(Duration);

pub(super) fn install(app: &mut App) {
    let counts = SharedCounts::default();
    let seconds = std::env::var("LIANYIN_PERF_POWER_REPORT_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| (1..=60).contains(value))
        .unwrap_or(30);
    app.insert_resource(counts.clone())
        .insert_resource(ReportEvery(Duration::from_secs(seconds)))
        .add_systems(Last, observe_main.after(super::super::window_power::sync_scene_wait));
    app.sub_app_mut(RenderApp)
        .insert_resource(counts)
        .init_resource::<Acquired>()
        .add_systems(
            Render,
            (
                before_render.before(render_system).in_set(RenderSystems::Render),
                after_render.after(render_system).in_set(RenderSystems::Render),
            ),
        );
}

struct MainCounts {
    started: Instant,
    reported: Option<Instant>,
    updates: u64,
    scene_updates_scheduled: u64,
    scene_continuations: u64,
    scene_input_changes: u64,
    burst_active_updates: u64,
}
impl Default for MainCounts {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            reported: None,
            updates: 0,
            scene_updates_scheduled: 0,
            scene_continuations: 0,
            scene_input_changes: 0,
            burst_active_updates: 0,
        }
    }
}
fn observe_main(
    shared: Res<SharedCounts>,
    activity: Option<Res<lianyin_player_scene::SceneActivity>>,
    input: Option<Res<lianyin_player_scene::SceneInput>>,
    burst: Option<Res<super::super::ui_redraw_burst::UiRedrawBurst>>,
    report_every: Res<ReportEvery>,
    window: Query<&Window, With<PrimaryWindow>>,
    settings: Res<WinitSettings>,
    preferences: Res<super::super::display_mode::DisplayPreferences>,
    mut local: Local<MainCounts>,
) {
    local.updates += 1;
    if let Some(activity) = activity {
        local.scene_updates_scheduled += u64::from(activity.changed);
        local.scene_continuations += u64::from(activity.needs_redraw);
    }
    local.burst_active_updates += u64::from(burst.is_some_and(|burst| burst.is_active()));
    local.scene_input_changes += u64::from(input.is_some_and(|input| input.is_changed()));
    let now = Instant::now();
    if local
        .reported
        .is_some_and(|previous| now.duration_since(previous) < report_every.0)
    {
        return;
    }
    local.reported = Some(now);
    let window = window.single().ok();
    let foreground_wait_ms = match settings.focused_mode {
        UpdateMode::Reactive { wait, .. } => wait.as_secs_f64() * 1000.0,
        UpdateMode::Continuous => 0.0,
    };
    let elapsed_s = now.duration_since(local.started).as_secs_f64();
    let render_iterations = shared.0.render_iterations.load(Ordering::Relaxed);
    let presents = shared.0.presents.load(Ordering::Relaxed);
    let window_focused = window.is_some_and(|window| window.focused);
    let window_visible = window.is_some_and(|window| window.visible);
    let frame_rate_limit = preferences.frame_rate_limit;
    info!(
        elapsed_s,
        main_updates = local.updates,
        render_iterations,
        presents,
        scene_updates_scheduled = local.scene_updates_scheduled,
        scene_continuations = local.scene_continuations,
        scene_input_changes = local.scene_input_changes,
        burst_active_updates = local.burst_active_updates,
        window_focused,
        window_visible,
        ?frame_rate_limit,
        foreground_wait_ms,
        "PERF_POWER_ACTIVITY"
    );
    // DeviceCtl's attached process console receives stderr. Emit just the
    // opt-in counters there so collection can leave application logs on iOS.
    #[cfg(target_os = "ios")]
    eprintln!(
        "PERF_POWER_ACTIVITY elapsed_s={elapsed_s} main_updates={} render_iterations={render_iterations} \
         presents={presents} scene_updates_scheduled={} scene_continuations={} scene_input_changes={} \
         burst_active_updates={} window_focused={window_focused} window_visible={window_visible} \
         frame_rate_limit={frame_rate_limit:?} foreground_wait_ms={foreground_wait_ms} process_cpu_ms={}",
        local.updates,
        local.scene_updates_scheduled,
        local.scene_continuations,
        local.scene_input_changes,
        local.burst_active_updates,
        process_cpu_ms().map_or_else(|| "unavailable".into(), |ms| ms.to_string()),
    );
}

#[cfg(target_os = "ios")]
fn process_cpu_ms() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // getrusage initializes the out parameter on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let usage = unsafe { usage.assume_init() };
    let millis = |time: libc::timeval| time.tv_sec as u64 * 1000 + time.tv_usec as u64 / 1000;
    Some(millis(usage.ru_utime) + millis(usage.ru_stime))
}

#[derive(Resource, Default)]
struct Acquired(Option<Entity>);
fn before_render(
    windows: Query<(Entity, &ExtractedWindow), With<PrimaryWindow>>,
    shared: Res<SharedCounts>,
    mut acquired: ResMut<Acquired>,
) {
    shared.0.render_iterations.fetch_add(1, Ordering::Relaxed);
    acquired.0 = windows
        .single()
        .ok()
        .filter(|(_, w)| w.swap_chain_texture.is_some())
        .map(|(e, _)| e);
}
fn after_render(
    windows: Query<(Entity, &ExtractedWindow), With<PrimaryWindow>>,
    shared: Res<SharedCounts>,
    mut acquired: ResMut<Acquired>,
) {
    if let Some(id) = acquired.0.take()
        && let Ok((entity, window)) = windows.single()
        && entity == id
        && window.swap_chain_texture.is_none()
    {
        shared.0.presents.fetch_add(1, Ordering::Relaxed);
    }
}
