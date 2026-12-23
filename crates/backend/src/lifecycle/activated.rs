//! Post-activation runtime: local playback, zone restore, handler dispatch.
//!
//! `ActivatedRuntime` is only constructable after the setup wizard has
//! successfully activated.  Its constructor requires an [`ActivatedPhase`]
//! token that is minted during `SetupPhase::Activating` — bootstrap code
//! cannot start activated capabilities (misuse fails at `cargo check`).
//!
//! ## Startup Guarantees
//!
//! - **All-or-nothing**: actor spawn and background task creation use a
//!   [`StartupGuard`].  Any failure stops already-started components in
//!   reverse order before returning the activation error.
//! - **Activation generation**: each `start()` attempt is assigned a
//!   generation; retry keeps only the newest generation, stale results are
//!   discarded.
//! - **Network optional**: [`NetworkServices`](super::network::NetworkServices)
//!   is only constructed when sharing is enabled.

mod library_work;

use library_work::LibraryStartupWork;
use std::fmt;
use std::sync::Arc;
#[cfg(test)]
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Error as AnyhowError;
use futures_util::future::join_all;
use lianyin_share::{
    startup_diagnostics::{StartupFailureClass, StartupOutcomeClass, StartupPhase, trace_startup_milestone},
    structs::{
        emit::{EmitSenderTrait, Emt},
        invoke::Ivk,
        lifecycle::{
            ActivationRuntimeFailureComponent, NetworkStartupFailureReason, NetworkStartupOperation, NetworkStatus,
        },
    },
};
use ractor::ActorRef;
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio_util::sync::CancellationToken;
use tracing::{info, instrument, warn};

use crate::lifecycle::activation_coordinator::CommercialWarningPresentation;
use crate::{
    device_access::DeviceAccessCoordinator,
    emit_sender::EmitSender,
    endpoint_server::EndpointServer,
    handler::Handler,
    invoke_handler::InvokeHandler,
    lifecycle::network::{NetworkServices, NetworkStartupResult},
    lifecycle::storage::StorageOwner,
    music_player::MusicPlayerController,
};

#[cfg(test)]
struct CleanupBlockedStartupTestControl {
    endpoint_id: String,
    graph_sender: tokio::sync::oneshot::Sender<(
        ActorRef<crate::music_player::types::SupervisorMessage>,
        ActorRef<crate::music_player::types::ZoneManagerMessage>,
        ActorRef<crate::music_player::types::DeviceManagerMessage>,
        ActorRef<crate::music_player::types::SourceManagerMessage>,
        crate::music_player::types::ZoneStartupFatalCleanupLatch,
    )>,
    zone_sender: tokio::sync::mpsc::UnboundedSender<ActorRef<crate::music_player::types::ZoneMessage>>,
    shutdown_probe_sender: tokio::sync::mpsc::UnboundedSender<&'static str>,
    pending_spawn_cleanup_gate: Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>,
}

#[cfg(test)]
static CLEANUP_BLOCKED_STARTUP_TEST_CONTROL: OnceLock<Mutex<Option<CleanupBlockedStartupTestControl>>> =
    OnceLock::new();

#[cfg(test)]
pub(crate) fn install_cleanup_blocked_startup_test_control(
    db: &crate::db::AppDb,
    pending_spawn_cleanup_gate: Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>,
) -> (
    tokio::sync::oneshot::Receiver<(
        ActorRef<crate::music_player::types::SupervisorMessage>,
        ActorRef<crate::music_player::types::ZoneManagerMessage>,
        ActorRef<crate::music_player::types::DeviceManagerMessage>,
        ActorRef<crate::music_player::types::SourceManagerMessage>,
        crate::music_player::types::ZoneStartupFatalCleanupLatch,
    )>,
    tokio::sync::mpsc::UnboundedReceiver<ActorRef<crate::music_player::types::ZoneMessage>>,
    tokio::sync::mpsc::UnboundedReceiver<&'static str>,
) {
    let endpoint_id = db
        .get_auth_identity()
        .expect("read isolated startup-test identity")
        .public_key
        .to_string();
    let (graph_sender, graph_receiver) = tokio::sync::oneshot::channel();
    let (zone_sender, zone_receiver) = tokio::sync::mpsc::unbounded_channel();
    let (shutdown_probe_sender, shutdown_probe_receiver) = tokio::sync::mpsc::unbounded_channel();
    *CLEANUP_BLOCKED_STARTUP_TEST_CONTROL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("cleanup-blocked startup test control lock") = Some(CleanupBlockedStartupTestControl {
        endpoint_id,
        graph_sender,
        zone_sender,
        shutdown_probe_sender,
        pending_spawn_cleanup_gate,
    });
    (graph_receiver, zone_receiver, shutdown_probe_receiver)
}

#[cfg(test)]
fn take_cleanup_blocked_startup_test_control(endpoint_id: &str) -> Option<CleanupBlockedStartupTestControl> {
    let mut control = CLEANUP_BLOCKED_STARTUP_TEST_CONTROL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("cleanup-blocked startup test control lock");
    if control
        .as_ref()
        .is_some_and(|control| control.endpoint_id == endpoint_id)
    {
        control.take()
    } else {
        None
    }
}

// ━━ ActivatedPhase ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Token proving that the system has passed through the activation gate.
///
/// Only minted during `SetupPhase::Activating` on the successful path.
/// Bootstrap code cannot construct this — misuse fails at `cargo check`.
#[derive(Debug)]
pub struct ActivatedPhase {
    _private: (),
}

impl ActivatedPhase {
    /// Mint a new token.  **Only callable from the activation handoff path.**
    pub(crate) fn new() -> Self {
        Self { _private: () }
    }
}

// ━━ ActivatedRuntimeInput ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Inputs required to start the activated runtime.
///
/// All fields are consumed by [`ActivatedRuntime::start`].
pub struct ActivatedRuntimeInput {
    /// Storage layer (obtained from `BootstrapLocal::into_storage()` after
    /// successful activation).
    pub storage: StorageOwner,

    /// Activation phase token — proves the setup wizard completed.
    pub phase: ActivatedPhase,

    /// Frontend emit sender (created by the platform host).
    pub emit_tx: UnboundedSender<Emt>,

    /// Frontend invoke receiver (created by the platform host).
    pub ivk_rx: Receiver<Ivk>,

    pub commercial_warning_presentation: CommercialWarningPresentation,

    /// Monotonic activation attempt counter.  Only the newest generation's
    /// results are accepted; stale generations are discarded.
    pub activation_generation: u64,
}

#[derive(Debug)]
pub struct NetworkStartupFailure {
    pub operation: NetworkStartupOperation,
    pub port: Option<u16>,
    pub reason: NetworkStartupFailureReason,
    pub technical_message: String,
}

pub struct ActivatedRuntimeStart {
    pub runtime: ActivatedRuntime,
    pub network_status: NetworkStatus,
}

pub struct ActivationRetryContext {
    pub storage: StorageOwner,
    pub ivk_rx: Receiver<Ivk>,
}

pub enum ActivatedRuntimeStartError {
    ActivationTimedOut {
        technical_message: String,
    },
    Runtime {
        error: AnyhowError,
        retry: Option<ActivationRetryContext>,
    },
    ActivationRuntime {
        component: ActivationRuntimeFailureComponent,
        technical_message: String,
        retry: Option<ActivationRetryContext>,
    },
    NetworkStartup {
        failure: NetworkStartupFailure,
        retry: Option<ActivationRetryContext>,
    },
}

impl ActivatedRuntimeStartError {
    fn runtime(error: impl Into<AnyhowError>) -> Self {
        Self::Runtime {
            error: error.into(),
            retry: None,
        }
    }

    fn runtime_with_retry(error: impl Into<AnyhowError>, storage: StorageOwner, ivk_rx: Receiver<Ivk>) -> Self {
        Self::Runtime {
            error: error.into(),
            retry: Some(ActivationRetryContext { storage, ivk_rx }),
        }
    }

    fn activation_runtime_with_retry(
        component: ActivationRuntimeFailureComponent,
        technical_message: String,
        storage: StorageOwner,
        ivk_rx: Receiver<Ivk>,
    ) -> Self {
        Self::ActivationRuntime {
            component,
            technical_message,
            retry: Some(ActivationRetryContext { storage, ivk_rx }),
        }
    }

    fn network_startup_with_retry(
        failure: NetworkStartupFailure,
        storage: StorageOwner,
        ivk_rx: Receiver<Ivk>,
    ) -> Self {
        Self::NetworkStartup {
            failure,
            retry: Some(ActivationRetryContext { storage, ivk_rx }),
        }
    }
}

impl fmt::Debug for ActivatedRuntimeStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActivationTimedOut { technical_message } => f
                .debug_struct("ActivationTimedOut")
                .field("technical_message", technical_message)
                .finish(),
            Self::Runtime { error, retry } => f
                .debug_struct("Runtime")
                .field("error", error)
                .field("retry_context", &retry.is_some())
                .finish(),
            Self::ActivationRuntime {
                component,
                technical_message,
                retry,
            } => f
                .debug_struct("ActivationRuntime")
                .field("component", component)
                .field("technical_message", technical_message)
                .field("retry_context", &retry.is_some())
                .finish(),
            Self::NetworkStartup { failure, retry } => f
                .debug_struct("NetworkStartup")
                .field("failure", failure)
                .field("retry_context", &retry.is_some())
                .finish(),
        }
    }
}

impl fmt::Display for ActivatedRuntimeStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActivationTimedOut { technical_message } => write!(f, "{technical_message}"),
            Self::Runtime { error, .. } => write!(f, "{error}"),
            Self::ActivationRuntime { technical_message, .. } => write!(f, "{technical_message}"),
            Self::NetworkStartup { failure, .. } => write!(f, "{}", failure.technical_message),
        }
    }
}

impl std::error::Error for ActivatedRuntimeStartError {}

impl From<AnyhowError> for ActivatedRuntimeStartError {
    fn from(error: AnyhowError) -> Self {
        Self::runtime(error)
    }
}

// ━━ RequestServerBinding ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Opaque holder for the iroh protocol router.
///
/// Dropping this unregisters the HTTP/3 ALPN handler from the endpoint.
/// Held by [`ActivatedRuntime`] for its entire lifetime.
#[allow(dead_code)]
struct RequestServerBinding(Box<dyn std::any::Any + Send>);

// ━━ ActivatedRuntime ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// The fully-activated backend runtime.
///
/// Holds all playback actors, handler dispatch, optional network services,
/// and background maintenance tasks.  Dropping this struct without calling
/// [`shutdown`](ActivatedRuntime::shutdown) will log a warning.
#[allow(dead_code)]
pub struct ActivatedRuntime {
    /// Storage layer (passed through from `BootstrapLocal`).
    storage: StorageOwner,

    /// Music player controller — the root of all playback actors.
    music_player: MusicPlayerController,

    /// Network services (only present when sharing is enabled).
    network: Option<NetworkServices>,

    /// Global cancel token for background tasks.
    shutdown: CancellationToken,

    /// Background task handles (cleanup, heartbeat, sweep, reconnect, mDNS,
    /// TCP discovery, name-change callback).
    tasks: Vec<tokio::task::JoinHandle<()>>,

    /// Invoke handler task — awaited during shutdown to confirm frontend
    /// channel closure.
    ivk_handle: Option<tokio::task::JoinHandle<()>>,

    /// Endpoint server — only present when sharing network starts successfully.
    endpoint_server: Option<Arc<EndpointServer>>,

    /// Endpoint clock registry — only present when endpoint exists.
    endpoint_clock_registry: Option<ActorRef<EndpointClockRegistryMessage>>,

    /// Opaque holder for the iroh protocol router binding.
    /// Dropping this unregisters the HTTP/3 ALPN handler.
    _request_server: Option<RequestServerBinding>,

    /// Consumed once by the activation owner, after publishing full readiness.
    library_startup: Option<LibraryStartupWork>,
    scrape_scheduler: Arc<crate::handler::scrape::ScrapeScheduler>,
    publication_work: crate::resource_publication::PublicationWork,

    invoke_stop: CancellationToken,
    shutdown_requested: CancellationToken,
}

impl ActivatedRuntime {
    /// Start the activated runtime.
    ///
    /// This performs the full startup sequence currently in
    /// `backend::run()`: storage init, endpoint build, actor spawn,
    /// zone/device restore, handler construction, request server,
    /// and all background tasks.
    #[instrument(skip_all, fields(generation = input.activation_generation))]
    pub async fn start(
        input: ActivatedRuntimeInput,
    ) -> std::result::Result<ActivatedRuntimeStart, ActivatedRuntimeStartError> {
        let ActivatedRuntimeInput {
            storage,
            phase,
            emit_tx,
            ivk_rx,
            commercial_warning_presentation,
            activation_generation,
        } = input;
        let start_time = Instant::now();
        let _phase = phase; // consume the token
        info!(
            activation_generation,
            version = lianyin_local_ipc::APP_VERSION,
            "Starting ActivatedRuntime"
        );
        tracing::info!("[backend] Starting LianYin backend server...");

        let db = storage.app_db().clone();
        let publication_work = crate::resource_publication::PublicationWork::new(&db);
        let commercial_authorization = storage.commercial_authorization();

        // ── Phase 3: 确保主库存在 + 清理残留临时文件 ──
        let startup_recovery_root = init_default_library(&db);
        cleanup_hidden_musiclist_drafts(&db);
        trace_startup_milestone(StartupPhase::ActivatedDefaultLibraryReady, StartupOutcomeClass::Ok);

        // ── StartupGuard: all-or-nothing component tracking ──
        let mut guard = StartupGuard::new();
        macro_rules! try_startup {
            ($expr:expr) => {
                match $expr {
                    Ok(value) => value,
                    Err(error) => {
                        guard.rollback().await;
                        return Err(ActivatedRuntimeStartError::runtime_with_retry(
                            error, storage, ivk_rx,
                        ));
                    }
                }
            };
        }
        macro_rules! try_startup_without_retry {
            ($expr:expr) => {
                match $expr {
                    Ok(value) => value,
                    Err(error) => {
                        guard.rollback().await;
                        return Err(ActivatedRuntimeStartError::runtime(error));
                    }
                }
            };
        }

        // ── Read backend settings ──
        let settings = storage.app_db().get_backend_settings().unwrap_or_default();
        trace_startup_milestone(StartupPhase::ActivatedSettingsReady, StartupOutcomeClass::Ok);

        // ── Local identity / owner epoch are local runtime facts ──
        let local_identity = match db.get_auth_identity() {
            Ok(identity) => identity,
            Err(error) => {
                return Err(ActivatedRuntimeStartError::runtime_with_retry(error, storage, ivk_rx));
            }
        };
        let local_endpoint_id = local_identity.public_key.to_string();
        let endpoint_server_secret = local_identity.secret_key();
        let (owner_epoch, epoch_recovery_required) = match db.next_owner_epoch() {
            Ok(owner_epoch) => (owner_epoch, false),
            Err(error) => {
                tracing::error!(error = %error, "owner_epoch storage unhealthy; entering fail-closed mode");
                (0, true)
            }
        };
        trace_startup_milestone(StartupPhase::ActivatedIdentityReady, StartupOutcomeClass::Ok);

        // ── Create EmitSender ──
        let emit_sender = Arc::new(EmitSender { emt_tx: emit_tx });
        let emit_sender_clone = emit_sender.clone();

        // ── Network endpoint/router/discovery (only when sharing enabled) ──
        let (endpoint_server, endpoint_clock_registry, network, network_runtime_cell, network_status) =
            match crate::lifecycle::network::start_network_services(
                &settings,
                storage.app_db(),
                endpoint_server_secret,
                owner_epoch,
                epoch_recovery_required,
                &mut guard,
                crate::lifecycle::startup_deadline::StartupDeadline::activation_default(),
            )
            .await
            {
                NetworkStartupResult::Disabled { runtime_cell, status } => {
                    trace_startup_milestone(StartupPhase::ActivatedNetworkReady, StartupOutcomeClass::Skipped);
                    (None, None, None, runtime_cell, status)
                }
                NetworkStartupResult::Running {
                    endpoint_server,
                    endpoint_clock_registry,
                    services,
                    runtime_cell,
                    status,
                } => {
                    trace_startup_milestone(StartupPhase::ActivatedNetworkReady, StartupOutcomeClass::Ok);
                    (
                        Some(endpoint_server),
                        Some(endpoint_clock_registry),
                        Some(services),
                        runtime_cell,
                        status,
                    )
                }
                NetworkStartupResult::Failed { failure } => {
                    trace_startup_milestone(
                        StartupPhase::ActivatedNetworkReady,
                        StartupOutcomeClass::Failed(StartupFailureClass::ActivationRuntime),
                    );
                    // Keep the retry boundary explicit. Port resolution has no
                    // guard-owned components, while later network failures may
                    // have registered endpoint pieces with StartupGuard.
                    guard.rollback().await;
                    return Err(ActivatedRuntimeStartError::network_startup_with_retry(
                        failure, storage, ivk_rx,
                    ));
                }
                NetworkStartupResult::ActivationRuntimeFailed {
                    component,
                    technical_message,
                } => {
                    trace_startup_milestone(
                        StartupPhase::ActivatedNetworkReady,
                        StartupOutcomeClass::Failed(StartupFailureClass::ActivationRuntime),
                    );
                    guard.rollback().await;
                    return Err(ActivatedRuntimeStartError::activation_runtime_with_retry(
                        component,
                        technical_message,
                        storage,
                        ivk_rx,
                    ));
                }
                NetworkStartupResult::ActivationTimedOut { technical_message } => {
                    trace_startup_milestone(
                        StartupPhase::ActivatedNetworkReady,
                        StartupOutcomeClass::Failed(StartupFailureClass::ActivationRuntime),
                    );
                    return Err(ActivatedRuntimeStartError::ActivationTimedOut { technical_message });
                }
            };

        // ── Create MusicPlayerController ──
        tracing::info!("[backend] Creating MusicPlayerController...");
        let music_player_controller = try_startup!(
            MusicPlayerController::new()
                .await
                .inspect_err(|e| tracing::error!(error = ?e, "MusicPlayerController::new failed"))
        );
        guard.push(StartedComponent::MusicPlayerController(music_player_controller.clone()));

        #[cfg(test)]
        if let Some(test_control) = take_cleanup_blocked_startup_test_control(&local_endpoint_id) {
            let graph = try_startup!(
                music_player_controller
                    .configure_cleanup_blocked_startup_test(
                        test_control.zone_sender,
                        test_control.shutdown_probe_sender,
                        test_control.pending_spawn_cleanup_gate,
                    )
                    .await
            );
            let _ = test_control.graph_sender.send(graph);
        }

        // Runtime admission must be restored before any committed device snapshot,
        // Owner mutation, share-intent restoration, or Endpoint admission can open.
        let device_access_coordinator = Arc::new(DeviceAccessCoordinator::new());
        let owner_restore_bootstrap = try_startup!(
            db.load_owner_restore_bootstrap()
                .inspect_err(|e| tracing::error!(error = ?e, "load_owner_restore_bootstrap failed"))
        );
        device_access_coordinator.restore_admission_guards(&owner_restore_bootstrap);
        try_startup!(
            music_player_controller
                .configure_device_access_runtime(device_access_coordinator.clone(), db.clone())
                .await
                .inspect_err(|e| tracing::error!(error = ?e, "set_device_access_coordinator failed"))
        );
        for device_id in &owner_restore_bootstrap.fence_required_device_ids {
            let config = try_startup!(
                db.get_device_config(device_id.clone())
                    .and_then(|config| config.ok_or_else(|| anyhow::anyhow!("owner restore device missing")))
            );
            if let Err(error) = device_access_coordinator
                .finalize_auto_restore_fence(&db, device_id, config.share_revision)
                .await
            {
                tracing::warn!(device_id, ?error, "startup auto restore fence remains retryable");
            }
        }
        for (device_id, cleanup_generation) in owner_restore_bootstrap.revoking_devices.iter().cloned() {
            let report = music_player_controller
                .revoke_device_runtime(&device_id, cleanup_generation)
                .await;
            if !matches!(
                report,
                crate::music_player::types::DeviceRuntimeCleanupReport::Complete { .. }
            ) {
                tracing::warn!(
                    device_id,
                    ?cleanup_generation,
                    ?report,
                    "startup device runtime cleanup remains retryable"
                );
            }
        }

        // ── Set endpoint clock registry only when network endpoint exists ──
        if let Some(endpoint_clock_registry) = endpoint_clock_registry.clone() {
            try_startup!(
                music_player_controller
                    .set_endpoint_clock_registry(endpoint_clock_registry)
                    .await
                    .inspect_err(|e| tracing::error!(error = ?e, "set_endpoint_clock_registry failed"))
            );
        }

        // ── Restore local share intents ──
        let device_configs = try_startup!(
            db.get_all_device_configs()
                .inspect_err(|e| tracing::error!(error = ?e, "get_all_device_configs failed"))
        );

        try_startup!(
            music_player_controller
                .restore_local_share_intents(&device_configs)
                .await
                .inspect_err(|e| tracing::error!(error = ?e, "restore_local_share_intents failed"))
        );
        trace_startup_milestone(StartupPhase::ActivatedPlayerDevicesReady, StartupOutcomeClass::Ok);

        // ── Set emit_sender on ZoneManager / DeviceManager ──
        try_startup!(
            music_player_controller
                .set_emit_sender(emit_sender.clone())
                .await
                .inspect_err(|e| tracing::error!(error = ?e, "set_emit_sender failed"))
        );

        // ── Load zones (after set_emit_sender) ──
        if let Err(failure) = music_player_controller
            .load_zones()
            .await
            .inspect_err(|e| tracing::error!(error = ?e, "load_zones failed"))
        {
            let kind = failure.kind;
            let error = anyhow::Error::new(failure);
            guard.rollback().await;
            return match kind {
                crate::music_player::types::ZoneStartupLoadFailureKind::Retryable => {
                    Err(ActivatedRuntimeStartError::runtime_with_retry(error, storage, ivk_rx))
                }
                crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked => {
                    Err(ActivatedRuntimeStartError::runtime(error))
                }
            };
        }
        trace_startup_milestone(StartupPhase::ActivatedZonesReady, StartupOutcomeClass::Ok);

        let zone_configs = try_startup!(
            db.get_all_zone_configs()
                .inspect_err(|e| tracing::error!(error = ?e, "restore queue workspaces failed"))
        );
        let queue_working_order_runtime =
            crate::queue_working_order::QueueWorkingOrderRuntime::from_persisted_workspaces(
                zone_configs.into_iter().filter_map(|config| config.workspace_state),
            );

        // ── Start device monitoring ──
        try_startup!(
            music_player_controller
                .start_device_monitoring()
                .await
                .inspect_err(|e| tracing::error!(error = ?e, "start_device_monitoring failed"))
        );

        // ── Relay store ──
        let relay_store = crate::handler::relay::RemoteStreamRelayStore::new();

        // ── Inject EndpointServer + relay store into DeviceManager when remote sharing is live ──
        if let Some(endpoint_server) = endpoint_server.clone() {
            try_startup!(
                music_player_controller
                    .set_endpoint_server(endpoint_server, relay_store.clone())
                    .await
                    .inspect_err(|e| tracing::error!(error = ?e, "set_endpoint_server failed"))
            );
        }
        tracing::info!("[backend] Core services ready, spawning InvokeHandler...");

        // ── Clone handles for background tasks ──
        let music_player_controller_for_shutdown = music_player_controller.clone();
        let music_player_controller_for_session_cleanup = music_player_controller.clone();
        let handler_for_access_cleanup;
        #[cfg(not(feature = "local-preview"))]
        let music_player_controller_for_network_tasks = music_player_controller.clone();
        #[cfg(not(feature = "local-preview"))]
        let db_for_network_tasks = db.clone();

        // ── Scrape scheduler ──
        let cancel_token = CancellationToken::new();
        let scrape_scheduler = crate::handler::scrape::ScrapeScheduler::new(
            db.clone(),
            emit_sender.clone(),
            cancel_token.clone(),
            Some(music_player_controller.clone()),
        );
        try_startup!(scrape_scheduler.prepare().await);
        trace_startup_milestone(StartupPhase::ActivatedCatalogPrepared, StartupOutcomeClass::Ok);

        let cover_download = Arc::new(crate::handler::cover_download::CoverDownloadManager::new(
            emit_sender.clone(),
        ));

        // ── Construct Handler ──
        let handler = Arc::new(Handler::new_with_commercial_authorization(
            db,
            endpoint_server.clone(),
            network_runtime_cell,
            local_endpoint_id,
            owner_epoch,
            emit_sender,
            music_player_controller,
            queue_working_order_runtime,
            device_access_coordinator,
            relay_store,
            crate::pending_requests::PendingRequestStore::new(),
            scrape_scheduler.clone(),
            cover_download,
            crate::handler::RemoteLibraryReadRuntime::default(),
            crate::handler::new_lyrics_auth_epoch_runtime(),
            commercial_authorization.clone(),
        ));

        try_startup_without_retry!(
            handler
                .music_player_controller
                .configure_device_runtime_cleanup_retry_handler((*handler).clone())
                .await
                .map_err(|error| {
                    tracing::error!(error = %error, "configure device runtime cleanup retry handler failed");
                    error
                })
        );

        // ── set_endpoint_clock_registry on DeviceAccessCoordinator ──
        if let Some(endpoint_clock_registry) = endpoint_clock_registry.clone() {
            handler
                .device_access_coordinator
                .set_endpoint_clock_registry(endpoint_clock_registry);
        }

        handler_for_access_cleanup = handler.clone();

        // ── Inject Handler weak ref into EndpointServer ──
        if let Some(endpoint_server) = endpoint_server.as_ref() {
            endpoint_server.set_handler(Arc::downgrade(&handler));
            try_startup_without_retry!(
                handler
                    .music_player_controller
                    .refresh_selected_zone_observation()
                    .await
            );
            try_startup_without_retry!(
                handler
                    .music_player_controller
                    .flush_committed_snapshot_ready_notification()
                    .await
                    .map_err(|error| {
                        tracing::error!(error = %error, "flush committed device snapshot notification failed");
                        error
                    })
            );
        }

        #[cfg(feature = "local-preview")]
        let _ = commercial_warning_presentation;
        #[cfg(not(feature = "local-preview"))]
        commercial_authorization.configure_assisted_activation_helper(
            commercial_warning_presentation == CommercialWarningPresentation::Gui,
        );
        let capture_restore = lianyin_share::structs::audio_input::AudioSourceKind::SystemAudio
            .is_available()
            .then(|| (handler.clone(), handler.music_player_controller.request_sequence()));

        // ── Build request router only when endpoint exists ──
        #[cfg(feature = "local-preview")]
        let request_server_binding = None;
        #[cfg(not(feature = "local-preview"))]
        let request_server_binding = endpoint_server.as_ref().map(|endpoint_server| {
            let request_server =
                crate::request_handler::serve_peer_requests(endpoint_server.endpoint.clone(), handler.clone());
            RequestServerBinding(Box::new(request_server))
        });

        // Library updates are owned by this runtime, but start after the
        // activation coordinator has published the complete success result.
        let library_startup = LibraryStartupWork::new(handler.clone(), startup_recovery_root);

        #[cfg(not(feature = "local-preview"))]
        let relationship_convergence_handle = tokio::spawn(
            crate::handler::relationship_convergence::run_relationship_convergence_loop(
                handler.clone(),
                cancel_token.clone(),
            ),
        );

        // Pending relationship cleanup belongs to the full build that owns the grants.
        #[cfg(not(feature = "local-preview"))]
        let runtime_cleanup_handle = tokio::spawn(crate::handler::runtime_cleanup::run_runtime_cleanup_loop(
            handler.clone(),
            cancel_token.clone(),
        ));

        let catalog_updates = handler.favorite_sync_runtime.clone();
        let catalog_update_shutdown = cancel_token.clone();
        let catalog_update_handle = tokio::spawn(async move {
            catalog_update_shutdown.cancelled().await;
            catalog_updates.shutdown_catalog_updates().await;
        });

        // ── InvokeHandler ──
        let invoke_stop = CancellationToken::new();
        let shutdown_requested = handler.shutdown_requested.clone();
        let ivk_handle = tokio::spawn(InvokeHandler::run(
            ivk_rx,
            handler,
            invoke_stop.clone(),
            shutdown_requested.clone(),
        ));
        trace_startup_milestone(StartupPhase::ActivatedHandlersReady, StartupOutcomeClass::Ok);
        let ct = cancel_token.clone();
        let device_access_for_cleanup = handler_for_access_cleanup.device_access_coordinator.clone();
        let _network_for_cleanup = handler_for_access_cleanup.network.clone();

        let cleanup_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
            #[cfg(not(feature = "local-preview"))]
            let mut last_relay_cleanup = Instant::now();
            loop {
                tokio::select! {
                    _ = ct.cancelled() => break,
                    _ = interval.tick() => {}
                }
                #[cfg(not(feature = "local-preview"))]
                let now = Instant::now();

                let expired_claims = device_access_for_cleanup.take_expired_pending_claims().await;
                if !expired_claims.is_empty() {
                    handler_for_access_cleanup
                        .finalize_pending_claims_resolution(
                            expired_claims,
                            lianyin_share::structs::request::ClaimRequestResolutionKind::Expired,
                        )
                        .await;
                }

                handler_for_access_cleanup.reconcile_local_device_access_state().await;

                // Retry only sessions that already hold an exact Releasing
                // cleanup fence. This closes transient cleanup failures without
                // touching a later Active session for the same endpoint.
                device_access_for_cleanup
                    .retry_releasing_sessions(&music_player_controller_for_session_cleanup)
                    .await;

                // 清理过期设备会话
                device_access_for_cleanup
                    .cleanup_idle_sessions(
                        &music_player_controller_for_session_cleanup,
                        std::time::Duration::from_secs(3600),
                    )
                    .await;

                // 清理过期 relay grants
                #[cfg(not(feature = "local-preview"))]
                if now.duration_since(last_relay_cleanup) >= std::time::Duration::from_secs(300) {
                    let removed = handler_for_access_cleanup.relay_store.cleanup_expired().await;
                    if removed > 0 {
                        tracing::debug!(removed, "Cleaned up expired relay grants");
                    }
                    last_relay_cleanup = now;
                }
            }
        });

        let elapsed = start_time.elapsed();
        tracing::info!(?elapsed, "LianYin backend server running");

        // ── Start network background tasks (mDNS, TCP discovery, etc.) ──
        #[cfg(not(feature = "local-preview"))]
        let mut network = network;
        #[cfg(not(feature = "local-preview"))]
        if let Some(ref mut net) = network {
            net.start_background_tasks(
                emit_sender_clone.clone(),
                music_player_controller_for_network_tasks,
                db_for_network_tasks,
            );
        }

        // ── Commit StartupGuard ──
        guard.commit();

        let mut tasks = vec![cleanup_handle, catalog_update_handle];
        #[cfg(not(feature = "local-preview"))]
        tasks.extend([runtime_cleanup_handle, relationship_convergence_handle]);
        emit_sender_clone
            .commercial_authorization_changed(commercial_authorization.display_projection())
            .await;
        if let Some((capture_handler, capture_sequence)) = capture_restore {
            let capture_shutdown = cancel_token.clone();
            tasks.push(tokio::spawn(async move {
                capture_handler
                    .run_local_audio_capture(capture_sequence, capture_shutdown)
                    .await;
            }));
        }
        #[cfg(not(feature = "local-preview"))]
        {
            tasks.push(spawn_assisted_activation_updates(
                commercial_authorization.clone(),
                emit_sender_clone.clone(),
                cancel_token.clone(),
            ));
            let commercial_emit_sender = emit_sender_clone.clone();
            let commercial_shutdown = cancel_token.clone();
            tasks.push(spawn_post_commit_commercial_status_convergence(
                network_status.clone(),
                commercial_authorization,
                commercial_emit_sender,
                commercial_warning_presentation,
                commercial_shutdown,
            ));
        }

        Ok(ActivatedRuntimeStart {
            runtime: ActivatedRuntime {
                storage,
                music_player: music_player_controller_for_shutdown,
                network,
                shutdown: cancel_token,
                tasks,
                ivk_handle: Some(ivk_handle),
                endpoint_server,
                endpoint_clock_registry,
                _request_server: request_server_binding,
                library_startup: Some(library_startup),
                scrape_scheduler,
                publication_work,
                invoke_stop,
                shutdown_requested,
            },
            network_status,
        })
    }

    pub(crate) fn start_library_work(&mut self) {
        self.publication_work.start(self.storage.app_db().clone());
        if let Some(startup) = self.library_startup.take() {
            self.tasks.extend(startup.start(self.shutdown.clone()));
        }
    }

    /// Observe backend-originated exit or an unexpected end of Invoke.
    /// Hosts initiate normal shutdown through their own request signal.
    pub async fn wait_for_shutdown_request(&mut self) {
        if let Some(handle) = &mut self.ivk_handle {
            let joined = tokio::select! {
                _ = self.shutdown_requested.cancelled() => return,
                result = handle => result,
            };
            self.ivk_handle.take();
            if let Err(error) = joined {
                warn!(%error, "Invoke task ended before the app requested shutdown");
            }
        }
    }

    pub fn cancel_disposable_invokes(&self) {
        self.shutdown_requested.cancel();
    }

    /// Stop new calls, settle accepted application work and close the owned
    /// background services before returning storage to the process host.
    #[instrument(skip_all)]
    pub async fn shutdown(mut self) -> StorageOwner {
        const TASK_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
        const ENDPOINT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

        self.cancel_disposable_invokes();
        self.invoke_stop.cancel();
        if let Some(handle) = self.ivk_handle.take()
            && let Err(error) = handle.await
        {
            warn!(%error, "Invoke task failed during shutdown");
        }
        let mut runtime = self;

        // ── Cancel and reap all background tasks in parallel ──
        runtime.shutdown.cancel();
        if let Some(endpoint) = &runtime.endpoint_server {
            endpoint.network_cancel.cancel();
        }

        let tasks = std::mem::take(&mut runtime.tasks);
        join_all(tasks.into_iter().map(|mut task| async move {
            match tokio::time::timeout(TASK_JOIN_TIMEOUT, &mut task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    warn!(error = %error, "Background task join failed during shutdown");
                }
                Err(_) => {
                    warn!("Background task did not stop after cancellation; aborting");
                    task.abort();
                    let _ = task.await;
                }
            }
        }))
        .await;

        runtime.scrape_scheduler.drain_root_scans().await;

        // ── Stop playback actors ──
        info!("Shutting down MusicPlayer actor system...");
        match runtime.music_player.shutdown().await {
            Ok(()) => {
                info!("MusicPlayer actor system shut down");
            }
            Err(error) => {
                warn!(error = %error, "MusicPlayerController shutdown returned error");
            }
        }

        runtime.scrape_scheduler.drain_playback_observations().await;
        runtime.publication_work.shutdown().await;

        if let Some(endpoint_clock_registry) = runtime.endpoint_clock_registry.take()
            && let Err(error) = endpoint_clock_registry
                .stop_and_wait(Some("backend shutdown".to_string()), Some(Duration::from_millis(100)))
                .await
        {
            warn!(%error, "Endpoint clock registry did not stop before network shutdown");
        }

        // Release any remaining audio producers. The host still joins its
        // blocking workers when it drops the Tokio runtime.
        crate::music_player::sync::stop_registry::stop_all_registered();

        // ── Close network (endpoint + background tasks + TCP discovery) ──
        if let Some(network) = runtime.network.take() {
            network.shutdown().await;
        }

        if let Some(endpoint_server) = runtime.endpoint_server.take()
            && let Err(_) = tokio::time::timeout(ENDPOINT_CLOSE_TIMEOUT, endpoint_server.endpoint.close()).await
        {
            warn!("Endpoint close timed out during shutdown");
        }

        info!("Backend runtime services stopped");
        runtime.storage
    }

    /// Borrow the inner [`StorageOwner`]'s [`AppDb`].
    pub fn db(&self) -> &crate::db::AppDb {
        self.storage.app_db()
    }
}

#[cfg(not(feature = "local-preview"))]
include!("activated/private/commercial.rs");

// ━━ StartupGuard ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Tracks components started during activation.
///
/// Accumulates [`StartedComponent`] values in start order.  On failure,
/// [`rollback`](StartupGuard::rollback) stops them in reverse order.
/// On success, [`commit`](StartupGuard::commit) transfers ownership.
///
/// If dropped without commit or rollback, an error is logged.
#[allow(dead_code)]
pub(crate) struct StartupGuard {
    components: Vec<StartedComponent>,
    committed: bool,
}

impl StartupGuard {
    pub(crate) fn new() -> Self {
        Self {
            components: Vec::new(),
            committed: false,
        }
    }

    /// Register a successfully-started component.
    pub(crate) fn push(&mut self, component: StartedComponent) {
        self.components.push(component);
    }

    /// Commit: transfer ownership of all components to the caller.
    ///
    /// After this, [`Drop`] will not call [`rollback`](StartupGuard::rollback).
    pub(crate) fn commit(mut self) -> Vec<StartedComponent> {
        self.committed = true;
        std::mem::take(&mut self.components)
    }

    /// Roll back: stop all components in reverse start order.
    #[allow(dead_code)]
    pub(crate) async fn rollback(&mut self) {
        while let Some(component) = self.components.pop() {
            component.cleanup().await;
        }
    }
}

impl Drop for StartupGuard {
    fn drop(&mut self) {
        if !self.committed && !self.components.is_empty() {
            tracing::error!(
                count = self.components.len(),
                "StartupGuard dropped without commit or rollback — components may leak"
            );
        }
    }
}

// ━━ StartedComponent ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// A component started during activation, tracked for rollback.
#[allow(dead_code)]
pub(crate) enum StartedComponent {
    /// An `EndpointServer` (close endpoint on rollback).
    EndpointServer(Arc<EndpointServer>),
    /// A `MusicPlayerController` (shutdown actors on rollback).
    MusicPlayerController(MusicPlayerController),
    /// An `EndpointClockRegistry` actor (stop on rollback).
    EndpointClockRegistry(ActorRef<EndpointClockRegistryMessage>),
}

impl StartedComponent {
    /// Clean up this component (called during rollback).
    #[allow(dead_code)]
    async fn cleanup(self) {
        match self {
            StartedComponent::EndpointServer(es) => {
                es.endpoint.close().await;
            }
            StartedComponent::MusicPlayerController(mpc) => {
                if let Err(e) = mpc.shutdown().await {
                    tracing::warn!(error = %e, "MusicPlayerController rollback shutdown error");
                }
            }
            StartedComponent::EndpointClockRegistry(ecr) => {
                ecr.stop(Some("activation rollback".into()));
            }
        }
    }
}

// ━━ Initialization helpers ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

use crate::db::AppDb;
use crate::music_player::EndpointClockRegistryMessage;

fn init_default_library(db: &AppDb) -> Option<String> {
    let data_dir = lianyin_share::data_dir();
    let library_path = data_dir.join("library");
    init_default_library_at(db, &library_path)
}

fn init_default_library_at(db: &AppDb, library_path: &std::path::Path) -> Option<String> {
    let tmp_dir = library_path.join(".tmp");

    let has_default = db.find_default_library().ok().flatten().is_some();
    let mut created_root_library_id = None;

    if !has_default {
        if let Err(e) = std::fs::create_dir_all(&tmp_dir) {
            tracing::warn!(error = %e, "Failed to create default library directories");
            return None;
        }

        let lib = build_default_library(library_path);
        if let Err(e) = db.create_library(&lib) {
            tracing::warn!(error = %e, "Failed to create default library");
        } else {
            tracing::info!(library_id = %lib.meta.id, path = %lib.meta.path, "Created default library");
            created_root_library_id = Some(lib.meta.id.clone());
        }
    }

    // Complete-copy recovery owns persisted parts after storage readiness.
    // Never unlink acquisition files here before that owner can inspect receipts.

    created_root_library_id
}

fn build_default_library(library_path: &std::path::Path) -> lianyin_share::structs::library::Library {
    use lianyin_share::structs::library::{Library, LibraryMeta, LibraryPrivate};

    Library {
        meta: LibraryMeta {
            id: uuid::Uuid::now_v7().to_string(),
            path: lianyin_share::normalize_path(library_path),
            name: "主库".to_string(),
            cover_hash: String::new(),
        },
        private: LibraryPrivate {
            enabled: true,
            is_default: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn cleanup_hidden_musiclist_drafts(db: &AppDb) {
    match db.cleanup_hidden_musiclist_drafts() {
        Ok(0) => {}
        Ok(deleted) => {
            tracing::info!(deleted, "Cleaned up hidden musiclist drafts on startup");
        }
        Err(error) => {
            tracing::warn!(error = %error, "Failed to clean up hidden musiclist drafts on startup");
        }
    }
}

#[cfg(test)]
mod default_library_tests {
    use super::{AppDb, init_default_library_at};

    #[test]
    fn default_library_path_is_normalized() {
        let temp_dir = tempfile::tempdir().unwrap();
        let library_root = temp_dir.path().join("library");
        let expected_path = library_root.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();

        let created_id = init_default_library_at(&db, &library_root).expect("default library must be created");

        let library = db.find_default_library().unwrap().unwrap();
        assert_eq!(library.meta.id, created_id);
        assert_eq!(library.meta.path, expected_path);
        assert!(library.private.is_default);
        assert!(db.find_library_by_path(&library_root).unwrap().is_some());

        drop(db);
        temp_dir.close().unwrap();
    }
}
