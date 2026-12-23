use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use bevy::{
    app::{App, Plugin, TerminalCtrlCHandlerPlugin, Update, ctrlc},
    ecs::{
        message::MessageWriter,
        schedule::IntoScheduleConfigs,
        system::{Res, ResMut},
    },
    prelude::Resource,
    window::RequestRedraw,
};
use tracing::{info, warn};

use super::{
    desktop_wake::{DesktopWakeBusHandle, DesktopWakeSource},
    ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
};

const TERMINAL_EXIT_BURST_REASON: &str = "terminal_ctrl_c_exit";

#[derive(Resource, Clone, Debug, Default)]
struct TerminalExitBurstRequest {
    pending: Arc<AtomicBool>,
}

impl TerminalExitBurstRequest {
    fn request(&self) {
        self.pending.store(true, Ordering::SeqCst);
    }

    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::SeqCst)
    }
}

fn request_terminal_exit(request: &TerminalExitBurstRequest, wake_handle: &DesktopWakeBusHandle) {
    request.request();
    wake_handle.request_wake(DesktopWakeSource::TerminalCtrlC);
}

fn begin_terminal_exit_burst(
    request: Res<TerminalExitBurstRequest>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
    exit: Option<Res<crate::host_exit::ExitControl>>,
    state: Option<Res<bevy::prelude::State<crate::lifecycle::GuiLifecycleState>>>,
) {
    if request.take() {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, TERMINAL_EXIT_BURST_REASON);
        if !crate::lifecycle::request_host_exit(exit.as_deref(), state.as_deref()) {
            TerminalCtrlCHandlerPlugin::gracefully_exit();
        }
    }
}

fn add_terminal_exit_systems(app: &mut App) {
    app.add_systems(
        Update,
        (begin_terminal_exit_burst, TerminalCtrlCHandlerPlugin::exit_on_flag).chain(),
    );
}

pub(crate) struct TerminalExitWakePlugin {
    wake_handle: DesktopWakeBusHandle,
}

impl TerminalExitWakePlugin {
    pub(crate) fn new(wake_handle: DesktopWakeBusHandle) -> Self {
        Self { wake_handle }
    }
}

impl Plugin for TerminalExitWakePlugin {
    fn build(&self, app: &mut App) {
        let request = TerminalExitBurstRequest::default();
        let callback_request = request.clone();
        let callback_wake = self.wake_handle.clone();
        match ctrlc::try_set_handler(move || {
            request_terminal_exit(&callback_request, &callback_wake);
        }) {
            Ok(()) => info!("Terminal Ctrl+C exit wake handler installed"),
            Err(error) => {
                warn!(error = %error, "Failed to install terminal Ctrl+C exit wake handler")
            }
        }

        app.insert_resource(request);
        add_terminal_exit_systems(app);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use bevy::{
        app::{App, AppExit},
        prelude::{AppExtStates, Messages, MinimalPlugins},
    };
    use lianyin_share::frontend_wake::FrontendWakeHandle;

    use super::*;
    use crate::plugin::{
        desktop_wake::DesktopWakeBus,
        ui_redraw_burst::{UiRedrawBurst, UiRedrawBurstPlugin},
    };

    // T2: route the actual terminal request through Bevy's Update boundary.
    // Repeated signals must not reach Bevy's immediate process-exit counter.
    #[test]
    fn active_terminal_exit_waits_for_host_without_early_app_exit() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin, UiRedrawBurstPlugin))
            .insert_state(crate::lifecycle::GuiLifecycleState::Activated);
        let exit = crate::host_exit::ExitControl::new(FrontendWakeHandle::default());
        let request = TerminalExitBurstRequest::default();
        app.insert_resource(exit.clone()).insert_resource(request.clone());
        add_terminal_exit_systems(&mut app);
        let mut exits = app.world_mut().resource_mut::<Messages<AppExit>>().get_cursor();
        for _ in 0..2 {
            request.request();
            app.update();
            assert!(matches!(exit.progress(), crate::host_exit::Progress::Waiting { .. }));
            assert_eq!(exits.read(app.world().resource::<Messages<AppExit>>()).count(), 0);
        }
    }

    #[test]
    fn terminal_ctrl_c_first_signal_starts_burst_before_app_exit() {
        let frontend_wake = FrontendWakeHandle::default();
        let bus = DesktopWakeBus::new(frontend_wake);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let observed_wake_count = wake_count.clone();
        bus.register_callback(move || {
            observed_wake_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        let request = TerminalExitBurstRequest::default();
        request_terminal_exit(&request, &bus.handle());
        assert_eq!(wake_count.load(Ordering::SeqCst), 1);

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, UiRedrawBurstPlugin))
            .insert_resource(request.clone());
        add_terminal_exit_systems(&mut app);
        let mut exit_reader = app.world_mut().resource_mut::<Messages<AppExit>>().get_cursor();

        // Bevy's Ctrl+C flag is process-global. Project tests use nextest's
        // process-per-test isolation, so exercising the first signal is hermetic.
        app.update();

        let burst = app.world().resource::<UiRedrawBurst>();
        assert!(burst.is_active());
        assert_eq!(burst.reason(), Some(TERMINAL_EXIT_BURST_REASON));
        assert_eq!(exit_reader.read(app.world().resource::<Messages<AppExit>>()).count(), 1);
    }
}
