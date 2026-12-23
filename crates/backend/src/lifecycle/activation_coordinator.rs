use anyhow::{Result, anyhow};
use lianyin_share::startup_diagnostics::{
    StartupFailureClass, StartupOutcomeClass, StartupPhase, trace_startup_milestone,
};
use lianyin_share::structs::{
    bootstrap::{
        SetupPermissionEffectiveStatus, SetupPermissionKind, SetupPermissionState, SetupPlatformPermissionStatus,
        StartupRecoveryCommand, StartupRecoveryResult,
    },
    emit::Emt,
    invoke::Ivk,
    lifecycle::{
        ActivationRuntimeFailureComponent, AppLifecycle, BlockingStartupError, BlockingStartupErrorKind, NetworkStatus,
        StartupRecoveryAction,
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "ios")]
pub mod apple_network;
#[cfg(target_os = "android")]
use std::sync::mpsc::Receiver as StdReceiver;
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tracing::{error, info, instrument, warn};

use crate::lifecycle::{
    activated::{ActivatedRuntime, ActivatedRuntimeStartError, ActivationRetryContext},
    startup_error,
    storage::StorageOwner,
};

pub use crate::lifecycle::startup_error::ActivationOrigin;

#[cfg(target_os = "android")]
pub type AndroidBackendGate = StdReceiver<()>;

#[cfg(not(target_os = "android"))]
pub type AndroidBackendGate = ();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommercialWarningPresentation {
    Gui,
    Silent,
}

pub struct ActivationCoordinatorInput {
    pub storage: Option<StorageOwner>,
    pub ivk_rx: Option<Receiver<Ivk>>,
    pub emit_tx: UnboundedSender<Emt>,
    pub android_gate: Option<AndroidBackendGate>,
    pub generation: u64,
    pub origin: ActivationOrigin,
    pub commercial_warning_presentation: CommercialWarningPresentation,
}

pub enum ActivationOutcome {
    Activated {
        runtime: ActivatedRuntime,
    },
    BlockingError {
        error: BlockingStartupError,
        storage: Option<StorageOwner>,
        ivk_rx: Option<Receiver<Ivk>>,
        retry_reopen_required: bool,
    },
}

type RuntimePermissionRecoveryRef = Arc<dyn RuntimePermissionRecovery>;

#[cfg(test)]
type CommercialWarningPresentationProbe = Arc<std::sync::Mutex<Vec<CommercialWarningPresentation>>>;

#[async_trait::async_trait]
pub(crate) trait RuntimePermissionRecovery: Send + Sync {
    fn can_request_permission(&self, kind: SetupPermissionKind) -> bool;
    fn can_open_system_settings(&self, kind: SetupPermissionKind) -> bool;
    fn request_permission(&self, kind: SetupPermissionKind) -> Result<()>;
    fn open_system_settings(&self, kind: SetupPermissionKind) -> Result<()>;
    async fn query_permission_status(&self, kind: SetupPermissionKind)
    -> Result<Option<SetupPlatformPermissionStatus>>;
}

#[derive(Clone)]
pub struct ActivationCoordinator {
    runtime_permission_recovery: RuntimePermissionRecoveryRef,
    ignore_local_network: Arc<AtomicBool>,
    #[cfg(test)]
    commercial_warning_presentation_probe: Option<CommercialWarningPresentationProbe>,
}

impl Default for ActivationCoordinator {
    fn default() -> Self {
        Self {
            runtime_permission_recovery: Arc::new(DefaultRuntimePermissionRecovery),
            // This only bypasses the peer startup prerequisite. It does not
            // grant a platform permission or change the full build's record.
            ignore_local_network: Arc::new(AtomicBool::new(cfg!(feature = "local-preview"))),
            #[cfg(test)]
            commercial_warning_presentation_probe: None,
        }
    }
}

impl ActivationCoordinator {
    #[cfg(test)]
    pub(crate) fn with_runtime_permission_recovery(runtime_permission_recovery: RuntimePermissionRecoveryRef) -> Self {
        Self {
            runtime_permission_recovery,
            ignore_local_network: Arc::default(),
            commercial_warning_presentation_probe: None,
        }
    }

    #[cfg(test)]
    fn with_commercial_warning_presentation_probe(mut self, probe: CommercialWarningPresentationProbe) -> Self {
        self.commercial_warning_presentation_probe = Some(probe);
        self
    }
}

impl ActivationCoordinator {
    #[instrument(skip_all, fields(generation = input.generation, origin = ?input.origin))]
    pub async fn activate(&self, input: ActivationCoordinatorInput) -> ActivationOutcome {
        #[cfg(test)]
        if let Some(probe) = &self.commercial_warning_presentation_probe {
            probe
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(input.commercial_warning_presentation);
        }
        let ActivationCoordinatorInput {
            storage,
            ivk_rx,
            emit_tx,
            android_gate,
            generation,
            origin,
            commercial_warning_presentation,
        } = input;
        trace_startup_milestone(StartupPhase::ActivationCoordinatorStarted, StartupOutcomeClass::Ok);

        let Some(storage) = storage else {
            trace_startup_milestone(
                StartupPhase::ActivationGateReady,
                StartupOutcomeClass::Failed(StartupFailureClass::ActivationInput),
            );
            let mut error = startup_error::activation_runtime_failed(
                origin,
                generation,
                ActivationRuntimeFailureComponent::Other {
                    component: "ActivationCoordinatorInput::storage".to_string(),
                },
                "Activation requested without StorageOwner".to_string(),
            );
            keep_only_exit_recovery_action(&mut error);
            emit_blocking_error(&emit_tx, &error);
            return ActivationOutcome::BlockingError {
                error,
                storage: None,
                ivk_rx,
                retry_reopen_required: true,
            };
        };

        let Some(ivk_rx) = ivk_rx else {
            trace_startup_milestone(
                StartupPhase::ActivationGateReady,
                StartupOutcomeClass::Failed(StartupFailureClass::ActivationInput),
            );
            let mut error = startup_error::activation_runtime_failed(
                origin,
                generation,
                ActivationRuntimeFailureComponent::Other {
                    component: "ActivationCoordinatorInput::ivk_rx".to_string(),
                },
                "Activation requested without Invoke receiver".to_string(),
            );
            keep_only_exit_recovery_action(&mut error);
            emit_blocking_error(&emit_tx, &error);
            return ActivationOutcome::BlockingError {
                error,
                storage: Some(storage),
                ivk_rx: None,
                retry_reopen_required: true,
            };
        };

        if let Some(error) = wait_for_android_backend_gate(android_gate, origin, generation).await {
            trace_startup_milestone(
                StartupPhase::ActivationGateReady,
                StartupOutcomeClass::Failed(StartupFailureClass::ActivationGate),
            );
            emit_blocking_error(&emit_tx, &error);
            return ActivationOutcome::BlockingError {
                error,
                storage: Some(storage),
                ivk_rx: Some(ivk_rx),
                retry_reopen_required: false,
            };
        }

        let missing = refresh_runtime_permissions(
            &storage,
            self.runtime_permission_recovery.as_ref(),
            self.ignore_local_network.load(Ordering::Relaxed),
        )
        .await;
        if !missing.is_empty() {
            trace_startup_milestone(
                StartupPhase::ActivationGateReady,
                StartupOutcomeClass::Failed(StartupFailureClass::ActivationGate),
            );
            let mut error = startup_error::required_runtime_permissions_missing(
                origin,
                generation,
                missing,
                "Required runtime permissions are not satisfied in persisted setup state".to_string(),
            );
            apply_runtime_permission_recovery_capability(
                &mut error,
                self.runtime_permission_recovery.as_ref(),
                commercial_warning_presentation,
            );
            emit_blocking_error(&emit_tx, &error);
            return ActivationOutcome::BlockingError {
                error,
                storage: Some(storage),
                ivk_rx: Some(ivk_rx),
                retry_reopen_required: false,
            };
        }
        trace_startup_milestone(StartupPhase::ActivationGateReady, StartupOutcomeClass::Ok);

        // Do not wrap the whole activation future in tokio::time::timeout here:
        // ActivatedRuntime::start is not cancel-safe as a single future. Total
        // activation timeout must be introduced inside cancel-safe startup steps
        // that still run StartupGuard rollback before returning.
        match crate::run_activated(
            storage,
            emit_tx.clone(),
            ivk_rx,
            commercial_warning_presentation,
            generation,
        )
        .await
        {
            Ok(mut startup) => {
                emit_activation_success(&emit_tx, startup.network_status.clone());
                startup.runtime.start_library_work();
                info!(generation, ?origin, "Activated runtime started");
                ActivationOutcome::Activated {
                    runtime: startup.runtime,
                }
            }
            Err(error) => {
                let mapped = map_activated_runtime_error_for_blocking_host(error, origin, generation);
                emit_blocking_error(&emit_tx, &mapped.error);
                ActivationOutcome::BlockingError {
                    error: mapped.error,
                    storage: mapped.storage,
                    ivk_rx: mapped.ivk_rx,
                    retry_reopen_required: mapped.retry_reopen_required,
                }
            }
        }
    }
}

struct BlockingActivationError {
    error: BlockingStartupError,
    storage: Option<StorageOwner>,
    ivk_rx: Option<Receiver<Ivk>>,
    retry_reopen_required: bool,
}

fn map_activated_runtime_error_for_blocking_host(
    error: ActivatedRuntimeStartError,
    origin: ActivationOrigin,
    generation: u64,
) -> BlockingActivationError {
    match error {
        ActivatedRuntimeStartError::ActivationTimedOut { technical_message } => {
            let mut error = startup_error::activation_timed_out(origin, generation, technical_message);
            keep_only_exit_recovery_action(&mut error);
            BlockingActivationError {
                error,
                storage: None,
                ivk_rx: None,
                retry_reopen_required: true,
            }
        }
        ActivatedRuntimeStartError::NetworkStartup { failure, retry } => {
            let (storage, ivk_rx, retry_reopen_required) = activation_retry_parts(retry);
            let mut error = startup_error::network_startup_failed(
                origin,
                generation,
                failure.operation,
                failure.port,
                failure.reason,
                failure.technical_message,
            );
            if !has_complete_retry_context(&storage, &ivk_rx, retry_reopen_required) {
                keep_only_exit_recovery_action(&mut error);
            }
            BlockingActivationError {
                error,
                storage,
                ivk_rx,
                retry_reopen_required,
            }
        }
        ActivatedRuntimeStartError::ActivationRuntime {
            component,
            technical_message,
            retry,
        } => {
            let (storage, ivk_rx, retry_reopen_required) = activation_retry_parts(retry);
            let mut error = startup_error::activation_runtime_failed(origin, generation, component, technical_message);
            if !has_complete_retry_context(&storage, &ivk_rx, retry_reopen_required) {
                keep_only_exit_recovery_action(&mut error);
            }
            BlockingActivationError {
                error,
                storage,
                ivk_rx,
                retry_reopen_required,
            }
        }
        ActivatedRuntimeStartError::Runtime { error, retry } => {
            let (storage, ivk_rx, retry_reopen_required) = activation_retry_parts(retry);
            let mut error = startup_error::activation_runtime_failed(
                origin,
                generation,
                ActivationRuntimeFailureComponent::Other {
                    component: "ActivatedRuntime::start".to_string(),
                },
                error.to_string(),
            );
            if !has_complete_retry_context(&storage, &ivk_rx, retry_reopen_required) {
                keep_only_exit_recovery_action(&mut error);
            }
            BlockingActivationError {
                error,
                storage,
                ivk_rx,
                retry_reopen_required,
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn cleanup_blocked_maps_to_exit_only(error: ActivatedRuntimeStartError) -> bool {
    let mapped = map_activated_runtime_error_for_blocking_host(error, ActivationOrigin::CompletedSetup, 1);
    mapped.storage.is_none()
        && mapped.ivk_rx.is_none()
        && mapped.error.recovery_actions == vec![StartupRecoveryAction::Exit]
}

fn activation_retry_parts(
    retry: Option<ActivationRetryContext>,
) -> (Option<StorageOwner>, Option<Receiver<Ivk>>, bool) {
    match retry {
        Some(retry) => (Some(retry.storage), Some(retry.ivk_rx), false),
        None => (None, None, true),
    }
}

fn has_complete_retry_context(
    storage: &Option<StorageOwner>,
    ivk_rx: &Option<Receiver<Ivk>>,
    retry_reopen_required: bool,
) -> bool {
    !retry_reopen_required && storage.is_some() && ivk_rx.is_some()
}

fn keep_only_exit_recovery_action(error: &mut BlockingStartupError) {
    error.recovery_actions = vec![StartupRecoveryAction::Exit];
}

pub enum StartupRecoveryCommandEffect {
    Blocked {
        error: BlockingStartupError,
        reply: StartupRecoveryResult,
    },
    Activated {
        runtime: ActivatedRuntime,
        reply: StartupRecoveryResult,
    },
    Exiting {
        storage: Option<StorageOwner>,
        ivk_rx: Option<Receiver<Ivk>>,
        reply: StartupRecoveryResult,
    },
}

pub struct ActivationRecoveryController {
    coordinator: ActivationCoordinator,
    runtime_permission_recovery: RuntimePermissionRecoveryRef,
    storage: Option<StorageOwner>,
    ivk_rx: Option<Receiver<Ivk>>,
    emit_tx: UnboundedSender<Emt>,
    generation: u64,
    origin: ActivationOrigin,
    commercial_warning_presentation: CommercialWarningPresentation,
}

impl ActivationRecoveryController {
    pub fn new(
        coordinator: ActivationCoordinator,
        storage: Option<StorageOwner>,
        ivk_rx: Option<Receiver<Ivk>>,
        emit_tx: UnboundedSender<Emt>,
        generation: u64,
        origin: ActivationOrigin,
        commercial_warning_presentation: CommercialWarningPresentation,
    ) -> Self {
        let runtime_permission_recovery = coordinator.runtime_permission_recovery.clone();
        Self {
            coordinator,
            runtime_permission_recovery,
            storage,
            ivk_rx,
            emit_tx,
            generation,
            origin,
            commercial_warning_presentation,
        }
    }

    #[cfg(test)]
    fn new_with_runtime_permission_recovery(
        coordinator: ActivationCoordinator,
        storage: Option<StorageOwner>,
        ivk_rx: Option<Receiver<Ivk>>,
        emit_tx: UnboundedSender<Emt>,
        generation: u64,
        origin: ActivationOrigin,
        commercial_warning_presentation: CommercialWarningPresentation,
        runtime_permission_recovery: RuntimePermissionRecoveryRef,
    ) -> Self {
        Self {
            coordinator,
            runtime_permission_recovery,
            storage,
            ivk_rx,
            emit_tx,
            generation,
            origin,
            commercial_warning_presentation,
        }
    }

    #[instrument(skip_all, fields(generation = self.generation, command = ?command))]
    pub async fn handle_command(&mut self, command: StartupRecoveryCommand) -> Result<StartupRecoveryCommandEffect> {
        match command {
            StartupRecoveryCommand::RetryActivation => self.retry_activation().await,
            StartupRecoveryCommand::IgnoreLocalNetworkPermission => {
                self.ensure_complete_retry_context()?;
                if self.commercial_warning_presentation != CommercialWarningPresentation::Gui {
                    return Err(anyhow!("Local network permission can only be ignored in the GUI"));
                }
                self.coordinator.ignore_local_network.store(true, Ordering::Relaxed);
                self.retry_activation().await
            }
            StartupRecoveryCommand::EditPort { port } => {
                self.persist_edit_port(port)?;
                self.retry_activation().await
            }
            StartupRecoveryCommand::RequestPermission { kind } => self.request_permission(kind).await,
            StartupRecoveryCommand::OpenSystemSettings { kind } => self.open_system_settings(kind).await,
            StartupRecoveryCommand::Exit => Ok(StartupRecoveryCommandEffect::Exiting {
                storage: self.storage.take(),
                ivk_rx: self.ivk_rx.take(),
                reply: StartupRecoveryResult::Exiting,
            }),
        }
    }

    fn persist_edit_port(&self, port: Option<u16>) -> Result<()> {
        self.ensure_complete_retry_context()?;
        let Some(storage) = self.storage.as_ref() else {
            return Err(anyhow!("cannot edit startup listen port without retryable storage"));
        };
        let db = storage.app_db();
        let mut settings = db.get_backend_settings()?;
        settings.set_listen_port(port);
        db.set_backend_settings(&settings)?;
        info!(?port, "Startup recovery listen port updated");
        Ok(())
    }

    fn ensure_complete_retry_context(&self) -> Result<()> {
        if self.storage.is_some() && self.ivk_rx.is_some() {
            return Ok(());
        }
        Err(anyhow!("activation retry context is unavailable"))
    }

    async fn request_permission(&mut self, kind: SetupPermissionKind) -> Result<StartupRecoveryCommandEffect> {
        self.ensure_complete_retry_context()?;
        if !self.runtime_permission_recovery.can_request_permission(kind) {
            return Err(anyhow!("startup permission request is not supported for {kind:?}"));
        }
        self.runtime_permission_recovery.request_permission(kind)?;
        self.refresh_permissions_then_retry_or_block().await
    }

    async fn open_system_settings(&mut self, kind: SetupPermissionKind) -> Result<StartupRecoveryCommandEffect> {
        self.ensure_complete_retry_context()?;
        if !self.runtime_permission_recovery.can_open_system_settings(kind) {
            return Err(anyhow!("startup permission settings are not supported for {kind:?}"));
        }
        self.runtime_permission_recovery.open_system_settings(kind)?;
        #[cfg(target_os = "ios")]
        {
            return Ok(self.missing_permissions_effect(vec![kind]));
        }
        #[cfg(not(target_os = "ios"))]
        self.refresh_permissions_then_retry_or_block().await
    }

    async fn refresh_permissions_then_retry_or_block(&mut self) -> Result<StartupRecoveryCommandEffect> {
        let Some(storage) = self.storage.as_ref() else {
            return Err(anyhow!("cannot refresh startup permissions without retryable storage"));
        };
        let missing = refresh_runtime_permissions(
            storage,
            self.runtime_permission_recovery.as_ref(),
            self.coordinator.ignore_local_network.load(Ordering::Relaxed),
        )
        .await;
        if missing.is_empty() {
            return self.retry_activation().await;
        }

        Ok(self.missing_permissions_effect(missing))
    }

    fn missing_permissions_effect(&self, missing: Vec<SetupPermissionKind>) -> StartupRecoveryCommandEffect {
        let mut error = startup_error::required_runtime_permissions_missing(
            self.origin,
            self.generation,
            missing.clone(),
            "Required runtime permissions are still missing after startup recovery refresh".to_string(),
        );
        apply_runtime_permission_recovery_capability(
            &mut error,
            self.runtime_permission_recovery.as_ref(),
            self.commercial_warning_presentation,
        );
        emit_blocking_error(&self.emit_tx, &error);
        StartupRecoveryCommandEffect::Blocked {
            error,
            reply: StartupRecoveryResult::PermissionRefreshed { missing },
        }
    }

    async fn retry_activation(&mut self) -> Result<StartupRecoveryCommandEffect> {
        self.ensure_complete_retry_context()?;
        let storage = self.storage.take();
        let ivk_rx = self.ivk_rx.take();

        self.generation = self.generation.saturating_add(1);
        let outcome = self
            .coordinator
            .activate(ActivationCoordinatorInput {
                storage,
                ivk_rx,
                emit_tx: self.emit_tx.clone(),
                android_gate: None,
                generation: self.generation,
                origin: self.origin,
                commercial_warning_presentation: self.commercial_warning_presentation,
            })
            .await;

        match outcome {
            ActivationOutcome::Activated { runtime } => Ok(StartupRecoveryCommandEffect::Activated {
                runtime,
                reply: StartupRecoveryResult::Submitted,
            }),
            ActivationOutcome::BlockingError {
                error,
                storage,
                ivk_rx,
                retry_reopen_required,
            } => {
                if retry_reopen_required {
                    warn!("Activation retry failed without reusable retry context");
                }
                self.storage = storage;
                self.ivk_rx = ivk_rx;
                Ok(StartupRecoveryCommandEffect::Blocked {
                    error,
                    reply: StartupRecoveryResult::Submitted,
                })
            }
        }
    }
}

async fn refresh_runtime_permissions(
    storage: &StorageOwner,
    runtime_permission_recovery: &dyn RuntimePermissionRecovery,
    ignore_local_network: bool,
) -> Vec<SetupPermissionKind> {
    let required = required_runtime_permission_order()
        .filter(|kind| !ignore_local_network || *kind != SetupPermissionKind::LocalNetwork);
    // The JSON store creates a default permission record on first read.
    if required.clone().next().is_none() {
        return Vec::new();
    }
    let db = storage.app_db();
    let mut store = db.get_setup_permission_state().unwrap_or_default();
    let setup_session_id = store.setup_session_id.clone();
    let mut changed = false;

    for kind in required.clone() {
        match runtime_permission_recovery.query_permission_status(kind).await {
            Ok(Some(platform_status)) => {
                let permission = setup_permission_record(&mut store, kind, setup_session_id.clone());
                if !permission.required {
                    permission.required = true;
                    changed = true;
                }
                let effective = effective_status_for_platform(platform_status);
                if permission.platform_status != platform_status || permission.effective_status != effective {
                    permission.platform_status = platform_status;
                    permission.effective_status = effective;
                    changed = true;
                }
            }
            Ok(None) => {}
            Err(error) => {
                warn!(?kind, error = %error, "Failed to query runtime permission status");
            }
        }
    }

    if changed && let Err(error) = db.save_setup_permission_state(&store) {
        warn!(error = %error, "Failed to persist refreshed runtime permission state");
    }

    required
        .filter(|kind| !setup_permission_satisfied(&store, *kind))
        .collect()
}

fn apply_runtime_permission_recovery_capability(
    error: &mut BlockingStartupError,
    runtime_permission_recovery: &dyn RuntimePermissionRecovery,
    presentation: CommercialWarningPresentation,
) {
    let BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { missing } = &mut error.kind else {
        return;
    };
    *missing = sorted_runtime_permissions(missing);
    let permission_action = missing.first().and_then(|kind| {
        if runtime_permission_recovery.can_request_permission(*kind) {
            Some(StartupRecoveryAction::RequestPermission)
        } else if runtime_permission_recovery.can_open_system_settings(*kind) {
            Some(StartupRecoveryAction::OpenSystemSettings)
        } else {
            None
        }
    });

    let retry_available = error.recovery_actions.contains(&StartupRecoveryAction::Retry);
    let exit_available = error.recovery_actions.contains(&StartupRecoveryAction::Exit);
    let mut actions = Vec::new();
    if let Some(action) = permission_action {
        actions.push(action);
    }
    if retry_available {
        actions.push(StartupRecoveryAction::Retry);
    }
    if presentation == CommercialWarningPresentation::Gui && missing.contains(&SetupPermissionKind::LocalNetwork) {
        actions.push(StartupRecoveryAction::IgnoreLocalNetworkPermission);
    }
    if exit_available {
        actions.push(StartupRecoveryAction::Exit);
    }
    error.recovery_actions = actions;
}

fn setup_permission_record(
    store: &mut lianyin_share::structs::bootstrap::SetupPermissionStore,
    kind: SetupPermissionKind,
    setup_session_id: String,
) -> &mut SetupPermissionState {
    if let Some(index) = store
        .permissions
        .iter()
        .position(|permission| permission.kind == kind && permission.setup_session_id == setup_session_id)
    {
        return &mut store.permissions[index];
    }
    store
        .permissions
        .push(SetupPermissionState::new(kind, setup_session_id));
    let index = store.permissions.len().saturating_sub(1);
    &mut store.permissions[index]
}

fn setup_permission_satisfied(
    store: &lianyin_share::structs::bootstrap::SetupPermissionStore,
    kind: SetupPermissionKind,
) -> bool {
    store.permissions.iter().any(|permission| {
        permission.setup_session_id == store.setup_session_id
            && permission.kind == kind
            && permission.required
            && permission.effective_status == SetupPermissionEffectiveStatus::Satisfied
    })
}

fn effective_status_for_platform(platform_status: SetupPlatformPermissionStatus) -> SetupPermissionEffectiveStatus {
    match platform_status {
        SetupPlatformPermissionStatus::Granted | SetupPlatformPermissionStatus::NotRequired => {
            SetupPermissionEffectiveStatus::Satisfied
        }
        SetupPlatformPermissionStatus::Denied => SetupPermissionEffectiveStatus::BlockedBySystem,
        SetupPlatformPermissionStatus::Unavailable => SetupPermissionEffectiveStatus::Unavailable,
        SetupPlatformPermissionStatus::Unknown => SetupPermissionEffectiveStatus::RequestFailed,
    }
}

fn required_runtime_permission_order() -> impl Iterator<Item = SetupPermissionKind> + Clone {
    [
        SetupPermissionKind::LocalNetwork,
        SetupPermissionKind::MediaNotifications,
        SetupPermissionKind::Storage,
    ]
    .into_iter()
    .filter(|kind| kind.is_required())
}

fn sorted_runtime_permissions(missing: &[SetupPermissionKind]) -> Vec<SetupPermissionKind> {
    required_runtime_permission_order()
        .into_iter()
        .filter(|kind| missing.contains(kind))
        .collect()
}

struct DefaultRuntimePermissionRecovery;

#[async_trait::async_trait]
impl RuntimePermissionRecovery for DefaultRuntimePermissionRecovery {
    fn can_request_permission(&self, _kind: SetupPermissionKind) -> bool {
        false
    }

    fn can_open_system_settings(&self, kind: SetupPermissionKind) -> bool {
        default_system_settings_supported(kind)
    }

    fn request_permission(&self, kind: SetupPermissionKind) -> Result<()> {
        Err(anyhow!(
            "direct startup permission request is not available for {kind:?}"
        ))
    }

    fn open_system_settings(&self, kind: SetupPermissionKind) -> Result<()> {
        open_default_system_settings(kind)
    }

    async fn query_permission_status(
        &self,
        kind: SetupPermissionKind,
    ) -> Result<Option<SetupPlatformPermissionStatus>> {
        default_query_permission_status(kind).await
    }
}

#[cfg(target_os = "ios")]
fn default_system_settings_supported(kind: SetupPermissionKind) -> bool {
    kind == SetupPermissionKind::LocalNetwork
}

#[cfg(target_os = "ios")]
fn open_default_system_settings(_kind: SetupPermissionKind) -> Result<()> {
    apple_network::open_application_settings();
    Ok(())
}

#[cfg(target_os = "ios")]
async fn default_query_permission_status(kind: SetupPermissionKind) -> Result<Option<SetupPlatformPermissionStatus>> {
    Ok(Some(apple_network::request(kind).await))
}

#[cfg(target_os = "android")]
fn default_system_settings_supported(kind: SetupPermissionKind) -> bool {
    matches!(
        kind,
        SetupPermissionKind::LocalNetwork | SetupPermissionKind::MediaNotifications | SetupPermissionKind::Storage
    )
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn default_system_settings_supported(_kind: SetupPermissionKind) -> bool {
    false
}

#[cfg(target_os = "android")]
fn open_default_system_settings(kind: SetupPermissionKind) -> Result<()> {
    lianyin_device_name::open_android_setup_permission_settings(android_permission_kind_key(kind))
        .map_err(|error| anyhow!(error))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn open_default_system_settings(kind: SetupPermissionKind) -> Result<()> {
    Err(anyhow!("opening system settings is not available for {kind:?}"))
}

#[cfg(target_os = "android")]
async fn default_query_permission_status(kind: SetupPermissionKind) -> Result<Option<SetupPlatformPermissionStatus>> {
    let result = lianyin_device_name::query_android_setup_permission_status(android_permission_kind_key(kind))
        .map_err(|error| anyhow!(error))?;
    match result {
        0 => Ok(Some(SetupPlatformPermissionStatus::Granted)),
        1 => Ok(Some(SetupPlatformPermissionStatus::Denied)),
        2 => Ok(Some(SetupPlatformPermissionStatus::Unavailable)),
        other => Err(anyhow!("unknown Android permission status code {other}")),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn default_query_permission_status(_kind: SetupPermissionKind) -> Result<Option<SetupPlatformPermissionStatus>> {
    Ok(None)
}

#[cfg(target_os = "android")]
fn android_permission_kind_key(kind: SetupPermissionKind) -> &'static str {
    match kind {
        SetupPermissionKind::LocalNetwork => "local_network",
        SetupPermissionKind::MediaNotifications => "media_notifications",
        SetupPermissionKind::Storage => "storage",
        SetupPermissionKind::BluetoothConnect => "bluetooth_connect",
        SetupPermissionKind::DeviceNameSuggestion => "device_name_suggestion",
    }
}

fn emit_activation_success(emit_tx: &UnboundedSender<Emt>, network_status: NetworkStatus) {
    let lifecycle_outcome = match emit_tx.send(Emt::AppLifecycleChanged(AppLifecycle::Activated)) {
        Ok(()) => StartupOutcomeClass::Ok,
        Err(error) => {
            error!(error = %error, "Failed to emit activated lifecycle");
            StartupOutcomeClass::Failed(StartupFailureClass::StartupChannel)
        }
    };
    trace_startup_milestone(StartupPhase::ActivatedLifecycleEmitted, lifecycle_outcome);
    if let Err(error) = emit_tx.send(Emt::NetworkStatusChanged(network_status)) {
        error!(error = %error, "Failed to emit network status");
    }
}

fn emit_blocking_error(emit_tx: &UnboundedSender<Emt>, error: &BlockingStartupError) {
    if let Err(send_error) = emit_tx.send(Emt::BlockingStartupError(error.clone())) {
        error!(error = %send_error, "Failed to emit blocking startup error");
    }
}

#[cfg(target_os = "android")]
async fn wait_for_android_backend_gate(
    android_gate: Option<AndroidBackendGate>,
    origin: ActivationOrigin,
    generation: u64,
) -> Option<BlockingStartupError> {
    let Some(gate) = android_gate else {
        return None;
    };

    match tokio::task::spawn_blocking(move || gate.recv()).await {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(startup_error::activation_runtime_failed(
            origin,
            generation,
            ActivationRuntimeFailureComponent::Other {
                component: "AndroidBackendGate".to_string(),
            },
            format!("Android backend gate closed before activation: {error}"),
        )),
        Err(error) => Some(startup_error::activation_runtime_failed(
            origin,
            generation,
            ActivationRuntimeFailureComponent::Other {
                component: "AndroidBackendGate".to_string(),
            },
            format!("Android backend gate task failed: {error}"),
        )),
    }
}

#[cfg(not(target_os = "android"))]
async fn wait_for_android_backend_gate(
    _android_gate: Option<AndroidBackendGate>,
    _origin: ActivationOrigin,
    _generation: u64,
) -> Option<BlockingStartupError> {
    None
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::{
        bootstrap::{
            SetupPermissionEffectiveStatus, SetupPermissionKind, SetupPermissionState, SetupPermissionStore,
            StartupRecoveryCommand, StartupRecoveryResult,
        },
        emit::Emt,
        lifecycle::{
            ActivationRuntimeFailureComponent, AppLifecycle, BlockingErrorOrigin, BlockingStartupErrorKind,
            NetworkStatus, StartupRecoveryAction,
        },
    };
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    use super::*;

    // These recovery scenarios need a blocking permission even in a preview test run.
    fn coordinator_requiring_local_network() -> ActivationCoordinator {
        ActivationCoordinator::with_runtime_permission_recovery(Arc::new(DefaultRuntimePermissionRecovery))
    }

    #[cfg(feature = "local-preview")]
    #[tokio::test]
    async fn local_preview_startup_does_not_require_or_grant_local_network() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
        let coordinator = ActivationCoordinator::default();
        let missing = refresh_runtime_permissions(
            &storage,
            coordinator.runtime_permission_recovery.as_ref(),
            coordinator.ignore_local_network.load(Ordering::Relaxed),
        )
        .await;
        assert!(missing.is_empty(), "local playback blocked by {missing:?}");
        let saved = storage.app_db().get_setup_permission_state().unwrap();
        assert!(!setup_permission_satisfied(&saved, SetupPermissionKind::LocalNetwork));
    }

    #[tokio::test]
    async fn activation_recovery_preserves_commercial_warning_presentation() {
        for presentation in [
            CommercialWarningPresentation::Gui,
            CommercialWarningPresentation::Silent,
        ] {
            let harness = TestHarness::new().expect("create harness");
            let storage = harness.new_storage_owner().expect("create storage");
            save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
            let observed = Arc::new(Mutex::new(Vec::new()));
            let coordinator =
                coordinator_requiring_local_network().with_commercial_warning_presentation_probe(observed.clone());
            let (emit_tx, _emit_rx) = tokio::sync::mpsc::unbounded_channel();
            let (_ivk_tx, ivk_rx) = tokio::sync::mpsc::channel(1);
            let mut recovery = ActivationRecoveryController::new(
                coordinator,
                Some(storage),
                Some(ivk_rx),
                emit_tx,
                1,
                ActivationOrigin::CompletedSetup,
                presentation,
            );

            assert!(matches!(
                recovery
                    .handle_command(StartupRecoveryCommand::RetryActivation)
                    .await
                    .expect("retry command"),
                StartupRecoveryCommandEffect::Blocked {
                    reply: StartupRecoveryResult::Submitted,
                    ..
                }
            ));
            assert_eq!(*observed.lock().unwrap(), vec![presentation]);
        }
    }
    use crate::{lifecycle::startup_error::ActivationOrigin, test_harness::TestHarness};

    fn save_required_permissions(storage: &crate::lifecycle::storage::StorageOwner, missing: &[SetupPermissionKind]) {
        let setup_session_id = uuid::Uuid::now_v7().to_string();
        let mut store = SetupPermissionStore {
            setup_session_id: setup_session_id.clone(),
            permissions: Vec::new(),
        };
        for kind in [
            SetupPermissionKind::LocalNetwork,
            SetupPermissionKind::MediaNotifications,
            SetupPermissionKind::Storage,
        ] {
            let mut permission = SetupPermissionState::new(kind, setup_session_id.clone());
            if !missing.contains(&kind) {
                permission.effective_status = SetupPermissionEffectiveStatus::Satisfied;
            }
            store.permissions.push(permission);
        }
        storage
            .app_db()
            .save_setup_permission_state(&store)
            .expect("save permission state");
    }

    #[derive(Default)]
    struct FakeRuntimePermissionRecovery {
        supports_request: bool,
        supports_settings: bool,
        requested: Mutex<Vec<SetupPermissionKind>>,
        opened_settings: Mutex<Vec<SetupPermissionKind>>,
        refreshed_missing: Mutex<Vec<SetupPermissionKind>>,
    }

    #[async_trait::async_trait]
    impl RuntimePermissionRecovery for FakeRuntimePermissionRecovery {
        fn can_request_permission(&self, _kind: SetupPermissionKind) -> bool {
            self.supports_request
        }

        fn can_open_system_settings(&self, _kind: SetupPermissionKind) -> bool {
            self.supports_settings
        }

        fn request_permission(&self, kind: SetupPermissionKind) -> Result<()> {
            self.requested.lock().expect("requested lock").push(kind);
            Ok(())
        }

        fn open_system_settings(&self, kind: SetupPermissionKind) -> Result<()> {
            self.opened_settings.lock().expect("opened settings lock").push(kind);
            Ok(())
        }

        async fn query_permission_status(
            &self,
            kind: SetupPermissionKind,
        ) -> Result<Option<SetupPlatformPermissionStatus>> {
            let missing = self.refreshed_missing.lock().expect("refreshed missing lock");
            if missing.contains(&kind) {
                Ok(Some(SetupPlatformPermissionStatus::Denied))
            } else {
                Ok(Some(SetupPlatformPermissionStatus::Granted))
            }
        }
    }

    #[test]
    fn lifecycle_activation_coordinator_timeout_mapping_forces_reopen_without_reusing_resources() {
        let outcome = map_activated_runtime_error_for_blocking_host(
            ActivatedRuntimeStartError::ActivationTimedOut {
                technical_message: "network startup timed out after 30s".to_string(),
            },
            ActivationOrigin::CompletedSetup,
            23,
        );

        assert!(outcome.storage.is_none());
        assert!(outcome.ivk_rx.is_none());
        assert!(
            outcome.retry_reopen_required,
            "timeout leaves activation resources in an unknown state"
        );
        assert_eq!(outcome.error.kind, BlockingStartupErrorKind::ActivationTimedOut);
        assert_eq!(outcome.error.recovery_actions, vec![StartupRecoveryAction::Exit]);
        assert_eq!(
            outcome.error.origin,
            BlockingErrorOrigin::CompletedSetupActivation { generation: 23 }
        );
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn lifecycle_activation_coordinator_returns_retryable_resources_when_required_permission_missing() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);

        let outcome = ActivationCoordinator::default()
            .activate(ActivationCoordinatorInput {
                storage: Some(storage),
                ivk_rx: Some(ivk_rx),
                emit_tx,
                android_gate: None,
                generation: 17,
                origin: ActivationOrigin::CompletedSetup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;

        let ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } = outcome
        else {
            panic!("missing permission should block activation");
        };
        assert!(
            storage.is_some(),
            "permission precheck failure should keep StorageOwner retryable"
        );
        assert!(
            ivk_rx.is_some(),
            "permission precheck failure should keep ivk_rx retryable"
        );
        assert!(!retry_reopen_required);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::LocalNetwork],
            }
        );
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted)) if emitted == error
        ));
    }

    #[tokio::test]
    async fn lifecycle_activation_permission_refresh_filters_recovery_actions_to_platform_settings() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[]);
        let platform = Arc::new(FakeRuntimePermissionRecovery {
            supports_settings: true,
            refreshed_missing: Mutex::new(vec![SetupPermissionKind::LocalNetwork]),
            ..Default::default()
        });
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);

        let outcome = ActivationCoordinator::with_runtime_permission_recovery(platform)
            .activate(ActivationCoordinatorInput {
                storage: Some(storage),
                ivk_rx: Some(ivk_rx),
                emit_tx,
                android_gate: None,
                generation: 21,
                origin: ActivationOrigin::CompletedSetup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;

        let ActivationOutcome::BlockingError { error, .. } = outcome else {
            panic!("revoked runtime permission should block activation");
        };
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::LocalNetwork],
            }
        );
        assert_eq!(
            error.recovery_actions,
            vec![
                StartupRecoveryAction::OpenSystemSettings,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::IgnoreLocalNetworkPermission,
                StartupRecoveryAction::Exit,
            ]
        );
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted)) if emitted == error
        ));
    }

    #[tokio::test]
    async fn lifecycle_activation_coordinator_missing_storage_keeps_provided_ivk_rx_retryable() {
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);

        let outcome = ActivationCoordinator::default()
            .activate(ActivationCoordinatorInput {
                storage: None,
                ivk_rx: Some(ivk_rx),
                emit_tx,
                android_gate: None,
                generation: 18,
                origin: ActivationOrigin::CompletedSetup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;

        let ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } = outcome
        else {
            panic!("missing storage should block activation");
        };
        assert!(storage.is_none());
        assert!(
            ivk_rx.is_some(),
            "missing storage happens before ivk_rx is consumed, so ivk_rx should be retryable"
        );
        assert!(retry_reopen_required);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::ActivationRuntimeFailed {
                component: ActivationRuntimeFailureComponent::Other {
                    component: "ActivationCoordinatorInput::storage".to_string(),
                },
            }
        );
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted)) if emitted == error
        ));
    }

    #[tokio::test]
    async fn lifecycle_activation_coordinator_missing_ivk_rx_keeps_storage_retryable_but_requires_reopen() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();

        let outcome = ActivationCoordinator::default()
            .activate(ActivationCoordinatorInput {
                storage: Some(storage),
                ivk_rx: None,
                emit_tx,
                android_gate: None,
                generation: 19,
                origin: ActivationOrigin::Setup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;

        let ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } = outcome
        else {
            panic!("missing ivk_rx should block activation");
        };
        assert!(
            storage.is_some(),
            "missing ivk_rx happens before storage is consumed, so storage should be returned"
        );
        assert!(ivk_rx.is_none());
        assert!(retry_reopen_required);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::ActivationRuntimeFailed {
                component: ActivationRuntimeFailureComponent::Other {
                    component: "ActivationCoordinatorInput::ivk_rx".to_string(),
                },
            }
        );
        assert_eq!(error.recovery_actions, vec![StartupRecoveryAction::Exit]);
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted)) if emitted == error
        ));
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn lifecycle_activation_coordinator_network_failure_blocks_activation_without_activated() {
        use lianyin_share::structs::lifecycle::{NetworkStartupFailureReason, NetworkStartupOperation};

        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[]);
        let probe = std::net::TcpListener::bind("0.0.0.0:0").expect("occupy test port");
        let mut settings = storage.app_db().get_backend_settings().expect("read backend settings");
        settings.network_services_enabled = true;
        settings.listen_port_auto = false;
        settings.listen_port = probe.local_addr().unwrap().port();
        storage
            .app_db()
            .set_backend_settings(&settings)
            .expect("write backend settings");
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);

        let outcome = ActivationCoordinator::default()
            .activate(ActivationCoordinatorInput {
                storage: Some(storage),
                ivk_rx: Some(ivk_rx),
                emit_tx,
                android_gate: None,
                generation: 20,
                origin: ActivationOrigin::CompletedSetup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;

        let ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } = outcome
        else {
            panic!("fixed occupied port should block activation");
        };
        assert!(
            storage.is_some(),
            "network startup failure happens before storage is consumed, so storage should be retryable"
        );
        assert!(
            ivk_rx.is_some(),
            "network startup failure happens before ivk_rx is consumed, so ivk_rx should be retryable"
        );
        assert!(!retry_reopen_required);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::NetworkStartupFailed {
                operation: NetworkStartupOperation::ResolvePort,
                port: Some(probe.local_addr().unwrap().port()),
                reason: NetworkStartupFailureReason::PortInUse {
                    port: probe.local_addr().unwrap().port(),
                    auto_exhausted: false,
                },
            }
        );
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted)) if emitted == error
        ));
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn lifecycle_recovery_ignores_local_network_for_this_coordinator_only() {
        let harness = TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().expect("storage");
        let db = storage.app_db().clone();
        let occupied = std::net::TcpListener::bind("0.0.0.0:0").expect("occupy test port");
        let mut settings = db.get_backend_settings().expect("settings");
        settings.network_services_enabled = true;
        settings.listen_port_auto = false;
        settings.listen_port = occupied.local_addr().unwrap().port();
        db.set_backend_settings(&settings).expect("set port");

        let platform = Arc::new(FakeRuntimePermissionRecovery {
            refreshed_missing: Mutex::new(vec![SetupPermissionKind::LocalNetwork]),
            ..Default::default()
        });
        let (emit_tx, _emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);
        let mut recovery = ActivationRecoveryController::new(
            ActivationCoordinator::with_runtime_permission_recovery(platform.clone()),
            Some(storage),
            Some(ivk_rx),
            emit_tx.clone(),
            1,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
        );
        let denied = recovery
            .handle_command(StartupRecoveryCommand::RetryActivation)
            .await
            .unwrap();
        assert!(matches!(
            denied,
            StartupRecoveryCommandEffect::Blocked {
                error: BlockingStartupError {
                    kind: BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { .. },
                    ..
                },
                ..
            }
        ));

        let allowed = recovery
            .handle_command(StartupRecoveryCommand::IgnoreLocalNetworkPermission)
            .await
            .unwrap();
        assert!(matches!(
            allowed,
            StartupRecoveryCommandEffect::Blocked {
                error: BlockingStartupError {
                    kind: BlockingStartupErrorKind::NetworkStartupFailed { .. },
                    ..
                },
                ..
            }
        ));
        let store = db.get_setup_permission_state().expect("permissions");
        assert_eq!(
            store
                .permissions
                .iter()
                .find(|record| record.kind == SetupPermissionKind::LocalNetwork)
                .expect("system denial remains stored")
                .platform_status,
            SetupPlatformPermissionStatus::Denied
        );
        let (_, ivk_rx) = mpsc::channel(1);
        let reopened = ActivationCoordinator::with_runtime_permission_recovery(platform)
            .activate(ActivationCoordinatorInput {
                storage: recovery.storage.take(),
                ivk_rx: Some(ivk_rx),
                emit_tx,
                android_gate: None,
                generation: 1,
                origin: ActivationOrigin::CompletedSetup,
                commercial_warning_presentation: CommercialWarningPresentation::Gui,
            })
            .await;
        assert!(matches!(
            reopened,
            ActivationOutcome::BlockingError {
                error: BlockingStartupError {
                    kind: BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { .. },
                    ..
                },
                ..
            }
        ));
    }

    #[tokio::test]
    async fn lifecycle_recovery_edit_port_persists_settings_and_retries_activation() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
        let db = storage.app_db().clone();
        let mut settings = db.get_backend_settings().expect("read backend settings");
        settings.listen_port_auto = false;
        settings.listen_port = 12121;
        db.set_backend_settings(&settings).expect("write backend settings");
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);
        let mut recovery = ActivationRecoveryController::new(
            coordinator_requiring_local_network(),
            Some(storage),
            Some(ivk_rx),
            emit_tx,
            1,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
        );

        let effect = recovery
            .handle_command(StartupRecoveryCommand::EditPort { port: None })
            .await
            .expect("edit port recovery should be handled");

        let StartupRecoveryCommandEffect::Blocked { error, reply } = effect else {
            panic!("the host needs the failed retry outcome, not only submission acknowledgement");
        };
        assert_eq!(reply, StartupRecoveryResult::Submitted);
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::LocalNetwork],
            }
        );
        let settings = db.get_backend_settings().expect("read updated backend settings");
        assert_eq!(settings.listen_port, 12121);
        assert!(settings.listen_port_auto);
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted))
                if emitted.origin == BlockingErrorOrigin::CompletedSetupActivation { generation: 2 }
                    && emitted.kind == BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                        missing: vec![SetupPermissionKind::LocalNetwork],
                    }
        ));
    }

    #[tokio::test]
    async fn lifecycle_recovery_edit_port_requires_complete_retry_context_before_persisting() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        let db = storage.app_db().clone();
        let mut settings = db.get_backend_settings().expect("read backend settings");
        settings.listen_port_auto = false;
        settings.listen_port = 12121;
        db.set_backend_settings(&settings).expect("write backend settings");
        let (emit_tx, _emit_rx) = mpsc::unbounded_channel();
        let mut recovery = ActivationRecoveryController::new(
            ActivationCoordinator::default(),
            Some(storage),
            None,
            emit_tx,
            1,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
        );

        let result = recovery
            .handle_command(StartupRecoveryCommand::EditPort { port: None })
            .await;
        let Err(error) = result else {
            panic!("edit port should require storage and ivk receiver before persisting");
        };

        assert!(format!("{error:#}").contains("retry context"));
        let settings = db.get_backend_settings().expect("read backend settings after error");
        assert_eq!(settings.listen_port, 12121);
        assert!(!settings.listen_port_auto);
    }

    #[tokio::test]
    async fn lifecycle_recovery_request_permission_refreshes_missing_and_keeps_blocking_when_still_missing() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
        let platform = Arc::new(FakeRuntimePermissionRecovery {
            supports_request: true,
            refreshed_missing: Mutex::new(vec![SetupPermissionKind::LocalNetwork]),
            ..Default::default()
        });
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);
        let mut recovery = ActivationRecoveryController::new_with_runtime_permission_recovery(
            ActivationCoordinator::with_runtime_permission_recovery(platform.clone()),
            Some(storage),
            Some(ivk_rx),
            emit_tx,
            4,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
            platform.clone(),
        );

        let effect = recovery
            .handle_command(StartupRecoveryCommand::RequestPermission {
                kind: SetupPermissionKind::LocalNetwork,
            })
            .await
            .expect("request permission recovery should be handled");

        assert_eq!(
            *platform.requested.lock().expect("requested lock"),
            vec![SetupPermissionKind::LocalNetwork]
        );
        let StartupRecoveryCommandEffect::Blocked { error, reply } = effect else {
            panic!("the host needs the remaining permission failure");
        };
        assert_eq!(
            reply,
            StartupRecoveryResult::PermissionRefreshed {
                missing: vec![SetupPermissionKind::LocalNetwork],
            }
        );
        assert_eq!(
            error.kind,
            BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::LocalNetwork],
            }
        );
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted))
                if emitted.kind == BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                    missing: vec![SetupPermissionKind::LocalNetwork],
                }
                    && emitted.recovery_actions.contains(&StartupRecoveryAction::RequestPermission)
        ));
    }

    #[cfg(not(feature = "local-preview"))]
    #[tokio::test]
    async fn lifecycle_recovery_open_settings_refreshes_missing_and_retries_activation_when_clear() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        save_required_permissions(&storage, &[SetupPermissionKind::LocalNetwork]);
        let probe = std::net::TcpListener::bind("0.0.0.0:0").expect("occupy test port");
        let db = storage.app_db().clone();
        let mut settings = db.get_backend_settings().expect("read backend settings");
        settings.network_services_enabled = true;
        settings.listen_port_auto = false;
        settings.listen_port = probe.local_addr().unwrap().port();
        db.set_backend_settings(&settings).expect("write backend settings");
        let platform = Arc::new(FakeRuntimePermissionRecovery {
            supports_settings: true,
            refreshed_missing: Mutex::new(Vec::new()),
            ..Default::default()
        });
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);
        let mut recovery = ActivationRecoveryController::new_with_runtime_permission_recovery(
            ActivationCoordinator::with_runtime_permission_recovery(platform.clone()),
            Some(storage),
            Some(ivk_rx),
            emit_tx,
            5,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
            platform.clone(),
        );

        let effect = recovery
            .handle_command(StartupRecoveryCommand::OpenSystemSettings {
                kind: SetupPermissionKind::LocalNetwork,
            })
            .await
            .expect("open settings recovery should be handled");

        assert_eq!(
            *platform.opened_settings.lock().expect("opened settings lock"),
            vec![SetupPermissionKind::LocalNetwork]
        );
        assert!(matches!(
            effect,
            StartupRecoveryCommandEffect::Blocked {
                reply: StartupRecoveryResult::Submitted,
                ..
            }
        ));
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::BlockingStartupError(emitted))
                if emitted.origin == BlockingErrorOrigin::CompletedSetupActivation { generation: 6 }
                    && matches!(
                        emitted.kind,
                        BlockingStartupErrorKind::NetworkStartupFailed {
                            port: Some(port),
                            ..
                        } if port == probe.local_addr().unwrap().port()
                    )
        ));
    }

    #[tokio::test]
    async fn lifecycle_recovery_exit_returns_exiting_effect_without_activation_success() {
        let harness = TestHarness::new().expect("create harness");
        let storage = harness.new_storage_owner().expect("create storage");
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();
        let (_ivk_tx, ivk_rx) = mpsc::channel(1);
        let mut recovery = ActivationRecoveryController::new(
            ActivationCoordinator::default(),
            Some(storage),
            Some(ivk_rx),
            emit_tx,
            1,
            ActivationOrigin::CompletedSetup,
            CommercialWarningPresentation::Gui,
        );

        let effect = recovery
            .handle_command(StartupRecoveryCommand::Exit)
            .await
            .expect("exit recovery should be handled by lifecycle host");

        let StartupRecoveryCommandEffect::Exiting {
            storage,
            ivk_rx,
            reply: StartupRecoveryResult::Exiting,
        } = effect
        else {
            panic!("exit recovery should return an exiting effect");
        };
        assert!(storage.is_some());
        assert!(ivk_rx.is_some());
        assert!(
            emit_rx.try_recv().is_err(),
            "exit recovery must not emit Activated or a fresh blocking error"
        );
    }

    #[tokio::test]
    async fn lifecycle_activation_coordinator_success_emit_helper_sends_lifecycle_then_network_status() {
        let (emit_tx, mut emit_rx) = mpsc::unbounded_channel();

        emit_activation_success(&emit_tx, NetworkStatus::Disabled);

        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::AppLifecycleChanged(AppLifecycle::Activated))
        ));
        assert!(matches!(
            emit_rx.recv().await,
            Some(Emt::NetworkStatusChanged(NetworkStatus::Disabled))
        ));
    }
}
