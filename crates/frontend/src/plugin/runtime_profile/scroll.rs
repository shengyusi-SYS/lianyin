//! Explicit touch replay for real-page measurements, using Bevy's input path.
//! Records geometry and time only; no library contents or user text.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use bevy::{
    input::touch::{TouchInput, TouchPhase},
    prelude::*,
    ui::InteractionDisabled,
    window::{PrimaryWindow, WindowEvent},
};
use serde::{Deserialize, Serialize};
use ui_widget::{ScrollInput, ScrollInputKind};

#[derive(Deserialize)]
struct Plan {
    start_after_secs: f64,
    duration_secs: f64,
    motion_output: PathBuf,
    present_output: PathBuf,
    profile_output: Option<PathBuf>,
    events: Vec<Input>,
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
struct Action {
    at_ms: f64,
    #[serde(flatten)]
    kind: ActionKind,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum ActionKind {
    Activate { target: String },
    PrepareScroll { offset_y: f32 },
}

#[derive(Deserialize)]
struct Input {
    at_ms: f64,
    #[serde(deserialize_with = "deserialize_phase")]
    phase: TouchPhase,
    position: [f32; 2],
}

fn deserialize_phase<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<TouchPhase, D::Error> {
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "Started" => Ok(TouchPhase::Started),
        "Moved" => Ok(TouchPhase::Moved),
        "Ended" => Ok(TouchPhase::Ended),
        "Canceled" => Ok(TouchPhase::Canceled),
        _ => Err(serde::de::Error::custom("unknown touch phase")),
    }
}

#[derive(Resource)]
struct Replay {
    begin: Instant,
    end: Instant,
    plan: Plan,
    next: usize,
    next_action: usize,
    pressed: bool,
    target: Option<Entity>,
    samples: Vec<Motion>,
    done: bool,
    context_logged: bool,
    deliveries: Vec<InputDelivery>,
}

#[derive(Serialize)]
struct InputDelivery {
    observed_frame: u32,
    scheduled_ms: f64,
    at_ms: f64,
    phase: &'static str,
}

#[derive(Serialize)]
struct Motion {
    observed_frame: u32,
    at_ms: f64,
    offset_y: f32,
    max_y: f32,
    pressed: bool,
    viewport_width: f32,
    viewport_height: f32,
    focused: bool,
}

#[derive(Resource)]
pub(super) struct PresentRecording {
    begin: Instant,
    end: Instant,
    path: PathBuf,
    samples: Vec<Present>,
    done: bool,
}

#[derive(Serialize)]
struct Present {
    frame: u32,
    at_ms: f64,
    interval_ms: f64,
}

pub(super) fn install(app: &mut App, path: &str) -> anyhow::Result<()> {
    let plan: Plan = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(
        plan.start_after_secs.is_finite() && plan.start_after_secs >= 0.0,
        "invalid replay start"
    );
    anyhow::ensure!(
        plan.duration_secs.is_finite() && (1.0..=600.0).contains(&plan.duration_secs),
        "invalid replay duration"
    );
    let mut previous = 0.0;
    for event in &plan.events {
        anyhow::ensure!(
            event.at_ms.is_finite()
                && event.at_ms >= previous
                && event.at_ms < plan.duration_secs * 1000.0
                && event.position.iter().all(|value| value.is_finite()),
            "invalid replay input"
        );
        previous = event.at_ms;
    }
    let mut previous = -plan.start_after_secs * 1000.0;
    for action in &plan.actions {
        anyhow::ensure!(
            action.at_ms.is_finite() && action.at_ms >= previous && action.at_ms < plan.duration_secs * 1000.0,
            "invalid replay action time"
        );
        match &action.kind {
            ActionKind::Activate { target } => anyhow::ensure!(!target.is_empty(), "empty activation target"),
            ActionKind::PrepareScroll { offset_y } => {
                anyhow::ensure!(offset_y.is_finite(), "invalid preparation offset")
            }
        }
        previous = action.at_ms;
    }
    let begin = Instant::now() + Duration::from_secs_f64(plan.start_after_secs);
    let end = begin + Duration::from_secs_f64(plan.duration_secs);
    if let Some(path) = &plan.profile_output {
        super::details::install(app, begin, end, path.clone());
    }
    // Real input wakes Winit even while Reactive is idle. Replay needs the
    // same handoff; it must not force Continuous or rely on an idle poll.
    let proxy = (**app.world().resource::<bevy::winit::EventLoopProxyWrapper>()).clone();
    let mut deadlines: Vec<_> = plan
        .events
        .iter()
        .map(|event| begin + Duration::from_secs_f64(event.at_ms / 1000.0))
        .collect();
    deadlines.extend(plan.actions.iter().map(|action| {
        if action.at_ms < 0.0 {
            begin - Duration::from_secs_f64(-action.at_ms / 1000.0)
        } else {
            begin + Duration::from_secs_f64(action.at_ms / 1000.0)
        }
    }));
    deadlines.sort_unstable();
    std::thread::Builder::new()
        .name("scroll-replay-input".into())
        .spawn(move || {
            for deadline in deadlines {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                if proxy.send_event(bevy::winit::WinitUserEvent::WakeUp).is_err() {
                    break;
                }
            }
        })?;
    let capacity = (plan.duration_secs * 1024.0) as usize;
    let deliveries = Vec::with_capacity(plan.events.len());
    app.sub_app_mut(bevy::render::RenderApp)
        .insert_resource(PresentRecording {
            begin,
            end,
            path: plan.present_output.clone(),
            samples: Vec::with_capacity(capacity),
            done: false,
        });
    app.insert_resource(Replay {
        begin,
        end,
        plan,
        next: 0,
        next_action: 0,
        pressed: false,
        target: None,
        samples: Vec::with_capacity(capacity),
        done: false,
        context_logged: false,
        deliveries,
    })
    .add_systems(
        First,
        (apply_actions, inject)
            .chain()
            .before(bevy::picking::PickingSystems::Input),
    )
    .add_systems(Last, observe)
    .add_observer(select_target);
    info!("PERF_SCROLL_REPLAY installed; input goes through TouchInput, picking and production scrolling");
    Ok(())
}

fn apply_actions(
    mut replay: ResMut<Replay>,
    buttons: Query<(Entity, &Name, &ComputedNode), (With<bevy::ui_widgets::Button>, Without<InteractionDisabled>)>,
    scrolls: Query<(Entity, &Node, &ComputedNode), With<ScrollPosition>>,
    mut commands: Commands,
) {
    if replay.done {
        return;
    }
    let now = Instant::now();
    let elapsed = if now >= replay.begin {
        now.duration_since(replay.begin).as_secs_f64() * 1000.0
    } else {
        -replay.begin.duration_since(now).as_secs_f64() * 1000.0
    };
    let Some(action) = replay.plan.actions.get(replay.next_action) else {
        return;
    };
    if action.at_ms > elapsed {
        return;
    }
    match &action.kind {
        ActionKind::Activate { target } => {
            let mut matches = buttons
                .iter()
                .filter(|(_, name, node)| name.as_str() == target && node.size().min_element() > 0.0);
            let Some((entity, _, _)) = matches.next() else {
                return;
            };
            if matches.next().is_some() {
                return;
            }
            // Same public entry as keyboard/accessibility activation. This is
            // setup/navigation, not a test of native pointer click qualification.
            commands.trigger(bevy::ui_widgets::Activate { entity });
            info!(target, "PERF_SCROLL_ACTION activate");
        }
        ActionKind::PrepareScroll { offset_y } => {
            let target = scrolls
                .iter()
                .filter(|(_, node, computed)| {
                    node.overflow.y == bevy::ui::OverflowAxis::Scroll
                        && computed.size().min_element() > 0.0
                        && computed.content_size().y > computed.size().y
                })
                .max_by(|a, b| a.2.size().x.total_cmp(&b.2.size().x))
                .map(|(entity, _, _)| entity);
            let Some(entity) = target else {
                return;
            };
            // Position preparation stays outside measured gestures and uses
            // the scroll library's existing cancellation/clamping contract.
            commands.trigger(ui_widget::ScrollToOffset {
                entity,
                offset: Vec2::new(0.0, *offset_y),
                behavior: ui_widget::ScrollBehavior::Instant,
            });
            info!(offset_y, "PERF_SCROLL_ACTION prepare-scroll");
        }
    }
    replay.next_action += 1;
}

fn inject(
    mut replay: ResMut<Replay>,
    windows: Query<Entity, With<PrimaryWindow>>,
    mut inputs: MessageWriter<TouchInput>,
    mut window_inputs: MessageWriter<WindowEvent>,
    frame: Res<bevy::diagnostic::FrameCount>,
) {
    let now = Instant::now();
    if now < replay.begin || replay.done {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let elapsed = now.duration_since(replay.begin).as_secs_f64() * 1000.0;
    while let Some(event) = replay.plan.events.get(replay.next) {
        if event.at_ms > elapsed {
            break;
        }
        let phase = event.phase;
        let scheduled_ms = event.at_ms;
        let input = TouchInput {
            phase,
            position: Vec2::from_array(event.position),
            window,
            force: None,
            id: 0x4c59,
        };
        // Mirror Winit/BRP fan-out: picking reads WindowEvent, while the
        // InputPlugin and Scroll library read the typed TouchInput stream.
        inputs.write(input);
        window_inputs.write(WindowEvent::TouchInput(input));
        if replay.plan.profile_output.is_some() {
            let at_ms = Instant::now().duration_since(replay.begin).as_secs_f64() * 1000.0;
            replay.deliveries.push(InputDelivery {
                observed_frame: frame.0,
                scheduled_ms,
                at_ms,
                phase: match phase {
                    TouchPhase::Started => "start",
                    TouchPhase::Moved => "move",
                    TouchPhase::Ended => "end",
                    TouchPhase::Canceled => "cancel",
                },
            });
        }
        replay.pressed = matches!(phase, TouchPhase::Started | TouchPhase::Moved);
        replay.next += 1;
    }
}

fn select_target(event: On<ScrollInput>, mut replay: ResMut<Replay>, nodes: Query<(&Node, &ComputedNode)>) {
    if event.kind == ScrollInputKind::Touch
        && nodes.get(event.entity).is_ok_and(|(node, computed)| {
            node.overflow.y == bevy::ui::OverflowAxis::Scroll && computed.content_size().y > computed.size().y
        })
    {
        replay.target = Some(event.entity);
    }
}

fn observe(
    mut replay: ResMut<Replay>,
    positions: Query<(&ScrollPosition, &ComputedNode)>,
    preferences: Res<crate::plugin::display_mode::DisplayPreferences>,
    scale: Res<UiScale>,
    windows: Query<&Window, With<PrimaryWindow>>,
    frame: Res<bevy::diagnostic::FrameCount>,
) {
    let now = Instant::now();
    if now < replay.begin || replay.done {
        return;
    }
    if now >= replay.end {
        replay.done = true;
        save(&replay.plan.motion_output, &replay.samples, "motion");
        if let Some(path) = &replay.plan.profile_output {
            save(&path.with_file_name("profile-input.json"), &replay.deliveries, "input");
        }
        return;
    }
    if !replay.context_logged {
        if let Ok(window) = windows.single() {
            info!(frame_rate_limit = ?preferences.frame_rate_limit,
                width = window.physical_width(), height = window.physical_height(),
                window_scale = window.scale_factor(), ui_scale = scale.0, window_focused = window.focused,
                "PERF_SCROLL_CONTEXT");
        }
        replay.context_logged = true;
    }
    let Some((position, node)) = replay.target.and_then(|target| positions.get(target).ok()) else {
        return;
    };
    let at_ms = now.duration_since(replay.begin).as_secs_f64() * 1000.0;
    let pressed = replay.pressed;
    replay.samples.push(Motion {
        observed_frame: frame.0,
        at_ms,
        offset_y: position.y,
        max_y: ((node.content_size().y - node.size().y + node.scrollbar_size.y) * node.inverse_scale_factor()).max(0.0),
        pressed,
        viewport_width: node.size().x * node.inverse_scale_factor(),
        viewport_height: node.size().y * node.inverse_scale_factor(),
        focused: windows.single().is_ok_and(|window| window.focused),
    });
}

impl PresentRecording {
    pub(super) fn record(&mut self, now: Instant, interval_ms: f64, frame: u32) {
        if now < self.begin || self.done {
            return;
        }
        if now >= self.end {
            self.done = true;
            save(&self.path, &self.samples, "present");
        } else {
            self.samples.push(Present {
                frame,
                at_ms: now.duration_since(self.begin).as_secs_f64() * 1000.0,
                interval_ms,
            });
        }
    }
}

pub(super) fn save(path: &PathBuf, samples: &impl Serialize, kind: &str) {
    let result = serde_json::to_vec(samples)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| std::fs::write(path, bytes).map_err(anyhow::Error::from));
    match result {
        Ok(()) => info!(kind, "PERF_SCROLL_REPLAY recording complete"),
        Err(error) => error!(kind, %error, "PERF_SCROLL_REPLAY could not save recording"),
    }
}
