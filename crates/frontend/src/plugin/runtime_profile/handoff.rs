//! Opt-in boundaries around Bevy's original sub-app callbacks and update schedule.
//! Receive includes native executor pumping; it is not an OS-wait measurement.
use std::{path::Path, time::Instant};

use bevy::{
    diagnostic::FrameCount,
    ecs::schedule::{InternedScheduleLabel, ScheduleLabel, SingleThreadedExecutor},
    prelude::*,
    render::{RenderApp, pipelined_rendering::RenderExtractApp},
};
use serde::Serialize;

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct ObserveMainUpdate;
#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct ObserveRenderUpdate;

#[derive(Clone, Copy, Default, Serialize)]
struct MainBody {
    start_ms: f64,
    end_ms: f64,
}

#[derive(Default, Serialize)]
struct Transfer {
    frame: u32,
    main: MainBody,
    receive_start_ms: f64,
    extract_start_ms: Option<f64>,
    extract_end_ms: Option<f64>,
    dispatch_end_ms: f64,
}

#[derive(Serialize)]
struct RenderBody {
    frame: u32,
    start_ms: f64,
    end_ms: f64,
}

#[derive(Resource)]
struct MainRecorder {
    begin: Instant,
    end: Instant,
    path: std::path::PathBuf,
    original: InternedScheduleLabel,
    body: MainBody,
    current: Option<Transfer>,
    samples: Vec<Transfer>,
    done: bool,
}

#[derive(Resource)]
struct RenderRecorder {
    begin: Instant,
    end: Instant,
    path: std::path::PathBuf,
    original: InternedScheduleLabel,
    samples: Vec<RenderBody>,
    done: bool,
}

fn at_ms(now: Instant, begin: Instant) -> f64 {
    now.saturating_duration_since(begin).as_secs_f64() * 1000.0
}

pub(super) fn install(app: &mut App, begin: Instant, end: Instant, path: &Path) {
    let Some(original_main) = app.main().update_schedule else {
        return;
    };
    let Some(render) = app.get_sub_app_mut(RenderApp) else {
        return;
    };
    let Some(original_render) = render.update_schedule else {
        return;
    };
    let Some(mut extract) = render.take_extract() else {
        return;
    };
    render.set_extract(move |main, render| {
        let start = Instant::now();
        if let Some(mut recorder) = main.get_resource_mut::<MainRecorder>()
            && let Some(sample) = recorder.current.as_mut()
        {
            sample.extract_start_ms = Some(at_ms(start, begin));
        }
        extract(main, render);
        let end = Instant::now();
        if let Some(mut recorder) = main.get_resource_mut::<MainRecorder>()
            && let Some(sample) = recorder.current.as_mut()
        {
            sample.extract_end_ms = Some(at_ms(end, begin));
        }
    });
    let capacity = (end.duration_since(begin).as_secs_f64() * 512.0) as usize;
    render.insert_resource(RenderRecorder {
        begin,
        end,
        path: path.with_file_name("profile-handoff-render.json"),
        original: original_render,
        samples: Vec::with_capacity(capacity),
        done: false,
    });
    let mut schedule = Schedule::new(ObserveRenderUpdate);
    schedule.set_executor(SingleThreadedExecutor::new());
    schedule.add_systems(observe_render);
    render.add_schedule(schedule);
    render.update_schedule = Some(ObserveRenderUpdate.intern());

    let Some(pipeline) = app.get_sub_app_mut(RenderExtractApp) else {
        return;
    };
    let Some(mut receive_and_extract) = pipeline.take_extract() else {
        return;
    };
    pipeline.set_extract(move |main, other| {
        let start = Instant::now();
        let frame = main.resource::<FrameCount>().0;
        {
            let mut p = main.resource_mut::<MainRecorder>();
            if !p.done && start >= p.begin && start < p.end {
                p.current = Some(Transfer {
                    frame,
                    main: p.body,
                    receive_start_ms: at_ms(start, p.begin),
                    ..default()
                });
            }
        }
        receive_and_extract(main, other);
        let now = Instant::now();
        let mut p = main.resource_mut::<MainRecorder>();
        if let Some(mut sample) = p.current.take() {
            sample.dispatch_end_ms = at_ms(now, p.begin);
            if now < p.end {
                p.samples.push(sample);
            }
        }
        if !p.done && now >= p.end {
            p.done = true;
            super::scroll::save(&p.path, &p.samples, "handoff-main");
        }
    });

    app.insert_resource(MainRecorder {
        begin,
        end,
        path: path.with_file_name("profile-handoff-main.json"),
        original: original_main,
        body: MainBody::default(),
        current: None,
        samples: Vec::with_capacity(capacity),
        done: false,
    });
    let mut schedule = Schedule::new(ObserveMainUpdate);
    schedule.set_executor(SingleThreadedExecutor::new());
    schedule.add_systems(observe_main);
    app.add_schedule(schedule);
    app.main_mut().update_schedule = Some(ObserveMainUpdate.intern());
}

fn observe_main(world: &mut World) {
    let (original, begin) = {
        let p = world.resource::<MainRecorder>();
        (p.original, p.begin)
    };
    let start = Instant::now();
    world.run_schedule(original);
    let end = Instant::now();
    world.resource_mut::<MainRecorder>().body = MainBody {
        start_ms: at_ms(start, begin),
        end_ms: at_ms(end, begin),
    };
}

fn observe_render(world: &mut World) {
    let (original, begin) = {
        let p = world.resource::<RenderRecorder>();
        (p.original, p.begin)
    };
    let start = Instant::now();
    world.run_schedule(original);
    let end = Instant::now();
    let frame = world.resource::<FrameCount>().0;
    let mut p = world.resource_mut::<RenderRecorder>();
    if p.done || start < p.begin {
        return;
    }
    if end >= p.end {
        p.done = true;
        super::scroll::save(&p.path, &p.samples, "handoff-render");
        return;
    }
    p.samples.push(RenderBody {
        frame,
        start_ms: at_ms(start, begin),
        end_ms: at_ms(end, begin),
    });
}
