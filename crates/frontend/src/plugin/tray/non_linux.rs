use anyhow::Result;
use bevy::prelude::Resource;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tray_icon::{
    TrayIconEvent,
    menu::{MenuEvent, MenuId},
};

pub const DESKTOP_TRAY_QUEUE_CAPACITY: usize = 32;

#[derive(Resource, Debug, Clone, PartialEq, Eq, Default)]
pub enum TrayAvailability {
    #[default]
    Enabled,
    Disabled {
        reason: String,
    },
}

#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DesktopTrayCloseFallbackState {
    #[default]
    Normal,
    WarnedExitOnNextClose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopCloseAction {
    HideWindow,
    WarnAndStayVisible,
    RequestExit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopQueuedAction {
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopQueuedEvent {
    pub action: DesktopQueuedAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopDrainAction {
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopOwnedMenuIds {
    pub show_item_id: MenuId,
    pub quit_item_id: MenuId,
}

pub trait DesktopWakeProxy: Send + Sync {
    fn wake(&self) -> Result<(), String>;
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

impl DesktopWakeProxy for CallbackWakeProxy {
    fn wake(&self) -> Result<(), String> {
        (self.callback)()
    }
}

#[derive(Debug)]
struct DesktopPendingEventQueue {
    capacity: usize,
    events: VecDeque<DesktopQueuedEvent>,
}

impl DesktopPendingEventQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            events: VecDeque::new(),
        }
    }

    fn enqueue(&mut self, action: DesktopQueuedAction) {
        match action {
            DesktopQueuedAction::ShowWindow => {
                if self
                    .events
                    .iter()
                    .any(|event| matches!(event.action, DesktopQueuedAction::Quit))
                {
                    return;
                }
                self.events
                    .retain(|event| !matches!(event.action, DesktopQueuedAction::ShowWindow));
                if self.events.len() >= self.capacity {
                    let _ = self.events.pop_front();
                }
                self.events.push_back(DesktopQueuedEvent { action });
            }
            DesktopQueuedAction::Quit => {
                self.events
                    .retain(|event| !matches!(event.action, DesktopQueuedAction::ShowWindow));
                if !self
                    .events
                    .iter()
                    .any(|event| matches!(event.action, DesktopQueuedAction::Quit))
                {
                    if self.events.len() >= self.capacity {
                        let _ = self.events.pop_front();
                    }
                    self.events.push_back(DesktopQueuedEvent { action });
                }
            }
        }
    }

    fn drain(&mut self) -> Vec<DesktopDrainAction> {
        let mut drained = Vec::new();
        while let Some(event) = self.events.pop_front() {
            match event.action {
                DesktopQueuedAction::ShowWindow => drained.push(DesktopDrainAction::ShowWindow),
                DesktopQueuedAction::Quit => {
                    drained.push(DesktopDrainAction::Quit);
                    self.events.clear();
                    break;
                }
            }
        }
        drained
    }
}

#[derive(Resource, Clone)]
pub struct DesktopTrayRuntime {
    queue: Arc<Mutex<DesktopPendingEventQueue>>,
    wake_proxy: Arc<dyn DesktopWakeProxy>,
}

impl DesktopTrayRuntime {
    pub fn new(capacity: usize, wake_proxy: Arc<dyn DesktopWakeProxy>) -> Self {
        Self {
            queue: Arc::new(Mutex::new(DesktopPendingEventQueue::new(capacity))),
            wake_proxy,
        }
    }

    pub fn enqueue_action(&self, action: DesktopQueuedAction) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.enqueue(action);
        }
        if let Err(error) = self.wake_proxy.wake() {
            tracing::debug!(%error, "failed to wake winit from desktop tray event");
        }
    }

    pub fn drain_actions(&self) -> Vec<DesktopDrainAction> {
        self.queue.lock().map(|mut queue| queue.drain()).unwrap_or_default()
    }
}

pub fn install_desktop_tray_event_handlers(runtime: DesktopTrayRuntime, owned_ids: DesktopOwnedMenuIds) {
    let menu_runtime = runtime.clone();
    let show_menu_id = owned_ids.show_item_id.clone();
    let quit_menu_id = owned_ids.quit_item_id.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == show_menu_id {
            menu_runtime.enqueue_action(DesktopQueuedAction::ShowWindow);
        } else if event.id == quit_menu_id {
            menu_runtime.enqueue_action(DesktopQueuedAction::Quit);
        }
    }));

    let tray_runtime = runtime;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        // tray-icon 0.22 only emits DoubleClick on Windows. On macOS the
        // native menu owns icon clicks; its Show Window item activates us.
        if cfg!(target_os = "windows")
            && matches!(
                event,
                TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
                    ..
                }
            )
        {
            tray_runtime.enqueue_action(DesktopQueuedAction::ShowWindow);
        }
    }));
}

pub fn uninstall_desktop_tray_event_handlers() {
    MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
}

pub fn resolve_desktop_close_action(
    close_behavior: lianyin_share::structs::settings::CloseBehavior,
    availability: &TrayAvailability,
    fallback: DesktopTrayCloseFallbackState,
) -> DesktopCloseAction {
    match close_behavior {
        lianyin_share::structs::settings::CloseBehavior::Exit => DesktopCloseAction::RequestExit,
        lianyin_share::structs::settings::CloseBehavior::Tray => match availability {
            TrayAvailability::Enabled => DesktopCloseAction::HideWindow,
            TrayAvailability::Disabled { .. } => match fallback {
                DesktopTrayCloseFallbackState::Normal => DesktopCloseAction::WarnAndStayVisible,
                DesktopTrayCloseFallbackState::WarnedExitOnNextClose => DesktopCloseAction::RequestExit,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct CountingWakeProxy {
        count: AtomicUsize,
    }

    impl DesktopWakeProxy for CountingWakeProxy {
        fn wake(&self) -> Result<(), String> {
            self.count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn queue_merges_restore_and_wakes_each_enqueue() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = DesktopTrayRuntime::new(32, wake.clone());

        runtime.enqueue_action(DesktopQueuedAction::ShowWindow);
        runtime.enqueue_action(DesktopQueuedAction::ShowWindow);

        assert_eq!(wake.count.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.drain_actions(), vec![DesktopDrainAction::ShowWindow]);
    }

    #[test]
    fn quit_drops_restore_and_wins() {
        let wake = Arc::new(CountingWakeProxy::default());
        let runtime = DesktopTrayRuntime::new(32, wake);

        runtime.enqueue_action(DesktopQueuedAction::ShowWindow);
        runtime.enqueue_action(DesktopQueuedAction::Quit);

        assert_eq!(runtime.drain_actions(), vec![DesktopDrainAction::Quit]);
    }

    #[test]
    fn disabled_tray_first_close_warns_and_stays_visible() {
        let availability = TrayAvailability::Disabled {
            reason: "test".to_string(),
        };

        assert_eq!(
            resolve_desktop_close_action(
                lianyin_share::structs::settings::CloseBehavior::Tray,
                &availability,
                DesktopTrayCloseFallbackState::Normal
            ),
            DesktopCloseAction::WarnAndStayVisible
        );
    }

    #[test]
    fn disabled_tray_second_close_requests_exit() {
        let availability = TrayAvailability::Disabled {
            reason: "test".to_string(),
        };

        assert_eq!(
            resolve_desktop_close_action(
                lianyin_share::structs::settings::CloseBehavior::Tray,
                &availability,
                DesktopTrayCloseFallbackState::WarnedExitOnNextClose
            ),
            DesktopCloseAction::RequestExit
        );
        assert_eq!(
            resolve_desktop_close_action(
                lianyin_share::structs::settings::CloseBehavior::Exit,
                &availability,
                DesktopTrayCloseFallbackState::Normal
            ),
            DesktopCloseAction::RequestExit
        );
    }
}
