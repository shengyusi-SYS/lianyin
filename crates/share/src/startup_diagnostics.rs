//! Process-local startup diagnostics shared by the app entrypoint, backend, and frontend.
//!
//! The values in this module are deliberately non-persistent and contain no user,
//! device, route, or storage data. They only correlate milestones within one process.

use std::{
    fmt,
    sync::{Mutex, OnceLock},
    time::Instant,
};

static STARTUP_CLOCK: OnceLock<StartupClock> = OnceLock::new();
static STARTUP_TRACE_STATE: OnceLock<Mutex<StartupTraceState>> = OnceLock::new();
const MAX_PENDING_STARTUP_MILESTONES: usize = 64;

struct StartupClock {
    started_at: Instant,
    startup_run: u32,
}

#[derive(Default)]
struct StartupTraceState {
    tracing_live: bool,
    pending: Vec<StartupMilestone>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupPhase {
    ProcessEntry,
    BackendThreadStarted,
    TokioRuntimeReady,
    StorageOpened,
    SetupStateRead,
    StartupPendingInputSent,
    ActivationCoordinatorStarted,
    ActivationGateReady,
    ActivatedDefaultLibraryReady,
    ActivatedSettingsReady,
    ActivatedIdentityReady,
    ActivatedNetworkPortResolved,
    ActivatedNetworkPublicationIdentityReady,
    ActivatedNetworkEndpointBindStarted,
    ActivatedNetworkEndpointBound,
    ActivatedNetworkMetadataReady,
    ActivatedNetworkMdnsReady,
    ActivatedNetworkClockRegistryReady,
    ActivatedNetworkServicesReady,
    ActivatedNetworkReady,
    ActivatedPlayerDevicesReady,
    ActivatedZonesReady,
    ActivatedCatalogPrepared,
    ActivatedHandlersReady,
    ActivatedLifecycleEmitted,
    FrontendRunEntered,
    FrontendAppAssembled,
    FrontendPrimaryWindowReady,
    FrontendMainCameraReady,
    FrontendFirstUpdate,
    FrontendStartupFeedbackLaidOut,
    FrontendBusinessLayoutReady,
    FrontendActivatedReceived,
    FrontendUiRootCreated,
    FrontendHomeRouteQueued,
}

impl StartupPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProcessEntry => "process_entry",
            Self::BackendThreadStarted => "backend_thread_started",
            Self::TokioRuntimeReady => "tokio_runtime_ready",
            Self::StorageOpened => "storage_opened",
            Self::SetupStateRead => "setup_state_read",
            Self::StartupPendingInputSent => "startup_pending_input_sent",
            Self::ActivationCoordinatorStarted => "activation_coordinator_started",
            Self::ActivationGateReady => "activation_gate_ready",
            Self::ActivatedDefaultLibraryReady => "activated_default_library_ready",
            Self::ActivatedSettingsReady => "activated_settings_ready",
            Self::ActivatedIdentityReady => "activated_identity_ready",
            Self::ActivatedNetworkPortResolved => "activated_network_port_resolved",
            Self::ActivatedNetworkPublicationIdentityReady => "activated_network_publication_identity_ready",
            Self::ActivatedNetworkEndpointBindStarted => "activated_network_endpoint_bind_started",
            Self::ActivatedNetworkEndpointBound => "activated_network_endpoint_bound",
            Self::ActivatedNetworkMetadataReady => "activated_network_metadata_ready",
            Self::ActivatedNetworkMdnsReady => "activated_network_mdns_ready",
            Self::ActivatedNetworkClockRegistryReady => "activated_network_clock_registry_ready",
            Self::ActivatedNetworkServicesReady => "activated_network_services_ready",
            Self::ActivatedNetworkReady => "activated_network_ready",
            Self::ActivatedPlayerDevicesReady => "activated_player_devices_ready",
            Self::ActivatedZonesReady => "activated_zones_ready",
            Self::ActivatedCatalogPrepared => "activated_catalog_prepared",
            Self::ActivatedHandlersReady => "activated_handlers_ready",
            Self::ActivatedLifecycleEmitted => "activated_lifecycle_emitted",
            Self::FrontendRunEntered => "frontend_run_entered",
            Self::FrontendAppAssembled => "frontend_app_assembled",
            Self::FrontendPrimaryWindowReady => "frontend_primary_window_ready",
            Self::FrontendMainCameraReady => "frontend_main_camera_ready",
            Self::FrontendFirstUpdate => "frontend_first_update",
            Self::FrontendStartupFeedbackLaidOut => "frontend_startup_feedback_laid_out",
            Self::FrontendBusinessLayoutReady => "frontend_business_layout_ready",
            Self::FrontendActivatedReceived => "frontend_activated_received",
            Self::FrontendUiRootCreated => "frontend_ui_root_created",
            Self::FrontendHomeRouteQueued => "frontend_home_route_queued",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupFailureClass {
    StorageOpen,
    StartupChannel,
    ActivationInput,
    ActivationGate,
    ActivationRuntime,
}

impl StartupFailureClass {
    const fn as_str(self) -> &'static str {
        match self {
            Self::StorageOpen => "failed_storage_open",
            Self::StartupChannel => "failed_startup_channel",
            Self::ActivationInput => "failed_activation_input",
            Self::ActivationGate => "failed_activation_gate",
            Self::ActivationRuntime => "failed_activation_runtime",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupOutcomeClass {
    Ok,
    Skipped,
    Cancelled,
    Failed(StartupFailureClass),
}

impl StartupOutcomeClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
            Self::Failed(class) => class.as_str(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupMilestone {
    pub startup_run: u32,
    pub phase: StartupPhase,
    pub elapsed_ms: u128,
    pub outcome: StartupOutcomeClass,
}

impl fmt::Display for StartupMilestone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "startup_run={} phase={} elapsed_ms={} outcome_class={}",
            self.startup_run,
            self.phase.as_str(),
            self.elapsed_ms,
            self.outcome.as_str()
        )
    }
}

fn clock() -> &'static StartupClock {
    STARTUP_CLOCK.get_or_init(|| StartupClock {
        started_at: Instant::now(),
        startup_run: std::process::id(),
    })
}

pub fn initialize_startup_diagnostics() {
    let _ = clock();
}

pub fn startup_milestone(phase: StartupPhase, outcome: StartupOutcomeClass) -> StartupMilestone {
    let clock = clock();
    StartupMilestone {
        startup_run: clock.startup_run,
        phase,
        elapsed_ms: clock.started_at.elapsed().as_millis(),
        outcome,
    }
}

pub fn eprintln_startup_milestone(phase: StartupPhase, outcome: StartupOutcomeClass) {
    let milestone = startup_milestone(phase, outcome);
    if !record_or_trace(milestone) {
        eprintln!("[startup] {milestone}");
    }
}

pub fn trace_startup_milestone(phase: StartupPhase, outcome: StartupOutcomeClass) {
    record_or_trace(startup_milestone(phase, outcome));
}

pub fn enable_startup_tracing() {
    let pending = {
        let mut state = trace_state().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.tracing_live = true;
        std::mem::take(&mut state.pending)
    };
    for milestone in pending {
        trace_milestone(milestone);
    }
}

fn trace_state() -> &'static Mutex<StartupTraceState> {
    STARTUP_TRACE_STATE.get_or_init(|| Mutex::new(StartupTraceState::default()))
}

fn record_or_trace(milestone: StartupMilestone) -> bool {
    let should_trace = {
        let mut state = trace_state().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.tracing_live {
            true
        } else {
            if state.pending.len() < MAX_PENDING_STARTUP_MILESTONES {
                state.pending.push(milestone);
            }
            false
        }
    };
    if should_trace {
        trace_milestone(milestone);
    }
    should_trace
}

fn trace_milestone(milestone: StartupMilestone) {
    tracing::info!(
        target: "startup",
        startup_run = milestone.startup_run,
        phase = milestone.phase.as_str(),
        elapsed_ms = milestone.elapsed_ms,
        outcome_class = milestone.outcome.as_str(),
        "startup milestone"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_diagnostics_stays_process_local_monotonic_and_allowlisted() {
        initialize_startup_diagnostics();
        let first = startup_milestone(StartupPhase::ProcessEntry, StartupOutcomeClass::Ok);
        let second = startup_milestone(
            StartupPhase::ActivationGateReady,
            StartupOutcomeClass::Failed(StartupFailureClass::ActivationGate),
        );

        assert_eq!(first.startup_run, std::process::id());
        assert_eq!(first.startup_run, second.startup_run);
        assert!(second.elapsed_ms >= first.elapsed_ms);
        assert_eq!(first.phase.as_str(), "process_entry");
        assert_eq!(first.outcome.as_str(), "ok");
        assert_eq!(second.outcome.as_str(), "failed_activation_gate");
        assert!(!second.to_string().contains('\\'));
        assert!(!second.to_string().contains('/'));
    }
}
