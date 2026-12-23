//! Count primary-window surface consumption around Bevy's actual present path.
//! This measures submission intervals, not compositor display or GPU completion.

use std::time::{Duration, Instant};

use bevy::{
    prelude::*,
    render::{Render, RenderApp, RenderSystems, renderer::render_system, view::window::ExtractedWindow},
    window::PrimaryWindow,
};

pub(super) fn install(app: &mut App) {
    app.sub_app_mut(RenderApp)
        .init_resource::<PresentIntervals>()
        .add_systems(
            Render,
            (
                before_present.in_set(RenderSystems::Render).before(render_system),
                after_present.in_set(RenderSystems::Render).after(render_system),
            ),
        );
}

#[derive(Resource, Default)]
struct PresentIntervals {
    acquired: Option<Entity>,
    previous: Option<Instant>,
    elapsed: Duration,
    samples: Vec<f64>,
    render_iterations: usize,
}

fn before_present(
    windows: Query<(Entity, &ExtractedWindow), With<PrimaryWindow>>,
    mut intervals: ResMut<PresentIntervals>,
) {
    intervals.render_iterations += 1;
    intervals.acquired = windows
        .single()
        .ok()
        .filter(|(_, window)| window.swap_chain_texture.is_some())
        .map(|(entity, _)| entity);
}

fn after_present(
    windows: Query<(Entity, &ExtractedWindow), With<PrimaryWindow>>,
    mut intervals: ResMut<PresentIntervals>,
    recording: Option<ResMut<super::scroll::PresentRecording>>,
    frame: Res<bevy::diagnostic::FrameCount>,
) {
    let Some(acquired) = intervals.acquired.take() else {
        return;
    };
    let Ok((entity, window)) = windows.single() else {
        return;
    };
    // Between these systems render_system presents by taking this texture.
    // A retained texture means no present; don't count an empty render loop.
    if entity != acquired || window.swap_chain_texture.is_some() {
        return;
    }
    let now = Instant::now();
    let Some(previous) = intervals.previous.replace(now) else {
        return;
    };
    let delta = now.duration_since(previous);
    if let Some(mut recording) = recording {
        recording.record(now, delta.as_secs_f64() * 1000.0, frame.0);
    }
    intervals.elapsed += delta;
    intervals.samples.push(delta.as_secs_f64() * 1000.0);
    if intervals.elapsed < Duration::from_secs(2) {
        return;
    }
    intervals.samples.sort_unstable_by(f64::total_cmp);
    let count = intervals.samples.len();
    let mean_ms = intervals.elapsed.as_secs_f64() * 1000.0 / count as f64;
    let percentile = |percent: usize| intervals.samples[(count * percent).div_ceil(100).saturating_sub(1)];
    info!(
        presents = count,
        render_iterations = intervals.render_iterations,
        fps = 1000.0 / mean_ms,
        mean_ms,
        min_ms = intervals.samples[0],
        p50_ms = percentile(50),
        p95_ms = percentile(95),
        p99_ms = percentile(99),
        max_ms = intervals.samples[count - 1],
        width = window.physical_width,
        height = window.physical_height,
        requested_present_mode = ?window.present_mode,
        "PERF_PRESENT_INTERVALS"
    );
    #[cfg(target_os = "ios")]
    eprintln!(
        "PERF_PRESENT_INTERVALS presents={count} mean_ms={mean_ms} p95_ms={} p99_ms={}",
        percentile(95),
        percentile(99),
    );
    intervals.samples.clear();
    intervals.elapsed = Duration::ZERO;
    intervals.render_iterations = 0;
}
