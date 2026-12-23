//! 前端 GUI 生命周期管理
//!
//! 将应用生命周期投影为 Bevy States，控制：
//! - SetupHost: 初始化向导宿主（首次启动或 setup 未完成）
//! - Activated: 正常激活状态
//! - ShuttingDown: 正在关闭
//!
//! SetupPhaseResource 承载初始化向导的阶段细节，
//! 避免将运行时可变数据放入 State 枚举。

use bevy::prelude::*;
use bevy::window::{PrimaryWindow, RequestRedraw};
use lianyin_share::startup_diagnostics::{StartupOutcomeClass, StartupPhase, trace_startup_milestone};
use lianyin_share::structs::{
    invoke::InvokeSenderTrait,
    lifecycle::{AppLifecycle, BlockingStartupError, NetworkStatus, SetupPhase},
};
use tracing::{info, warn};

use crate::BootstrapClientResource;
use crate::host_exit::{self, ExitControl, HostExitUi, begin_host_exit_ui};
use crate::plugin::{
    AsyncTask,
    safe_area::{
        SafeAreaBottomSpacer, SafeAreaFrame, SafeAreaInsets, SafeAreaObservationGate, SafeAreaTopSpacer,
        safe_area_bottom_spacer, safe_area_top_spacer,
    },
    ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst, request_ui_redraw_burst_now},
};
use crate::ui::view::setup::{
    SetupContainer, SetupContentHost, SetupOverlayHost, SetupSafeFrame, setup_content_host, setup_overlay_host,
    setup_safe_frame,
};

// ─── GuiLifecycleState ──────────────────────────────────────

/// GUI 生命周期投影为 Bevy States。
#[derive(States, Debug, Clone, Eq, PartialEq, Hash, Default)]
pub enum GuiLifecycleState {
    /// 初始化向导宿主
    #[default]
    SetupHost,
    /// 后端激活尚未完成，前端等待生命周期推送
    StartupPending,
    /// 启动阻塞错误宿主
    BlockingErrorHost,
    /// 已激活，正常运行
    Activated,
    /// 正在关闭
    ShuttingDown,
}

// ─── SetupPhaseResource ────────────────────────────────────

/// 初始化向导的运行时状态（放在 Resource 中，不放在 State 枚举里）。
#[derive(Resource, Debug, Clone)]
pub struct SetupPhaseResource {
    /// 当前向导阶段
    pub phase: SetupPhase,
    /// 当前激活批次号，用于丢弃过期的异步结果
    pub generation: u64,
}

impl Default for SetupPhaseResource {
    fn default() -> Self {
        Self {
            phase: SetupPhase::Ready,
            generation: 0,
        }
    }
}

// ─── BlockingStartupErrorResource ───────────────────────────

#[derive(Resource, Debug, Clone)]
pub struct BlockingStartupErrorResource {
    pub error: BlockingStartupError,
}

#[derive(Event, Debug, Clone)]
pub struct BlockingStartupErrorChanged {
    pub error: BlockingStartupError,
}

// ─── NetworkStatusResource ───────────────────────────────────

#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct NetworkStatusResource {
    pub status: NetworkStatus,
}

#[derive(Resource, Debug, Clone)]
struct PendingNetworkStatusResource {
    status: NetworkStatus,
}

#[derive(Event, Debug, Clone)]
pub struct NetworkStatusChangedEvent {
    pub status: NetworkStatus,
}

// ─── Plugin ────────────────────────────────────────────────

pub struct GuiLifecyclePlugin;

impl Plugin for GuiLifecyclePlugin {
    fn build(&self, app: &mut App) {
        host_exit::install_projection(app);
        app.init_state::<GuiLifecycleState>()
            .init_resource::<SetupPhaseResource>()
            .add_message::<RequestRedraw>()
            .add_systems(OnEnter(GuiLifecycleState::SetupHost), on_enter_setup_host)
            .add_systems(
                OnEnter(GuiLifecycleState::StartupPending),
                (remove_setup_shell, crate::ui::view::startup_pending::spawn).chain(),
            )
            .add_systems(
                OnExit(GuiLifecycleState::StartupPending),
                crate::ui::view::startup_pending::cleanup,
            )
            .add_systems(
                PostUpdate,
                crate::ui::view::startup_pending::trace_layout.after(bevy::ui::UiSystems::Layout),
            )
            .add_systems(
                OnEnter(GuiLifecycleState::BlockingErrorHost),
                on_enter_blocking_error_host,
            )
            .add_systems(
                OnEnter(GuiLifecycleState::Activated),
                (on_enter_activated, apply_pending_network_status_on_enter_activated).chain(),
            )
            .add_systems(OnEnter(GuiLifecycleState::ShuttingDown), on_enter_shutting_down)
            .add_observer(on_app_lifecycle_changed)
            .add_observer(on_blocking_startup_error_changed)
            .add_observer(on_network_status_changed);
    }
}

// ─── State Enter Observers ─────────────────────────────────

fn on_enter_setup_host(world: &mut World) {
    info!("GuiLifecycleState: entered SetupHost");

    // Load the setup snapshot from business truth
    if let Some(bootstrap) = world.get_resource::<BootstrapClientResource>().cloned() {
        let action = crate::ui::view::setup::actions::load_snapshot_action(bootstrap.0);
        let mut commands = world.commands();
        action(&mut commands);
    }

    normalize_setup_shell(world);
}

fn on_enter_activated(mut commands: Commands, setup_container: Query<Entity, With<SetupContainer>>) {
    info!("GuiLifecycleState: entered Activated");

    // ── 激活后订阅控制栏数据 ──
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        subscribe_control_bar_on_activation(&ivk).await
    }));

    for entity in &setup_container {
        commands.entity(entity).despawn();
    }
}

fn remove_setup_shell(mut commands: Commands, containers: Query<Entity, With<SetupContainer>>) {
    for container in &containers {
        commands.entity(container).despawn();
    }
}

async fn subscribe_control_bar_on_activation(
    ivk: &impl InvokeSenderTrait,
) -> anyhow::Result<bevy::ecs::world::CommandQueue> {
    info!("Subscribing control bar data...");
    if let Err(e) = ivk.subscribe_control_bar().await {
        tracing::error!(error = %e, "Failed to subscribe control bar");
    }
    Ok(bevy::ecs::world::CommandQueue::default())
}

fn normalize_setup_shell(world: &mut World) {
    let containers = world
        .query_filtered::<Entity, With<SetupContainer>>()
        .iter(world)
        .collect::<Vec<_>>();

    if containers.len() == 1 && setup_shell_is_complete(world, containers[0]) {
        return;
    }

    if !containers.is_empty() {
        warn!(
            count = containers.len(),
            "Setup shell structure invalid; rebuilding setup shell"
        );
    }
    for container in containers {
        if let Ok(entity) = world.get_entity_mut(container) {
            entity.despawn();
        }
    }

    spawn_setup_shell(world);
}

fn setup_shell_is_complete(world: &mut World, container: Entity) -> bool {
    let children = direct_children(world, container);
    if children.len() != 4 {
        return false;
    }

    let top = children[0];
    let frame = children[1];
    let bottom = children[2];
    let overlay = children[3];
    if world.get::<SafeAreaTopSpacer>(top).is_none()
        || world.get::<SetupSafeFrame>(frame).is_none()
        || world.get::<SafeAreaFrame>(frame).is_none()
        || world.get::<SafeAreaObservationGate>(frame).is_none()
        || world.get::<SafeAreaBottomSpacer>(bottom).is_none()
        || world.get::<SetupOverlayHost>(overlay).is_none()
    {
        return false;
    }

    let frame_children = direct_children(world, frame);
    frame_children.len() == 1 && world.get::<SetupContentHost>(frame_children[0]).is_some()
}

fn direct_children(world: &mut World, entity: Entity) -> Vec<Entity> {
    let mut children_state = world.query::<&Children>();
    children_state
        .query(world)
        .relationship_sources::<Children>(entity)
        .collect()
}

fn spawn_setup_shell(world: &mut World) {
    let insets = world.get_resource::<SafeAreaInsets>().copied().unwrap_or_default();
    let container = world
        .spawn((
            SetupContainer,
            Name::new("setup_fullscreen"),
            (
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    flex_direction: FlexDirection::Column,
                    overflow: Overflow::hidden(),
                    ..default()
                },
                ZIndex(50i32),
            ),
            Pickable::IGNORE,
        ))
        .id();

    world.spawn((
        ChildOf(container),
        safe_area_top_spacer(insets.structural_top),
        ui_widget::ThemeBackgroundColor(ui_widget::tokens::SYSTEM_BAR_SAFE_AREA_TOP_BG),
    ));
    let frame = world.spawn((ChildOf(container), setup_safe_frame(insets))).id();
    world.spawn((ChildOf(frame), setup_content_host()));
    world.spawn((
        ChildOf(container),
        safe_area_bottom_spacer(insets.structural_bottom),
        ui_widget::ThemeBackgroundColor(ui_widget::tokens::BG_SECONDARY),
    ));
    world.spawn((ChildOf(container), setup_overlay_host()));
}

fn on_enter_blocking_error_host() {
    info!("GuiLifecycleState: entered BlockingErrorHost");
}

fn on_enter_shutting_down(
    host_ui: Option<Res<HostExitUi>>,
    mut app_exit: MessageWriter<AppExit>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
) {
    info!("GuiLifecycleState: entered ShuttingDown");
    if host_ui.is_some_and(|ui| ui.active) {
        return;
    }
    for mut window in &mut windows {
        window.visible = false;
    }
    request_ui_redraw_burst_now(&mut burst, &mut redraw, "app_lifecycle_shutting_down");
    app_exit.write(AppExit::Success);
}

// The host control exists during startup as well. Only the active business
// surface joins this handshake; setup/errors/fixtures retain their AppExit path.
pub(crate) fn request_host_exit(exit: Option<&ExitControl>, state: Option<&State<GuiLifecycleState>>) -> bool {
    if let (Some(exit), Some(state)) = (exit, state) {
        if matches!(
            state.get(),
            GuiLifecycleState::Activated | GuiLifecycleState::ShuttingDown
        ) {
            exit.request();
            return true;
        }
    }
    false
}

// ─── AppLifecycleChanged Event ────────────────────────────

/// 后端推送的应用生命周期变更事件。
#[derive(Event, Debug, Clone)]
pub struct AppLifecycleChanged {
    pub lifecycle: AppLifecycle,
}

fn on_blocking_startup_error_changed(
    ev: On<BlockingStartupErrorChanged>,
    current: Res<State<GuiLifecycleState>>,
    mut commands: Commands,
    mut next_state: ResMut<NextState<GuiLifecycleState>>,
) {
    if shutdown_requested(current.get(), &next_state) {
        return;
    }
    commands.insert_resource(BlockingStartupErrorResource {
        error: ev.error.clone(),
    });
    next_state.set(GuiLifecycleState::BlockingErrorHost);
}

fn on_network_status_changed(
    ev: On<NetworkStatusChangedEvent>,
    current: Res<State<GuiLifecycleState>>,
    mut commands: Commands,
) {
    match current.get() {
        GuiLifecycleState::Activated => {
            commands.insert_resource(NetworkStatusResource {
                status: ev.status.clone(),
            });
        }
        GuiLifecycleState::StartupPending | GuiLifecycleState::BlockingErrorHost | GuiLifecycleState::SetupHost => {
            info!(
                ?ev.status,
                "Deferring NetworkStatusChanged until Activated"
            );
            commands.insert_resource(PendingNetworkStatusResource {
                status: ev.status.clone(),
            });
        }
        state => {
            warn!(
                ?ev.status,
                state = ?state,
                "Ignoring NetworkStatusChanged before Activated"
            );
        }
    }
}

fn apply_pending_network_status_on_enter_activated(
    mut commands: Commands,
    pending: Option<Res<PendingNetworkStatusResource>>,
) {
    if let Some(pending) = pending {
        commands.insert_resource(NetworkStatusResource {
            status: pending.status.clone(),
        });
        commands.remove_resource::<PendingNetworkStatusResource>();
    }
}

fn on_app_lifecycle_changed(
    ev: On<AppLifecycleChanged>,
    current: Res<State<GuiLifecycleState>>,
    mut next_state: ResMut<NextState<GuiLifecycleState>>,
    mut commands: Commands,
    mut activated_received: Local<bool>,
    exit: Option<Res<ExitControl>>,
    burst: Option<ResMut<UiRedrawBurst>>,
    redraw: Option<ResMut<Messages<RequestRedraw>>>,
) {
    if shutdown_requested(current.get(), &next_state) {
        return;
    }
    if ev.lifecycle == AppLifecycle::Activated && !*activated_received {
        trace_startup_milestone(StartupPhase::FrontendActivatedReceived, StartupOutcomeClass::Ok);
        *activated_received = true;
    }

    if matches!(ev.lifecycle, AppLifecycle::ShuttingDown) {
        if request_host_exit(exit.as_deref(), Some(&current)) {
            // The backend/CLI may publish the lifecycle event before the host
            // observes its request. Latch the same control before State enters.
            commands.queue(begin_host_exit_ui);
        }
        if let Some(mut burst) = burst {
            request_ui_redraw_burst(&mut burst, "app_lifecycle_shutting_down");
        }
        if let Some(mut redraw) = redraw {
            redraw.write(RequestRedraw);
        }
    }

    let target = match ev.lifecycle {
        AppLifecycle::SetupHost => GuiLifecycleState::SetupHost,
        AppLifecycle::Activated => GuiLifecycleState::Activated,
        AppLifecycle::ShuttingDown => GuiLifecycleState::ShuttingDown,
    };
    if **current == target {
        info!(?target, "Skipping GuiLifecycleState transition (already in target)");
        return;
    }
    info!(?target, "Transitioning GuiLifecycleState");
    next_state.set(target);
}

// Preserve exit intent even before Bevy applies the queued state transition.
// Startup work can still finish after the host has begun shutting down.
fn shutdown_requested(current: &GuiLifecycleState, next: &NextState<GuiLifecycleState>) -> bool {
    *current == GuiLifecycleState::ShuttingDown
        || matches!(
            next,
            NextState::Pending(GuiLifecycleState::ShuttingDown)
                | NextState::PendingIfDifferent(GuiLifecycleState::ShuttingDown)
        )
}

#[cfg(test)]
mod tests {
    use crate::host_exit::{Progress, Stage, drive_host_exit, force_eligible};

    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::invoke::Ivk;
    use lianyin_share::structs::lifecycle::{
        BlockingErrorOrigin, BlockingErrorStage, BlockingStartupErrorKind, StartupRecoveryAction,
    };
    use tokio::sync::mpsc;
    use tokio::time::{Duration, timeout};

    fn lifecycle_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.init_state::<GuiLifecycleState>();
        app
    }

    // T2: the real host watch crosses the lifecycle observer and Bevy state
    // boundary. A pure transition test cannot expose an early AppExit here.
    #[test]
    fn active_host_exit_keeps_window_alive_until_host_completion() {
        let mut app = lifecycle_test_app();
        app.insert_state(GuiLifecycleState::Activated);
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.add_plugins(crate::plugin::ui_redraw_burst::UiRedrawBurstPlugin)
            .init_resource::<HostExitUi>()
            .add_observer(on_app_lifecycle_changed)
            .add_systems(PreUpdate, drive_host_exit)
            .add_systems(OnEnter(GuiLifecycleState::ShuttingDown), on_enter_shutting_down);
        let exit = ExitControl::new(lianyin_share::frontend_wake::FrontendWakeHandle::default());
        app.insert_resource(exit.clone());
        let mut exits = app.world_mut().resource_mut::<Messages<AppExit>>().get_cursor();
        // The backend notification can arrive before its host sees the request.
        app.world_mut().trigger(AppLifecycleChanged {
            lifecycle: AppLifecycle::ShuttingDown,
        });
        app.update();
        app.update();
        assert!(matches!(exit.progress(), Progress::Waiting { .. }));
        assert_eq!(
            app.world().resource::<State<GuiLifecycleState>>().get(),
            &GuiLifecycleState::ShuttingDown
        );
        assert_eq!(exits.read(app.world().resource::<Messages<AppExit>>()).count(), 0);
        exit.complete();
        app.update();
        assert_eq!(exits.read(app.world().resource::<Messages<AppExit>>()).count(), 1);
        app.update();
        assert_eq!(exits.read(app.world().resource::<Messages<AppExit>>()).count(), 0);
    }

    #[test]
    fn force_quit_waits_for_local_stage_or_total_budget() {
        let now = std::time::Instant::now();
        assert!(!force_eligible(
            Stage::Requests,
            now - std::time::Duration::from_secs(31),
            now - std::time::Duration::from_secs(31)
        ));
        assert!(!force_eligible(
            Stage::Runtime,
            now - std::time::Duration::from_secs(31),
            now
        ));
        assert!(force_eligible(
            Stage::Runtime,
            now - std::time::Duration::from_secs(31),
            now - std::time::Duration::from_secs(31)
        ));
        assert!(force_eligible(
            Stage::Storage,
            now - std::time::Duration::from_secs(61),
            now
        ));
    }

    #[test]
    fn startup_feedback_keeps_business_gated_through_failure_and_retry() {
        #[derive(Resource, Default)]
        struct BusinessEntries(usize);
        let mut app = lifecycle_test_app();
        app.insert_resource(crate::i18n::build_i18n("zh-CN"));
        app.init_resource::<SafeAreaInsets>();
        app.init_resource::<UiRedrawBurst>();
        app.init_resource::<BusinessEntries>();
        app.add_plugins(GuiLifecyclePlugin);
        app.add_systems(
            OnEnter(GuiLifecycleState::Activated),
            |mut entries: ResMut<BusinessEntries>| entries.0 += 1,
        );
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::StartupPending);
        app.update();
        let roots = |world: &mut World| {
            world
                .query_filtered::<Entity, With<crate::ui::view::startup_pending::StartupPendingRoot>>()
                .iter(world)
                .count()
        };
        assert_eq!(roots(app.world_mut()), 1);
        assert_eq!(app.world().resource::<BusinessEntries>().0, 0);
        app.world_mut().trigger(NetworkStatusChangedEvent {
            status: NetworkStatus::Running { port: 12121 },
        });
        app.update();
        assert_eq!(
            app.world().resource::<BusinessEntries>().0,
            0,
            "network alone is not complete readiness"
        );
        app.world_mut().trigger(BlockingStartupErrorChanged {
            error: BlockingStartupError {
                origin: BlockingErrorOrigin::ProcessStartup,
                stage: BlockingErrorStage::StorageOpen,
                kind: BlockingStartupErrorKind::StorageOpenFailed,
                technical_message: "synthetic startup failure".into(),
                recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
            },
        });
        app.update();
        assert_eq!(
            app.world().resource::<State<GuiLifecycleState>>().get(),
            &GuiLifecycleState::BlockingErrorHost
        );
        assert_eq!(roots(app.world_mut()), 0);
        assert_eq!(app.world().resource::<BusinessEntries>().0, 0);
        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::StartupPending);
        app.update();
        assert_eq!(roots(app.world_mut()), 1);
        app.world_mut().trigger(AppLifecycleChanged {
            lifecycle: AppLifecycle::Activated,
        });
        app.update();
        app.update();
        assert_eq!(roots(app.world_mut()), 0);
        assert_eq!(app.world().resource::<BusinessEntries>().0, 1);
        app.world_mut().trigger(AppLifecycleChanged {
            lifecycle: AppLifecycle::Activated,
        });
        app.update();
        assert_eq!(app.world().resource::<BusinessEntries>().0, 1);
    }

    #[tokio::test]
    async fn activated_control_bar_bootstrap_uses_subscription_as_single_authority_ingress() {
        let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
        let sender = InvokeSender { ivk_tx };
        let task = tokio::spawn(async move { subscribe_control_bar_on_activation(&sender).await });

        match ivk_rx.recv().await.expect("control bar subscription invoke") {
            Ivk::SubscribeControlBar(reply) => reply.send(Ok(())).expect("subscription reply"),
            other => panic!(
                "expected SubscribeControlBar first, got {:?}",
                std::mem::discriminant(&other)
            ),
        }

        match timeout(Duration::from_millis(20), ivk_rx.recv()).await {
            Err(_) | Ok(None) => {}
            Ok(Some(unexpected)) => {
                task.abort();
                panic!(
                    "activation must not open a second authority ingress after subscription, got {:?}",
                    std::mem::discriminant(&unexpected)
                );
            }
        }

        assert!(task.await.expect("join activation bootstrap").is_ok());
    }

    #[test]
    fn shutting_down_emit_during_update_schedules_follow_up_exit_frame() {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::state::app::StatesPlugin,
            crate::plugin::ui_redraw_burst::UiRedrawBurstPlugin,
            GuiLifecyclePlugin,
        ))
        .add_systems(
            Update,
            (|mut commands: Commands| {
                commands.trigger(AppLifecycleChanged {
                    lifecycle: AppLifecycle::ShuttingDown,
                });
            })
            .run_if(run_once),
        );

        let mut exit_reader = app.world_mut().resource_mut::<Messages<AppExit>>().get_cursor();
        app.update();

        let first_update_exit_count = exit_reader.read(app.world().resource::<Messages<AppExit>>()).count();
        let burst = app.world().resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>();
        assert_eq!(first_update_exit_count, 0);
        assert!(burst.is_active());
        assert_eq!(burst.reason(), Some("app_lifecycle_shutting_down"));

        app.update();

        let second_update_exit_count = exit_reader.read(app.world().resource::<Messages<AppExit>>()).count();
        assert_eq!(second_update_exit_count, 1);
    }

    #[test]
    fn cli_release_gui_shutdown_survives_late_startup_events() {
        // A minimal App is needed for the real observers, NextState application
        // and AppExit system. No UI tree, window, device or backend is created.
        for late_failure in [false, true] {
            let mut app = lifecycle_test_app();
            app.add_plugins(crate::plugin::ui_redraw_burst::UiRedrawBurstPlugin)
                .add_observer(on_app_lifecycle_changed)
                .add_observer(on_blocking_startup_error_changed)
                .add_systems(OnEnter(GuiLifecycleState::ShuttingDown), on_enter_shutting_down);
            app.world_mut()
                .resource_mut::<NextState<GuiLifecycleState>>()
                .set(GuiLifecycleState::StartupPending);
            app.update();
            let mut exits = app.world_mut().resource_mut::<Messages<AppExit>>().get_cursor();
            let late_startup = |world: &mut World| {
                if late_failure {
                    world.trigger(BlockingStartupErrorChanged {
                        error: BlockingStartupError {
                            origin: BlockingErrorOrigin::ProcessStartup,
                            stage: BlockingErrorStage::StorageOpen,
                            kind: BlockingStartupErrorKind::StorageOpenFailed,
                            technical_message: "synthetic late startup failure".into(),
                            recovery_actions: vec![StartupRecoveryAction::Exit],
                        },
                    });
                } else {
                    world.trigger(AppLifecycleChanged {
                        lifecycle: AppLifecycle::Activated,
                    });
                }
            };

            app.world_mut().trigger(AppLifecycleChanged {
                lifecycle: AppLifecycle::ShuttingDown,
            });
            late_startup(app.world_mut());
            app.update();
            assert_eq!(
                exits.read(app.world().resource::<Messages<AppExit>>()).count(),
                1,
                "a late startup result must not replace the pending exit (failure={late_failure})"
            );
            assert_eq!(
                app.world().resource::<State<GuiLifecycleState>>().get(),
                &GuiLifecycleState::ShuttingDown
            );

            late_startup(app.world_mut());
            app.update();
            assert_eq!(
                app.world().resource::<State<GuiLifecycleState>>().get(),
                &GuiLifecycleState::ShuttingDown
            );
            assert_eq!(exits.read(app.world().resource::<Messages<AppExit>>()).count(), 0);
        }
    }

    #[test]
    fn blocking_startup_error_event_sets_resource_and_state() {
        let mut app = lifecycle_test_app();
        app.add_observer(on_blocking_startup_error_changed);

        let error = BlockingStartupError {
            origin: BlockingErrorOrigin::ProcessStartup,
            stage: BlockingErrorStage::StorageOpen,
            kind: BlockingStartupErrorKind::StorageOpenFailed,
            technical_message: "storage open failed".to_string(),
            recovery_actions: vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit],
        };
        app.world_mut()
            .trigger(BlockingStartupErrorChanged { error: error.clone() });
        app.update();

        let stored = app.world().resource::<BlockingStartupErrorResource>();
        assert_eq!(stored.error.kind, error.kind);

        let current = app.world().resource::<State<GuiLifecycleState>>();
        assert_eq!(current.get(), &GuiLifecycleState::BlockingErrorHost);
    }

    #[test]
    fn network_status_changed_only_updates_after_activation() {
        let mut app = lifecycle_test_app();
        app.add_observer(on_network_status_changed);

        let status = NetworkStatus::Running { port: 12121 };
        app.world_mut()
            .trigger(NetworkStatusChangedEvent { status: status.clone() });
        app.update();

        assert!(!app.world().contains_resource::<NetworkStatusResource>());

        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        app.update();

        app.world_mut()
            .trigger(NetworkStatusChangedEvent { status: status.clone() });
        app.update();

        let stored = app.world().resource::<NetworkStatusResource>();
        assert_eq!(stored.status, status);
    }

    #[test]
    fn network_status_changed_in_same_update_as_activation_is_applied() {
        #[derive(Resource, Default)]
        struct EmitSequenceTriggered(bool);

        fn trigger_activation_then_network_status(
            mut commands: Commands,
            mut triggered: ResMut<EmitSequenceTriggered>,
        ) {
            if triggered.0 {
                return;
            }
            triggered.0 = true;
            commands.trigger(AppLifecycleChanged {
                lifecycle: AppLifecycle::Activated,
            });
            commands.trigger(NetworkStatusChangedEvent {
                status: NetworkStatus::Running { port: 12121 },
            });
        }

        // Initial startup and a retry both receive lifecycle then network in
        // one Update, before the deferred GUI state transition is applied.
        for waiting_state in [GuiLifecycleState::StartupPending, GuiLifecycleState::BlockingErrorHost] {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
            app.insert_resource(crate::i18n::build_i18n("zh-CN"));
            app.init_resource::<SafeAreaInsets>();
            app.init_resource::<UiRedrawBurst>();
            app.add_plugins(GuiLifecyclePlugin);

            app.world_mut()
                .resource_mut::<NextState<GuiLifecycleState>>()
                .set(waiting_state.clone());
            app.update();
            assert_eq!(app.world().resource::<State<GuiLifecycleState>>().get(), &waiting_state);

            app.init_resource::<EmitSequenceTriggered>();
            app.add_systems(Update, trigger_activation_then_network_status);

            let status = NetworkStatus::Running { port: 12121 };
            app.update();

            assert_eq!(app.world().resource::<State<GuiLifecycleState>>().get(), &waiting_state);
            assert!(app.world().contains_resource::<PendingNetworkStatusResource>());
            assert!(!app.world().contains_resource::<NetworkStatusResource>());

            app.update();

            assert_eq!(
                app.world().resource::<State<GuiLifecycleState>>().get(),
                &GuiLifecycleState::Activated
            );
            let stored = app.world().resource::<NetworkStatusResource>();
            assert_eq!(stored.status, status);
            assert!(!app.world().contains_resource::<PendingNetworkStatusResource>());
        }
    }

    #[test]
    fn network_status_during_setup_is_deferred_until_activated() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.insert_resource(crate::i18n::build_i18n("zh-CN"));
        app.init_resource::<SafeAreaInsets>();
        app.init_resource::<UiRedrawBurst>();
        app.add_plugins(GuiLifecyclePlugin);

        app.world_mut().trigger(AppLifecycleChanged {
            lifecycle: AppLifecycle::Activated,
        });
        app.world_mut().trigger(NetworkStatusChangedEvent {
            status: NetworkStatus::Running { port: 12121 },
        });
        app.update();

        assert_eq!(
            app.world().resource::<State<GuiLifecycleState>>().get(),
            &GuiLifecycleState::Activated
        );
        assert_eq!(
            app.world().resource::<NetworkStatusResource>().status,
            NetworkStatus::Running { port: 12121 }
        );
        assert!(!app.world().contains_resource::<PendingNetworkStatusResource>());
    }

    #[test]
    fn entering_activated_removes_all_setup_containers() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins(GuiLifecyclePlugin);
        app.world_mut()
            .spawn((crate::ui::view::setup::SetupContainer, Name::new("setup_a")));
        app.world_mut()
            .spawn((crate::ui::view::setup::SetupContainer, Name::new("setup_b")));

        app.world_mut()
            .resource_mut::<NextState<GuiLifecycleState>>()
            .set(GuiLifecycleState::Activated);
        app.update();

        let mut containers = app
            .world_mut()
            .query_filtered::<Entity, With<crate::ui::view::setup::SetupContainer>>();
        assert_eq!(containers.iter(app.world()).count(), 0);
    }
}
