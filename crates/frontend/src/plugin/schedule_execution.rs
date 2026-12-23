//! Shared native UI execution policy and opt-in comparisons.

use std::num::NonZeroUsize;

use bevy::{
    app::SpawnScene,
    core_pipeline::{Core2d, Core3d},
    ecs::schedule::{MultiThreadedExecutor, ScheduleLabel, Schedules, SingleThreadedExecutor},
    prelude::*,
    render::{ExtractSchedule, Render, RenderApp, renderer::RenderGraph},
};

pub(crate) fn install(app: &mut App) {
    let (main, render, expanded, inline) = selection();
    let (serial_main, serial_render) = serial_selection();
    let send_limit = send_limit();
    let main_labels = if serial_main {
        single_threaded_schedules(app.world_mut(), false)
    } else {
        let mut labels = vec![PreUpdate.intern(), Update.intern(), PostUpdate.intern()];
        if expanded {
            labels.extend([
                First.intern(),
                StateTransition.intern(),
                SpawnScene.intern(),
                Last.intern(),
            ]);
        }
        for label in labels.iter().copied() {
            apply_executor(
                app.get_schedule_mut(label)
                    .expect("UI schedule is installed before execution policy"),
                main,
                inline,
                false,
                send_limit,
            );
        }
        labels.iter().map(|label| format!("{label:?}")).collect()
    };
    let render_app = app
        .get_sub_app_mut(RenderApp)
        .expect("renderer is installed before execution policy");
    // Apple surface creation uses NonSendMarker in Render. Preserve Bevy's
    // executor there so it can dispatch that system onto the OS main thread.
    let keep_render_affinity = cfg!(any(target_os = "macos", target_os = "ios"));
    let mut render_labels = if serial_render {
        single_threaded_schedules(render_app.world_mut(), keep_render_affinity)
    } else {
        let mut labels = vec![Render.intern()];
        if expanded {
            labels.extend([RenderGraph.intern(), Core2d.intern(), Core3d.intern()]);
            labels.push(
                render_app
                    .update_schedule
                    .expect("renderer update schedule is installed"),
            );
        }
        for label in labels.iter().copied() {
            apply_executor(
                render_app
                    .get_schedule_mut(label)
                    .expect("render schedule is installed before execution policy"),
                render,
                inline,
                false,
                send_limit,
            );
        }
        labels.iter().map(|label| format!("{label:?}")).collect()
    };
    if expanded || serial_main || serial_render {
        let extraction = render_app
            .get_schedule_mut(ExtractSchedule)
            .expect("renderer extraction schedule is installed");
        apply_executor(extraction, main, inline, serial_main, send_limit);
        // Extraction leaves Commands for the render thread's next phase.
        extraction.set_apply_final_deferred(false);
        let label = format!("{ExtractSchedule:?}");
        if !render_labels.contains(&label) {
            render_labels.push(label);
        }
    }
    info!(
        main = main && !serial_main,
        render = render && !serial_render,
        expanded,
        inline,
        serial_main,
        serial_render,
        keep_render_affinity,
        max_parallel_send_systems = ?send_limit,
        ?main_labels,
        ?render_labels,
        "SCHEDULE_SCOPE_EXECUTION configured"
    );
}

/// Configure the schedules already installed by frontend assembly, including
/// state transitions, fixed phases and nested render schedules.
fn single_threaded_schedules(world: &mut World, keep_render_affinity: bool) -> Vec<String> {
    world
        .resource_mut::<Schedules>()
        .iter_mut()
        .filter(|(label, _)| !keep_render_affinity || *label != &Render as &dyn ScheduleLabel)
        .map(|(label, schedule)| {
            schedule.set_executor(SingleThreadedExecutor::new());
            format!("{label:?}")
        })
        .collect()
}

#[cfg(test)]
#[test]
fn platform_surface_affinity_keeps_only_the_outer_render_schedule() {
    let mut app = App::new();
    app.add_systems(Render, || {});
    app.add_systems(Core2d, || {});

    let serial = single_threaded_schedules(app.world_mut(), true);
    assert!(serial.iter().any(|label| *label == format!("{Core2d:?}")));
    assert!(!serial.iter().any(|label| *label == format!("{Render:?}")));
}

fn apply_executor(schedule: &mut Schedule, caller: bool, inline: bool, serial: bool, send_limit: Option<NonZeroUsize>) {
    if serial {
        schedule.set_executor(SingleThreadedExecutor::new());
    } else {
        schedule.set_executor(executor(caller, inline, send_limit));
    }
}

/// Select the ECS executor. Query-level parallelism, the render pipeline and
/// background pools remain independent.
fn serial_selection() -> (bool, bool) {
    #[cfg(feature = "perf-probe")]
    {
        serial_policy(std::env::var("LIANYIN_PERF_SERIAL_SCHEDULES").ok().as_deref())
    }
    #[cfg(not(feature = "perf-probe"))]
    {
        serial_policy(None)
    }
}

fn serial_policy(mode: Option<&str>) -> (bool, bool) {
    match mode {
        None | Some("all") => (true, true),
        Some("none" | "multi") => (false, false),
        Some("main") => (true, false),
        Some("render") => (false, true),
        Some(mode) => {
            warn!(%mode, "Ignoring invalid LIANYIN_PERF_SERIAL_SCHEDULES; using single-threaded executors");
            (true, true)
        }
    }
}

fn executor(caller: bool, inline: bool, send_limit: Option<NonZeroUsize>) -> MultiThreadedExecutor {
    let executor = MultiThreadedExecutor::new()
        .with_scope_thread_execution(caller)
        .with_inline_system_continuations(inline);
    if let Some(limit) = send_limit {
        executor.with_max_parallel_send_systems(limit)
    } else {
        executor
    }
}

fn send_limit() -> Option<NonZeroUsize> {
    #[cfg(feature = "perf-probe")]
    if let Ok(value) = std::env::var("LIANYIN_PERF_MAX_PARALLEL_SEND_SYSTEMS") {
        let limit = value
            .parse::<usize>()
            .ok()
            .filter(|value| (1..=64).contains(value))
            .and_then(NonZeroUsize::new);
        if limit.is_none() {
            warn!("Ignoring invalid LIANYIN_PERF_MAX_PARALLEL_SEND_SYSTEMS; expected 1..=64");
        }
        return limit;
    }
    None
}

fn selection() -> (bool, bool, bool, bool) {
    #[cfg(feature = "perf-probe")]
    {
        // Native platforms share the same policy. Diagnostic builds may
        // independently compare caller participation and task continuations.
        let default_caller = true;
        let (main, render, expanded) = match std::env::var("LIANYIN_PERF_SCOPE_EXECUTION_MODE").as_deref() {
            Ok("workers") => (false, false, false),
            Ok("main") => (true, false, false),
            Ok("render") => (false, true, false),
            Ok("all") => (true, true, false),
            Ok("expanded") => (true, true, true),
            Err(_) => (default_caller, default_caller, false),
            Ok(mode) => {
                warn!(%mode, "Ignoring invalid LIANYIN_PERF_SCOPE_EXECUTION_MODE");
                (default_caller, default_caller, false)
            }
        };
        let inline = match std::env::var("LIANYIN_PERF_SYSTEM_DISPATCH").as_deref() {
            Ok("spawn") | Err(_) => false,
            Ok("inline") => true,
            Ok(mode) => {
                warn!(%mode, "Ignoring invalid LIANYIN_PERF_SYSTEM_DISPATCH");
                false
            }
        };
        (main, render, expanded, inline)
    }
    #[cfg(not(feature = "perf-probe"))]
    {
        (true, true, false, false)
    }
}

#[cfg(all(test, not(feature = "perf-probe")))]
mod tests {
    #[test]
    fn default_native_executor_is_single_threaded_on_main_and_render() {
        assert_eq!(super::serial_selection(), (true, true));
    }

    #[test]
    fn executor_overrides_keep_multithreaded_and_one_side_comparisons_available() {
        assert_eq!(super::serial_policy(Some("none")), (false, false));
        assert_eq!(super::serial_policy(Some("main")), (true, false));
        assert_eq!(super::serial_policy(Some("render")), (false, true));
    }

    #[test]
    fn single_executor_installation_preserves_extract_command_handoff() {
        use super::*;
        #[derive(ScheduleLabel, Debug, Clone, PartialEq, Eq, Hash)]
        struct CustomFrame;
        #[derive(Resource)]
        struct Applied;
        fn queue(mut commands: Commands) {
            commands.insert_resource(Applied);
        }

        // T2: actual App/SubApp schedules and deferred commands, without a GPU.
        let mut app = App::new();
        app.add_systems(CustomFrame, queue);
        let mut render = bevy::app::SubApp::new();
        render.add_systems(ExtractSchedule, queue);
        render.add_systems(CustomFrame, queue);
        app.insert_sub_app(RenderApp, render);
        install(&mut app);

        app.world_mut().run_schedule(CustomFrame);
        assert!(app.world().contains_resource::<Applied>());
        let render = app.sub_app_mut(RenderApp);
        render.world_mut().run_schedule(ExtractSchedule);
        assert!(!render.world().contains_resource::<Applied>());
        render
            .world_mut()
            .schedule_scope(ExtractSchedule, |world, schedule| schedule.apply_deferred(world));
        assert!(render.world().contains_resource::<Applied>());
    }
}
