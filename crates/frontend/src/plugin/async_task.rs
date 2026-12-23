use anyhow::Result;
use bevy::{ecs::world::CommandQueue, prelude::*};
use bevy::{
    window::RequestRedraw,
    winit::{EventLoopProxyWrapper, WinitUserEvent},
};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};
use tokio::{runtime::Handle, task::JoinHandle};

use crate::{ResourceClientCtx, invoke_sender::InvokeSender};

use ui_widget::UiWake;

struct EventLoopWake(winit::event_loop::EventLoopProxy<WinitUserEvent>);
impl Wake for EventLoopWake {
    fn wake(self: Arc<Self>) {
        if let Err(error) = self.0.send_event(WinitUserEvent::WakeUp) {
            debug!(%error, "UI task completed after the window event loop closed");
        }
    }
}

fn install_task_waker(proxy: Option<Res<EventLoopProxyWrapper>>, wake: Res<UiWake>) {
    if let Some(proxy) = proxy {
        let proxy = std::ops::Deref::deref(&*proxy).clone();
        wake.register(Waker::from(Arc::new(EventLoopWake(proxy))));
        #[cfg(target_os = "android")]
        super::android_ime::register(wake.waker());
    }
}

pub struct AsyncTaskPlugin;
impl Plugin for AsyncTaskPlugin {
    fn build(&self, app: &mut App) {
        install_deferred_tasks(app);
        app.init_resource::<UiWake>()
            .add_systems(Startup, install_task_waker)
            .add_systems(Update, handle_tasks)
            .add_observer(async_task);
    }
}

pub(crate) fn install_deferred_tasks(app: &mut App) {
    app.add_message::<RequestRedraw>()
        .add_systems(Update, handle_deferred_tasks)
        .add_observer(deferred_task);
}

#[derive(Event)]
pub struct AsyncTask(
    pub  Option<
        Box<
            dyn FnOnce(
                    InvokeSender,
                )
                    -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<CommandQueue>> + Send>>
                + Send
                + Sync
                + 'static,
        >,
    >,
);

impl AsyncTask {
    /// Stamp transport intent on the UI thread, before Tokio schedules it.
    pub(crate) fn playback<F, Fut>(f: F) -> Self
    where
        F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<CommandQueue>> + Send + 'static,
    {
        let ticket = crate::invoke_sender::reserve_playback_request();
        Self::spawn(move |sender| crate::invoke_sender::ordered_playback(ticket, f(sender)))
    }

    pub fn spawn<F, Fut>(f: F) -> Self
    where
        F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<CommandQueue>> + Send + 'static,
    {
        AsyncTask(Some(Box::new(move |ivk| Box::pin(f(ivk)))))
    }
}

/// 延迟到下一帧执行的同步任务。
///
/// 在触发当前帧仅创建组件，下一帧 `handle_deferred_tasks` 才执行闭包。
/// 适用于弹窗关闭后需要延迟 despawn 等场景，避免同帧操作冲突。
///
/// # 示例
/// ```ignore
/// commands.trigger(DeferredTask::next(move |commands: &mut Commands| {
///     commands.entity(dialog_entity).despawn();
/// }));
/// ```
#[derive(Event)]
pub struct DeferredTask(Option<Box<dyn FnOnce(&mut Commands) + Send + Sync + 'static>>);

impl DeferredTask {
    /// 创建延迟到下一帧执行的任务。
    pub fn next(f: impl FnOnce(&mut Commands) + Send + Sync + 'static) -> Self {
        DeferredTask(Some(Box::new(f)))
    }
}

/// 延迟执行组件：存储闭包和剩余等待帧数。
#[derive(Component)]
struct PendingDeferred {
    frames_remaining: u32,
    callback: Option<Box<dyn FnOnce(&mut Commands) + Send + Sync + 'static>>,
}

fn deferred_task(mut ev: On<DeferredTask>, mut commands: Commands, mut redraw: MessageWriter<RequestRedraw>) {
    if let Some(f) = ev.0.take() {
        commands.spawn(PendingDeferred {
            frames_remaining: 1,
            callback: Some(f),
        });
        redraw.write(RequestRedraw);
    }
}

fn handle_deferred_tasks(
    mut commands: Commands,
    mut tasks: Query<(Entity, &mut PendingDeferred)>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    for (entity, mut task) in &mut tasks {
        if task.frames_remaining > 0 {
            task.frames_remaining -= 1;
            redraw.write(RequestRedraw);
            continue;
        }
        if let Some(callback) = task.callback.take() {
            callback(&mut commands);
            redraw.write(RequestRedraw);
        }
        commands.entity(entity).despawn();
    }
}

pub(crate) fn async_task(
    mut ev: On<AsyncTask>,
    mut commands: Commands,
    ctx: Res<ResourceClientCtx>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let invoke_sender = ctx.invoke_sender.clone();
    let rt: Handle = ctx.rt.clone();
    if let Some(f) = ev.0.take() {
        let future = f(invoke_sender);
        let task = rt.spawn(future);
        commands.spawn(ComputeTransform::new(task));
        // Ensure the new JoinHandle gets one poll to register its completion
        // waker, even when this observer ran after handle_tasks this frame.
        redraw.write(RequestRedraw);
    }
}

#[derive(Component)]
pub(crate) struct ComputeTransform(Option<JoinHandle<Result<CommandQueue>>>);

impl ComputeTransform {
    fn new(handle: JoinHandle<Result<CommandQueue>>) -> Self {
        Self(Some(handle))
    }
}

pub(crate) fn handle_tasks(
    mut commands: Commands,
    mut transform_tasks: Query<(Entity, &mut ComputeTransform)>,
    i18n: Res<crate::i18n::I18n>,
    wake: Option<Res<UiWake>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let waker = wake.as_deref().map_or(Waker::noop(), UiWake::waker);
    let mut context = Context::from_waker(waker);
    for (entity, mut task) in &mut transform_tasks {
        let Some(handle) = task.0.as_mut() else {
            commands.entity(entity).despawn();
            continue;
        };
        debug!("Checking async task... {}", handle.is_finished());

        // Tokio publishes the result before waking this registered consumer.
        // Waking from inside the task before its return races JoinHandle readiness.
        if let Poll::Ready(join_res) = Pin::new(handle).poll(&mut context) {
            // A completed Tokio handle cannot be polled again, even if applying its UI commands unwinds.
            task.0 = None;
            commands.entity(entity).despawn();
            match join_res {
                Ok(Ok(mut commands_queue)) => {
                    commands.append(&mut commands_queue);
                }
                Ok(Err(err)) => {
                    if let Some(validation_error) =
                        err.downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                    {
                        warn!(?validation_error, "Async task rejected invalid user text");
                        crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
                    } else {
                        error!("Async task error: {:?}", err);
                    }
                }
                Err(join_err) => {
                    error!("Async task join error: {}", join_err);
                }
            }
            redraw.write(RequestRedraw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Resource)]
    struct Applied;

    // T2: a real Tokio task must wake its registered UI consumer after the
    // completion becomes readable, without polling the UI to discover it.
    #[test]
    fn pending_task_wakes_ui_when_result_becomes_readable() {
        use bevy::ecs::system::RunSystemOnce;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use std::task::{Wake, Waker};
        struct Counter(AtomicUsize);
        impl Wake for Counter {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let count = Arc::new(Counter(AtomicUsize::new(0)));
        let mut world = World::new();
        world.insert_resource(crate::i18n::build_i18n("en"));
        world.init_resource::<Messages<bevy::window::RequestRedraw>>();
        world.insert_resource(UiWake::from(Waker::from(count.clone())));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = rt.spawn(async move {
            rx.await.unwrap();
            let mut queue = CommandQueue::default();
            queue.push(|world: &mut World| world.insert_resource(Applied));
            Ok(queue)
        });
        let entity = world.spawn(ComputeTransform::new(task)).id();
        world.run_system_once(handle_tasks).unwrap();
        assert_eq!(count.0.load(Ordering::SeqCst), 0);
        rt.block_on(async {
            tx.send(()).unwrap();
            let handle = world.get::<ComputeTransform>(entity).unwrap().0.as_ref().unwrap();
            while !handle.is_finished() {
                tokio::task::yield_now().await;
            }
        });
        assert!(
            count.0.load(Ordering::SeqCst) > 0,
            "completion did not wake the UI consumer"
        );
        assert!(!world.contains_resource::<Applied>());
        world.run_system_once(handle_tasks).unwrap();
        assert!(world.contains_resource::<Applied>());
        assert!(world.get_entity(entity).is_err());
    }

    #[test]
    fn deferred_tasks_request_only_the_updates_needed_to_finish() {
        use bevy::window::RequestRedraw;
        let mut app = App::new();
        app.add_message::<RequestRedraw>();
        install_deferred_tasks(&mut app);
        app.world_mut().trigger(DeferredTask::next(|commands| {
            commands.insert_resource(Applied);
        }));
        assert!(!app.world().resource::<Messages<RequestRedraw>>().is_empty());
        app.world_mut().resource_mut::<Messages<RequestRedraw>>().clear();
        app.update();
        assert!(!app.world().resource::<Messages<RequestRedraw>>().is_empty());
        app.update();
        assert!(app.world().contains_resource::<Applied>());
        app.world_mut().resource_mut::<Messages<RequestRedraw>>().clear();
        app.update();
        assert!(app.world().resource::<Messages<RequestRedraw>>().is_empty());
    }

    // T2/default: the real Update system and deferred Commands must run together
    // to verify that task cleanup preserves the returned UI commands. No window.
    #[test]
    fn completed_tasks_release_entities_and_apply_success_commands() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(Update, handle_tasks);
        let mut entities = Vec::new();
        rt.block_on(async {
            for outcome in 0..3 {
                let task = tokio::spawn(async move {
                    if outcome == 1 {
                        anyhow::bail!("synthetic task failure");
                    }
                    let mut queue = CommandQueue::default();
                    queue.push(|world: &mut World| world.insert_resource(Applied));
                    Ok(queue)
                });
                if outcome == 2 {
                    task.abort();
                }
                // Drive the actual runtime until the task has completed, without consuming its handle.
                while !task.is_finished() {
                    tokio::task::yield_now().await;
                }
                entities.push(app.world_mut().spawn(ComputeTransform::new(task)).id());
            }
        });
        app.update();
        assert!(app.world().contains_resource::<Applied>());
        for entity in entities {
            assert!(
                app.world().get_entity(entity).is_err(),
                "completed task entity retained"
            );
        }
    }
}
