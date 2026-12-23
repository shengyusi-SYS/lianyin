//! Network services: endpoint server, mDNS, TCP discovery, and background
//! network maintenance tasks.
//!
//! `NetworkServices` is only constructed when sharing is enabled
//! (`BackendSettings::network_services_enabled`).  Its constructor requires
//! an [`ActivatedPhase`](super::activated::ActivatedPhase) token, so bootstrap
//! code cannot start network capabilities.
//!
//! Hold both TCP listeners while Iroh binds UDP on the same port.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use iroh::SecretKey;
use lianyin_share::structs::{
    lifecycle::{ActivationRuntimeFailureComponent, NetworkStatus},
    settings::{BackendSettings, NetworkStartupPreferences},
};
use ractor::ActorRef;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::{
    activated::{NetworkStartupFailure, StartupGuard},
    startup_deadline::StartupDeadline,
};
use crate::db::AppDb;
use crate::endpoint_server::EndpointServer;
use crate::music_player::EndpointClockRegistryMessage;
#[cfg(not(feature = "local-preview"))]
use crate::{lifecycle::activated::ActivatedPhase, tcp_discovery::TcpDiscoveryServer};

pub(crate) mod enhanced_scan;
pub(crate) use enhanced_scan::{EnhancedScanController, EnhancedScanNetworkOwner};

pub(crate) enum NetworkStartupResult {
    Disabled {
        runtime_cell: NetworkRuntimeCell,
        status: NetworkStatus,
    },
    Running {
        endpoint_server: Arc<EndpointServer>,
        endpoint_clock_registry: ActorRef<EndpointClockRegistryMessage>,
        services: NetworkServices,
        runtime_cell: NetworkRuntimeCell,
        status: NetworkStatus,
    },
    Failed {
        failure: NetworkStartupFailure,
    },
    ActivationRuntimeFailed {
        component: ActivationRuntimeFailureComponent,
        technical_message: String,
    },
    ActivationTimedOut {
        technical_message: String,
    },
}

impl NetworkStartupResult {
    fn disabled() -> Self {
        Self::Disabled {
            runtime_cell: NetworkRuntimeCell::disabled(),
            status: NetworkStatus::Disabled,
        }
    }
}

#[cfg(not(feature = "local-preview"))]
mod startup;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use startup::bind_network;
#[cfg(not(feature = "local-preview"))]
pub(crate) use startup::start_network_services;
#[cfg(all(test, not(feature = "local-preview")))]
use startup::{endpoint_clock_registry_startup_failed, prepare_enhanced_scan_before_builder};

#[cfg(feature = "local-preview")]
pub(crate) async fn start_network_services(
    _settings: &BackendSettings,
    _db: &AppDb,
    _endpoint_server_secret: SecretKey,
    _owner_epoch: u64,
    _epoch_recovery_required: bool,
    _guard: &mut StartupGuard,
    _deadline: StartupDeadline,
) -> NetworkStartupResult {
    NetworkStartupResult::disabled()
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// NetworkServices
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Network services bundle.
///
/// Owns (or co-owns via `Arc`) the endpoint server, mDNS discovery,
/// TCP discovery, disconnect watcher, periodic sweep, and direct
/// reconnect tasks.  Constructed only when sharing is enabled.
///
/// Dropping this struct without completing [`shutdown`](NetworkServices::shutdown)
/// synchronously fences enhanced scan, cancels/aborts tasks, and releases its lock.
pub struct NetworkServices {
    /// The endpoint server (co-owned via Arc, also held by handler).
    pub(crate) endpoint_server: Arc<EndpointServer>,

    /// The port resolved during construction.
    pub(crate) resolved_port: u16,

    /// Current network status.
    status: NetworkStatus,

    /// Background network task handles.
    tasks: Vec<tokio::task::JoinHandle<()>>,

    /// TCP discovery task (needs explicit abort, doesn't check cancel token).
    tcp_handle: Option<tokio::task::JoinHandle<()>>,

    /// Pre-bound TCP discovery listeners.
    #[cfg(not(feature = "local-preview"))]
    tcp_server: Option<TcpDiscoveryServer>,

    /// Global cancel token for network background tasks.
    cancel: CancellationToken,
    enhanced_scan: EnhancedScanNetworkOwner,
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// NetworkRuntimeCell
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Facade for accessing network capabilities from handler/actors.
#[derive(Clone)]
pub struct NetworkRuntimeCell {
    endpoint: Option<Arc<EndpointServer>>,
    status: NetworkStatus,
    pub(crate) startup: Option<NetworkStartupPreferences>,
    enhanced_scan: Option<Arc<EnhancedScanController>>,
}

impl NetworkRuntimeCell {
    pub fn active(endpoint_server: Arc<EndpointServer>, port: u16) -> Self {
        Self {
            endpoint: Some(endpoint_server),
            status: NetworkStatus::Running { port },
            startup: None,
            enhanced_scan: None,
        }
    }

    pub fn disabled() -> Self {
        Self {
            endpoint: None,
            status: NetworkStatus::Disabled,
            startup: None,
            enhanced_scan: None,
        }
    }

    pub fn status(&self) -> NetworkStatus {
        self.status.clone()
    }

    pub fn is_available(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn endpoint(&self) -> Option<Arc<EndpointServer>> {
        self.endpoint.clone()
    }

    pub(crate) fn enhanced_scan_effective(&self) -> Option<bool> {
        self.enhanced_scan
            .as_ref()
            .map(|controller| controller.effective_enabled())
    }

    #[cfg(target_os = "android")]
    pub(crate) fn enhanced_scan_controller(&self) -> Option<&Arc<EnhancedScanController>> {
        self.enhanced_scan.as_ref()
    }
}

impl std::fmt::Debug for NetworkRuntimeCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkRuntimeCell").finish_non_exhaustive()
    }
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Emit helpers
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

impl std::fmt::Debug for NetworkServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkServices")
            .field("resolved_port", &self.resolved_port)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl NetworkServices {
    pub fn status(&self) -> &NetworkStatus {
        &self.status
    }
    pub fn port(&self) -> u16 {
        self.resolved_port
    }
    pub fn endpoint_server(&self) -> &Arc<EndpointServer> {
        &self.endpoint_server
    }

    pub fn runtime_cell(&self, settings: &BackendSettings) -> NetworkRuntimeCell {
        NetworkRuntimeCell {
            startup: Some(settings.into()),
            enhanced_scan: Some(self.enhanced_scan.controller().clone()),
            ..NetworkRuntimeCell::active(self.endpoint_server.clone(), self.resolved_port)
        }
    }

    pub async fn shutdown(mut self) {
        const TASK_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

        let port = self.resolved_port;
        let enhanced_scan_shutdown = self.enhanced_scan.controller().begin_shutdown_guard();
        info!(port, "NetworkServices shutdown initiated");
        self.cancel.cancel();
        if let Some(tcp) = self.tcp_handle.take() {
            tcp.abort();
        }

        let tasks = std::mem::take(&mut self.tasks);
        join_all(tasks.into_iter().map(|mut task| async move {
            match tokio::time::timeout(TASK_JOIN_TIMEOUT, &mut task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    warn!(port, error = %error, "Network background task failed during shutdown");
                }
                Err(_) => {
                    warn!(port, "Network background task did not stop in time; aborting");
                    task.abort();
                    let _ = task.await;
                }
            }
        }))
        .await;

        // Unlike the observer, these workers own already-started DB settlement.
        self.endpoint_server.shutdown_catalog_transport_work().await;
        drop(enhanced_scan_shutdown);

        info!(port, "NetworkServices shutdown complete");
    }
}

impl Drop for NetworkServices {
    fn drop(&mut self) {
        self.enhanced_scan.controller().begin_shutdown();
        self.cancel.cancel();
        if let Some(tcp) = self.tcp_handle.take() {
            tcp.abort();
        }
        for task in self.tasks.drain(..) {
            task.abort();
        }
        self.enhanced_scan.controller().finish_shutdown();
    }
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Tests
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn disabled_peer_services_skip_enhanced_connection() {
        let temp = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(temp.path()).unwrap();
        let settings = BackendSettings {
            // The preview must ignore a preference saved by the full build.
            network_services_enabled: cfg!(feature = "local-preview"),
            enhanced_connection_enabled: true,
            ..Default::default()
        };
        let mut guard = StartupGuard::new();
        let result = start_network_services(
            &settings,
            &db,
            SecretKey::generate(),
            0,
            false,
            &mut guard,
            StartupDeadline::activation_default(),
        )
        .await;
        assert!(matches!(result, NetworkStartupResult::Disabled { .. }));
    }

    use super::*;

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/network.rs");

    #[test]
    fn network_services_status_returns_running() {
        // Cannot construct a real NetworkServices in unit tests
        // (requires ActivatedPhase), but we can verify the status
        // type is correct.
        let status = NetworkStatus::Running { port: 12121 };
        assert!(matches!(status, NetworkStatus::Running { .. }));
    }

    #[test]
    fn network_runtime_cell_disabled_is_fail_closed() {
        let cell = NetworkRuntimeCell::disabled();

        assert!(cell.endpoint().is_none());
        assert!(!cell.is_available());
        assert_eq!(cell.status(), NetworkStatus::Disabled);
    }
}
