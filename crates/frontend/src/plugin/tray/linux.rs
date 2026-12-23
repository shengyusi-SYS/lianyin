use anyhow::{Context, Result};
use bevy::prelude::Resource;
use lianyin_share::structs::settings::CloseBehavior;
use std::rc::Rc;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId},
};

pub const LINUX_TRAY_DISABLED_WARNING_KEY: &str = "tray-linux-disabled-close-warning";
pub const LINUX_TRAY_QUEUE_CAPACITY: usize = 32;
pub const LINUX_GTK_PUMP_BUDGET: usize = 16;
pub const LINUX_DIAGNOSTIC_BURST_LIMIT: usize = 2;

#[derive(Resource, Debug, Clone, PartialEq, Eq, Default)]
pub enum TrayAvailability {
    #[default]
    Enabled,
    Disabled {
        reason: String,
    },
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinuxTrayCloseFallbackState {
    #[default]
    Normal,
    WarnedExitOnNextClose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxCloseAction {
    HideWindow,
    WarnAndStayVisible,
    RequestExit,
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinuxEventDispatchMode {
    #[default]
    DefaultReceivers,
    HandlerQueue,
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinuxTrayExitRequest {
    #[default]
    None,
    Requested {
        source: LinuxExitSource,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxExitSource {
    CloseBehavior,
    TrayMenu,
    DegradedClose,
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinuxPendingAppExit(pub Option<LinuxExitSource>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxQueuedAction {
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxQueuedEvent {
    pub id: MenuId,
    pub action: LinuxQueuedAction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxQueueDiagnostics {
    pub merged_restore_count: usize,
    pub dropped_low_priority_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxEnqueueResult {
    Enqueued,
    IgnoredShutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxDrainAction {
    ShowWindow,
    Quit,
}

pub trait LinuxWakeProxy: Send + Sync {
    fn wake(&self) -> Result<(), String>;
}

#[allow(dead_code)]
#[derive(Default)]
pub struct NoopWakeProxy;

impl LinuxWakeProxy for NoopWakeProxy {
    fn wake(&self) -> Result<(), String> {
        Ok(())
    }
}

pub struct CallbackWakeProxy {
    callback: Box<dyn Fn() -> Result<(), String> + Send + Sync>,
}

impl CallbackWakeProxy {
    pub fn new<F>(callback: F) -> Self
    where
        F: Fn() -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            callback: Box::new(callback),
        }
    }
}

impl LinuxWakeProxy for CallbackWakeProxy {
    fn wake(&self) -> Result<(), String> {
        (self.callback)()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxOwnedMenuIds {
    pub show_item_id: MenuId,
    pub quit_item_id: MenuId,
}

pub struct LinuxTrayUiState {
    pub _tray_icon: TrayIcon,
    pub owned_menu_ids: LinuxOwnedMenuIds,
}

#[derive(Default)]
pub struct LinuxGtkMainThreadGuard {
    _not_send: Rc<()>,
}

pub trait GtkBootstrap: Send + Sync {
    fn ensure_initialized(&self) -> Result<()>;
    fn pending_iteration(&self) -> bool;
}

pub struct RealGtkBootstrap;

impl GtkBootstrap for RealGtkBootstrap {
    fn ensure_initialized(&self) -> Result<()> {
        if gtk::is_initialized_main_thread() {
            return Ok(());
        }

        gtk::init().context("failed to initialize gtk")?;
        anyhow::ensure!(
            gtk::is_initialized_main_thread(),
            "gtk initialized without acquiring the main thread"
        );
        Ok(())
    }

    fn pending_iteration(&self) -> bool {
        if !gtk::is_initialized() {
            return false;
        }
        if !gtk::events_pending() {
            return false;
        }

        gtk::main_iteration_do(false);
        true
    }
}

pub trait TrayBuilderAdapter: Send + Sync {
    fn build(&self, icon: Icon, menu: Menu) -> Result<TrayIcon>;
}

pub struct RealTrayBuilder;

impl TrayBuilderAdapter for RealTrayBuilder {
    fn build(&self, icon: Icon, menu: Menu) -> Result<TrayIcon> {
        TrayIconBuilder::new()
            .with_tooltip("涟音")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .build()
            .context("failed to build tray icon")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinuxGtkPumpResult {
    pub processed_iterations: usize,
    pub budget_hit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxQueueWarning {
    pub merged_restore_count: usize,
    pub dropped_low_priority_count: usize,
    pub burst_count: usize,
}

#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxQueueWarningState {
    last_seen_merged_restore_count: usize,
    last_seen_dropped_low_priority_count: usize,
    pending_merged_restore_count: usize,
    pending_dropped_low_priority_count: usize,
    pending_burst_count: usize,
    has_emitted: bool,
}

impl LinuxQueueWarningState {
    pub fn observe(&mut self, diagnostics: &LinuxQueueDiagnostics) -> Option<LinuxQueueWarning> {
        let merged_delta = diagnostics
            .merged_restore_count
            .saturating_sub(self.last_seen_merged_restore_count);
        let dropped_delta = diagnostics
            .dropped_low_priority_count
            .saturating_sub(self.last_seen_dropped_low_priority_count);

        self.last_seen_merged_restore_count = diagnostics.merged_restore_count;
        self.last_seen_dropped_low_priority_count = diagnostics.dropped_low_priority_count;

        if merged_delta == 0 && dropped_delta == 0 {
            return None;
        }

        self.pending_merged_restore_count += merged_delta;
        self.pending_dropped_low_priority_count += dropped_delta;
        self.pending_burst_count += 1;

        let should_emit = !self.has_emitted || self.pending_burst_count >= LINUX_DIAGNOSTIC_BURST_LIMIT;
        if !should_emit {
            return None;
        }

        self.has_emitted = true;
        let warning = LinuxQueueWarning {
            merged_restore_count: self.pending_merged_restore_count,
            dropped_low_priority_count: self.pending_dropped_low_priority_count,
            burst_count: self.pending_burst_count,
        };
        self.pending_merged_restore_count = 0;
        self.pending_dropped_low_priority_count = 0;
        self.pending_burst_count = 0;
        Some(warning)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinuxPumpBudgetWarning {
    pub budget: usize,
    pub hit_count: usize,
    pub burst_count: usize,
}

#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxPumpWarningState {
    pending_hit_count: usize,
    pending_burst_count: usize,
    has_emitted: bool,
}

impl LinuxPumpWarningState {
    pub fn observe(&mut self, pump_result: LinuxGtkPumpResult, budget: usize) -> Option<LinuxPumpBudgetWarning> {
        if !pump_result.budget_hit {
            return None;
        }

        self.pending_hit_count += 1;
        self.pending_burst_count += 1;

        let should_emit = !self.has_emitted || self.pending_burst_count >= LINUX_DIAGNOSTIC_BURST_LIMIT;
        if !should_emit {
            return None;
        }

        self.has_emitted = true;
        let warning = LinuxPumpBudgetWarning {
            budget,
            hit_count: self.pending_hit_count,
            burst_count: self.pending_burst_count,
        };
        self.pending_hit_count = 0;
        self.pending_burst_count = 0;
        Some(warning)
    }
}

pub fn pump_gtk_pending_events<B: GtkBootstrap>(bootstrap: &B, budget: usize) -> LinuxGtkPumpResult {
    let mut processed_iterations = 0;
    while processed_iterations < budget && bootstrap.pending_iteration() {
        processed_iterations += 1;
    }

    LinuxGtkPumpResult {
        processed_iterations,
        budget_hit: processed_iterations == budget,
    }
}

pub fn ensure_linux_gtk_ready<B: GtkBootstrap>(bootstrap: &B) -> Result<()> {
    bootstrap.ensure_initialized()
}

pub fn build_linux_tray_ui<T: TrayBuilderAdapter>(
    tray_builder: &T,
    icon: Icon,
    menu: Menu,
    owned_menu_ids: LinuxOwnedMenuIds,
) -> Result<LinuxTrayUiState> {
    let tray_icon = tray_builder.build(icon, menu)?;
    Ok(LinuxTrayUiState {
        _tray_icon: tray_icon,
        owned_menu_ids,
    })
}

#[derive(Debug, Default)]
struct LinuxPendingEventQueue {
    capacity: usize,
    events: VecDeque<LinuxQueuedEvent>,
    diagnostics: LinuxQueueDiagnostics,
}

impl LinuxPendingEventQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            events: VecDeque::new(),
            diagnostics: LinuxQueueDiagnostics::default(),
        }
    }

    fn enqueue(&mut self, event: LinuxQueuedEvent) {
        match event.action {
            LinuxQueuedAction::ShowWindow => {
                let had_quit = self
                    .events
                    .iter()
                    .any(|existing| matches!(existing.action, LinuxQueuedAction::Quit));
                if had_quit {
                    self.diagnostics.dropped_low_priority_count += 1;
                    return;
                }

                let before = self.events.len();
                self.events
                    .retain(|existing| !matches!(existing.action, LinuxQueuedAction::ShowWindow));
                self.diagnostics.merged_restore_count += before.saturating_sub(self.events.len());

                if self.events.len() >= self.capacity {
                    self.diagnostics.dropped_low_priority_count += 1;
                    let _ = self.events.pop_front();
                }
                self.events.push_back(event);
            }
            LinuxQueuedAction::Quit => {
                let before = self.events.len();
                self.events
                    .retain(|existing| !matches!(existing.action, LinuxQueuedAction::ShowWindow));
                self.diagnostics.dropped_low_priority_count += before.saturating_sub(self.events.len());

                if !self
                    .events
                    .iter()
                    .any(|existing| matches!(existing.action, LinuxQueuedAction::Quit))
                {
                    if self.events.len() >= self.capacity {
                        let _ = self.events.pop_front();
                    }
                    self.events.push_back(event);
                }
            }
        }
    }

    fn drain(&mut self, owned_ids: &LinuxOwnedMenuIds) -> Vec<LinuxDrainAction> {
        let mut drained = Vec::new();

        while let Some(event) = self.events.pop_front() {
            match event.action {
                LinuxQueuedAction::ShowWindow if event.id == owned_ids.show_item_id => {
                    drained.push(LinuxDrainAction::ShowWindow);
                }
                LinuxQueuedAction::Quit if event.id == owned_ids.quit_item_id => {
                    drained.push(LinuxDrainAction::Quit);
                    self.events.clear();
                    break;
                }
                _ => {}
            }
        }

        drained
    }
}

#[derive(Resource, Clone)]
pub struct LinuxTrayRuntime {
    queue: Arc<Mutex<LinuxPendingEventQueue>>,
    shutdown_flag: Arc<AtomicBool>,
    wake_proxy: Arc<dyn LinuxWakeProxy>,
}

impl LinuxTrayRuntime {
    pub fn new(capacity: usize, wake_proxy: Arc<dyn LinuxWakeProxy>) -> Self {
        Self {
            queue: Arc::new(Mutex::new(LinuxPendingEventQueue::new(capacity))),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            wake_proxy,
        }
    }

    pub fn enqueue_menu_event(&self, id: MenuId, action: LinuxQueuedAction) -> LinuxEnqueueResult {
        if self.shutdown_flag.load(Ordering::SeqCst) {
            return LinuxEnqueueResult::IgnoredShutdown;
        }

        if let Ok(mut queue) = self.queue.lock() {
            queue.enqueue(LinuxQueuedEvent { id, action });
        }
        if let Err(error) = self.wake_proxy.wake() {
            tracing::debug!(%error, "failed to wake winit from linux tray event");
        }
        LinuxEnqueueResult::Enqueued
    }

    pub fn begin_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
    }

    pub fn drain_actions(&self, owned_ids: &LinuxOwnedMenuIds) -> Vec<LinuxDrainAction> {
        self.queue
            .lock()
            .map(|mut queue| queue.drain(owned_ids))
            .unwrap_or_default()
    }

    pub fn diagnostics_snapshot(&self) -> LinuxQueueDiagnostics {
        self.queue
            .lock()
            .map(|queue| queue.diagnostics.clone())
            .unwrap_or_default()
    }
}

pub fn linux_should_consume_default_receivers(mode: LinuxEventDispatchMode) -> bool {
    matches!(mode, LinuxEventDispatchMode::DefaultReceivers)
}

pub fn install_linux_tray_event_handlers(runtime: LinuxTrayRuntime, owned_ids: LinuxOwnedMenuIds) {
    let menu_runtime = runtime.clone();
    let show_menu_id = owned_ids.show_item_id.clone();
    let quit_menu_id = owned_ids.quit_item_id.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let action = if event.id == show_menu_id {
            Some(LinuxQueuedAction::ShowWindow)
        } else if event.id == quit_menu_id {
            Some(LinuxQueuedAction::Quit)
        } else {
            None
        };

        if let Some(action) = action {
            let _ = menu_runtime.enqueue_menu_event(event.id, action);
        }
    }));

    let tray_runtime = runtime;
    let show_menu_id = owned_ids.show_item_id;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            let _ = tray_runtime.enqueue_menu_event(show_menu_id.clone(), LinuxQueuedAction::ShowWindow);
        }
    }));
}

pub fn uninstall_linux_tray_event_handlers() {
    MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
}

pub fn request_linux_exit(request: &mut LinuxTrayExitRequest, source: LinuxExitSource) -> bool {
    match request {
        LinuxTrayExitRequest::None => {
            *request = LinuxTrayExitRequest::Requested { source };
            true
        }
        LinuxTrayExitRequest::Requested { .. } => false,
    }
}

pub fn resolve_linux_close_action(
    close_behavior: CloseBehavior,
    availability: &TrayAvailability,
    fallback: LinuxTrayCloseFallbackState,
) -> LinuxCloseAction {
    match close_behavior {
        CloseBehavior::Exit => LinuxCloseAction::RequestExit,
        CloseBehavior::Tray => match availability {
            TrayAvailability::Enabled => LinuxCloseAction::HideWindow,
            TrayAvailability::Disabled { .. } => match fallback {
                LinuxTrayCloseFallbackState::Normal => LinuxCloseAction::WarnAndStayVisible,
                LinuxTrayCloseFallbackState::WarnedExitOnNextClose => LinuxCloseAction::RequestExit,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GtkBootstrap, LINUX_DIAGNOSTIC_BURST_LIMIT, LINUX_GTK_PUMP_BUDGET, LINUX_TRAY_DISABLED_WARNING_KEY,
        LinuxCloseAction, LinuxDrainAction, LinuxEnqueueResult, LinuxEventDispatchMode, LinuxExitSource,
        LinuxOwnedMenuIds, LinuxPumpWarningState, LinuxQueueDiagnostics, LinuxQueueWarningState, LinuxQueuedAction,
        LinuxTrayCloseFallbackState, LinuxTrayExitRequest, LinuxTrayRuntime, LinuxWakeProxy, TrayAvailability,
        TrayBuilderAdapter, build_linux_tray_ui, ensure_linux_gtk_ready, linux_should_consume_default_receivers,
        pump_gtk_pending_events, request_linux_exit, resolve_linux_close_action,
    };
    use anyhow::anyhow;
    use lianyin_share::structs::settings::CloseBehavior;
    use std::collections::HashMap;
    use std::{
        sync::Mutex,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use tray_icon::{
        Icon, TrayIcon,
        menu::{Menu, MenuId},
    };

    #[derive(Default)]
    struct CountingWakeProxy {
        count: AtomicUsize,
    }

    impl CountingWakeProxy {
        fn count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl LinuxWakeProxy for CountingWakeProxy {
        fn wake(&self) -> std::result::Result<(), String> {
            self.count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct StubGtkBootstrap {
        init_error: Option<String>,
        remaining_iterations: Mutex<usize>,
    }

    impl StubGtkBootstrap {
        fn ok(iterations: usize) -> Self {
            Self {
                init_error: None,
                remaining_iterations: Mutex::new(iterations),
            }
        }

        fn fail(message: &str) -> Self {
            Self {
                init_error: Some(message.to_string()),
                remaining_iterations: Mutex::new(0),
            }
        }
    }

    impl GtkBootstrap for StubGtkBootstrap {
        fn ensure_initialized(&self) -> anyhow::Result<()> {
            match &self.init_error {
                Some(message) => Err(anyhow!(message.clone())),
                None => Ok(()),
            }
        }

        fn pending_iteration(&self) -> bool {
            let Ok(mut remaining) = self.remaining_iterations.lock() else {
                return false;
            };
            if *remaining == 0 {
                return false;
            }
            *remaining -= 1;
            true
        }
    }

    struct StubTrayBuilder {
        build_error: Option<String>,
    }

    impl StubTrayBuilder {
        fn fail(message: &str) -> Self {
            Self {
                build_error: Some(message.to_string()),
            }
        }
    }

    impl TrayBuilderAdapter for StubTrayBuilder {
        fn build(&self, _icon: Icon, _menu: Menu) -> anyhow::Result<TrayIcon> {
            match &self.build_error {
                Some(error) => Err(anyhow!(error.clone())),
                None => unreachable!("success path is not needed in tests"),
            }
        }
    }

    fn dummy_icon() -> Icon {
        Icon::from_rgba(vec![0, 0, 0, 0], 1, 1).expect("dummy icon")
    }

    #[test]
    fn linux_disabled_tray_first_close_warns_and_keeps_window_visible() {
        let action = resolve_linux_close_action(
            CloseBehavior::Tray,
            &TrayAvailability::Disabled {
                reason: "gtk init failed".to_string(),
            },
            LinuxTrayCloseFallbackState::Normal,
        );

        assert_eq!(action, LinuxCloseAction::WarnAndStayVisible);
    }

    #[test]
    fn linux_disabled_tray_second_close_requests_exit() {
        let action = resolve_linux_close_action(
            CloseBehavior::Tray,
            &TrayAvailability::Disabled {
                reason: "tray build failed".to_string(),
            },
            LinuxTrayCloseFallbackState::WarnedExitOnNextClose,
        );

        assert_eq!(action, LinuxCloseAction::RequestExit);
    }

    #[test]
    fn linux_enabled_tray_close_still_hides_window() {
        let action = resolve_linux_close_action(
            CloseBehavior::Tray,
            &TrayAvailability::Enabled,
            LinuxTrayCloseFallbackState::Normal,
        );

        assert_eq!(action, LinuxCloseAction::HideWindow);
    }

    #[test]
    fn linux_queue_keeps_latest_restore_intent() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = LinuxTrayRuntime::new(32, wake);
        let owned = LinuxOwnedMenuIds {
            show_item_id: MenuId::new("show-2"),
            quit_item_id: MenuId::new("quit"),
        };

        runtime.enqueue_menu_event(MenuId::new("show-1"), LinuxQueuedAction::ShowWindow);
        runtime.enqueue_menu_event(MenuId::new("show-2"), LinuxQueuedAction::ShowWindow);

        assert_eq!(runtime.diagnostics_snapshot().merged_restore_count, 1);
        assert_eq!(runtime.drain_actions(&owned), vec![LinuxDrainAction::ShowWindow]);
    }

    #[test]
    fn linux_queue_does_not_drop_quit_behind_restore() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = LinuxTrayRuntime::new(1, wake);
        let owned = LinuxOwnedMenuIds {
            show_item_id: MenuId::new("show"),
            quit_item_id: MenuId::new("quit"),
        };

        runtime.enqueue_menu_event(MenuId::new("show"), LinuxQueuedAction::ShowWindow);
        runtime.enqueue_menu_event(MenuId::new("quit"), LinuxQueuedAction::Quit);

        assert_eq!(runtime.drain_actions(&owned), vec![LinuxDrainAction::Quit]);
    }

    #[test]
    fn linux_exit_request_is_first_wins() {
        let mut request = LinuxTrayExitRequest::None;

        assert!(request_linux_exit(&mut request, LinuxExitSource::CloseBehavior));
        assert!(!request_linux_exit(&mut request, LinuxExitSource::TrayMenu));
        assert_eq!(
            request,
            LinuxTrayExitRequest::Requested {
                source: LinuxExitSource::CloseBehavior,
            }
        );
    }

    #[test]
    fn linux_drain_ignores_foreign_menu_ids() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = LinuxTrayRuntime::new(4, wake);
        let owned = LinuxOwnedMenuIds {
            show_item_id: MenuId::new("show"),
            quit_item_id: MenuId::new("quit"),
        };

        runtime.enqueue_menu_event(MenuId::new("foreign-show"), LinuxQueuedAction::ShowWindow);
        runtime.enqueue_menu_event(MenuId::new("foreign-quit"), LinuxQueuedAction::Quit);

        assert!(runtime.drain_actions(&owned).is_empty());
    }

    #[test]
    fn linux_handler_mode_stops_consuming_default_receivers() {
        assert!(!linux_should_consume_default_receivers(
            LinuxEventDispatchMode::HandlerQueue,
        ));
    }

    #[test]
    fn linux_shutdown_ignores_late_restore_events() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = LinuxTrayRuntime::new(4, wake.clone());
        let owned = LinuxOwnedMenuIds {
            show_item_id: MenuId::new("show"),
            quit_item_id: MenuId::new("quit"),
        };

        runtime.begin_shutdown();

        let result = runtime.enqueue_menu_event(MenuId::new("show"), LinuxQueuedAction::ShowWindow);

        assert_eq!(result, LinuxEnqueueResult::IgnoredShutdown);
        assert!(runtime.drain_actions(&owned).is_empty());
        assert_eq!(wake.count(), 0);
    }

    #[test]
    fn linux_disabled_close_warning_uses_existing_warning_event_chain() {
        let i18n = crate::i18n::build_i18n("en");
        let event = crate::ui::ui_event::WarningEvent {
            i18n_key: LINUX_TRAY_DISABLED_WARNING_KEY.to_string(),
            args: HashMap::new(),
        };

        assert_eq!(event.i18n_key, LINUX_TRAY_DISABLED_WARNING_KEY);
        assert_eq!(
            i18n.t(&event.i18n_key),
            "System tray is unavailable. Close again to exit."
        );
    }

    #[test]
    fn linux_pump_budget_stops_after_configured_limit() {
        let bootstrap = StubGtkBootstrap::ok(LINUX_GTK_PUMP_BUDGET + 4);

        let result = pump_gtk_pending_events(&bootstrap, LINUX_GTK_PUMP_BUDGET);

        assert_eq!(result.processed_iterations, LINUX_GTK_PUMP_BUDGET);
        assert!(result.budget_hit);
    }

    #[test]
    fn gtk_bootstrap_failure_disables_tray_without_panic() {
        let bootstrap = StubGtkBootstrap::fail("gtk init failed");

        let availability = ensure_linux_gtk_ready(&bootstrap)
            .map(|_| TrayAvailability::Enabled)
            .unwrap_or_else(|error| TrayAvailability::Disabled {
                reason: error.to_string(),
            });

        assert_eq!(
            availability,
            TrayAvailability::Disabled {
                reason: "gtk init failed".to_string(),
            }
        );
    }

    #[test]
    fn tray_build_failure_disables_tray_without_panic() {
        let builder = StubTrayBuilder::fail("tray build failed");
        let owned = LinuxOwnedMenuIds {
            show_item_id: MenuId::new("show"),
            quit_item_id: MenuId::new("quit"),
        };

        let availability = build_linux_tray_ui(&builder, dummy_icon(), Menu::new(), owned)
            .map(|_| TrayAvailability::Enabled)
            .unwrap_or_else(|error| TrayAvailability::Disabled {
                reason: error.to_string(),
            });

        assert_eq!(
            availability,
            TrayAvailability::Disabled {
                reason: "tray build failed".to_string(),
            }
        );
    }

    #[test]
    fn linux_queue_overflow_warns_with_aggregated_counts() {
        let mut warning_state = LinuxQueueWarningState::default();

        let first_warning = warning_state.observe(&LinuxQueueDiagnostics {
            merged_restore_count: 1,
            dropped_low_priority_count: 1,
        });
        let suppressed = warning_state.observe(&LinuxQueueDiagnostics {
            merged_restore_count: 2,
            dropped_low_priority_count: 2,
        });
        let aggregated_warning = warning_state.observe(&LinuxQueueDiagnostics {
            merged_restore_count: 4,
            dropped_low_priority_count: 3,
        });

        assert_eq!(
            first_warning.expect("first burst must warn"),
            super::LinuxQueueWarning {
                merged_restore_count: 1,
                dropped_low_priority_count: 1,
                burst_count: 1,
            }
        );
        assert!(suppressed.is_none());
        assert_eq!(
            aggregated_warning.expect("second burst should aggregate"),
            super::LinuxQueueWarning {
                merged_restore_count: 3,
                dropped_low_priority_count: 2,
                burst_count: LINUX_DIAGNOSTIC_BURST_LIMIT,
            }
        );
    }

    #[test]
    fn linux_pump_budget_hit_warns_with_aggregated_counts() {
        let mut warning_state = LinuxPumpWarningState::default();

        let first_warning = warning_state.observe(
            super::LinuxGtkPumpResult {
                processed_iterations: LINUX_GTK_PUMP_BUDGET,
                budget_hit: true,
            },
            LINUX_GTK_PUMP_BUDGET,
        );
        let suppressed = warning_state.observe(
            super::LinuxGtkPumpResult {
                processed_iterations: LINUX_GTK_PUMP_BUDGET,
                budget_hit: true,
            },
            LINUX_GTK_PUMP_BUDGET,
        );
        let aggregated_warning = warning_state.observe(
            super::LinuxGtkPumpResult {
                processed_iterations: LINUX_GTK_PUMP_BUDGET,
                budget_hit: true,
            },
            LINUX_GTK_PUMP_BUDGET,
        );

        assert_eq!(
            first_warning.expect("first budget hit must warn"),
            super::LinuxPumpBudgetWarning {
                budget: LINUX_GTK_PUMP_BUDGET,
                hit_count: 1,
                burst_count: 1,
            }
        );
        assert!(suppressed.is_none());
        assert_eq!(
            aggregated_warning.expect("second burst should aggregate"),
            super::LinuxPumpBudgetWarning {
                budget: LINUX_GTK_PUMP_BUDGET,
                hit_count: LINUX_DIAGNOSTIC_BURST_LIMIT,
                burst_count: LINUX_DIAGNOSTIC_BURST_LIMIT,
            }
        );
    }
}
