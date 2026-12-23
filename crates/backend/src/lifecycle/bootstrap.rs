//! Setup-only backend facade (BootstrapLocal)
//!
//! Provides a compile-time separated channel for setup wizard operations.
//! Setup UI receives only [`BootstrapClient`], never a full `InvokeSender`,
//! `Handler`, `AppDb`, or activated token.
//!
//! ## Design
//!
//! - **Idempotent writes**: write business source of truth directly.
//!   Re-submitting the same value is upsert/no-op safe.
//! - **Crash resilience**: if process crashes between business write and
//!   completion, re-entering shows already-written values.
//! - **Freeze on activation**: after `FinishAndActivate`, the command queue is
//!   frozen before returning.
//! - **No actors**: `BootstrapLocal` does NOT start playback actors, endpoint
//!   server, TCP discovery, mDNS, disconnect watcher, device monitor, zone
//!   restore, or playback restore.

use std::{fmt::Display, sync::Arc};

use anyhow::{Result, anyhow};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{info, instrument, warn};

use crate::db::AppDb;
use crate::lifecycle::storage::StorageOwner;
use lianyin_share::structs::bootstrap::{
    BootstrapClient, BootstrapCommand, BootstrapResponse, SetupPermissionDecision, SetupPermissionEffectiveStatus,
    SetupPermissionIntent, SetupPermissionKind, SetupPermissionState, SetupPlatformPermissionRequest,
    SetupPlatformPermissionStatus, SetupSnapshot,
};
use lianyin_share::structs::identity::LocalIdentity;
use lianyin_share::structs::lifecycle::SetupSubmitFailureReason;
use lianyin_share::structs::setup_state::SetupState;

// ━━ BootstrapRunOutcome ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// The outcome of a [`BootstrapLocal::run()`] invocation.
///
/// Callers match on this to determine the next lifecycle step.
pub enum BootstrapRunOutcome {
    /// Setup completed – proceed to activated runtime.
    Activate { storage: StorageOwner },
    /// Factory reset was requested – caller should shut down and restart.
    Reset { storage: StorageOwner },
    /// The command channel was closed without activation or reset.
    ChannelClosed { storage: StorageOwner },
}

// ━━ CommandFlow (internal) ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Internal result from command processing that may terminate the loop.
enum CommandFlow {
    /// Continue the loop, send this response to the client.
    Continue(BootstrapResponse),
    /// Return an operation error without ending the setup session.
    Failed(anyhow::Error),
    /// Stop the loop – activation submitted.
    Activate(BootstrapResponse),
    /// Stop the loop after accepting a reset, including incomplete cleanup.
    Reset(Result<BootstrapResponse>),
}

// ━━ BootstrapLocal ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Setup-only backend facade.
///
/// Owns [`StorageOwner`] and processes [`BootstrapCommand`] messages
/// on a dedicated mpsc channel.  Does NOT start any actors, background
/// tasks, or network services.
pub struct BootstrapLocal {
    storage: StorageOwner,
    rx: mpsc::Receiver<(BootstrapCommand, oneshot::Sender<Result<BootstrapResponse>>)>,
    frozen: Arc<Mutex<bool>>,
}

impl BootstrapLocal {
    /// Create a new `BootstrapLocal` and its paired [`BootstrapClient`].
    ///
    /// The `StorageOwner` is consumed and held for the lifetime of
    /// the setup phase.  After `FinishAndActivate`, [`run`](Self::run)
    /// returns the `StorageOwner` inside [`BootstrapRunOutcome::Activate`].
    pub fn new(storage: StorageOwner) -> (Self, BootstrapClient) {
        let (tx, rx) = mpsc::channel(32);
        let frozen = Arc::new(Mutex::new(false));
        let client = BootstrapClient::new(tx, frozen.clone());
        let local = Self { storage, rx, frozen };
        (local, client)
    }

    /// Borrow the inner [`AppDb`] for read-only access.
    pub fn db(&self) -> &AppDb {
        self.storage.app_db()
    }

    /// Run the command loop until activation, reset, or channel close.
    ///
    /// Returns a [`BootstrapRunOutcome`] indicating the next lifecycle step.
    ///
    /// This is a blocking async loop; spawn it in a tokio task.
    #[instrument(skip_all)]
    pub async fn run(mut self) -> BootstrapRunOutcome {
        while let Some((cmd, reply)) = self.rx.recv().await {
            // Check frozen before processing
            {
                let frozen = self.frozen.lock().await;
                if *frozen && !cmd.allowed_when_frozen() {
                    let _ = reply.send(Err(anyhow!("Bootstrap command queue frozen (activation submitted)")));
                    continue;
                }
            }

            let result = self.process(cmd).await;
            match result {
                CommandFlow::Failed(error) => {
                    let _ = reply.send(Err(error));
                }
                CommandFlow::Continue(response) => {
                    let _ = reply.send(Ok(response));
                }
                CommandFlow::Activate(response) => {
                    let _ = reply.send(Ok(response));
                    info!("BootstrapLocal: activation flow – exiting loop");
                    return BootstrapRunOutcome::Activate { storage: self.storage };
                }
                CommandFlow::Reset(response) => {
                    let _ = reply.send(response);
                    info!("BootstrapLocal: reset flow – exiting loop");
                    return BootstrapRunOutcome::Reset { storage: self.storage };
                }
            }
        }
        info!("BootstrapLocal command loop exited (channel closed)");
        BootstrapRunOutcome::ChannelClosed { storage: self.storage }
    }

    // ── Command Processing ──

    #[instrument(skip_all)]
    async fn process(&mut self, cmd: BootstrapCommand) -> CommandFlow {
        match cmd {
            BootstrapCommand::LoadSnapshot => self.handle_load_snapshot().map_or_else(
                |e| {
                    tracing::error!(error = %e, "LoadSnapshot failed");
                    CommandFlow::Continue(BootstrapResponse::Unit)
                },
                |r| CommandFlow::Continue(r),
            ),
            BootstrapCommand::SetLanguage { lang } => self.handle_set_language(lang).map_or_else(
                |e| {
                    tracing::error!(error = %e, "SetLanguage failed");
                    CommandFlow::Continue(BootstrapResponse::Unit)
                },
                |r| CommandFlow::Continue(r),
            ),
            BootstrapCommand::SavePermissionDecision { kind, decision } => {
                self.handle_save_permission_decision(kind, decision).map_or_else(
                    |e| {
                        tracing::error!(error = %e, "SavePermissionDecision failed");
                        CommandFlow::Continue(BootstrapResponse::Unit)
                    },
                    |r| CommandFlow::Continue(r),
                )
            }
            BootstrapCommand::SavePermissionIntent { kind, intent } => {
                self.handle_save_permission_intent(kind, intent).map_or_else(
                    |e| {
                        tracing::error!(error = %e, "SavePermissionIntent failed");
                        CommandFlow::Continue(BootstrapResponse::Unit)
                    },
                    |r| CommandFlow::Continue(r),
                )
            }
            BootstrapCommand::BeginPlatformPermissionRequest {
                kind,
                activity_generation,
            } => self
                .handle_begin_platform_permission_request(kind, activity_generation)
                .map_or_else(
                    |e| {
                        tracing::error!(error = %e, "BeginPlatformPermissionRequest failed");
                        CommandFlow::Continue(BootstrapResponse::Unit)
                    },
                    |r| CommandFlow::Continue(r),
                ),
            BootstrapCommand::SubmitPlatformPermissionResult {
                kind,
                setup_session_id,
                request_generation,
                platform_status,
            } => self
                .handle_submit_platform_permission_result(kind, setup_session_id, request_generation, platform_status)
                .map_or_else(
                    |e| {
                        tracing::error!(error = %e, "SubmitPlatformPermissionResult failed");
                        CommandFlow::Continue(BootstrapResponse::Unit)
                    },
                    |r| CommandFlow::Continue(r),
                ),
            BootstrapCommand::SetDisplayName { name } => self
                .handle_set_display_name(name)
                .map_or_else(CommandFlow::Failed, |r| CommandFlow::Continue(r)),
            BootstrapCommand::SaveSharingPreference { enabled } => self
                .handle_save_sharing_preference(enabled)
                .map_or_else(CommandFlow::Failed, |r| CommandFlow::Continue(r)),
            BootstrapCommand::FinishAndActivate {
                accepted_license_version,
            } => self.handle_finish_and_activate(accepted_license_version).await,
            BootstrapCommand::RestartSetupWizard { keep_covers } => self.handle_reset(keep_covers, false),
            BootstrapCommand::SubmitFactoryReset { keep_covers } => self.handle_reset(keep_covers, true),
        }
    }

    // ── Load Snapshot ──

    /// Assemble the full setup snapshot from all truth sources.
    fn handle_load_snapshot(&self) -> Result<BootstrapResponse> {
        let db = self.storage.app_db();

        let setup_state = self.load_setup_state_safe();
        let frontend_settings = db.get_frontend_settings().unwrap_or_default();
        let backend_settings = db.get_backend_settings().unwrap_or_default();
        let identity = db.get_auth_identity().unwrap_or_else(|_| {
            // First launch: identity is created but may not be persisted yet.
            // Use system device name as fallback.
            let mut id = LocalIdentity::build(
                iroh::SecretKey::generate().public(),
                vec![],
                lianyin_share::default_setup_display_name(),
                String::new(),
                lianyin_share::detect_device_type(),
            );
            id.set_bootstrap_display_name(lianyin_share::default_setup_display_name());
            id
        });
        let permission_store = self.load_or_init_permission_store()?;
        let setup_session_id = permission_store.setup_session_id;
        let permissions = permission_store
            .permissions
            .into_iter()
            .filter(|permission| permission.setup_session_id == setup_session_id)
            .collect();

        Ok(BootstrapResponse::Snapshot(SetupSnapshot {
            setup_session_id,
            setup_state,
            language: frontend_settings.locale,
            display_name: identity.display_name.clone(),
            display_name_source: identity.display_name_source,
            permissions,
            sharing_enabled: !cfg!(feature = "local-preview") && backend_settings.network_services_enabled,
            listen_port: backend_settings.listen_port,
            listen_port_auto: backend_settings.listen_port_auto,
        }))
    }

    // ── Load Setup State (corrupt recovery) ──

    /// Load setup state with corrupt-file recovery.
    ///
    /// If `setup_state.json` fails to parse, the corrupt file is backed up
    /// (renamed to `setup_state.json.corrupt`) and a default `SetupState`
    /// (`Required`) is returned.
    fn load_setup_state_safe(&self) -> SetupState {
        let db = self.storage.app_db();
        match db.get_setup_state() {
            Ok(state) => state,
            Err(e) => {
                warn!(error = %e, "Corrupt setup_state.json, backing up and resetting to Required");
                self.backup_corrupt_setup_state();
                SetupState::default()
            }
        }
    }

    fn backup_corrupt_setup_state(&self) {
        let setup_path = lianyin_share::data_dir().join("config").join("setup_state.json");
        if setup_path.exists() {
            let backup_path = setup_path.with_extension("json.corrupt");
            if let Err(e) = std::fs::rename(&setup_path, &backup_path) {
                warn!(error = %e, "Failed to backup corrupt setup_state.json");
            } else {
                info!(backup = %backup_path.display(), "Corrupt setup_state.json backed up");
            }
        }
    }

    // ── Set Language ──

    fn handle_set_language(&mut self, lang: String) -> Result<BootstrapResponse> {
        let db = self.storage.app_db();
        let mut settings = db.get_frontend_settings()?;
        settings.locale = Some(lang);
        db.set_frontend_settings(&settings)?;
        info!(locale = %settings.locale.as_deref().unwrap_or("none"), "Language set");
        Ok(BootstrapResponse::Unit)
    }

    // ── Save Permission Decision ──

    /// Upsert a permission decision by kind.
    fn handle_save_permission_decision(
        &mut self,
        kind: SetupPermissionKind,
        decision: SetupPermissionDecision,
    ) -> Result<BootstrapResponse> {
        let intent = match decision {
            SetupPermissionDecision::Granted | SetupPermissionDecision::NotRequired => SetupPermissionIntent::Allow,
            SetupPermissionDecision::Later => SetupPermissionIntent::Later,
            SetupPermissionDecision::Denied => SetupPermissionIntent::Deny,
        };
        self.handle_save_permission_intent(kind, intent)?;

        let db = self.storage.app_db();
        let mut store = self.load_or_init_permission_store()?;
        let setup_session_id = store.setup_session_id.clone();
        let permission = upsert_permission(&mut store, kind, setup_session_id);
        match decision {
            SetupPermissionDecision::Granted => {
                permission.platform_status = SetupPlatformPermissionStatus::Granted;
                permission.effective_status = SetupPermissionEffectiveStatus::Satisfied;
            }
            SetupPermissionDecision::NotRequired => {
                permission.platform_status = SetupPlatformPermissionStatus::NotRequired;
                permission.effective_status = SetupPermissionEffectiveStatus::Satisfied;
            }
            SetupPermissionDecision::Denied => {
                permission.platform_status = SetupPlatformPermissionStatus::Denied;
                permission.effective_status = SetupPermissionEffectiveStatus::BlockedByUser;
            }
            SetupPermissionDecision::Later => {
                permission.platform_status = SetupPlatformPermissionStatus::Unknown;
                permission.effective_status = SetupPermissionEffectiveStatus::BlockedByUser;
            }
        }
        permission.pending_android_request_id = None;
        db.save_setup_permission_state(&store)?;
        info!(?kind, ?decision, "Permission decision saved");
        Ok(BootstrapResponse::PermissionSaved)
    }

    fn handle_save_permission_intent(
        &mut self,
        kind: SetupPermissionKind,
        intent: SetupPermissionIntent,
    ) -> Result<BootstrapResponse> {
        let db = self.storage.app_db();
        let mut store = self.load_or_init_permission_store()?;
        let setup_session_id = store.setup_session_id.clone();
        let permission = upsert_permission(&mut store, kind, setup_session_id);
        permission.user_intent = intent;
        permission.last_error = None;
        match intent {
            SetupPermissionIntent::Allow => {
                if matches!(
                    permission.platform_status,
                    SetupPlatformPermissionStatus::Granted | SetupPlatformPermissionStatus::NotRequired
                ) {
                    permission.effective_status = SetupPermissionEffectiveStatus::Satisfied;
                } else {
                    permission.effective_status = SetupPermissionEffectiveStatus::Pending;
                }
            }
            SetupPermissionIntent::Deny | SetupPermissionIntent::Later | SetupPermissionIntent::Unknown => {
                permission.effective_status = SetupPermissionEffectiveStatus::BlockedByUser;
                permission.pending_android_request_id = None;
            }
        }
        db.save_setup_permission_state(&store)?;
        info!(?kind, ?intent, "Permission intent saved");
        Ok(BootstrapResponse::PermissionSaved)
    }

    fn handle_begin_platform_permission_request(
        &mut self,
        kind: SetupPermissionKind,
        activity_generation: u64,
    ) -> Result<BootstrapResponse> {
        let db = self.storage.app_db();
        let mut store = self.load_or_init_permission_store()?;
        let setup_session_id = store.setup_session_id.clone();
        let permission = upsert_permission(&mut store, kind, setup_session_id.clone());
        permission.user_intent = SetupPermissionIntent::Allow;
        permission.platform_status = SetupPlatformPermissionStatus::Unknown;
        permission.effective_status = SetupPermissionEffectiveStatus::Pending;
        permission.request_generation = permission.request_generation.saturating_add(1);
        permission.last_error = None;
        let android_request_id = format!(
            "{}:{}:{}:{}",
            android_request_kind_key(kind),
            setup_session_id,
            permission.request_generation,
            uuid::Uuid::now_v7()
        );
        permission.pending_android_request_id = Some(android_request_id.clone());
        let request = SetupPlatformPermissionRequest {
            kind,
            setup_session_id,
            request_generation: permission.request_generation,
            android_request_id,
            activity_generation,
        };
        db.save_setup_permission_state(&store)?;
        info!(
            ?kind,
            request_generation = request.request_generation,
            activity_generation,
            "Platform permission request started"
        );
        Ok(BootstrapResponse::PlatformPermissionRequestStarted(request))
    }

    fn handle_submit_platform_permission_result(
        &mut self,
        kind: SetupPermissionKind,
        setup_session_id: String,
        request_generation: u64,
        platform_status: SetupPlatformPermissionStatus,
    ) -> Result<BootstrapResponse> {
        let db = self.storage.app_db();
        let mut store = self.load_or_init_permission_store()?;
        if setup_session_id != store.setup_session_id {
            warn!(?kind, %setup_session_id, current_session = %store.setup_session_id, "Ignoring stale permission result session");
            return Ok(BootstrapResponse::PermissionSaved);
        }
        let current_session = store.setup_session_id.clone();
        let permission = upsert_permission(&mut store, kind, current_session);
        if request_generation != permission.request_generation {
            warn!(
                ?kind,
                request_generation,
                current_generation = permission.request_generation,
                "Ignoring stale permission result generation"
            );
            return Ok(BootstrapResponse::PermissionSaved);
        }

        permission.platform_status = platform_status;
        permission.pending_android_request_id = None;
        permission.effective_status = if permission.user_intent != SetupPermissionIntent::Allow {
            SetupPermissionEffectiveStatus::BlockedByUser
        } else {
            effective_status_for_platform(platform_status)
        };
        db.save_setup_permission_state(&store)?;
        info!(?kind, ?platform_status, "Platform permission result saved");
        Ok(BootstrapResponse::PermissionSaved)
    }

    // ── Set Display Name ──

    fn handle_set_display_name(&mut self, name: String) -> Result<BootstrapResponse> {
        let name = lianyin_share::user_text::normalize_required_name(&name)?;
        let db = self.storage.app_db();
        db.update_auth_identity_with(|identity: &mut LocalIdentity| {
            identity.set_display_name(name.clone());
            Ok((true, ()))
        })?;
        info!(
            characters = name.chars().count(),
            bytes = name.len(),
            "Display name set (user-defined from setup)"
        );
        Ok(BootstrapResponse::Unit)
    }

    // ── Save Sharing Preference ──

    fn handle_save_sharing_preference(&mut self, enabled: bool) -> Result<BootstrapResponse> {
        // Never overwrite the full build's saved preference.
        if cfg!(feature = "local-preview") {
            anyhow::ensure!(!enabled, "Peer sharing is unavailable in the local preview");
            return Ok(BootstrapResponse::Unit);
        }
        let db = self.storage.app_db();
        db.update_backend_settings(|settings| {
            settings.network_services_enabled = enabled;
            Ok(())
        })?;
        info!(enabled, "Sharing preference saved");
        Ok(BootstrapResponse::Unit)
    }

    // ── Finish And Activate ──

    /// Mark setup as completed and freeze the command queue.
    #[instrument(skip_all)]
    async fn handle_finish_and_activate(&mut self, accepted_license_version: Option<String>) -> CommandFlow {
        let state = match self.storage.app_db().get_setup_state() {
            Ok(state) => state,
            Err(error) => {
                return CommandFlow::Continue(setup_submit_failed_response(
                    SetupSubmitFailureReason::SetupStateWriteFailed,
                    error,
                ));
            }
        };
        if !state.is_completed() && accepted_license_version.as_deref() != Some(lianyin_share::license::LICENSE_VERSION)
        {
            return CommandFlow::Continue(BootstrapResponse::LicenseAcceptanceRequired {
                required_version: lianyin_share::license::LICENSE_VERSION.to_string(),
            });
        }
        info!("Finishing setup – activating");

        let db = self.storage.app_db();
        // Permission acceptance does not opt the user into sharing. The sharing
        // preference was already persisted by SaveSharingPreference.
        if let Err(error) = db.complete_setup_with_license() {
            tracing::error!(%error, "Failed to commit setup completion and license acceptance");
            return CommandFlow::Continue(setup_submit_failed_response(
                SetupSubmitFailureReason::SetupStateWriteFailed,
                error,
            ));
        }

        // 2. Freeze the command queue
        {
            let mut frozen = self.frozen.lock().await;
            *frozen = true;
        }
        info!("Bootstrap command queue frozen");

        // 3. Drain any pending commands (reject them)
        while let Ok((cmd, reply)) = self.rx.try_recv() {
            if cmd.allowed_when_frozen() {
                warn!(?cmd, "Processing command queued during activation freeze");
                let BootstrapCommand::SubmitFactoryReset { keep_covers } = cmd else {
                    let _ = reply.send(Err(anyhow!("Activation already submitted")));
                    continue;
                };
                match self.handle_reset(keep_covers, true) {
                    CommandFlow::Failed(error) => {
                        let _ = reply.send(Err(error));
                    }
                    CommandFlow::Reset(response) => {
                        let cleanup_completed = response.is_ok();
                        let _ = reply.send(response);
                        return CommandFlow::Reset(if cleanup_completed {
                            Ok(BootstrapResponse::ActivationSubmitted)
                        } else {
                            Err(anyhow!("Application must restart to finish the pending factory reset"))
                        });
                    }
                    CommandFlow::Continue(response) | CommandFlow::Activate(response) => {
                        let _ = reply.send(Ok(response));
                    }
                }
            } else {
                warn!(?cmd, "Rejecting command after activation freeze");
                let _ = reply.send(Err(anyhow!("Activation already submitted")));
            }
        }

        info!("Activation submitted successfully");
        CommandFlow::Activate(BootstrapResponse::ActivationSubmitted)
    }

    // ── Reset / Restart ──

    fn handle_reset(&self, keep_covers: bool, exit_after_reset: bool) -> CommandFlow {
        info!(keep_covers, exit_after_reset, "Reset requested from setup");
        let db = self.storage.app_db();
        if let Err(error) = db.request_bootstrap_factory_reset(keep_covers) {
            tracing::error!(%error, "Could not record factory reset");
            return CommandFlow::Failed(error);
        }
        if let Err(error) = db.complete_factory_reset() {
            // Recovery retries this intent on reopen. End setup now so no new
            // setup changes can be written and then erased by the pending reset.
            tracing::error!(%error, "Factory reset cleanup incomplete; retry on reopen");
            return CommandFlow::Reset(Err(error));
        }
        if exit_after_reset {
            CommandFlow::Reset(Ok(BootstrapResponse::ResetSubmitted))
        } else {
            CommandFlow::Continue(BootstrapResponse::SetupRestarted)
        }
    }

    fn load_or_init_permission_store(&self) -> Result<lianyin_share::structs::bootstrap::SetupPermissionStore> {
        let db = self.storage.app_db();
        let store = db.get_setup_permission_state().unwrap_or_default();
        if store.setup_session_id.is_empty() {
            let initialized = lianyin_share::structs::bootstrap::SetupPermissionStore::default();
            db.save_setup_permission_state(&initialized)?;
            return Ok(initialized);
        }
        Ok(store)
    }
}

#[cfg(test)]
mod user_text_tests {
    use super::BootstrapLocal;
    use crate::lifecycle::storage::StorageOwner;

    #[test]
    fn user_text_bootstrap_display_name_rejects_invalid_input_without_persisting() {
        let temp_dir = tempfile::TempDir::new().expect("bootstrap validation tempdir");
        let storage = StorageOwner::new_for_test(temp_dir.path().to_path_buf()).expect("bootstrap validation storage");
        let before = storage.app_db().get_auth_identity().expect("initial identity");
        let (mut local, _client) = BootstrapLocal::new(storage);

        let error = local
            .handle_set_display_name("unsafe\nname".to_string())
            .expect_err("invalid display name must be rejected");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some()
        );
        let after = local.db().get_auth_identity().expect("identity after rejection");
        assert_eq!(after.display_name, before.display_name);
        assert_eq!(after.display_name_source, before.display_name_source);
    }
}

fn upsert_permission(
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

fn setup_submit_failed_response(reason: SetupSubmitFailureReason, error: impl Display) -> BootstrapResponse {
    BootstrapResponse::SetupSubmitFailed {
        reason,
        technical_message: error.to_string(),
    }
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

fn android_request_kind_key(kind: SetupPermissionKind) -> &'static str {
    match kind {
        SetupPermissionKind::LocalNetwork => "local_network",
        SetupPermissionKind::BluetoothConnect => "bluetooth_connect",
        SetupPermissionKind::DeviceNameSuggestion => "device_name_suggestion",
        SetupPermissionKind::MediaNotifications => "media_notifications",
        SetupPermissionKind::Storage => "storage",
    }
}
