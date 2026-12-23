//! Bootstrap shared contract types.
//!
//! Defines the channel types, commands, responses, and client handle
//! shared between the setup wizard frontend and the BootstrapLocal backend.
//! Backend keeps only processing logic; the contract lives here.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::instrument;

use super::lifecycle::SetupSubmitFailureReason;
use super::setup_state::SetupState;

// ━━ SetupPermissionKind ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPermissionKind {
    LocalNetwork,
    BluetoothConnect,
    DeviceNameSuggestion,
    MediaNotifications,
    Storage,
}

// ━━ Setup permission state model ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPermissionDecision {
    Granted,
    Later,
    NotRequired,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPermissionIntent {
    Unknown,
    Allow,
    Deny,
    Later,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPlatformPermissionStatus {
    Unknown,
    Granted,
    Denied,
    NotRequired,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPermissionEffectiveStatus {
    Pending,
    Satisfied,
    BlockedByUser,
    BlockedBySystem,
    Unavailable,
    RequestFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupPermissionError {
    BootstrapRequestFailed,
    JavaInvokeFailed,
    UnknownAndroidRequest,
    CallbackTimeout,
    StaleCallback,
    PlatformUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupPermissionState {
    pub kind: SetupPermissionKind,
    pub required: bool,
    pub user_intent: SetupPermissionIntent,
    pub platform_status: SetupPlatformPermissionStatus,
    pub effective_status: SetupPermissionEffectiveStatus,
    pub setup_session_id: String,
    pub request_generation: u64,
    pub pending_android_request_id: Option<String>,
    pub last_error: Option<SetupPermissionError>,
}

impl SetupPermissionState {
    pub fn new(kind: SetupPermissionKind, setup_session_id: String) -> Self {
        Self {
            kind,
            required: kind.is_required(),
            user_intent: SetupPermissionIntent::Unknown,
            platform_status: SetupPlatformPermissionStatus::Unknown,
            effective_status: SetupPermissionEffectiveStatus::BlockedByUser,
            setup_session_id,
            request_generation: 0,
            pending_android_request_id: None,
            last_error: None,
        }
    }
}

impl SetupPermissionKind {
    pub fn is_required(self) -> bool {
        self == Self::LocalNetwork
    }
}

// ━━ SetupPermissionStore ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Persisted to `setup_permission_state.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupPermissionStore {
    pub setup_session_id: String,
    pub permissions: Vec<SetupPermissionState>,
}

impl Default for SetupPermissionStore {
    fn default() -> Self {
        Self {
            setup_session_id: uuid::Uuid::now_v7().to_string(),
            permissions: Vec::new(),
        }
    }
}

// ━━ SetupSnapshot ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Full setup wizard snapshot assembled by [`BootstrapCommand::LoadSnapshot`].
#[derive(Debug, Clone)]
pub struct SetupSnapshot {
    pub setup_session_id: String,
    pub setup_state: SetupState,
    pub language: Option<String>,
    pub display_name: String,
    pub display_name_source: super::identity::DisplayNameSource,
    pub permissions: Vec<SetupPermissionState>,
    pub sharing_enabled: bool,
    pub listen_port: u16,
    pub listen_port_auto: bool,
}

// ━━ BootstrapCommand ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Setup-only commands. These cover the entire setup wizard flow.
#[derive(Debug)]
pub enum BootstrapCommand {
    /// Load the full setup snapshot (state + permissions + settings).
    LoadSnapshot,
    /// Set the UI language (updates FrontendSettings.locale).
    SetLanguage { lang: String },
    /// Save a permission decision (upsert by kind).
    SavePermissionDecision {
        kind: SetupPermissionKind,
        decision: SetupPermissionDecision,
    },
    /// Save a permission user intent (upsert by kind within current setup session).
    SavePermissionIntent {
        kind: SetupPermissionKind,
        intent: SetupPermissionIntent,
    },
    /// Begin a platform permission request and return an opaque Android request id.
    BeginPlatformPermissionRequest {
        kind: SetupPermissionKind,
        activity_generation: u64,
    },
    /// Persist a platform permission result.
    SubmitPlatformPermissionResult {
        kind: SetupPermissionKind,
        setup_session_id: String,
        request_generation: u64,
        platform_status: SetupPlatformPermissionStatus,
    },
    /// Set the device display name (updates identity.json, bootstrap source).
    SetDisplayName { name: String },
    /// Save the network-sharing preference (updates BackendSettings.network_services_enabled).
    SaveSharingPreference { enabled: bool },
    /// Finalize setup: mark completed and freeze queue.
    FinishAndActivate { accepted_license_version: Option<String> },
    /// Restart the setup wizard in-place without leaving bootstrap mode.
    RestartSetupWizard { keep_covers: bool },
    /// Perform a factory reset from setup (clears all data, exits).
    SubmitFactoryReset { keep_covers: bool },
}

impl BootstrapCommand {
    pub fn allowed_when_frozen(&self) -> bool {
        matches!(self, Self::SubmitFactoryReset { .. })
    }
}

// ━━ BootstrapResponse ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Responses from BootstrapLocal command processing.
#[derive(Debug)]
pub enum BootstrapResponse {
    /// Full setup snapshot.
    Snapshot(SetupSnapshot),
    /// Permission decision was saved.
    PermissionSaved,
    /// Platform permission request was started.
    PlatformPermissionRequestStarted(SetupPlatformPermissionRequest),
    /// Activation submitted and queue frozen.
    ActivationSubmitted,
    /// Explicit acceptance of the bundled version is required for new setup.
    LicenseAcceptanceRequired { required_version: String },
    /// Setup submit failed before activation could be submitted.
    SetupSubmitFailed {
        reason: SetupSubmitFailureReason,
        technical_message: String,
    },
    /// Setup wizard was reset while keeping bootstrap alive.
    SetupRestarted,
    /// Factory reset submitted.
    ResetSubmitted,
    /// Generic success (no data).
    Unit,
}

// ━━ StartupRecoveryCommand ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRecoveryCommand {
    RetryActivation,
    IgnoreLocalNetworkPermission,
    EditPort { port: Option<u16> },
    RequestPermission { kind: SetupPermissionKind },
    OpenSystemSettings { kind: SetupPermissionKind },
    Exit,
}

pub type StartupRecoveryEnvelope = (StartupRecoveryCommand, oneshot::Sender<Result<StartupRecoveryResult>>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupRecoveryResult {
    Submitted,
    Exiting,
    PermissionRefreshed { missing: Vec<SetupPermissionKind> },
}

#[derive(Clone)]
pub struct StartupRecoveryClient {
    tx: mpsc::Sender<StartupRecoveryEnvelope>,
}

impl StartupRecoveryClient {
    pub fn new(tx: mpsc::Sender<StartupRecoveryEnvelope>) -> Self {
        Self { tx }
    }

    #[instrument(skip(self))]
    pub async fn send(&self, command: StartupRecoveryCommand) -> Result<StartupRecoveryResult> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send((command, tx))
            .await
            .map_err(|_| anyhow!("startup recovery handler has shut down"))?;
        rx.await
            .map_err(|_| anyhow!("startup recovery handler dropped reply channel"))?
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupPlatformPermissionRequest {
    pub kind: SetupPermissionKind,
    pub setup_session_id: String,
    pub request_generation: u64,
    pub android_request_id: String,
    pub activity_generation: u64,
}

// ━━ BootstrapClient ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Send-only handle for setup operations.
///
/// Clonable and `Send`-safe.  Setup UI receives only this handle,
/// never a full `InvokeSender`, `Handler`, or `AppDb`.
#[derive(Clone)]
pub struct BootstrapClient {
    tx: mpsc::Sender<(BootstrapCommand, oneshot::Sender<Result<BootstrapResponse>>)>,
    frozen: Arc<Mutex<bool>>,
}

impl BootstrapClient {
    /// Create a new `BootstrapClient`.
    pub fn new(
        tx: mpsc::Sender<(BootstrapCommand, oneshot::Sender<Result<BootstrapResponse>>)>,
        frozen: Arc<Mutex<bool>>,
    ) -> Self {
        Self { tx, frozen }
    }

    /// Send a raw command and wait for the response.
    /// Prefer typed convenience methods; use this only for advanced cases.
    #[instrument(skip(self))]
    pub async fn send(&self, cmd: BootstrapCommand) -> Result<BootstrapResponse> {
        // Fast-path reject if already frozen
        {
            let frozen = self.frozen.lock().await;
            if *frozen && !cmd.allowed_when_frozen() {
                return Err(anyhow!("Bootstrap command queue is frozen (activation submitted)"));
            }
        }

        let (tx, rx) = oneshot::channel();
        self.tx
            .send((cmd, tx))
            .await
            .map_err(|_| anyhow!("BootstrapLocal has shut down"))?;
        rx.await.map_err(|_| anyhow!("BootstrapLocal dropped reply channel"))?
    }

    // ── Typed convenience methods ──

    /// Load the full setup snapshot.
    #[instrument(skip(self))]
    pub async fn load_snapshot(&self) -> Result<SetupSnapshot> {
        match self.send(BootstrapCommand::LoadSnapshot).await? {
            BootstrapResponse::Snapshot(snapshot) => Ok(snapshot),
            other => Err(anyhow!("Unexpected response for LoadSnapshot: {other:?}")),
        }
    }

    /// Set the UI language.
    #[instrument(skip(self))]
    pub async fn set_language(&self, lang: String) -> Result<()> {
        match self.send(BootstrapCommand::SetLanguage { lang }).await? {
            BootstrapResponse::Unit => Ok(()),
            other => Err(anyhow!("Unexpected response for SetLanguage: {other:?}")),
        }
    }

    /// Save a permission decision (upsert by kind).
    #[instrument(skip(self))]
    pub async fn save_permission_decision(
        &self,
        kind: SetupPermissionKind,
        decision: SetupPermissionDecision,
    ) -> Result<()> {
        match self
            .send(BootstrapCommand::SavePermissionDecision { kind, decision })
            .await?
        {
            BootstrapResponse::PermissionSaved => Ok(()),
            other => Err(anyhow!("Unexpected response for SavePermissionDecision: {other:?}")),
        }
    }

    /// Save a permission user intent.
    #[instrument(skip(self))]
    pub async fn save_permission_intent(&self, kind: SetupPermissionKind, intent: SetupPermissionIntent) -> Result<()> {
        match self
            .send(BootstrapCommand::SavePermissionIntent { kind, intent })
            .await?
        {
            BootstrapResponse::PermissionSaved => Ok(()),
            other => Err(anyhow!("Unexpected response for SavePermissionIntent: {other:?}")),
        }
    }

    /// Begin a platform permission request.
    #[instrument(skip(self))]
    pub async fn begin_platform_permission_request(
        &self,
        kind: SetupPermissionKind,
        activity_generation: u64,
    ) -> Result<SetupPlatformPermissionRequest> {
        match self
            .send(BootstrapCommand::BeginPlatformPermissionRequest {
                kind,
                activity_generation,
            })
            .await?
        {
            BootstrapResponse::PlatformPermissionRequestStarted(request) => Ok(request),
            other => Err(anyhow!(
                "Unexpected response for BeginPlatformPermissionRequest: {other:?}"
            )),
        }
    }

    /// Persist a platform permission result.
    #[instrument(skip(self))]
    pub async fn submit_platform_permission_result(
        &self,
        kind: SetupPermissionKind,
        setup_session_id: String,
        request_generation: u64,
        platform_status: SetupPlatformPermissionStatus,
    ) -> Result<()> {
        match self
            .send(BootstrapCommand::SubmitPlatformPermissionResult {
                kind,
                setup_session_id,
                request_generation,
                platform_status,
            })
            .await?
        {
            BootstrapResponse::PermissionSaved => Ok(()),
            other => Err(anyhow!(
                "Unexpected response for SubmitPlatformPermissionResult: {other:?}"
            )),
        }
    }

    /// Set the device display name (bootstrap source).
    #[instrument(skip(self))]
    pub async fn set_display_name(&self, name: String) -> Result<()> {
        match self.send(BootstrapCommand::SetDisplayName { name }).await? {
            BootstrapResponse::Unit => Ok(()),
            other => Err(anyhow!("Unexpected response for SetDisplayName: {other:?}")),
        }
    }

    /// Save sharing preference.
    #[instrument(skip(self))]
    pub async fn save_sharing_preference(&self, enabled: bool) -> Result<()> {
        match self.send(BootstrapCommand::SaveSharingPreference { enabled }).await? {
            BootstrapResponse::Unit => Ok(()),
            other => Err(anyhow!("Unexpected response for SaveSharingPreference: {other:?}")),
        }
    }

    /// Finalize setup: mark completed, freeze queue.
    #[instrument(skip(self))]
    pub async fn finish_and_activate_response(
        &self,
        accepted_license_version: Option<String>,
    ) -> Result<BootstrapResponse> {
        self.send(BootstrapCommand::FinishAndActivate {
            accepted_license_version,
        })
        .await
    }

    /// Finalize setup: mark completed, freeze queue.
    #[instrument(skip(self))]
    pub async fn finish_and_activate(&self, accepted_license_version: Option<String>) -> Result<()> {
        match self.finish_and_activate_response(accepted_license_version).await? {
            BootstrapResponse::ActivationSubmitted => Ok(()),
            other => Err(anyhow!("Unexpected response for FinishAndActivate: {other:?}")),
        }
    }

    /// Restart setup without shutting down bootstrap.
    #[instrument(skip(self))]
    pub async fn restart_setup_wizard(&self, keep_covers: bool) -> Result<()> {
        match self.send(BootstrapCommand::RestartSetupWizard { keep_covers }).await? {
            BootstrapResponse::SetupRestarted => Ok(()),
            other => Err(anyhow!("Unexpected response for RestartSetupWizard: {other:?}")),
        }
    }

    /// Submit factory reset.
    #[instrument(skip(self))]
    pub async fn submit_factory_reset(&self, keep_covers: bool) -> Result<()> {
        match self.send(BootstrapCommand::SubmitFactoryReset { keep_covers }).await? {
            BootstrapResponse::ResetSubmitted => Ok(()),
            other => Err(anyhow!("Unexpected response for SubmitFactoryReset: {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::{Mutex, mpsc};

    use super::{
        BootstrapClient, BootstrapCommand, BootstrapResponse, StartupRecoveryClient, StartupRecoveryCommand,
        StartupRecoveryResult,
    };

    #[tokio::test]
    async fn bootstrap_client_allows_factory_reset_after_freeze() {
        let (tx, mut rx) = mpsc::channel(1);
        let frozen = Arc::new(Mutex::new(true));
        let client = BootstrapClient::new(tx, frozen);

        let handle = tokio::spawn(async move {
            let Some((cmd, reply)) = rx.recv().await else {
                panic!("expected bootstrap command");
            };
            assert!(matches!(
                cmd,
                BootstrapCommand::SubmitFactoryReset { keep_covers: false }
            ));
            let _ = reply.send(Ok(BootstrapResponse::ResetSubmitted));
        });

        client
            .submit_factory_reset(false)
            .await
            .expect("factory reset should bypass freeze");
        handle.await.expect("receiver task");
    }

    #[tokio::test]
    async fn bootstrap_client_still_rejects_regular_commands_after_freeze() {
        let (tx, _rx) = mpsc::channel(1);
        let frozen = Arc::new(Mutex::new(true));
        let client = BootstrapClient::new(tx, frozen);

        let err = client
            .load_snapshot()
            .await
            .expect_err("load snapshot should be frozen");
        assert!(format!("{err:#}").contains("frozen"));
    }

    #[tokio::test]
    async fn startup_recovery_client_sends_command_and_returns_result() {
        let (tx, mut rx) = mpsc::channel(1);
        let client = StartupRecoveryClient::new(tx);

        let handle = tokio::spawn(async move {
            let Some((cmd, reply)) = rx.recv().await else {
                panic!("expected recovery command");
            };
            assert!(matches!(cmd, StartupRecoveryCommand::RetryActivation));
            let _ = reply.send(Ok(StartupRecoveryResult::Submitted));
        });

        let result = client
            .send(StartupRecoveryCommand::RetryActivation)
            .await
            .expect("recovery command should return");
        assert_eq!(result, StartupRecoveryResult::Submitted);
        handle.await.expect("receiver task");
    }
}
