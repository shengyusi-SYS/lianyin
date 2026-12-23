//! One host timer for the nearest widget deadline. Continuous animation keeps
//! using RequestRedraw; this adapter adds no polling thread or result queue.
use bevy::prelude::*;
use std::time::Instant;
use tokio::task::JoinHandle;
use ui_widget::{UiUpdateDemand, UiWake};

#[derive(Resource, Default)]
struct ScheduledDeadline {
    at: Option<Instant>,
    task: Option<JoinHandle<()>>,
}
impl Drop for ScheduledDeadline {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub(crate) fn install(app: &mut App) {
    app.init_resource::<UiUpdateDemand>()
        .init_resource::<UiWake>()
        .init_resource::<ScheduledDeadline>()
        .add_systems(Last, (schedule_deadline, super::window_power::sync_scene_wait));
    if super::window_power::cursor_deadlines_enabled() {
        app.add_systems(
            PostUpdate,
            request_focused_cursor_deadline.after(bevy::ui::UiSystems::PostLayout),
        );
    }
}

fn request_focused_cursor_deadline(
    focus: Option<Res<bevy::input_focus::InputFocus>>,
    inputs: Query<(&ComputedNode, &InheritedVisibility, &bevy::text::TextLayoutInfo), With<bevy::text::EditableText>>,
    windows: Query<&Window>,
    time: Res<Time<Real>>,
    mut demand: ResMut<UiUpdateDemand>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if crate::application_visibility::current_visibility() == crate::application_visibility::ActivityVisibility::Hidden
    {
        return;
    }
    let Some(entity) = focus.and_then(|focus| focus.get()) else {
        return;
    };
    if !windows.iter().any(|window| window.visible && window.focused) {
        return;
    }
    let Ok((node, visibility, layout)) = inputs.get(entity) else {
        return;
    };
    if visibility.get()
        && node.size().min_element() > 0.0
        && let Some(remaining) = layout.cursor_blink_remaining
        && let Some(at) = time.last_update().and_then(|now| now.checked_add(remaining))
    {
        // The first update after sleeping can still see the preceding render
        // timestamp. Let text layout consume the new timestamp on the next frame.
        if at <= Instant::now() {
            redraw.write(bevy::window::RequestRedraw);
        } else {
            demand.wake_at(at);
        }
    }
}

fn schedule_deadline(
    demand: Res<UiUpdateDemand>,
    wake: Res<UiWake>,
    context: Option<Res<crate::ResourceClientCtx>>,
    mut scheduled: ResMut<ScheduledDeadline>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let next = demand.deadline();
    if scheduled.at == next {
        return;
    }
    if let Some(task) = scheduled.task.take() {
        task.abort();
    }
    scheduled.at = next;
    let Some(at) = next else { return };
    if at <= Instant::now() {
        redraw.write(bevy::window::RequestRedraw);
    } else if let Some(context) = context {
        let wake = wake.clone();
        scheduled.task = Some(context.rt.spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
            wake.wake();
        }));
    } else {
        // Data-only hosts can install their runtime later, or keep driving App
        // updates themselves; don't remember an unscheduled future deadline.
        scheduled.at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use std::{
        sync::Arc,
        task::{Wake, Waker},
        time::Duration,
    };

    #[test]
    fn cursor_deadline_uses_owner_clock_and_stops_after_focus_or_window_loss() {
        let mut world = World::new();
        let mut clock = Time::<Real>::default();
        clock.update_with_instant(Instant::now());
        let expected = clock.last_update().unwrap() + Duration::from_millis(500);
        world.insert_resource(clock);
        world.init_resource::<UiUpdateDemand>();
        world.init_resource::<Messages<bevy::window::RequestRedraw>>();
        let window = world
            .spawn(Window {
                focused: true,
                ..default()
            })
            .id();
        let input = world
            .spawn((
                bevy::text::EditableText::default(),
                ComputedNode {
                    size: Vec2::splat(100.0),
                    ..default()
                },
                InheritedVisibility::VISIBLE,
                bevy::text::TextLayoutInfo {
                    cursor: Some((true, Rect::from_corners(Vec2::ZERO, Vec2::ONE))),
                    cursor_blink_remaining: Some(Duration::from_millis(500)),
                    ..default()
                },
            ))
            .id();
        world.insert_resource(bevy::input_focus::InputFocus::from_entity(input));
        world.run_system_once(request_focused_cursor_deadline).unwrap();
        assert_eq!(world.resource::<UiUpdateDemand>().deadline(), Some(expected));
        world.insert_resource(UiUpdateDemand::default());
        let previous = Instant::now() - Duration::from_secs(2);
        let mut clock = Time::<Real>::new(previous);
        clock.update_with_instant(previous);
        world.insert_resource(clock);
        world.run_system_once(request_focused_cursor_deadline).unwrap();
        assert_eq!(world.resource::<UiUpdateDemand>().deadline(), None);
        assert!(!world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty());
        world.resource_mut::<Messages<bevy::window::RequestRedraw>>().clear();
        world.insert_resource(bevy::input_focus::InputFocus::default());
        world.run_system_once(request_focused_cursor_deadline).unwrap();
        assert_eq!(world.resource::<UiUpdateDemand>().deadline(), None);
        assert!(world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty());
        world.insert_resource(bevy::input_focus::InputFocus::from_entity(input));
        world.get_mut::<Window>(window).unwrap().focused = false;
        world.run_system_once(request_focused_cursor_deadline).unwrap();
        assert_eq!(world.resource::<UiUpdateDemand>().deadline(), None);
    }

    // T2: a real Tokio timer wakes the host once, and source cancellation must
    // abort its pending timer. No window/device/network; timeout only bounds a missed wake.
    #[tokio::test]
    async fn widget_deadline_wakes_once_and_cancellation_releases_the_timer() {
        struct Notify(tokio::sync::mpsc::UnboundedSender<()>);
        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }
        let (notify, mut notified) = tokio::sync::mpsc::unbounded_channel();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(1);
        let (_emit_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new();
        app.add_message::<bevy::window::RequestRedraw>();
        install(&mut app);
        app.insert_resource(UiWake::from(Waker::from(Arc::new(Notify(notify)))));
        app.insert_resource(crate::ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        let at = Instant::now() + Duration::from_millis(20);
        app.world_mut().resource_mut::<UiUpdateDemand>().wake_at(at);
        app.world_mut().run_system_cached(schedule_deadline).unwrap();
        if app.world().resource::<ScheduledDeadline>().task.is_some() {
            tokio::time::timeout(Duration::from_secs(1), notified.recv())
                .await
                .unwrap()
                .unwrap();
        } else {
            assert!(
                !app.world()
                    .resource::<Messages<bevy::window::RequestRedraw>>()
                    .is_empty()
            );
        }
        app.world_mut()
            .resource_mut::<Messages<bevy::window::RequestRedraw>>()
            .clear();
        app.world_mut().run_system_cached(schedule_deadline).unwrap();
        assert!(notified.try_recv().is_err());
        assert!(
            app.world()
                .resource::<Messages<bevy::window::RequestRedraw>>()
                .is_empty(),
            "unchanged deadline is not rearmed after firing"
        );

        app.insert_resource(UiUpdateDemand::default());
        app.world_mut()
            .resource_mut::<UiUpdateDemand>()
            .wake_at(Instant::now() + Duration::from_secs(60));
        app.world_mut().run_system_cached(schedule_deadline).unwrap();
        let abort = app
            .world()
            .resource::<ScheduledDeadline>()
            .task
            .as_ref()
            .unwrap()
            .abort_handle();
        app.insert_resource(UiUpdateDemand::default());
        app.world_mut().run_system_cached(schedule_deadline).unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !abort.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(notified.try_recv().is_err());
    }
}
