//! 系统托盘插件（桌面端）
//!
//! 功能：
//! - 系统托盘图标 + 右键菜单（显示窗口 / 退出）
//! - 拦截窗口关闭事件，根据 CloseBehavior 隐藏到托盘或退出
//! - 保留各桌面平台的系统默认最小化行为
//! - Windows 托盘左键双击 / 各平台菜单恢复窗口
//!
//! 启用条件：仅桌面端（`cfg(not(target_os = "android"))`）
//!
//! TODO: 托盘菜单添加播放控制（播放/暂停、上一曲、下一曲）
//!
//! 图标来源：`crates/frontend/embedded-assets/icons/tray-icon-32.rgba`
//! （由 `bun run ly icons` 从 SVG 预渲染）

#[cfg(target_os = "linux")]
use bevy::winit::EventLoopProxyWrapper;
use bevy::{
    app::AppExit,
    ecs::system::NonSendMarker,
    prelude::*,
    window::{ClosingWindow, PrimaryWindow, RequestRedraw, WindowCloseRequested},
    winit::WinitSettings,
};
use lianyin_share::structs::invoke::{GetPlayerStateInvoke, InvokeSenderTrait};
#[cfg(target_os = "linux")]
use lianyin_share::structs::settings::CloseBehavior;
use std::collections::HashMap;
use std::time::{Duration, Instant};
#[cfg(not(target_os = "linux"))]
use tray_icon::TrayIconBuilder;
use tray_icon::{
    Icon,
    menu::{Menu, MenuItem, PredefinedMenuItem},
};
#[cfg(target_os = "linux")]
use tray_icon::{TrayIconEvent, menu::MenuEvent};

use crate::frontend_store::FrontendStore;
use crate::plugin::{
    desktop_wake::{DesktopWakeBus, RestoreCalibrationQueue},
    ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst, request_ui_redraw_burst_now},
    window_power::{
        DesktopWindowPowerState, DesktopWindowPowerTiming, enter_tray_hidden_power_state,
        restore_visible_interactive_power_state,
    },
};
use crate::ui::player_state_cache::PlayerStateCache;
use crate::ui::ui_event::WarningEvent;
use crate::{ForegroundActivationReceiver, FrontendStartupOptions, ResourceClientCtx};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
mod non_linux;

pub struct TrayPlugin;

impl Plugin for TrayPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(target_os = "linux")]
        app.insert_non_send(linux::LinuxGtkMainThreadGuard::default())
            .init_resource::<linux::TrayAvailability>()
            .init_resource::<linux::LinuxTrayCloseFallbackState>()
            .init_resource::<linux::LinuxEventDispatchMode>()
            .init_resource::<linux::LinuxTrayExitRequest>()
            .init_resource::<linux::LinuxPendingAppExit>()
            .init_resource::<linux::LinuxQueueWarningState>()
            .init_resource::<linux::LinuxPumpWarningState>();

        app.add_systems(Startup, setup_tray_icon)
            .add_systems(Last, apply_native_window_activation);
        #[cfg(not(target_os = "linux"))]
        app.add_systems(Last, finalize_desktop_host_exit)
            .init_resource::<non_linux::TrayAvailability>()
            .init_resource::<non_linux::DesktopTrayCloseFallbackState>();
        #[cfg(not(target_os = "linux"))]
        app.add_systems(
            Update,
            (
                handle_window_close,
                drain_desktop_tray_event_queue,
                handle_foreground_activation_requests,
            ),
        );
        #[cfg(target_os = "linux")]
        app.add_systems(
            Update,
            (
                handle_window_close,
                handle_tray_events,
                handle_menu_events,
                handle_foreground_activation_requests,
            ),
        )
        .add_systems(PreUpdate, pump_linux_gtk_pending_events)
        .add_systems(Update, drain_linux_tray_event_queue)
        .add_systems(PostUpdate, begin_linux_tray_shutdown)
        .add_systems(Last, (finalize_linux_tray_teardown, request_app_exit).chain());
    }
}

/// A user activation is an action, not a change to the cached `Window::focused` value.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeWindowActivationRequest(pub(crate) Entity);

fn apply_native_window_activation(
    _main_thread: NonSendMarker,
    request: Option<Res<NativeWindowActivationRequest>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut commands: Commands,
) {
    let Some(request) = request else { return };
    // Consume once, including when the window disappeared or a later action hid it.
    commands.remove_resource::<NativeWindowActivationRequest>();
    if !windows.get(request.0).is_ok_and(|window| window.visible) {
        return;
    }
    bevy::winit::WINIT_WINDOWS.with_borrow(|windows| {
        let Some(window) = windows.get_window(request.0) else {
            return;
        };
        // Bevy's cached update can focus before showing. Issue the full ordered
        // native action here, independently of its Last-schedule ordering.
        window.set_visible(true);
        window.set_minimized(false);
        // winit 0.30 does not support focus_window on Wayland. This requests
        // activation on supported platforms; it does not prove OS focus was granted.
        window.focus_window();
    });
}

// ─── Non-Send Resource ──────────────────────────────────────────────────────
// TrayIcon 内部使用 Rc（macOS），不支持 Send/Sync，须作为 NonSend resource

#[cfg(not(target_os = "linux"))]
struct TrayState {
    // 保持 TrayIcon 存活（drop 会移除托盘图标）
    _tray_icon: tray_icon::TrayIcon,
}

#[cfg(not(target_os = "linux"))]
impl Drop for TrayState {
    fn drop(&mut self) {
        non_linux::uninstall_desktop_tray_event_handlers();
    }
}

// ─── Startup ────────────────────────────────────────────────────────────────

fn setup_tray_icon(world: &mut World) {
    #[cfg(target_os = "linux")]
    {
        let owned_menu_ids = linux::LinuxOwnedMenuIds {
            show_item_id: tray_icon::menu::MenuId::new("lianyin-tray-show"),
            quit_item_id: tray_icon::menu::MenuId::new("lianyin-tray-quit"),
        };
        let bootstrap = linux::RealGtkBootstrap;
        let tray_builder = linux::RealTrayBuilder;

        if let Err(error) = linux::ensure_linux_gtk_ready(&bootstrap) {
            let reason = error.to_string();
            world.insert_resource(linux::TrayAvailability::Disabled { reason: reason.clone() });
            error!(reason = %reason, "Failed to bootstrap Linux GTK tray runtime");
            reveal_window_if_start_hidden_without_tray(world, &reason);
            return;
        }

        let icon = create_default_icon();
        let show_item = MenuItem::with_id(&owned_menu_ids.show_item_id.0, "显示窗口", true, None);
        let quit_item = MenuItem::with_id(&owned_menu_ids.quit_item_id.0, "退出", true, None);
        let menu = Menu::new();
        let _ = menu.append(&show_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        if let Some(event_loop_proxy) = world.get_resource::<EventLoopProxyWrapper>() {
            let event_loop_proxy = std::ops::Deref::deref(event_loop_proxy).clone();
            let wake_proxy = linux::CallbackWakeProxy::new(move || {
                event_loop_proxy
                    .send_event(bevy::winit::WinitUserEvent::WakeUp)
                    .map_err(|err| err.to_string())
            });
            let runtime =
                linux::LinuxTrayRuntime::new(linux::LINUX_TRAY_QUEUE_CAPACITY, std::sync::Arc::new(wake_proxy));
            linux::install_linux_tray_event_handlers(runtime.clone(), owned_menu_ids.clone());
            world.insert_resource(runtime);
            world.insert_resource(linux::LinuxEventDispatchMode::HandlerQueue);
        } else {
            let reason = "missing Bevy EventLoopProxyWrapper".to_string();
            world.insert_resource(linux::TrayAvailability::Disabled { reason: reason.clone() });
            error!(reason = %reason, "Linux tray host probe failed");
            reveal_window_if_start_hidden_without_tray(world, &reason);
            return;
        }

        match linux::build_linux_tray_ui(&tray_builder, icon, menu, owned_menu_ids) {
            Ok(tray_ui_state) => {
                world.insert_resource(linux::TrayAvailability::Enabled);
                world.insert_non_send(tray_ui_state);
                info!("Tray icon created");
            }
            Err(error) => {
                linux::uninstall_linux_tray_event_handlers();
                let reason = error.to_string();
                world.insert_resource(linux::TrayAvailability::Disabled { reason: reason.clone() });
                error!(reason = %reason, "Failed to create Linux tray icon");
                reveal_window_if_start_hidden_without_tray(world, &reason);
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    let icon = create_default_icon();
    #[cfg(not(target_os = "linux"))]
    let show_item = MenuItem::new("显示窗口", true, None);
    #[cfg(not(target_os = "linux"))]
    let quit_item = MenuItem::new("退出", true, None);
    #[cfg(not(target_os = "linux"))]
    let show_id = show_item.id().clone();
    #[cfg(not(target_os = "linux"))]
    let quit_id = quit_item.id().clone();
    #[cfg(not(target_os = "linux"))]
    let menu = Menu::new();
    #[cfg(not(target_os = "linux"))]
    let _ = menu.append(&show_item);
    #[cfg(not(target_os = "linux"))]
    let _ = menu.append(&PredefinedMenuItem::separator());
    #[cfg(not(target_os = "linux"))]
    let _ = menu.append(&quit_item);

    #[cfg(not(target_os = "linux"))]
    let Some(event_loop_proxy) = world.get_resource::<bevy::winit::EventLoopProxyWrapper>() else {
        let reason = "missing Bevy EventLoopProxyWrapper".to_string();
        world.insert_resource(non_linux::TrayAvailability::Disabled { reason: reason.clone() });
        error!(reason = %reason, "Desktop tray wake bridge unavailable");
        reveal_window_if_start_hidden_without_tray(world, &reason);
        return;
    };
    #[cfg(not(target_os = "linux"))]
    let event_loop_proxy = std::ops::Deref::deref(event_loop_proxy).clone();
    #[cfg(not(target_os = "linux"))]
    let wake_proxy = non_linux::CallbackWakeProxy::new(move || {
        event_loop_proxy
            .send_event(bevy::winit::WinitUserEvent::WakeUp)
            .map_err(|error| error.to_string())
    });
    #[cfg(not(target_os = "linux"))]
    let runtime =
        non_linux::DesktopTrayRuntime::new(non_linux::DESKTOP_TRAY_QUEUE_CAPACITY, std::sync::Arc::new(wake_proxy));

    #[cfg(not(target_os = "linux"))]
    let builder = TrayIconBuilder::new()
        .with_tooltip("涟音")
        .with_icon(icon)
        .with_menu(Box::new(menu));
    // Windows reserves left double-click for activation; other platforms keep
    // their native menu behavior supported by the current tray backend.
    #[cfg(target_os = "windows")]
    let builder = builder.with_menu_on_left_click(false);
    #[cfg(not(target_os = "linux"))]
    match builder.build() {
        Ok(tray_icon) => {
            non_linux::install_desktop_tray_event_handlers(
                runtime.clone(),
                non_linux::DesktopOwnedMenuIds {
                    show_item_id: show_id.clone(),
                    quit_item_id: quit_id.clone(),
                },
            );
            world.insert_resource(runtime);
            world.insert_resource(non_linux::TrayAvailability::Enabled);
            world.insert_non_send(TrayState { _tray_icon: tray_icon });
            info!("Tray icon created");
        }
        Err(e) => {
            world.insert_resource(non_linux::TrayAvailability::Disabled { reason: e.to_string() });
            non_linux::uninstall_desktop_tray_event_handlers();
            error!(error = %e, "Failed to create tray icon");
            reveal_window_if_start_hidden_without_tray(world, &e.to_string());
        }
    }
}

fn reveal_window_if_start_hidden_without_tray(world: &mut World, reason: &str) {
    let Some(options) = world.get_resource::<FrontendStartupOptions>().copied() else {
        return;
    };
    let is_hidden_to_tray = world
        .get_resource::<DesktopWindowPowerState>()
        .is_some_and(|state| *state == DesktopWindowPowerState::HiddenToTray);
    if !(options.from_autostart && is_hidden_to_tray) {
        return;
    }
    let mut activation_target = None;
    world.resource_scope(|world, mut winit_settings: Mut<WinitSettings>| {
        world.resource_scope(|world, mut power_state: Mut<DesktopWindowPowerState>| {
            world.resource_scope(|world, mut timing: Mut<DesktopWindowPowerTiming>| {
                let mut q = world.query_filtered::<(Entity, &mut Window), With<PrimaryWindow>>();
                if let Ok((entity, mut window)) = q.single_mut(world) {
                    activation_target = Some(entity);
                    let _ = restore_visible_interactive_power_state(
                        &mut window,
                        &mut winit_settings,
                        &mut power_state,
                        &mut timing,
                        "tray_unavailable_reveal_start_hidden",
                    );
                }
            });
        });
    });
    if let Some(entity) = activation_target {
        world.insert_resource(NativeWindowActivationRequest(entity));
    }
    world.resource_scope(|_world, mut burst: Mut<UiRedrawBurst>| {
        request_ui_redraw_burst(&mut burst, "tray_unavailable_reveal_start_hidden");
    });
    warn!(reason, "Tray unavailable during hidden autostart; showing window");
}

// ─── Window Close / Tray Hide ───────────────────────────────────────────────

/// 替代 Bevy 默认 `close_when_requested` 系统。
/// Tray 模式隐藏窗口，Exit 模式走标准销毁流程。
#[cfg(not(target_os = "linux"))]
fn handle_window_close(
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Res<State<crate::lifecycle::GuiLifecycleState>>,
    mut commands: Commands,
    mut closed: MessageReader<WindowCloseRequested>,
    closing: Query<Entity, With<ClosingWindow>>,
    mut windows: Query<&mut Window>,
    store: Res<FrontendStore>,
    availability: Res<non_linux::TrayAvailability>,
    mut fallback: ResMut<non_linux::DesktopTrayCloseFallbackState>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    // 上一帧标记 ClosingWindow 的实体本帧销毁（复制 Bevy 默认行为）
    for entity in closing.iter() {
        commands.entity(entity).despawn();
    }

    for event in closed.read() {
        // A second close during active shutdown must not hide its only status
        // and force action according to the normal close-to-tray preference.
        if exit
            .as_deref()
            .is_some_and(|exit| !matches!(exit.progress(), crate::host_exit::Progress::Running))
            && crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state))
        {
            continue;
        }
        let settings = store.load_settings();
        match non_linux::resolve_desktop_close_action(settings.close_behavior, &availability, *fallback) {
            non_linux::DesktopCloseAction::HideWindow => {
                if let Ok(mut window) = windows.get_mut(event.window) {
                    enter_tray_hidden_power_state(
                        &mut window,
                        &mut winit_settings,
                        &mut power_state,
                        &mut timing,
                        "window_close_to_tray",
                    );
                    *fallback = non_linux::DesktopTrayCloseFallbackState::Normal;
                }
            }
            non_linux::DesktopCloseAction::WarnAndStayVisible => {
                commands.trigger(WarningEvent {
                    i18n_key: "tray-linux-disabled-close-warning".to_string(),
                    args: HashMap::new(),
                });
                *fallback = non_linux::DesktopTrayCloseFallbackState::WarnedExitOnNextClose;
                warn!("Tray unavailable; next close will exit");
            }
            non_linux::DesktopCloseAction::RequestExit => {
                if crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state)) {
                    continue;
                }
                request_ui_redraw_burst_now(&mut burst, &mut redraw, "window_close_exit");
                commands.entity(event.window).try_insert(ClosingWindow);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn handle_window_close(
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Res<State<crate::lifecycle::GuiLifecycleState>>,
    mut commands: Commands,
    mut closed: MessageReader<WindowCloseRequested>,
    closing: Query<Entity, With<ClosingWindow>>,
    mut windows: Query<&mut Window>,
    store: Res<FrontendStore>,
    availability: Res<linux::TrayAvailability>,
    mut fallback: ResMut<linux::LinuxTrayCloseFallbackState>,
    mut exit_request: ResMut<linux::LinuxTrayExitRequest>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    for entity in closing.iter() {
        commands.entity(entity).despawn();
    }

    for event in closed.read() {
        // A second close during active shutdown must not hide its only status
        // and force action according to the normal close-to-tray preference.
        if exit
            .as_deref()
            .is_some_and(|exit| !matches!(exit.progress(), crate::host_exit::Progress::Running))
            && crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state))
        {
            continue;
        }
        let settings = store.load_settings();
        let action = linux::resolve_linux_close_action(settings.close_behavior, &availability, *fallback);

        match action {
            linux::LinuxCloseAction::HideWindow => {
                if let Ok(mut window) = windows.get_mut(event.window) {
                    enter_tray_hidden_power_state(
                        &mut window,
                        &mut winit_settings,
                        &mut power_state,
                        &mut timing,
                        "window_close_to_tray",
                    );
                    *fallback = linux::LinuxTrayCloseFallbackState::Normal;
                }
            }
            linux::LinuxCloseAction::WarnAndStayVisible => {
                commands.trigger(WarningEvent {
                    i18n_key: linux::LINUX_TRAY_DISABLED_WARNING_KEY.to_string(),
                    args: HashMap::new(),
                });
                *fallback = linux::LinuxTrayCloseFallbackState::WarnedExitOnNextClose;
                warn!("Tray unavailable; next close will exit");
            }
            linux::LinuxCloseAction::RequestExit => {
                if crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state)) {
                    continue;
                }
                let source = if settings.close_behavior == CloseBehavior::Exit {
                    linux::LinuxExitSource::CloseBehavior
                } else {
                    linux::LinuxExitSource::DegradedClose
                };
                let _ = linux::request_linux_exit(&mut exit_request, source);
                request_ui_redraw_burst_now(&mut burst, &mut redraw, "linux_window_close_exit");
            }
        }
    }
}

// ─── Tray Events ────────────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
fn handle_tray_events(
    mut commands: Commands,
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    dispatch_mode: Res<linux::LinuxEventDispatchMode>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut cache: ResMut<PlayerStateCache>,
    ctx: Option<Res<ResourceClientCtx>>,
    queue: Option<Res<RestoreCalibrationQueue>>,
    wake_bus: Option<Res<DesktopWakeBus>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if !linux::linux_should_consume_default_receivers(*dispatch_mode) {
        return;
    }

    while let Ok(event) = TrayIconEvent::receiver().try_recv() {
        if let TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            show_window(
                &mut commands,
                &mut windows,
                &mut winit_settings,
                &mut power_state,
                &mut timing,
                &mut cache,
                ctx.as_deref(),
                queue.as_deref(),
                wake_bus.as_deref(),
                &mut burst,
                &mut redraw,
                "linux_tray_restore",
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn handle_menu_events(
    mut commands: Commands,
    tray_state: Option<NonSend<linux::LinuxTrayUiState>>,
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    dispatch_mode: Res<linux::LinuxEventDispatchMode>,
    mut exit_request: ResMut<linux::LinuxTrayExitRequest>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut cache: ResMut<PlayerStateCache>,
    ctx: Option<Res<ResourceClientCtx>>,
    queue: Option<Res<RestoreCalibrationQueue>>,
    wake_bus: Option<Res<DesktopWakeBus>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if !linux::linux_should_consume_default_receivers(*dispatch_mode) {
        return;
    }

    let Some(state) = tray_state else { return };

    while let Ok(event) = MenuEvent::receiver().try_recv() {
        if event.id == state.owned_menu_ids.show_item_id {
            show_window(
                &mut commands,
                &mut windows,
                &mut winit_settings,
                &mut power_state,
                &mut timing,
                &mut cache,
                ctx.as_deref(),
                queue.as_deref(),
                wake_bus.as_deref(),
                &mut burst,
                &mut redraw,
                "linux_tray_menu_show",
            );
        } else if event.id == state.owned_menu_ids.quit_item_id {
            let _ = linux::request_linux_exit(&mut exit_request, linux::LinuxExitSource::TrayMenu);
            request_ui_redraw_burst_now(&mut burst, &mut redraw, "linux_tray_menu_exit");
            info!("Quit from tray menu");
        }
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn show_window(
    commands: &mut Commands,
    windows: &mut Query<(Entity, &mut Window), With<PrimaryWindow>>,
    winit_settings: &mut WinitSettings,
    power_state: &mut DesktopWindowPowerState,
    timing: &mut DesktopWindowPowerTiming,
    cache: &mut PlayerStateCache,
    ctx: Option<&ResourceClientCtx>,
    queue: Option<&RestoreCalibrationQueue>,
    wake_bus: Option<&DesktopWakeBus>,
    burst: &mut UiRedrawBurst,
    redraw: &mut MessageWriter<RequestRedraw>,
    reason: &'static str,
) {
    if let Ok((entity, mut window)) = windows.single_mut() {
        commands.insert_resource(NativeWindowActivationRequest(entity));
        let hidden_duration =
            restore_visible_interactive_power_state(&mut window, winit_settings, power_state, timing, reason);
        let _ = maybe_request_restore_calibration(hidden_duration, cache, ctx, queue, wake_bus, reason);
        request_ui_redraw_burst_now(burst, redraw, reason);
        info!("Window restored from tray");
    }
}

const RESTORE_CALIBRATION_MIN_HIDDEN_DURATION: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
enum RestoreCalibrationRequestOutcome {
    Requested {
        generation: u64,
        zone_id: String,
        authority_revision: u64,
    },
    SkippedMissingDuration,
    SkippedHiddenDurationTooShort,
    SkippedMissingDependencies,
    SkippedMissingZone,
    SkippedUntrustedAuthority,
}

fn maybe_request_restore_calibration(
    hidden_duration: Option<Duration>,
    cache: &mut PlayerStateCache,
    ctx: Option<&ResourceClientCtx>,
    queue: Option<&RestoreCalibrationQueue>,
    wake_bus: Option<&DesktopWakeBus>,
    reason: &'static str,
) -> RestoreCalibrationRequestOutcome {
    let Some(hidden_duration) = hidden_duration else {
        return RestoreCalibrationRequestOutcome::SkippedMissingDuration;
    };
    let hidden_duration_ms = hidden_duration.as_millis() as u64;
    if hidden_duration <= RESTORE_CALIBRATION_MIN_HIDDEN_DURATION {
        tracing::debug!(
            recovery_stage = "restore_calibration",
            zone_id = "",
            hidden_duration_ms,
            request_result = "skipped_hidden_duration_too_short",
            reason,
            "restore calibration request skipped"
        );
        return RestoreCalibrationRequestOutcome::SkippedHiddenDurationTooShort;
    }

    let (Some(ctx), Some(queue), Some(wake_bus)) = (ctx, queue, wake_bus) else {
        tracing::warn!(
            recovery_stage = "restore_calibration",
            zone_id = "",
            hidden_duration_ms,
            request_result = "skipped_missing_dependencies",
            reason,
            "restore calibration request skipped"
        );
        return RestoreCalibrationRequestOutcome::SkippedMissingDependencies;
    };

    let Some(zone_id) = cache.effective_current_zone_id().map(str::to_string) else {
        tracing::warn!(
            recovery_stage = "restore_calibration",
            zone_id = "",
            hidden_duration_ms,
            request_result = "skipped_missing_zone",
            reason,
            "restore calibration request skipped"
        );
        return RestoreCalibrationRequestOutcome::SkippedMissingZone;
    };

    let authority_revision = cache
        .control_authority_snapshot
        .as_ref()
        .map(|snapshot| snapshot.control_authority_revision)
        .unwrap_or(0);
    if authority_revision == 0 {
        tracing::warn!(
            recovery_stage = "restore_calibration",
            zone_id = %zone_id,
            hidden_duration_ms,
            request_result = "skipped_untrusted_authority",
            reason,
            "restore calibration request skipped"
        );
        return RestoreCalibrationRequestOutcome::SkippedUntrustedAuthority;
    }
    let generation = cache.begin_current_zone_hydration_fallback();
    let baseline_realtime_version = cache.current_hydration_fallback_baseline_realtime_version(generation);
    let requested_at = Instant::now();
    let ivk = ctx.invoke_sender.clone();
    let rt = ctx.rt.clone();
    let queue = queue.clone();
    let wake_handle = wake_bus.handle();
    let requested_zone_id = zone_id.clone();

    tracing::info!(
        recovery_stage = "restore_calibration",
        zone_id = %zone_id,
        hidden_duration_ms,
        request_result = "started",
        generation,
        authority_revision,
        baseline_realtime_version = ?baseline_realtime_version,
        reason,
        "restore calibration request started"
    );

    rt.spawn(async move {
        let received = ivk
            .get_player_state(GetPlayerStateInvoke {
                zone_id: requested_zone_id.clone(),
            })
            .await;
        let received_at = Instant::now();
        match received {
            Ok(state) => {
                tracing::info!(
                    recovery_stage = "restore_calibration",
                    zone_id = %requested_zone_id,
                    hidden_duration_ms,
                    request_result = "ok",
                    generation,
                    authority_revision,
                    requested_elapsed_ms = received_at.duration_since(requested_at).as_millis() as u64,
                    "restore calibration request resolved"
                );
                queue.push_restore_calibration_resolved(crate::plugin::desktop_wake::RestoreCalibrationResolved {
                    generation,
                    started_zone_id: requested_zone_id,
                    started_authority_revision: authority_revision,
                    baseline_realtime_version,
                    hidden_duration,
                    requested_at,
                    state,
                    received_at,
                });
                wake_handle.request_wake(crate::plugin::desktop_wake::DesktopWakeSource::RestoreCalibration);
            }
            Err(error) => {
                tracing::warn!(
                    recovery_stage = "restore_calibration",
                    zone_id = %requested_zone_id,
                    hidden_duration_ms,
                    request_result = "error",
                    generation,
                    authority_revision,
                    error = %error,
                    requested_elapsed_ms = received_at.duration_since(requested_at).as_millis() as u64,
                    "restore calibration request failed"
                );
            }
        }
    });

    RestoreCalibrationRequestOutcome::Requested {
        generation,
        zone_id,
        authority_revision,
    }
}

fn handle_foreground_activation_requests(
    mut commands: Commands,
    receiver: Option<Res<ForegroundActivationReceiver>>,
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut cache: ResMut<PlayerStateCache>,
    ctx: Option<Res<ResourceClientCtx>>,
    queue: Option<Res<RestoreCalibrationQueue>>,
    wake_bus: Option<Res<DesktopWakeBus>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let Some(receiver) = receiver else { return };
    let mut should_show = false;
    while receiver.0.try_recv().is_ok() {
        should_show = true;
    }
    if should_show {
        show_window(
            &mut commands,
            &mut windows,
            &mut winit_settings,
            &mut power_state,
            &mut timing,
            &mut cache,
            ctx.as_deref(),
            queue.as_deref(),
            wake_bus.as_deref(),
            &mut burst,
            &mut redraw,
            "foreground_activation",
        );
    }
}

#[cfg(target_os = "linux")]
fn begin_linux_tray_shutdown(
    mut exit_request: ResMut<linux::LinuxTrayExitRequest>,
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Res<State<crate::lifecycle::GuiLifecycleState>>,
    mut pending_exit: ResMut<linux::LinuxPendingAppExit>,
    runtime: Option<Res<linux::LinuxTrayRuntime>>,
) {
    let linux::LinuxTrayExitRequest::Requested { source } = *exit_request else {
        return;
    };
    if pending_exit.0.is_some() {
        return;
    }

    if crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state)) {
        *exit_request = linux::LinuxTrayExitRequest::None;
        return;
    }
    pending_exit.0 = Some(source);
    if let Some(runtime) = runtime {
        runtime.begin_shutdown();
    }
}

#[cfg(target_os = "linux")]
fn finalize_linux_tray_teardown(world: &mut World) {
    let Some(pending_exit) = world.get_resource::<linux::LinuxPendingAppExit>() else {
        return;
    };
    let host_finished = world
        .get_resource::<crate::host_exit::ExitControl>()
        .is_some_and(|exit| {
            matches!(
                exit.progress(),
                crate::host_exit::Progress::Complete | crate::host_exit::Progress::ForceRequested
            )
        });
    if pending_exit.0.is_none() && !host_finished {
        return;
    }

    linux::uninstall_linux_tray_event_handlers();
    let _ = world.remove_non_send::<linux::LinuxTrayUiState>();
}

#[cfg(target_os = "linux")]
fn request_app_exit(
    mut commands: Commands,
    mut app_exit: MessageWriter<AppExit>,
    mut pending_exit: ResMut<linux::LinuxPendingAppExit>,
    windows: Query<Entity, With<PrimaryWindow>>,
) {
    let Some(source) = pending_exit.0 else {
        return;
    };

    match source {
        linux::LinuxExitSource::TrayMenu => {
            app_exit.write(AppExit::Success);
            pending_exit.0 = None;
        }
        linux::LinuxExitSource::CloseBehavior | linux::LinuxExitSource::DegradedClose => {
            if let Ok(entity) = windows.single() {
                commands.entity(entity).try_insert(ClosingWindow);
                pending_exit.0 = None;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn drain_desktop_tray_event_queue(
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Res<State<crate::lifecycle::GuiLifecycleState>>,
    mut commands: Commands,
    runtime: Option<Res<non_linux::DesktopTrayRuntime>>,
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut cache: ResMut<PlayerStateCache>,
    ctx: Option<Res<ResourceClientCtx>>,
    queue: Option<Res<RestoreCalibrationQueue>>,
    wake_bus: Option<Res<DesktopWakeBus>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut app_exit: MessageWriter<AppExit>,
) {
    let Some(runtime) = runtime else {
        return;
    };

    for action in runtime.drain_actions() {
        match action {
            non_linux::DesktopDrainAction::ShowWindow => show_window(
                &mut commands,
                &mut windows,
                &mut winit_settings,
                &mut power_state,
                &mut timing,
                &mut cache,
                ctx.as_deref(),
                queue.as_deref(),
                wake_bus.as_deref(),
                &mut burst,
                &mut redraw,
                "desktop_tray_restore",
            ),
            non_linux::DesktopDrainAction::Quit => {
                if crate::lifecycle::request_host_exit(exit.as_deref(), Some(&state)) {
                    break;
                }
                request_ui_redraw_burst_now(&mut burst, &mut redraw, "desktop_tray_exit");
                non_linux::uninstall_desktop_tray_event_handlers();
                app_exit.write(AppExit::Success);
                info!("Quit from tray menu");
                break;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn drain_linux_tray_event_queue(
    mut commands: Commands,
    runtime: Option<Res<linux::LinuxTrayRuntime>>,
    tray_state: Option<NonSend<linux::LinuxTrayUiState>>,
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    mut exit_request: ResMut<linux::LinuxTrayExitRequest>,
    mut queue_warning_state: ResMut<linux::LinuxQueueWarningState>,
    mut winit_settings: ResMut<WinitSettings>,
    mut power_state: ResMut<DesktopWindowPowerState>,
    mut timing: ResMut<DesktopWindowPowerTiming>,
    mut cache: ResMut<PlayerStateCache>,
    ctx: Option<Res<ResourceClientCtx>>,
    queue: Option<Res<RestoreCalibrationQueue>>,
    wake_bus: Option<Res<DesktopWakeBus>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let (Some(runtime), Some(tray_state)) = (runtime, tray_state) else {
        return;
    };

    for action in runtime.drain_actions(&tray_state.owned_menu_ids) {
        match action {
            linux::LinuxDrainAction::ShowWindow => show_window(
                &mut commands,
                &mut windows,
                &mut winit_settings,
                &mut power_state,
                &mut timing,
                &mut cache,
                ctx.as_deref(),
                queue.as_deref(),
                wake_bus.as_deref(),
                &mut burst,
                &mut redraw,
                "linux_tray_restore",
            ),
            linux::LinuxDrainAction::Quit => {
                let _ = linux::request_linux_exit(&mut exit_request, linux::LinuxExitSource::TrayMenu);
                request_ui_redraw_burst_now(&mut burst, &mut redraw, "linux_tray_exit");
            }
        }
    }

    if let Some(warning) = queue_warning_state.observe(&runtime.diagnostics_snapshot()) {
        warn!(
            merged_restore_count = warning.merged_restore_count,
            dropped_low_priority_count = warning.dropped_low_priority_count,
            burst_count = warning.burst_count,
            "Linux tray queue pressure detected"
        );
    }
}

#[cfg(target_os = "linux")]
fn pump_linux_gtk_pending_events(
    _gtk_main_thread: NonSend<linux::LinuxGtkMainThreadGuard>,
    availability: Res<linux::TrayAvailability>,
    mut pump_warning_state: ResMut<linux::LinuxPumpWarningState>,
) {
    if matches!(*availability, linux::TrayAvailability::Disabled { .. }) {
        return;
    }

    let pump_result = linux::pump_gtk_pending_events(&linux::RealGtkBootstrap, linux::LINUX_GTK_PUMP_BUDGET);

    if let Some(warning) = pump_warning_state.observe(pump_result, linux::LINUX_GTK_PUMP_BUDGET) {
        warn!(
            budget = warning.budget,
            hit_count = warning.hit_count,
            burst_count = warning.burst_count,
            "Linux tray GTK pump hit iteration budget"
        );
    }
}

/// 从编译期嵌入的 RGBA 数据创建托盘图标。
/// 图标由 `bun run ly icons` 预渲染为 32×32 RGBA。
fn create_default_icon() -> Icon {
    const TRAY_ICON_RGBA: &[u8] = include_bytes!("../../embedded-assets/icons/tray-icon-32.rgba");
    const TRAY_ICON_SIZE: u32 = 32;
    Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .expect("Failed to create tray icon from embedded RGBA")
}

#[cfg(test)]
mod restore_calibration_tests {
    use std::time::Duration;

    use lianyin_share::structs::{
        invoke::Ivk,
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };
    use tokio::{runtime::Runtime, sync::mpsc::channel, time::timeout};

    use super::*;
    use crate::invoke_sender::InvokeSender;
    use crate::plugin::desktop_wake::{DesktopWakeBus, RestoreCalibrationQueue};
    use crate::ui::player_state_cache::PlayerStateCache;

    fn cache_with_authority_zone(zone_id: &str) -> PlayerStateCache {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            summaries: Vec::new(),
        });
        cache
    }

    #[test]
    fn restore_calibration_does_not_request_for_short_hidden_duration() {
        let runtime = Runtime::new().expect("tokio runtime");
        let (ivk_tx, mut ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        };
        let queue = RestoreCalibrationQueue::default();
        let bus = DesktopWakeBus::new(Default::default());
        let mut cache = cache_with_authority_zone("zone-a");

        let outcome = maybe_request_restore_calibration(
            Some(Duration::from_secs(3)),
            &mut cache,
            Some(&ctx),
            Some(&queue),
            Some(&bus),
            "test_restore",
        );

        assert_eq!(outcome, RestoreCalibrationRequestOutcome::SkippedHiddenDurationTooShort);
        assert!(
            runtime
                .block_on(async { timeout(Duration::from_millis(50), ivk_rx.recv()).await })
                .is_err()
        );
    }

    #[test]
    fn restore_calibration_requests_direct_player_state_for_long_hidden_duration() {
        let runtime = Runtime::new().expect("tokio runtime");
        let (ivk_tx, mut ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        };
        let queue = RestoreCalibrationQueue::default();
        let bus = DesktopWakeBus::new(Default::default());
        let mut cache = cache_with_authority_zone("zone-a");

        let outcome = maybe_request_restore_calibration(
            Some(Duration::from_millis(3001)),
            &mut cache,
            Some(&ctx),
            Some(&queue),
            Some(&bus),
            "test_restore",
        );

        assert!(matches!(outcome, RestoreCalibrationRequestOutcome::Requested { .. }));
        let invoke = runtime
            .block_on(async { timeout(Duration::from_millis(100), ivk_rx.recv()).await })
            .expect("invoke should arrive before timeout")
            .expect("invoke channel should remain open");
        let Ivk::GetPlayerState(reply_tx, params) = invoke else {
            panic!("expected GetPlayerState invoke");
        };
        assert_eq!(params.zone_id, "zone-a");
        let _ = reply_tx.send(Ok(Default::default()));
    }

    #[test]
    fn restore_calibration_does_not_request_without_trusted_authority_revision() {
        let runtime = Runtime::new().expect("tokio runtime");
        let (ivk_tx, mut ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        };
        let queue = RestoreCalibrationQueue::default();
        let bus = DesktopWakeBus::new(Default::default());
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 0,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });

        let outcome = maybe_request_restore_calibration(
            Some(Duration::from_millis(3001)),
            &mut cache,
            Some(&ctx),
            Some(&queue),
            Some(&bus),
            "test_restore",
        );

        assert_eq!(outcome, RestoreCalibrationRequestOutcome::SkippedUntrustedAuthority);
        assert!(
            runtime
                .block_on(async { timeout(Duration::from_millis(50), ivk_rx.recv()).await })
                .is_err()
        );
    }
}

#[cfg(test)]
mod native_activation_tests {
    use super::*;
    use crate::plugin::window_power::tray_hidden_winit_settings;

    fn activation_app() -> (App, Entity) {
        let mut app = App::new();
        app.insert_resource(tray_hidden_winit_settings())
            .insert_resource(DesktopWindowPowerState::HiddenToTray)
            .init_resource::<DesktopWindowPowerTiming>()
            .init_resource::<PlayerStateCache>()
            .init_resource::<UiRedrawBurst>()
            .add_message::<RequestRedraw>();
        let mut window = Window {
            visible: false,
            ..default()
        };
        window.set_minimized(true);
        let entity = app.world_mut().spawn((PrimaryWindow, window)).id();
        (app, entity)
    }

    #[test]
    fn tray_activation_repeated_foreground_requests_enqueue_native_request() {
        let (mut app, entity) = activation_app();
        let (sender, receiver) = crossbeam_channel::unbounded();
        app.insert_resource(ForegroundActivationReceiver(receiver))
            .add_systems(Update, handle_foreground_activation_requests);

        // The second request has unchanged ECS visibility/focus. It must still
        // dispatch the user action; these checks do not assert native OS focus.
        for _ in 0..2 {
            sender.send(()).unwrap();
            app.update();
            assert_eq!(
                app.world_mut().remove_resource::<NativeWindowActivationRequest>(),
                Some(NativeWindowActivationRequest(entity))
            );
            let mut window = app.world_mut().get_mut::<Window>(entity).unwrap();
            assert!(window.visible);
            assert_eq!(window.internal.take_minimize_request(), Some(false));
            assert_eq!(window.window_level, bevy::window::WindowLevel::Normal);
            assert_eq!(
                *app.world().resource::<DesktopWindowPowerState>(),
                DesktopWindowPowerState::VisibleInteractive
            );
            assert!(app.world().resource::<UiRedrawBurst>().is_active());
        }
    }

    #[test]
    fn tray_activation_unavailable_autostart_uses_same_native_request() {
        let (mut app, entity) = activation_app();
        app.insert_resource(FrontendStartupOptions {
            from_autostart: true,
            start_hidden: true,
            ..default()
        });
        reveal_window_if_start_hidden_without_tray(app.world_mut(), "test unavailable tray");
        assert_eq!(
            app.world().resource::<NativeWindowActivationRequest>(),
            &NativeWindowActivationRequest(entity)
        );
        assert!(app.world().get::<Window>(entity).unwrap().visible);
    }

    #[test]
    fn tray_activation_missing_native_window_consumes_request_without_retry() {
        let (mut app, entity) = activation_app();
        app.world_mut().get_mut::<Window>(entity).unwrap().visible = true;
        app.insert_resource(NativeWindowActivationRequest(entity))
            .add_systems(Last, apply_native_window_activation);
        // No WinitPlugin or event loop is installed; there is no native window.
        app.update();
        assert!(!app.world().contains_resource::<NativeWindowActivationRequest>());
        app.update();
        assert!(!app.world().contains_resource::<NativeWindowActivationRequest>());
    }
}

#[cfg(not(target_os = "linux"))]
fn finalize_desktop_host_exit(exit: Option<Res<crate::host_exit::ExitControl>>) {
    if exit.is_some_and(|exit| {
        matches!(
            exit.progress(),
            crate::host_exit::Progress::Complete | crate::host_exit::Progress::ForceRequested
        )
    }) {
        non_linux::uninstall_desktop_tray_event_handlers();
    }
}
