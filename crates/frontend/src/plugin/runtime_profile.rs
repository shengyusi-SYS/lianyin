//! Opt-in measurement wiring. No plugin or system is installed in normal mode.

use std::time::{Duration, Instant};

use bevy::{
    app::{PluginGroupBuilder, TaskPoolOptions, TaskPoolPlugin},
    diagnostic::DiagnosticsStore,
    prelude::*,
    render::{diagnostic::RenderDiagnosticsPlugin, renderer::RenderDevice},
    window::PresentMode,
    winit::{UpdateMode, WinitSettings},
};
use bevy_framepace::{FramepaceSettings, Limiter};

mod clock;
pub(crate) mod details;
mod handoff;
mod power;
mod present;
mod scale;
mod scroll;
mod transfer_check;

pub(crate) struct RuntimeProfile {
    uncapped: bool,
    gpu: bool,
    present: bool,
    power: bool,
    scale: bool,
    transfer_check: bool,
    compute_workers: Option<usize>,
    scroll_plan: Option<String>,
}

#[derive(Resource)]
pub(crate) struct UncappedProfile;

impl RuntimeProfile {
    pub(crate) fn has_scroll_replay(&self) -> bool {
        self.scroll_plan.is_some()
    }

    pub(crate) fn from_env() -> Self {
        let enabled = |name| std::env::var(name).is_ok_and(|value| value == "1");
        let compute_workers = std::env::var("LIANYIN_PERF_COMPUTE_WORKERS").ok().and_then(|value| {
            let count = value.parse::<usize>().ok().filter(|count| (1..=64).contains(count));
            if count.is_none() {
                warn!("Ignoring invalid LIANYIN_PERF_COMPUTE_WORKERS; expected 1..=64");
            }
            count
        });
        Self {
            uncapped: cfg!(feature = "perf-uncapped") || enabled("LIANYIN_PERF_UNCAPPED"),
            gpu: enabled("LIANYIN_PERF_GPU"),
            present: cfg!(feature = "perf-uncapped") || enabled("LIANYIN_PERF_PRESENT"),
            power: cfg!(feature = "perf-power") || enabled("LIANYIN_PERF_POWER"),
            scale: enabled("LIANYIN_PERF_SCALE"),
            transfer_check: enabled("LIANYIN_PERF_TRANSFER_CHECK"),
            compute_workers,
            scroll_plan: std::env::var("LIANYIN_PERF_SCROLL_PLAN").ok(),
        }
    }

    pub(crate) fn configure_pools(&self, plugins: PluginGroupBuilder) -> PluginGroupBuilder {
        let Some(count) = self.compute_workers else {
            return plugins;
        };
        let mut options = TaskPoolOptions::default();
        options.compute.min_threads = count;
        options.compute.max_threads = count;
        plugins.set(TaskPoolPlugin {
            task_pool_options: options,
        })
    }

    pub(crate) fn install(self, app: &mut App) {
        if !self.uncapped
            && !self.gpu
            && !self.present
            && !self.power
            && !self.scale
            && !self.transfer_check
            && self.compute_workers.is_none()
            && self.scroll_plan.is_none()
        {
            return;
        }
        info!(
            uncapped = self.uncapped,
            gpu_diagnostics = self.gpu,
            present_intervals = self.present || self.scroll_plan.is_some(),
            power_activity = self.power,
            compute_workers = ?self.compute_workers,
            "PERF_PROBE enabled; diagnostic configuration is not persisted"
        );
        if self.uncapped {
            app.insert_resource(UncappedProfile)
                .add_systems(Startup, uncap)
                .add_systems(Last, uncap);
        }
        if self.power {
            #[cfg(all(feature = "ui-debug", debug_assertions, not(target_os = "android")))]
            app.insert_resource(crate::ui_debug::UiDebugReactive);
            power::install(app);
        }
        if self.present || self.scroll_plan.is_some() {
            present::install(app);
        }
        if let Some(path) = self.scroll_plan
            && let Err(error) = scroll::install(app, &path)
        {
            error!(%error, "could not install explicit scroll replay");
        }
        if self.scale {
            scale::install(app);
        }
        if self.transfer_check {
            transfer_check::install(app);
        }
        if self.gpu {
            if !app.is_plugin_added::<RenderDiagnosticsPlugin>() {
                app.add_plugins(RenderDiagnosticsPlugin);
            }
            app.add_systems(Startup, log_gpu_support)
                .add_systems(Update, log_render_timings);
        }
    }
}

fn uncap(
    mut windows: Query<&mut Window>,
    mut settings: ResMut<WinitSettings>,
    mut framepace: ResMut<FramepaceSettings>,
) {
    // Android surfaces may offer Mailbox without Immediate. Let the existing
    // surface capability selection choose the available non-vsync mode.
    let mode = if cfg!(target_os = "android") {
        PresentMode::AutoNoVsync
    } else {
        PresentMode::Immediate
    };
    for mut window in &mut windows {
        if window.present_mode != mode {
            window.present_mode = mode;
        }
    }
    if settings.focused_mode != UpdateMode::Continuous || settings.unfocused_mode != UpdateMode::Continuous {
        settings.focused_mode = UpdateMode::Continuous;
        settings.unfocused_mode = UpdateMode::Continuous;
    }
    if !matches!(framepace.limiter, Limiter::Off) {
        framepace.limiter = Limiter::Off;
    }
}

fn log_gpu_support(device: Option<Res<RenderDevice>>) {
    // Functionality priority negotiates adapter-supported features. Report the
    // actual device, rather than forcing an unsupported feature at creation.
    info!(features = ?device.as_ref().map(|device| device.features()), "PERF_PROBE device features");
}

fn log_render_timings(store: Res<DiagnosticsStore>, mut last: Local<Option<Instant>>) {
    let now = Instant::now();
    if last.is_some_and(|last| now.duration_since(last) < Duration::from_secs(1)) {
        return;
    }
    *last = Some(now);
    let mut gpu_available = false;
    // DiagnosticsStore already bounds the per-path history. These means are
    // per pass, may overlap and must not be summed into an invented frame time.
    for diagnostic in store.iter() {
        let path = diagnostic.path().as_str();
        if !path.starts_with("render/") || !(path.ends_with("elapsed_gpu") || path.ends_with("elapsed_cpu")) {
            continue;
        }
        let Some(measurement) = diagnostic.measurement() else {
            continue;
        };
        if now.duration_since(measurement.time) > Duration::from_secs(1) {
            continue;
        }
        gpu_available |= path.ends_with("elapsed_gpu") && measurement.value > 0.0;
        info!(path, mean_ms = diagnostic.average(), "PERF_RENDER_PASS");
    }
    info!(gpu_available, "PERF_RENDER_STATUS");
}
