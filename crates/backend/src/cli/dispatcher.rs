use std::sync::Arc;

mod account;
mod library;
mod management;
mod music;
mod output;
mod page;
mod playback;
mod queue;
mod resource;
mod source;
mod subscription;
mod update;
mod zone;

#[cfg(test)]
#[path = "dispatcher/playback_tests.rs"]
mod playback_tests;

use lianyin_share::structs::{
    bootstrap::{
        BootstrapClient, BootstrapResponse, SetupPermissionDecision, SetupPermissionKind, StartupRecoveryClient,
        StartupRecoveryCommand,
    },
    invoke::{
        ApproveAccessRequestInvoke, CancelPairingInvoke, ConfirmPairingInvoke, ConnectDirectInvoke,
        ConnectDirectStatus, ContinuePairingInvoke, GetPairingStatusInvoke, InitiatePairingInvoke,
        InitiatePairingReturn, InvokeSenderTrait, PairingSessionRef, RejectAccessRequestInvoke, RevokeAccessInvoke,
        SendAccessRequestInvoke, SendAccessRequestReturn, SetCatalogUpdatePolicyInvoke, SetFilePlaybackBehaviorInvoke,
        SetNetworkPreferencesInvoke, UpdateDisplayNameInvoke,
    },
    lifecycle::{BlockingStartupError, StartupRecoveryAction},
    permission::{DeviceRole, Permissions, UserRelation},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    contract::{
        AccessCommand, CLI_SCHEMA_VERSION, CliCommand, CliError, CliErrorCode, CliRequest, CliResponse,
        CommercialCommand, NodeCommand, PairCommand, ServiceCommand, SettingsCommand, SetupCommand,
    },
    invoke_client::InvokeClient,
};

#[derive(Clone)]
pub struct CliDispatcher {
    expected_profile_hash: Arc<str>,
    phase: Arc<RwLock<CliPhase>>,
    shutdown: CancellationToken,
    logging: Option<lianyin_logging::LogControl>,
    host_kind: &'static str,
}

#[derive(Clone)]
enum CliPhase {
    Starting,
    Bootstrap(BootstrapClient),
    Activated(InvokeClient),
    Failed {
        error: Arc<BlockingStartupError>,
        recovery: Option<StartupRecoveryClient>,
    },
    Draining,
}

impl CliDispatcher {
    pub fn starting(expected_profile_hash: impl Into<Arc<str>>, shutdown: CancellationToken) -> Self {
        Self {
            expected_profile_hash: expected_profile_hash.into(),
            phase: Arc::new(RwLock::new(CliPhase::Starting)),
            shutdown,
            logging: None,
            host_kind: "unknown",
        }
    }

    pub async fn set_bootstrap(&self, client: BootstrapClient) {
        self.set_phase(CliPhase::Bootstrap(client)).await;
    }

    pub async fn set_starting(&self) {
        self.set_phase(CliPhase::Starting).await;
    }

    pub async fn set_failed(&self, error: BlockingStartupError) {
        self.set_phase(CliPhase::Failed {
            error: Arc::new(error),
            recovery: None,
        })
        .await;
    }

    pub async fn set_recoverable_failure(&self, error: BlockingStartupError, recovery: StartupRecoveryClient) {
        self.set_phase(CliPhase::Failed {
            error: Arc::new(error),
            recovery: Some(recovery),
        })
        .await;
    }

    async fn retry_startup(&self, port: Option<crate::cli::contract::ListenPort>) -> Result<Value, CliError> {
        use crate::cli::contract::ListenPort;
        let action = if port.is_some() {
            StartupRecoveryAction::EditPort
        } else {
            StartupRecoveryAction::Retry
        };
        let client = {
            let mut phase = self.phase.write().await;
            let CliPhase::Failed {
                error,
                recovery: Some(client),
            } = &*phase
            else {
                return Err(unavailable(
                    "startup recovery is unavailable; check `lianyinctl service status`",
                ));
            };
            if client.is_closed() || !error.recovery_actions.contains(&action) {
                return Err(unavailable(
                    "this startup failure does not support the requested recovery",
                ));
            }
            let client = client.clone();
            // Reserve this attempt before releasing the phase lock. Concurrent
            // retries must not queue a second activation against stale failure state.
            *phase = CliPhase::Starting;
            client
        };
        let command = match port {
            Some(ListenPort::Fixed(port)) => StartupRecoveryCommand::EditPort { port: Some(port.get()) },
            Some(ListenPort::Auto) => StartupRecoveryCommand::EditPort { port: None },
            None => StartupRecoveryCommand::RetryActivation,
        };
        // The host owns the final phase, including a rejected retry and shutdown.
        client.send(command).await.map_err(backend_error)?;
        let phase = self.phase.read().await;
        match &*phase {
            CliPhase::Failed { error, .. } => Err(backend_error(&error.technical_message)),
            CliPhase::Draining => Err(unavailable("backend is draining")),
            _ => Ok(service_status(&phase)),
        }
    }

    async fn set_phase(&self, next: CliPhase) {
        let mut phase = self.phase.write().await;
        if !matches!(&*phase, CliPhase::Draining) {
            *phase = next;
        }
    }

    pub fn bootstrap(
        expected_profile_hash: impl Into<Arc<str>>,
        client: BootstrapClient,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            expected_profile_hash: expected_profile_hash.into(),
            phase: Arc::new(RwLock::new(CliPhase::Bootstrap(client))),
            shutdown,
            logging: None,
            host_kind: "unknown",
        }
    }

    pub fn activated(
        expected_profile_hash: impl Into<Arc<str>>,
        client: InvokeClient,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            expected_profile_hash: expected_profile_hash.into(),
            phase: Arc::new(RwLock::new(CliPhase::Activated(client))),
            shutdown,
            logging: None,
            host_kind: "unknown",
        }
    }

    /// Set by the process assembly, never inferred from business readiness.
    pub fn with_host_kind(mut self, kind: &'static str) -> Self {
        self.host_kind = kind;
        self
    }

    pub fn with_logging(mut self, logging: Option<lianyin_logging::LogControl>) -> Self {
        self.logging = logging;
        self
    }

    pub async fn set_activated(&self, client: InvokeClient) {
        self.set_phase(CliPhase::Activated(client)).await;
    }

    pub async fn begin_draining(&self) {
        *self.phase.write().await = CliPhase::Draining;
        self.shutdown.cancel();
    }

    pub async fn dispatch(&self, request: CliRequest) -> CliResponse {
        // Capture before any phase/target/snapshot await; transport adoption keeps this identity.
        let playback_sequence = lianyin_share::structs::invoke::next_playback_request_id();
        let request_id = request.request_id.clone();
        if let Err(error) = self.validate_envelope(&request) {
            return CliResponse::failure(request_id, error);
        }

        if let CliCommand::Service(ServiceCommand::LogLevel { level }) = &request.command {
            // Keep the phase guard through this mutation so draining
            // cannot begin between the phase check and filter replacement.
            let phase = self.phase.read().await;
            let result = if level.is_some() && matches!(*phase, CliPhase::Draining) {
                Err(unavailable("backend is draining"))
            } else if let Some(logging) = &self.logging {
                let state = match level {
                    Some(level) => {
                        let logging = logging.clone();
                        let level = *level;
                        tokio::task::spawn_blocking(move || logging.set_level(level))
                            .await
                            .map_err(backend_error)
                            .and_then(|result| result.map_err(backend_error))
                    }
                    None => Ok(logging.state()),
                };
                state.and_then(to_value)
            } else {
                Err(unavailable("process logging is unavailable"))
            };
            return match result {
                Ok(state) => CliResponse::success(request_id, state),
                Err(error) => CliResponse::failure(request_id, error),
            };
        }

        if matches!(request.command, CliCommand::Service(ServiceCommand::Stop)) {
            self.begin_draining().await;
            return CliResponse::success(request_id, json!({ "stopping": true, "pid": std::process::id() }));
        }

        if let CliCommand::Service(ServiceCommand::Retry { port }) = &request.command {
            return match self.retry_startup(*port).await {
                Ok(data) => CliResponse::success(request_id, data),
                Err(error) => CliResponse::failure(request_id, error),
            };
        }

        // Snapshot the phase before awaiting a backend request. Holding the read
        // guard across that await would let a slow request delay `service stop`
        // from entering the draining phase.
        let phase = self.phase.read().await.clone();
        let result = match (&phase, request.command) {
            (CliPhase::Activated(client), CliCommand::Output(command)) => {
                output::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Zone(command)) => {
                zone::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Playback(command)) => {
                playback::dispatch(&client.with_playback_sequence(playback_sequence), command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Queue(command)) => {
                queue::dispatch(client, command, &request_id).await
            }
            (_, CliCommand::Service(ServiceCommand::Status)) => {
                let mut data = service_status(&phase);
                data["host_kind"] = self.host_kind.into();
                data["pid"] = std::process::id().into();
                data["version"] = lianyin_local_ipc::APP_VERSION.into();
                data["features"] = json!({"desktop_audio_routing": cfg!(feature="desktop-audio-routing")});
                Ok(data)
            }
            (CliPhase::Bootstrap(client), CliCommand::Setup(command)) => dispatch_setup(client, command).await,
            (CliPhase::Activated(_), CliCommand::Setup(SetupCommand::Status)) => Ok(json!({"completed": true})),
            (CliPhase::Activated(client), CliCommand::Network(command)) => management::network(client, command).await,
            (CliPhase::Activated(client), CliCommand::Music(command)) => {
                music::music(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Playlist(command)) => {
                music::playlist(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Storage(command)) => management::storage(client, command).await,
            (CliPhase::Activated(client), CliCommand::Settings(command)) => dispatch_settings(client, command).await,
            (CliPhase::Activated(client), CliCommand::Resource(command)) => resource::dispatch(client, command).await,
            (CliPhase::Activated(client), CliCommand::Source(command)) => {
                source::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Library(command)) => {
                library::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Update(command)) => {
                update::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Subscription(command)) => {
                subscription::dispatch(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Node(command)) => {
                dispatch_node(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Pair(command)) => dispatch_pair(client, command).await,
            (CliPhase::Activated(client), CliCommand::Access(command)) => {
                dispatch_access(client, command, &request_id).await
            }
            (CliPhase::Activated(client), CliCommand::Commercial(command)) => account::dispatch(client, command).await,
            (CliPhase::Draining, _) => Err(unavailable("backend is draining")),
            (CliPhase::Starting, _) => Err(unavailable("backend is starting; check `lianyinctl service status`")),
            (CliPhase::Failed { .. }, _) => Err(unavailable(
                "backend startup failed; check `lianyinctl service status` for recovery",
            )),
            (CliPhase::Bootstrap(_), _) => Err(unavailable("command requires completed setup")),
            (CliPhase::Activated(_), CliCommand::Setup(_)) => Err(unavailable("setup is already completed")),
            (
                _,
                CliCommand::Service(
                    ServiceCommand::Stop | ServiceCommand::Retry { .. } | ServiceCommand::LogLevel { .. },
                ),
            ) => {
                unreachable!("process service commands handled before phase dispatch")
            }
        };

        match result {
            Ok(data) => CliResponse::success(request_id, data),
            Err(error) => CliResponse::failure(request_id, error),
        }
    }

    fn validate_envelope(&self, request: &CliRequest) -> Result<(), CliError> {
        if request.schema_version != CLI_SCHEMA_VERSION {
            return Err(unavailable(format!(
                "CLI schema mismatch: expected {CLI_SCHEMA_VERSION}, got {}",
                request.schema_version
            )));
        }
        if request.profile_hash != self.expected_profile_hash.as_ref() {
            return Err(unavailable("profile hash mismatch"));
        }
        Uuid::parse_str(&request.request_id).map_err(|_| invalid_argument("request_id must be a UUID"))?;
        Ok(())
    }
}

fn service_status(phase: &CliPhase) -> Value {
    let (name, ready, next_action) = match phase {
        CliPhase::Starting => ("starting", false, "Wait, then run `lianyinctl service status`."),
        CliPhase::Bootstrap(_) => (
            "setup_required",
            false,
            "Run `lianyinctl setup status` and complete setup.",
        ),
        CliPhase::Activated(_) => ("ready", true, ""),
        CliPhase::Failed {
            error,
            recovery: Some(client),
        } if !client.is_closed() && error.recovery_actions.contains(&StartupRecoveryAction::EditPort) => (
            "startup_failed",
            false,
            "Run `lianyinctl service retry`; add `--port <PORT>` to change an occupied listen port.",
        ),
        CliPhase::Failed {
            error,
            recovery: Some(client),
        } if !client.is_closed() && error.recovery_actions.contains(&StartupRecoveryAction::Retry) => (
            "startup_failed",
            false,
            "Correct the reported cause, then run `lianyinctl service retry`.",
        ),
        CliPhase::Failed { .. } => (
            "startup_failed",
            false,
            "Run `lianyinctl service stop`, correct the reported cause, then restart the backend.",
        ),
        CliPhase::Draining => ("draining", false, "Wait for the backend to exit."),
    };
    let mut data = json!({
        "running": true, "ready": ready, "phase": name,
        "protocol_version": crate::lifecycle::control_socket::CONTROL_PROTOCOL_VERSION,
    });
    if !next_action.is_empty() {
        data["next_action"] = next_action.into();
    }
    if let CliPhase::Failed { error, recovery } = phase {
        data["failure"] = json!(error.as_ref());
        data["recovery_available"] = json!(recovery.as_ref().is_some_and(|client| !client.is_closed()));
    }
    data
}

async fn dispatch_setup(client: &BootstrapClient, command: SetupCommand) -> Result<Value, CliError> {
    match command {
        SetupCommand::SetPermission { kind, allowed } => {
            if !matches!(
                kind,
                SetupPermissionKind::LocalNetwork
                    | SetupPermissionKind::MediaNotifications
                    | SetupPermissionKind::Storage
            ) {
                return Err(invalid_argument("this permission is not part of headless setup"));
            }
            // Current desktop setup has no app-managed OS permission request.
            // Match that policy without claiming an OS grant or enabling sharing.
            // Android retains its platform request flow and is not a CLI host.
            if cfg!(target_os = "android") {
                return Err(unavailable("use the Android platform permission flow"));
            }
            let decision = if allowed {
                SetupPermissionDecision::NotRequired
            } else {
                SetupPermissionDecision::Denied
            };
            client
                .save_permission_decision(kind, decision)
                .await
                .map_err(backend_error)?;
            let snapshot = client.load_snapshot().await.map_err(backend_error)?;
            Ok(json!({ "updated": true, "permissions": snapshot.permissions }))
        }
        SetupCommand::Status => {
            let snapshot = client.load_snapshot().await.map_err(backend_error)?;
            Ok(json!({
                "setup_state": snapshot.setup_state,
                "display_name": snapshot.display_name,
                "permissions": snapshot.permissions,
                "sharing_enabled": snapshot.sharing_enabled,
                "listen_port": snapshot.listen_port,
                "listen_port_auto": snapshot.listen_port_auto,
            }))
        }
        SetupCommand::SetName { name } => {
            let name = lianyin_share::user_text::normalize_required_name(&name)
                .map_err(|error| invalid_argument(error.to_string()))?;
            client.set_display_name(name).await.map_err(backend_error)?;
            Ok(json!({ "updated": true }))
        }
        SetupCommand::SetSharing { enabled } => {
            client.save_sharing_preference(enabled).await.map_err(backend_error)?;
            Ok(json!({ "updated": true }))
        }
        SetupCommand::Complete {
            accepted_license_version,
        } => match client
            .finish_and_activate_response(accepted_license_version)
            .await
            .map_err(backend_error)?
        {
            BootstrapResponse::ActivationSubmitted => Ok(json!({ "activation_submitted": true })),
            BootstrapResponse::LicenseAcceptanceRequired { required_version } => Err(invalid_argument(format!(
                "Read offline terms with `lianyinctl setup terms`; explicit acceptance required: --accept-license {required_version}"
            ))),
            response => Err(backend_error(format!("setup completion was rejected: {response:?}"))),
        },
    }
}

async fn dispatch_settings(client: &InvokeClient, command: SettingsCommand) -> Result<Value, CliError> {
    match command {
        SettingsCommand::Status => {
            let identity = client.get_local_identity().await.map_err(backend_error)?;
            let sharing = client.get_network_services_status().await.map_err(backend_error)?;
            let settings = client.get_backend_settings().await.map_err(backend_error)?;
            Ok(
                json!({ "display_name": identity.display_name, "sharing": sharing, "fixed_listen_port": settings.fixed_listen_port(), "catalog_update_policy": settings.catalog_update_policy, "file_playback_behavior": settings.file_playback_behavior }),
            )
        }
        SettingsCommand::SetName { name } => {
            let display_name = lianyin_share::user_text::normalize_required_name(&name)
                .map_err(|error| invalid_argument(error.to_string()))?;
            let identity = client
                .update_display_name(UpdateDisplayNameInvoke { display_name })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "updated": true, "display_name": identity.display_name }))
        }
        SettingsCommand::SetSharing { enabled } => {
            let sharing = client
                .set_network_preferences(SetNetworkPreferencesInvoke {
                    enabled: Some(enabled),
                    ..Default::default()
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "updated": true, "sharing": sharing }))
        }
        SettingsCommand::SetUpdatePolicy { policy } => {
            let policy = client
                .set_catalog_update_policy(SetCatalogUpdatePolicyInvoke { policy })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "updated": true, "catalog_update_policy": policy }))
        }
        #[cfg(not(feature = "desktop-audio-routing"))]
        SettingsCommand::Capture { .. } => Err(unavailable("desktop audio routing is unavailable on this host")),
        #[cfg(feature = "desktop-audio-routing")]
        SettingsCommand::Capture { enabled, zone } => {
            use lianyin_share::structs::audio_input::AudioSourceLocation;
            use lianyin_share::structs::invoke::SaveAudioSourceInvoke;
            let current = client.get_local_audio_capture().await.map_err(backend_error)?;
            if enabled.is_none() && zone.is_none() {
                return to_value(current);
            }
            let previous = current.source.as_ref();
            let target = match zone {
                Some(selector) => Some(zone::target_id(client, Some(&selector)).await?),
                None => previous.and_then(|source| source.default_zone_id.clone()),
            };
            let enabled = enabled.unwrap_or_else(|| {
                previous.is_some_and(|source| {
                    matches!(source.location, AudioSourceLocation::LocalCapture { enabled: true })
                })
            });
            client
                .save_audio_source(SaveAudioSourceInvoke {
                    id: previous.map(|source| source.id),
                    name: previous.map_or_else(|| "System audio".into(), |source| source.name.clone()),
                    location: AudioSourceLocation::LocalCapture { enabled },
                    default_zone_id: target,
                })
                .await
                .map_err(backend_error)?;
            to_value(client.get_local_audio_capture().await.map_err(backend_error)?)
        }
        SettingsCommand::SetFileBehavior { behavior } => {
            let behavior = client
                .set_file_playback_behavior(SetFilePlaybackBehaviorInvoke { behavior })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "updated": true, "file_playback_behavior": behavior }))
        }
    }
}

async fn dispatch_node(client: &InvokeClient, command: NodeCommand, request_id: &str) -> Result<Value, CliError> {
    match command {
        NodeCommand::Addresses => {
            Ok(json!({"addresses":client.get_local_pairing_addresses().await.map_err(backend_error)?}))
        }
        NodeCommand::Probe { endpoint_id } => {
            use lianyin_share::structs::invoke::{RetryOfflineClientProbeInvoke, RetryOfflineClientProbeStatus::*};
            let result = client
                .retry_offline_client_probe(RetryOfflineClientProbeInvoke { endpoint_id })
                .await
                .map_err(backend_error)?;
            match result.status {
                Connected | AlreadyReachable => to_value(result),
                Blocked => Err(backend_error("device is blocked")),
                NoUsableAddress => Err(unavailable("no usable saved address")),
                NetworkUnavailable => Err(unavailable("network unavailable")),
                Busy => Err(unavailable("probe in progress")),
            }
        }
        NodeCommand::Nickname { endpoint_id, name } => {
            client
                .update_peer_nickname(lianyin_share::structs::invoke::UpdatePeerNicknameInvoke {
                    endpoint_id,
                    nickname: name,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"updated":true}))
        }
        NodeCommand::Block { endpoint_id } => {
            client
                .block_peer(lianyin_share::structs::invoke::BlockPeerInvoke { endpoint_id })
                .await
                .map_err(backend_error)?;
            Ok(json!({"blocked":true}))
        }
        NodeCommand::Unblock { endpoint_id } => {
            client
                .unblock_peer(lianyin_share::structs::invoke::UnblockPeerInvoke { endpoint_id })
                .await
                .map_err(backend_error)?;
            Ok(json!({"blocked":false}))
        }
        NodeCommand::RemoveAddress {
            endpoint_id,
            host,
            port,
        } => {
            client
                .remove_direct_address(lianyin_share::structs::invoke::RemoveDirectAddressInvoke {
                    endpoint_id,
                    host,
                    port: port.get(),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"removed":true}))
        }
        NodeCommand::Identity => to_value(client.get_local_identity().await.map_err(backend_error)?),
        NodeCommand::List(paging) => {
            validate_page(paging.limit)?;
            let items = client.get_discovered_clients().await.map_err(backend_error)?;
            page::collection_page(
                items.into_iter().map(|item| (item.endpoint_id.clone(), item)),
                paging,
                request_id,
                "items",
                json!({}),
            )
        }
        NodeCommand::Discover(paging) => {
            validate_page(paging.limit)?;
            let items = client.get_discovery_candidates().await.map_err(backend_error)?;
            page::collection_page(
                items.into_iter().map(|item| (item.endpoint_id.clone(), item)),
                paging,
                request_id,
                "items",
                json!({}),
            )
        }
        NodeCommand::Connect { address } => {
            let address = lianyin_share::user_text::normalize_direct_address(&address)
                .map_err(|_| invalid_argument("expected host:port or [IPv6]:port"))?;
            let result = client
                .connect_direct(ConnectDirectInvoke { address })
                .await
                .map_err(backend_error)?;
            if matches!(result.status, ConnectDirectStatus::Blocked) {
                return Err(backend_error("connection rejected: this device is blocked"));
            }
            to_value(result)
        }
    }
}

async fn dispatch_pair(client: &InvokeClient, command: PairCommand) -> Result<Value, CliError> {
    match command {
        PairCommand::Start { endpoint_id } => {
            let result = client
                .initiate_pairing(InitiatePairingInvoke {
                    target_endpoint_id: endpoint_id,
                    direct_address: None,
                    operation_id: None,
                })
                .await
                .map_err(backend_error)?;
            match result {
                InitiatePairingReturn::Started { session } => Ok(json!({ "session": session })),
                InitiatePairingReturn::ConvergedAsResponder { session } => {
                    Ok(json!({ "session": session, "converged_as_responder": true }))
                }
                InitiatePairingReturn::AlreadyBound => Ok(json!({ "already_bound": true })),
                InitiatePairingReturn::RateLimited => Err(backend_error(
                    "pairing rate limited; wait before starting another attempt",
                )),
            }
        }
        PairCommand::Confirm {
            endpoint_id,
            request_id,
            session_id,
        } => {
            client
                .confirm_pairing(ConfirmPairingInvoke {
                    endpoint_id,
                    session: parse_pairing_session(&request_id, &session_id)?,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "locally_confirmed": true }))
        }
        PairCommand::Continue {
            endpoint_id,
            request_id,
            session_id,
        } => {
            let session = client
                .continue_pairing(ContinuePairingInvoke {
                    endpoint_id,
                    session: parse_pairing_session(&request_id, &session_id)?,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "session": session }))
        }
        PairCommand::Status {
            endpoint_id,
            request_id,
            session_id,
        } => {
            let session = parse_pairing_session(&request_id, &session_id)?;
            let status = client
                .get_pairing_status(GetPairingStatusInvoke { endpoint_id, session })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "status": status }))
        }
        PairCommand::Cancel {
            endpoint_id,
            request_id,
            session_id,
        } => {
            client
                .cancel_pairing(CancelPairingInvoke {
                    endpoint_id,
                    request_id: parse_uuid(&request_id, "request_id")?,
                    pairing_session_id: parse_uuid(&session_id, "session_id")?,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "cancelled": true }))
        }
    }
}

fn parse_pairing_session(request_id: &str, session_id: &str) -> Result<PairingSessionRef, CliError> {
    Ok(PairingSessionRef {
        request_id: parse_uuid(request_id, "request_id")?,
        pairing_session_id: parse_uuid(session_id, "session_id")?,
    })
}

async fn dispatch_access(client: &InvokeClient, command: AccessCommand, request_id: &str) -> Result<Value, CliError> {
    match command {
        AccessCommand::Cancel {
            endpoint_id,
            request_id,
        } => {
            let result = client
                .cancel_access_request(lianyin_share::structs::invoke::CancelAccessRequestInvoke {
                    endpoint_id,
                    request_id: parse_uuid(&request_id, "request_id")?,
                })
                .await
                .map_err(backend_error)?;
            to_value(result)
        }
        AccessCommand::Relinquish { endpoint_id } => {
            let result = client
                .relinquish_inbound_access(lianyin_share::structs::invoke::RelinquishInboundAccessInvoke {
                    endpoint_id,
                })
                .await
                .map_err(backend_error)?;
            to_value(result)
        }
        AccessCommand::Update {
            endpoint_id,
            role,
            relation,
            permissions_bits,
        } => {
            let (role, relation, custom) = grant(&role, &relation, permissions_bits)?;
            let permissions =
                custom.unwrap_or_else(|| lianyin_share::structs::permission::compute_tag_permissions(role, relation));
            client
                .update_permissions(lianyin_share::structs::invoke::UpdatePermissionsInvoke {
                    endpoint_id,
                    permissions,
                    device_role: Some(role),
                    user_relation: Some(relation),
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({"updated":true}))
        }
        AccessCommand::Pending(paging) => {
            validate_page(paging.limit)?;
            let result = client.get_pending_requests().await.map_err(backend_error)?;
            page::collection_page(
                result
                    .requests
                    .into_iter()
                    .map(|item| (item.request_id.to_string(), item)),
                paging,
                request_id,
                "requests",
                json!({}),
            )
        }
        AccessCommand::Request {
            endpoint_id,
            role,
            relation,
            message,
        } => {
            let result = client
                .send_access_request(SendAccessRequestInvoke {
                    endpoint_id,
                    message,
                    requested_role: parse_role(&role)?,
                    requested_relation: parse_relation(&relation)?,
                })
                .await
                .map_err(backend_error)?;
            match result {
                SendAccessRequestReturn::Admitted => Ok(json!({"requested": true})),
                rejection => Err(backend_error(format!("access request rejected: {rejection:?}"))),
            }
        }
        AccessCommand::Approve {
            request_id,
            role,
            relation,
            permissions_bits,
        } => {
            let (device_role, user_relation, custom_permissions) = grant(&role, &relation, permissions_bits)?;
            client
                .approve_access_request(ApproveAccessRequestInvoke {
                    request_id: parse_uuid(&request_id, "request_id")?,
                    custom_permissions,
                    device_role,
                    user_relation,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "approved": true }))
        }
        AccessCommand::Reject { request_id } => {
            client
                .reject_access_request(RejectAccessRequestInvoke {
                    request_id: parse_uuid(&request_id, "request_id")?,
                })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "rejected": true }))
        }
        AccessCommand::Revoke { endpoint_id } => {
            client
                .revoke_access(RevokeAccessInvoke { endpoint_id })
                .await
                .map_err(backend_error)?;
            Ok(json!({ "revoked": true }))
        }
    }
}

fn validate_page(limit: u32) -> Result<(), CliError> {
    if !(1..=2000).contains(&limit) {
        return Err(invalid_argument("limit must be between 1 and 2000"));
    }
    Ok(())
}

fn parse_uuid(value: &str, field: &str) -> Result<Uuid, CliError> {
    Uuid::parse_str(value).map_err(|_| invalid_argument(format!("{field} must be a UUID")))
}

fn grant(
    role: &str,
    relation: &str,
    permissions: Option<u64>,
) -> Result<(DeviceRole, UserRelation, Option<Permissions>), CliError> {
    let custom = permissions
        .map(|bits| Permissions::from_bits(bits).ok_or_else(|| invalid_argument("unknown permissions bits")))
        .transpose()?;
    Ok((parse_role(role)?, parse_relation(relation)?, custom))
}

fn parse_role(value: &str) -> Result<DeviceRole, CliError> {
    match value {
        "full" => Ok(DeviceRole::Full),
        "library" => Ok(DeviceRole::Library),
        "player" => Ok(DeviceRole::Player),
        _ => Err(invalid_argument("role must be full, library, or player")),
    }
}

fn parse_relation(value: &str) -> Result<UserRelation, CliError> {
    match value {
        "family" => Ok(UserRelation::Family),
        "friend" => Ok(UserRelation::Friend),
        "guest" => Ok(UserRelation::Guest),
        "custom" => Ok(UserRelation::Custom),
        _ => Err(invalid_argument("relation must be family, friend, guest, or custom")),
    }
}

/// Membership stamps belong to the local CLI response, never to shared MusicMeta.
fn local_selections<'a>(
    mut page: Value,
    tracks: impl IntoIterator<Item = &'a lianyin_share::structs::music::MusicMeta>,
) -> Value {
    if let Some(rows) = page["items"].as_array_mut() {
        for (row, music) in rows.iter_mut().zip(tracks) {
            if let Some(selection) = &music.selection {
                row["selection"] = serde_json::json!(selection);
            }
        }
    }
    page
}

fn to_value(value: impl Serialize) -> Result<Value, CliError> {
    serde_json::to_value(value).map_err(|error| internal(format!("failed to serialize CLI data: {error}")))
}

fn invalid_argument(message: impl Into<String>) -> CliError {
    CliError::new(CliErrorCode::InvalidArgument, message)
}

fn unavailable(message: impl Into<String>) -> CliError {
    CliError::new(CliErrorCode::Unavailable, message)
}

fn backend_error(error: impl std::fmt::Display) -> CliError {
    CliError::new(CliErrorCode::BackendError, error.to_string())
}

fn internal(message: impl Into<String>) -> CliError {
    CliError::new(CliErrorCode::Internal, message)
}

#[cfg(test)]
mod tests {
    use crate::cli::contract::{LibraryCommand, UpdateCommand};
    use std::sync::Arc;

    use lianyin_share::structs::{
        bootstrap::BootstrapClient,
        commercial_authorization::{
            CommercialAccessView, CommercialAuthorizationMutationOutcome, CommercialAuthorizationView,
            CommercialDeviceLoginPoll, CommercialDeviceLoginStart, CommercialPrimaryAction, CommercialSessionView,
            CommercialTierView,
        },
        invoke::{Ivk, ParentFilter, RemoveLibraryRejection, RemoveLibraryReturn},
    };
    use tokio::sync::{Mutex, mpsc};

    use super::*;
    use crate::cli::contract::{LibraryListScope, ServiceCommand};

    pub(super) fn request(command: CliCommand) -> CliRequest {
        CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".to_string(),
            request_id: Uuid::now_v7().to_string(),
            command,
        }
    }

    // T1: the real dispatcher must page complete source entries under the wire
    // budget while retaining scope. Only the generated Invoke reply is replaced.
    #[tokio::test]
    async fn cli_release_control_pages_preserve_source_scope_and_complete_entries() {
        use lianyin_share::structs::external_source::{BrowseExternalSourceReturn, ExternalSourceScope};
        let (tx, mut rx) = mpsc::channel(2);
        let backend = tokio::spawn(async move {
            for _ in 0..2 {
                let Some(Ivk::BrowseExternalSource(respond_to, params)) = rx.recv().await else {
                    panic!("expected source browse Invoke");
                };
                assert_eq!(params.source_id, "source-a");
                assert_eq!(params.path.as_deref(), Some("/Music/"));
                respond_to
                    .send(Ok(BrowseExternalSourceReturn {
                        bound_scope_ids: Default::default(),
                        current_path: "/Music/".into(),
                        parent_path: Some("/".into()),
                        entries: ["/Music/d/", "/Music/b/", "/Music/a/", "/Music/c/"]
                            .into_iter()
                            .map(|id| ExternalSourceScope {
                                id: id.into(),
                                name: "x".repeat(18_000),
                            })
                            .collect(),
                    }))
                    .unwrap();
            }
        });
        let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(tx), CancellationToken::new());
        let mut cursor = Value::Null;
        let mut found = Vec::new();
        for page_index in 0..2 {
            let command = serde_json::from_value(json!({"source": {"browse": {
                "source_id": "source-a", "path": "/Music/", "cursor": cursor, "limit": 4
            }}}))
            .unwrap();
            let response = dispatcher.dispatch(request(command)).await;
            assert!(response.ok, "{:?}", response.error);
            assert!(
                serde_json::to_vec(&response).unwrap().len() <= 65_536,
                "complete wire response must fit"
            );
            let page = response.data.unwrap();
            assert_eq!(page["current_path"], "/Music/");
            assert_eq!(page["parent_path"], "/");
            let entries = page["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 2);
            for entry in entries {
                assert_eq!(entry["name"], "x".repeat(18_000), "items must never be truncated");
                found.push(entry["id"].as_str().unwrap().to_owned());
            }
            cursor = page["next_cursor"].clone();
            assert_eq!(page["has_more"], page_index == 0);
            if page_index == 1 {
                assert!(cursor.is_null());
            } else {
                assert_eq!(cursor, "/Music/b/");
            }
        }
        assert_eq!(found, ["/Music/a/", "/Music/b/", "/Music/c/", "/Music/d/"]);
        backend.await.unwrap();
    }

    // T1: small typed replies cover the other collection consumers. Budget and
    // source browsing are exercised once above, rather than repeating large fixtures.
    #[tokio::test]
    async fn cli_release_control_pages_route_items_and_pending_requests() {
        use lianyin_share::structs::{
            external_source::{ExternalSourceKind, ExternalSourceSummary},
            invoke::{GetPendingRequestsReturn, PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind},
        };
        for (group, verb, field, id_field) in [
            ("source", "list", "items", "id"),
            ("node", "list", "items", "endpoint_id"),
            ("access", "pending", "requests", "request_id"),
        ] {
            let (tx, mut rx) = mpsc::channel(2);
            let backend = tokio::spawn(async move {
                for _ in 0..2 {
                    let ids = [3, 1, 2].map(Uuid::from_u128);
                    match rx.recv().await.unwrap() {
                        Ivk::GetExternalSources(reply) => {
                            let items = ids
                                .into_iter()
                                .map(|id| ExternalSourceSummary {
                                    id: id.to_string(),
                                    name: "Saved source".into(),
                                    kind: ExternalSourceKind::WebDav,
                                    server_url: "https://dav.invalid/".into(),
                                })
                                .collect();
                            reply.send(Ok(items)).unwrap();
                        }
                        Ivk::GetDiscoveredClients(reply) => {
                            let items = ids
                                .into_iter()
                                .map(|id| {
                                    serde_json::from_value(json!({
                                        "endpoint_id": id,
                                        "display_name": "Peer",
                                        "device_type": "Desktop",
                                        "is_reachable": true
                                    }))
                                    .unwrap()
                                })
                                .collect();
                            reply.send(Ok(items)).unwrap();
                        }
                        Ivk::GetPendingRequests(reply) => {
                            let requests = ids
                                .into_iter()
                                .map(|id| PendingRequestInfo {
                                    request_id: id,
                                    endpoint_id: "peer".into(),
                                    counterparty_display: PendingCounterpartyDisplay::Resolving,
                                    message: Some("Library access".into()),
                                    elapsed_secs: 0,
                                    kind: PendingRequestKind::AccessRequestIncoming {
                                        requested_role: DeviceRole::Library,
                                        requested_relation: UserRelation::Guest,
                                    },
                                })
                                .collect();
                            reply.send(Ok(GetPendingRequestsReturn { requests })).unwrap();
                        }
                        _ => panic!("unexpected collection Invoke"),
                    }
                }
            });
            let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(tx), CancellationToken::new());
            let mut cursor = Value::Null;
            let mut found = Vec::new();
            for (index, limit) in [1, 2].into_iter().enumerate() {
                let command =
                    serde_json::from_value(json!({group: {verb: {"cursor": cursor, "limit": limit}}})).unwrap();
                let response = dispatcher.dispatch(request(command)).await;
                assert!(response.ok, "{:?}", response.error);
                let page = response.data.unwrap();
                let items = page[field].as_array().unwrap();
                assert_eq!(items.len(), limit);
                for item in items {
                    found.push(item[id_field].as_str().unwrap().to_owned());
                    match group {
                        "source" => assert_eq!(item["server_url"], "https://dav.invalid/"),
                        "node" => assert_eq!(item["is_reachable"], true),
                        "access" => assert_eq!(item["message"], "Library access"),
                        _ => unreachable!(),
                    }
                }
                assert_eq!(page["has_more"], index == 0);
                cursor = page["next_cursor"].clone();
                if index == 1 {
                    assert!(cursor.is_null());
                }
            }
            assert_eq!(found, [1, 2, 3].map(|id| Uuid::from_u128(id).to_string()));
            backend.await.unwrap();
        }
        // The JSON entry shares defaults and bounds with these collection consumers.
        let command: CliCommand = serde_json::from_value(json!({"source": {"list": {}}})).unwrap();
        assert_eq!(serde_json::to_value(command).unwrap()["source"]["list"]["limit"], 50);
        let (dispatcher, _invokes) = activated_dispatcher();
        for limit in [0, 2001] {
            let command = serde_json::from_value(json!({"source": {"list": {"limit": limit}}})).unwrap();
            let response = dispatcher.dispatch(request(command)).await;
            assert_eq!(response.error.unwrap().code, CliErrorCode::InvalidArgument);
        }
    }

    fn bootstrap_dispatcher() -> CliDispatcher {
        let (tx, _rx) = mpsc::channel(1);
        let client = BootstrapClient::new(tx, Arc::new(Mutex::new(false)));
        CliDispatcher::bootstrap("profile-a", client, CancellationToken::new())
    }

    pub(super) fn activated_dispatcher() -> (CliDispatcher, mpsc::Receiver<Ivk>) {
        let (tx, rx) = mpsc::channel(1);
        (
            CliDispatcher::activated("profile-a", InvokeClient::new(tx), CancellationToken::new()),
            rx,
        )
    }

    #[tokio::test]
    async fn cli_output_pending_keeps_identity_and_remote_config_never_mutates() {
        use crate::cli::contract::OutputCommand;
        use lianyin_share::structs::{invoke::RequestRemoteClaimReturn, player_state::AudioDeviceInfoSerializable};
        let (dispatcher, mut invokes) = activated_dispatcher();
        let endpoint = iroh::SecretKey::generate().public().to_string();
        let device_id = format!("remote:{endpoint}:speaker-a");
        let pending_id = Uuid::from_u128(7);
        let device: AudioDeviceInfoSerializable = serde_json::from_value(json!({
            "id": device_id, "name": "Speaker", "device_type": "Speaker",
            "sample_rate": null, "channels": 2, "is_default": false,
            "status": "Connected", "current_zone_id": "",
            "endpoint_id": endpoint, "candidate_online": true,
            "device_instance_id": "instance-a"
        }))
        .unwrap();
        let expected_endpoint = endpoint.clone();
        let expected_device = device_id.clone();
        let backend = tokio::spawn(async move {
            let mut claims = 0;
            while let Some(invoke) = invokes.recv().await {
                match invoke {
                    Ivk::GetOutputDevices(reply) => {
                        reply.send(Ok(vec![device.clone()])).unwrap();
                    }
                    Ivk::RequestRemoteClaim(reply, params) => {
                        claims += 1;
                        assert_eq!(params.endpoint_id, expected_endpoint);
                        assert_eq!(params.device_id, expected_device);
                        assert_eq!(params.device_instance_id.as_deref(), Some("instance-a"));
                        reply
                            .send(Ok(RequestRemoteClaimReturn::Pending {
                                request_id: pending_id,
                                expires_at_ms: 10_000,
                            }))
                            .unwrap();
                    }
                    _ => panic!("remote configuration must not send a mutation Invoke"),
                }
            }
            claims
        });
        let claim = dispatcher
            .dispatch(request(CliCommand::Output(OutputCommand::Claim {
                device_id: device_id.clone(),
            })))
            .await;
        assert!(claim.ok, "{:?}", claim.error);
        let data = claim.data.unwrap();
        assert_eq!(data["status"], "pending");
        assert_eq!(data["request_id"], pending_id.to_string());
        assert_eq!(data["endpoint_id"], endpoint);
        let setting = dispatcher
            .dispatch(request(CliCommand::Output(OutputCommand::SetEnabled {
                device_id,
                enabled: false,
            })))
            .await;
        assert!(!setting.ok);
        assert_eq!(setting.error.unwrap().code, CliErrorCode::InvalidArgument);
        drop(dispatcher);
        assert_eq!(backend.await.unwrap(), 1, "claim must not be retried");
    }

    #[tokio::test]
    async fn cli_zone_ambiguous_name_lists_candidates_and_full_id_selects_once() {
        use crate::cli::contract::ZoneCommand;
        use lianyin_share::structs::player_state::{
            ZoneControlAuthorityState, ZoneControlPlaneSnapshot, ZoneRosterEntry,
        };
        let (dispatcher, mut invokes) = activated_dispatcher();
        let mut snapshot = ZoneControlPlaneSnapshot {
            zones: ["zone-a", "zone-b"]
                .into_iter()
                .map(|id| ZoneRosterEntry {
                    id: id.into(),
                    name: "客厅".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        snapshot.authority.local_endpoint_id = Some(crate::test_harness::zone_target("").host_endpoint_id);
        let backend = tokio::spawn(async move {
            let mut selections = 0;
            while let Some(invoke) = invokes.recv().await {
                match invoke {
                    Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                        reply.send(Ok(snapshot.clone())).unwrap();
                    }
                    Ivk::GetJoinedZones(reply) => {
                        reply.send(Ok(vec![])).unwrap();
                    }
                    Ivk::SetCurrentZone(reply, params) => {
                        selections += 1;
                        assert_eq!(params.target.zone_id, "zone-b");
                        snapshot.authority.local_endpoint_id =
                            Some(crate::test_harness::zone_target("").host_endpoint_id);
                        snapshot.authority.authority = ZoneControlAuthorityState::Active {
                            target: crate::test_harness::zone_target(params.target.zone_id),
                        };
                        reply.send(Ok(())).unwrap();
                    }
                    _ => panic!("unexpected zone Invoke"),
                }
            }
            selections
        });
        let ambiguous = dispatcher
            .dispatch(request(CliCommand::Zone(ZoneCommand::Select {
                zone: "客厅".into(),
                host: None,
            })))
            .await;
        assert!(!ambiguous.ok);
        let error = ambiguous.error.unwrap();
        assert_eq!(error.code, CliErrorCode::InvalidArgument);
        assert!(error.message.contains("zone-a"));
        assert!(error.message.contains("zone-b"));
        let selected = dispatcher
            .dispatch(request(CliCommand::Zone(ZoneCommand::Select {
                zone: "zone-b".into(),
                host: None,
            })))
            .await;
        assert!(selected.ok, "{:?}", selected.error);
        drop(dispatcher);
        assert_eq!(backend.await.unwrap(), 1);
    }

    #[tokio::test]
    async fn cli_release_diff_pages_bind_operation_revision_and_reject_oversized_item() {
        // T2: run the real CLI dispatcher and generated Invoke boundary; only
        // the backend snapshot reply is synthetic. Page/revision policy is the SUT.
        use lianyin_share::structs::{catalog_metadata::*, music::MusicId};
        let (dispatcher, mut rx) = activated_dispatcher();
        let differences = (0..4)
            .map(|index| {
                let id = MusicId::new();
                let mut incoming = CatalogMetadata::default();
                incoming.meta.id = id.clone();
                incoming.meta.title = format!("Difference {index}");
                incoming.detail.comment = "曲\"".repeat(4_000);
                CatalogMetadataDifference {
                    music_id: id.clone(),
                    remote_music_id: id,
                    current: CatalogMetadata::default(),
                    incoming,
                    known_empty_groups: vec![],
                    groups: vec![CatalogGroupDifference {
                        group: MetadataGroup::Title,
                        protected: false,
                    }],
                }
            })
            .collect::<Vec<_>>();
        let expected = differences.clone();
        let view = Arc::new(std::sync::Mutex::new(CatalogUpdateView {
            operation_id: "operation-a".into(),
            request_id: "update-a".into(),
            target: CatalogUpdateTarget::Library("library-a".into()),
            display_name: "Test catalog".into(),
            source: CatalogUpdateSource::Peer {
                endpoint_id: "peer-a".into(),
            },
            revision: 7,
            phase: CatalogUpdatePhase::Reviewing,
            counts: CatalogUpdateCounts::default(),
            enumeration_complete: true,
            failure: None,
            differences,
            failed_scopes: vec![],
        }));
        let server_view = view.clone();
        let server = tokio::spawn(async move {
            while let Some(invoke) = rx.recv().await {
                let Ivk::GetCatalogUpdate(reply, target) = invoke else {
                    panic!("comparison only reads its existing owner")
                };
                assert_eq!(target.target, CatalogUpdateTarget::Library("library-a".into()));
                let _ = reply.send(Ok(Some(server_view.lock().unwrap().clone())));
            }
        });
        let command = |cursor: Value, limit| {
            serde_json::from_value(json!({"update": {"diff": {
                "target": {"Library": "library-a"}, "cursor": cursor, "limit": limit
            }}}))
            .unwrap()
        };
        let first = dispatcher.dispatch(request(command(Value::Null, 4))).await;
        assert!(first.ok, "{:?}", first.error);
        assert!(serde_json::to_vec(&first).unwrap().len() <= 65_536);
        let first = first.data.unwrap();
        assert_eq!(first["has_more"], true);
        let first_count = first["differences"].as_array().unwrap().len();
        assert!(
            first_count > 0 && first_count < expected.len(),
            "budget must shrink the requested page"
        );
        assert_eq!(first["differences"], json!(&expected[..first_count]));
        let cursor = first["next_cursor"].clone();
        assert_eq!(cursor["operation_id"], "operation-a");
        assert_eq!(cursor["revision"], 7);
        assert_eq!(cursor["offset"], first_count);
        let mut next = cursor.clone();
        let mut found = first_count;
        for _ in 0..expected.len() {
            let response = dispatcher.dispatch(request(command(next, 4))).await;
            assert!(response.ok, "{:?}", response.error);
            assert!(serde_json::to_vec(&response).unwrap().len() <= 65_536);
            let page = response.data.unwrap();
            let count = page["differences"].as_array().unwrap().len();
            assert!(count > 0);
            assert_eq!(page["differences"], json!(&expected[found..found + count]));
            found += count;
            next = page["next_cursor"].clone();
            if page["has_more"] == false {
                assert_eq!(next, Value::Null);
                break;
            }
            assert_eq!(next["offset"], found);
        }
        assert_eq!(found, expected.len());
        view.lock().unwrap().revision = 8;
        let stale = dispatcher.dispatch(request(command(cursor.clone(), 2))).await;
        assert!(!stale.ok, "a continuation must not combine two revisions");
        assert!(stale.data.is_none());
        assert_eq!(stale.error.unwrap().code, CliErrorCode::InvalidArgument);
        {
            let mut changed = view.lock().unwrap();
            changed.revision = 7;
            changed.operation_id = "operation-b".into();
        }
        let stale = dispatcher.dispatch(request(command(cursor, 2))).await;
        assert!(
            !stale.ok,
            "matching revision alone must not admit a different operation"
        );
        assert!(stale.data.is_none());
        assert_eq!(stale.error.unwrap().code, CliErrorCode::InvalidArgument);
        {
            let mut changed = view.lock().unwrap();
            changed.differences.truncate(1);
            changed.differences[0].incoming.detail.comment = "x".repeat(65_536);
        }
        let large = dispatcher.dispatch(request(command(Value::Null, 2))).await;
        assert!(!large.ok);
        assert_eq!(
            serde_json::to_value(large.error.unwrap().code).unwrap(),
            "response_too_large"
        );
        drop(dispatcher);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn cli_host_status_reports_assembly_identity_before_setup() {
        for kind in ["gui", "headless", "container"] {
            let dispatcher = CliDispatcher::starting("profile-a", CancellationToken::new()).with_host_kind(kind);
            let response = dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
                .await;
            let data = response.data.unwrap();
            assert_eq!(data["host_kind"], kind);
            assert_eq!(data["phase"], "starting");
            assert_eq!(data["pid"], std::process::id());
        }
    }

    #[tokio::test]
    async fn service_status_distinguishes_setup_ready_and_draining() {
        let bootstrap = bootstrap_dispatcher();
        let status = bootstrap
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        let data = status.data.expect("setup status");
        assert_eq!(data["phase"], "setup_required");
        assert_eq!(data["ready"], false);

        let (dispatcher, _invokes) = activated_dispatcher();
        let status = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        let data = status.data.expect("ready status");
        assert_eq!(data["phase"], "ready");
        assert_eq!(data["ready"], true);

        dispatcher.begin_draining().await;
        let status = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        let data = status.data.expect("draining status");
        assert_eq!(data["phase"], "draining");
        assert_eq!(data["ready"], false);
    }

    #[tokio::test]
    async fn service_startup_failure_remains_queryable_and_stop_wins_over_late_activation() {
        let dispatcher = CliDispatcher::starting("profile-a", CancellationToken::new());
        let status = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        assert_eq!(status.data.expect("starting status")["phase"], "starting");
        let blocked = dispatcher
            .dispatch(request(CliCommand::Node(NodeCommand::Identity)))
            .await;
        assert_eq!(blocked.error.expect("not yet ready").code, CliErrorCode::Unavailable);

        let failure = crate::lifecycle::startup_error::storage_open_failed("test storage failure".into());
        dispatcher.set_failed(failure.clone()).await;
        let status = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        let data = status.data.expect("failure status");
        assert_eq!(data["phase"], "startup_failed");
        assert_eq!(data["ready"], false);
        assert_eq!(data["failure"], json!(failure));
        assert!(data["next_action"].as_str().expect("recovery").contains("service stop"));

        assert!(
            dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Stop)))
                .await
                .ok
        );
        let (tx, mut rx) = mpsc::channel(1);
        dispatcher.set_activated(InvokeClient::new(tx)).await;
        dispatcher.set_starting().await;
        dispatcher.set_failed(failure).await;
        assert!(rx.recv().await.is_none(), "late activation must release invoke ingress");
        let status = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
            .await;
        assert_eq!(status.data.expect("stopped status")["phase"], "draining");
    }

    #[tokio::test]
    async fn service_retry_routes_one_attempt_and_preserves_failure_and_stop_results() {
        use lianyin_share::structs::{
            bootstrap::StartupRecoveryResult,
            lifecycle::{NetworkStartupFailureReason, NetworkStartupOperation},
        };
        let dispatcher = CliDispatcher::starting("profile-a", CancellationToken::new());
        let failure = crate::lifecycle::startup_error::network_startup_failed(
            crate::lifecycle::startup_error::ActivationOrigin::CompletedSetup,
            1,
            NetworkStartupOperation::ResolvePort,
            Some(12121),
            NetworkStartupFailureReason::PortInUse {
                port: 12121,
                auto_exhausted: false,
            },
            "fixture port occupied".into(),
        );
        let (tx, mut recovery) = mpsc::channel(1);
        let client = StartupRecoveryClient::new(tx);
        dispatcher
            .set_recoverable_failure(failure.clone(), client.clone())
            .await;
        let retry = |port| request(CliCommand::Service(ServiceCommand::Retry { port }));
        let first_dispatcher = dispatcher.clone();
        let first = tokio::spawn(async move {
            first_dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Retry {
                    port: Some("42001".parse().unwrap()),
                })))
                .await
        });
        let (command, reply) = recovery.recv().await.expect("recovery request");
        assert_eq!(command, StartupRecoveryCommand::EditPort { port: Some(42001) });
        assert_eq!(
            dispatcher.dispatch(retry(None)).await.error.unwrap().code,
            CliErrorCode::Unavailable
        );
        let (invokes, _rx) = mpsc::channel(1);
        dispatcher.set_activated(InvokeClient::new(invokes)).await;
        reply.send(Ok(StartupRecoveryResult::Submitted)).unwrap();
        assert_eq!(first.await.unwrap().data.unwrap()["phase"], "ready");

        dispatcher
            .set_recoverable_failure(failure.clone(), client.clone())
            .await;
        let failed_dispatcher = dispatcher.clone();
        let failed = tokio::spawn(async move {
            failed_dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Retry { port: None })))
                .await
        });
        let (command, reply) = recovery.recv().await.unwrap();
        assert_eq!(command, StartupRecoveryCommand::RetryActivation);
        dispatcher
            .set_recoverable_failure(failure.clone(), client.clone())
            .await;
        reply.send(Err(anyhow::anyhow!("fixture port still occupied"))).unwrap();
        assert_eq!(failed.await.unwrap().error.unwrap().code, CliErrorCode::BackendError);

        let stopped_dispatcher = dispatcher.clone();
        let stopped = tokio::spawn(async move {
            stopped_dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Retry {
                    port: Some(crate::cli::contract::ListenPort::Auto),
                })))
                .await
        });
        let (command, reply) = recovery.recv().await.unwrap();
        assert_eq!(command, StartupRecoveryCommand::EditPort { port: None });
        dispatcher.begin_draining().await;
        dispatcher.set_recoverable_failure(failure, client).await;
        reply.send(Ok(StartupRecoveryResult::Submitted)).unwrap();
        assert_eq!(stopped.await.unwrap().error.unwrap().code, CliErrorCode::Unavailable);
        assert_eq!(
            dispatcher
                .dispatch(request(CliCommand::Service(ServiceCommand::Status)))
                .await
                .data
                .unwrap()["phase"],
            "draining"
        );
    }

    #[tokio::test]
    async fn runtime_settings_preserve_owner_results_and_validate_names() {
        let (dispatcher, mut invokes) = activated_dispatcher();
        let invalid = dispatcher
            .dispatch(request(CliCommand::Settings(SettingsCommand::SetName {
                name: "  ".into(),
            })))
            .await;
        assert_eq!(invalid.error.expect("invalid name").code, CliErrorCode::InvalidArgument);
        assert!(invokes.try_recv().is_err());
        let client = dispatcher.clone();
        let rename = tokio::spawn(async move {
            client
                .dispatch(request(CliCommand::Settings(SettingsCommand::SetName {
                    name: "  Music NAS  ".into(),
                })))
                .await
        });
        let Ivk::UpdateDisplayName(reply, params) = invokes.recv().await.expect("name request") else {
            panic!("expected identity owner request");
        };
        assert_eq!(params.display_name, "Music NAS");
        let identity = lianyin_share::structs::identity::LocalIdentityInfo {
            public_key: "test-device".into(),
            display_name: params.display_name,
            device_type: lianyin_share::structs::identity::DeviceType::HeadlessService,
        };
        reply.send(Ok(identity)).expect("reply");
        assert_eq!(
            rename.await.expect("rename").data.expect("rename data")["display_name"],
            "Music NAS"
        );

        let client = dispatcher.clone();
        let update = tokio::spawn(async move {
            client
                .dispatch(request(CliCommand::Settings(SettingsCommand::SetSharing {
                    enabled: true,
                })))
                .await
        });
        let Ivk::SetNetworkPreferences(reply, params) = invokes.recv().await.expect("sharing request") else {
            panic!("expected narrow settings request");
        };
        assert_eq!(params.enabled, Some(true));
        let mut settings = Default::default();
        params.apply(&mut settings);
        let saved = lianyin_share::structs::invoke::NetworkServicesSettingsStatus::new(
            &settings,
            lianyin_share::structs::lifecycle::NetworkStatus::Disabled,
            None,
        );
        reply.send(Ok(saved.clone())).expect("reply");
        assert_eq!(
            update.await.expect("update").data.expect("data")["sharing"],
            json!(saved)
        );
    }

    fn commercial_authorization_view() -> CommercialAuthorizationView {
        CommercialAuthorizationView {
            session: CommercialSessionView::SignedIn,
            access: CommercialAccessView::AvailableToEnable,
            tier: CommercialTierView::Founder,
            trial_expires_at: None,
            current_device_enabled: false,
            device_quota: None,
            online_required_for_account_actions: true,
            has_local_account_scope: true,
            primary_action: CommercialPrimaryAction::EnableCurrent,
        }
    }

    // T2: real management requests reach the process filter in both phases.
    // No daemon, user profile, device or external network is started.
    #[tokio::test]
    async fn process_logging_cli_updates_real_filter_and_draining_rejects_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let mut runtime = lianyin_logging::LogRuntime::start(directory.path().to_path_buf()).unwrap();
        let control = runtime.control();
        control.set_level(lianyin_logging::LogLevel::Info).unwrap();
        let dispatcher = bootstrap_dispatcher().with_logging(Some(control.clone()));
        let set = |level| request(CliCommand::Service(ServiceCommand::LogLevel { level: Some(level) }));
        let get = || request(CliCommand::Service(ServiceCommand::LogLevel { level: None }));
        let mut wrong_profile = set(lianyin_logging::LogLevel::Off);
        wrong_profile.profile_hash = "wrong-profile".into();
        assert!(!dispatcher.dispatch(wrong_profile).await.ok);
        assert_eq!(control.state().level, Some(lianyin_logging::LogLevel::Info));
        tracing::debug!(target: "lianyin_backend::lifecycle","cli-before-debug");
        let response = dispatcher.dispatch(set(lianyin_logging::LogLevel::Debug)).await;
        assert!(response.ok);
        assert_eq!(response.data.unwrap()["level"], "debug");
        tracing::debug!(target: "lianyin_backend::lifecycle","cli-after-debug");
        let (tx, _rx) = mpsc::channel(1);
        dispatcher.set_activated(InvokeClient::new(tx)).await;
        assert_eq!(dispatcher.dispatch(get()).await.data.unwrap()["level"], "debug");
        assert!(dispatcher.dispatch(set(lianyin_logging::LogLevel::Warn)).await.ok);
        tracing::info!("cli-after-warn-hidden");
        dispatcher.begin_draining().await;
        assert!(!dispatcher.dispatch(set(lianyin_logging::LogLevel::Off)).await.ok);
        assert_eq!(dispatcher.dispatch(get()).await.data.unwrap()["level"], "warn");
        tracing::warn!("cli-draining-tail");
        runtime.shutdown();
        let output: String = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(!output.contains("cli-before-debug"));
        assert_eq!(output.matches("cli-after-debug").count(), 1);
        assert!(!output.contains("cli-after-warn-hidden"));
        assert_eq!(output.matches("cli-draining-tail").count(), 1);
    }

    #[tokio::test]
    async fn setup_name_failure_is_reported_through_real_bootstrap() {
        let harness = crate::test_harness::TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().expect("storage");
        let handle = crate::run_bootstrap(storage);
        let dispatcher = CliDispatcher::bootstrap("profile-a", handle.client.clone(), CancellationToken::new());
        let before = handle.client.load_snapshot().await.expect("snapshot").display_name;
        let result = dispatcher
            .dispatch(request(CliCommand::Setup(SetupCommand::SetName {
                name: "bad\nname".into(),
            })))
            .await;
        assert!(!result.ok, "invalid name must not report updated=true");
        assert!(
            handle.client.set_display_name("bad\nname".into()).await.is_err(),
            "the owner error must survive the Bootstrap reply"
        );
        assert_eq!(
            handle.client.load_snapshot().await.expect("snapshot").display_name,
            before
        );
        dispatcher.begin_draining().await;
        handle.join().await.expect("bootstrap stopped");
    }

    #[tokio::test]
    async fn setup_sharing_write_failure_is_reported_and_preserves_saved_value() {
        let harness = crate::test_harness::TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().expect("storage");
        let db = storage.app_db().clone();
        // Local preview acknowledges an off preference without writing it.
        // Establish the saved value before blocking atomic writes.
        db.update_backend_settings(|settings| {
            settings.network_services_enabled = false;
            Ok(())
        })
        .expect("seed saved preference");
        let handle = crate::run_bootstrap(storage);
        std::fs::create_dir(harness.data_dir().join("config/backend.json.tmp")).expect("block atomic write");
        let dispatcher = CliDispatcher::bootstrap("profile-a", handle.client.clone(), CancellationToken::new());
        let result = dispatcher
            .dispatch(request(CliCommand::Setup(SetupCommand::SetSharing { enabled: true })))
            .await;
        assert!(!result.ok, "failed persistence must not report updated=true");
        assert_eq!(result.error.expect("write failure").code, CliErrorCode::BackendError);
        assert!(
            !db.get_backend_settings()
                .expect("saved preference")
                .network_services_enabled
        );
        dispatcher.begin_draining().await;
        handle.join().await.expect("bootstrap stopped");
    }

    #[tokio::test]
    async fn cli_setup_permissions_complete_without_gui_and_preserve_sharing() {
        // T2: real dispatcher -> Bootstrap -> isolated AppDb. No activated
        // runtime, OS prompt, external network or default user profile.
        let harness = crate::test_harness::TestHarness::new().expect("harness");
        let storage = harness.new_storage_owner().expect("storage");
        let db = storage.app_db().clone();
        let (local, client) = crate::lifecycle::bootstrap::BootstrapLocal::new(storage);
        let task = tokio::spawn(local.run());
        let dispatcher = CliDispatcher::bootstrap("profile-a", client, CancellationToken::new());
        let complete = || {
            request(CliCommand::Setup(SetupCommand::Complete {
                accepted_license_version: Some("personal-use-2026-09-23".into()),
            }))
        };

        assert!(
            dispatcher
                .dispatch(request(CliCommand::Setup(SetupCommand::SetPermission {
                    kind: SetupPermissionKind::LocalNetwork,
                    allowed: true,
                })))
                .await
                .ok
        );
        assert!(
            dispatcher
                .dispatch(request(CliCommand::Setup(SetupCommand::SetSharing { enabled: false })))
                .await
                .ok
        );
        assert!(
            !dispatcher
                .dispatch(request(CliCommand::Setup(SetupCommand::Complete {
                    accepted_license_version: None,
                })))
                .await
                .ok,
            "permissions must not bypass license acceptance"
        );
        let result = dispatcher.dispatch(complete()).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.data, Some(json!({"activation_submitted": true})));
        assert!(db.get_setup_state().expect("setup state").is_completed());
        assert!(!db.get_backend_settings().expect("settings").network_services_enabled);
        let permissions = db.get_setup_permission_state().expect("permissions");
        assert!(
            permissions
                .permissions
                .iter()
                .all(|permission| permission.platform_status
                    == lianyin_share::structs::bootstrap::SetupPlatformPermissionStatus::NotRequired)
        );
        drop(dispatcher);
        assert!(matches!(
            task.await.expect("bootstrap exits"),
            crate::lifecycle::bootstrap::BootstrapRunOutcome::Activate { .. }
        ));
    }

    #[tokio::test]
    async fn bootstrap_dispatch_rejects_activated_only_command() {
        let response = bootstrap_dispatcher()
            .dispatch(request(CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: None,
                cursor: None,
                limit: 50,
            })))
            .await;

        assert_eq!(response.error.expect("error response").code, CliErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn activated_dispatch_routes_library_pages_with_scope_and_continuation() {
        use lianyin_share::structs::invoke::LibraryCursor;
        let (dispatcher, mut invokes) = activated_dispatcher();
        let backend = tokio::spawn(async move {
            let Ivk::GetLibraryPage(reply, params) = invokes.recv().await.expect("receive invoke") else {
                panic!("unexpected invoke variant");
            };
            assert_eq!(params.ids, Some(vec!["library-a".to_string()]));
            assert!(matches!(params.parent_filter, ParentFilter::Root));
            assert_eq!(
                params.cursor,
                Some(LibraryCursor {
                    name: "Previous".into(),
                    id: "library-before".into()
                })
            );
            assert_eq!(params.limit, 3);
            reply.send(Ok(Default::default())).expect("return libraries");
            let Ivk::GetLocalRootLibraryScanPage(reply, params) = invokes.recv().await.expect("receive scan page")
            else {
                panic!("scan status must use the bounded query");
            };
            assert_eq!(
                params.cursor,
                Some(LibraryCursor {
                    name: "Previous".into(),
                    id: "library-before".into()
                })
            );
            assert_eq!(params.limit, 3);
            reply.send(Ok(Default::default())).expect("return scan snapshots");
        });

        let cursor = Some(LibraryCursor {
            name: "Previous".into(),
            id: "library-before".into(),
        });
        let response = dispatcher
            .dispatch(request(CliCommand::Library(LibraryCommand::List {
                ids: vec!["library-a".to_string()],
                scope: LibraryListScope::Root,
                cursor: cursor.clone(),
                limit: 3,
            })))
            .await;

        assert!(response.ok);
        assert_eq!(
            response.data,
            Some(json!({ "items": [], "has_more": false, "next_cursor": null }))
        );
        let response = dispatcher
            .dispatch(request(CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: None,
                cursor,
                limit: 3,
            })))
            .await;
        assert!(response.ok);
        assert_eq!(
            response.data,
            Some(json!({ "items": [], "has_more": false, "next_cursor": null }))
        );
        backend.await.expect("backend task succeeds");
    }

    #[tokio::test]
    async fn cli_release_pair_and_connect_business_rejections_are_errors() {
        use lianyin_share::structs::invoke::{ConnectDirectReturn, ConnectDirectStatus};
        for command in [
            CliCommand::Pair(PairCommand::Start {
                endpoint_id: "peer-a".into(),
            }),
            CliCommand::Node(NodeCommand::Connect {
                address: "fixture.invalid:12121".into(),
            }),
        ] {
            let (dispatcher, mut invokes) = activated_dispatcher();
            let backend = tokio::spawn(async move {
                match invokes.recv().await.expect("one typed request") {
                    Ivk::InitiatePairing(reply, _) => {
                        reply.send(Ok(InitiatePairingReturn::RateLimited)).unwrap();
                    }
                    Ivk::ConnectDirect(reply, _) => {
                        reply
                            .send(Ok(ConnectDirectReturn {
                                status: ConnectDirectStatus::Blocked,
                                client_info: None,
                            }))
                            .unwrap();
                    }
                    _ => panic!("unexpected request"),
                }
            });
            let response = dispatcher.dispatch(request(command)).await;
            assert!(!response.ok, "a backend business rejection is not CLI success");
            assert_eq!(response.error.unwrap().code, CliErrorCode::BackendError);
            backend.await.unwrap();
        }
    }

    #[tokio::test]
    async fn cli_pairing_only_mutates_on_explicit_exact_commands() {
        use lianyin_share::structs::invoke::PairingStatus;

        let (dispatcher, mut invokes) = activated_dispatcher();
        let endpoint_id = "fixture-peer".to_owned();
        let session = PairingSessionRef {
            request_id: Uuid::from_u128(17),
            pairing_session_id: Uuid::from_u128(18),
        };
        let request_id = session.request_id.to_string();
        let session_id = session.pairing_session_id.to_string();
        let confirm = CliCommand::Pair(PairCommand::Confirm {
            endpoint_id: endpoint_id.clone(),
            request_id: request_id.clone(),
            session_id: session_id.clone(),
        });
        let invalid = dispatcher
            .dispatch(request(CliCommand::Pair(PairCommand::Confirm {
                endpoint_id: endpoint_id.clone(),
                request_id: request_id.clone(),
                session_id: "missing".into(),
            })))
            .await;
        assert_eq!(invalid.error.unwrap().code, CliErrorCode::InvalidArgument);
        assert!(invokes.try_recv().is_err());

        let status = CliCommand::Pair(PairCommand::Status {
            endpoint_id: endpoint_id.clone(),
            request_id: request_id.clone(),
            session_id: session_id.clone(),
        });
        let (response, ()) = tokio::join!(dispatcher.dispatch(request(status)), async {
            let Ivk::GetPairingStatus(reply, args) = invokes.recv().await.unwrap() else {
                panic!("expected read-only status")
            };
            assert_eq!(
                (args.endpoint_id.as_str(), args.session),
                (endpoint_id.as_str(), session)
            );
            reply.send(Ok(Some(PairingStatus::CompareCodes))).unwrap();
        });
        assert_eq!(response.data.unwrap(), json!({ "status": "CompareCodes" }));
        assert!(invokes.try_recv().is_err());

        let (response, ()) = tokio::join!(dispatcher.dispatch(request(confirm)), async {
            let Ivk::ConfirmPairing(reply, args) = invokes.recv().await.unwrap() else {
                panic!("expected explicit confirmation")
            };
            assert_eq!(
                (args.endpoint_id.as_str(), args.session),
                (endpoint_id.as_str(), session)
            );
            reply.send(Ok(())).unwrap();
        });
        assert_eq!(response.data.unwrap(), json!({ "locally_confirmed": true }));
        let cancel = CliCommand::Pair(PairCommand::Cancel {
            endpoint_id: endpoint_id.clone(),
            request_id,
            session_id,
        });
        let (response, ()) = tokio::join!(dispatcher.dispatch(request(cancel)), async {
            let Ivk::CancelPairing(reply, args) = invokes.recv().await.unwrap() else {
                panic!("expected explicit cancellation")
            };
            assert_eq!(args.endpoint_id, endpoint_id);
            assert_eq!(
                (args.request_id, args.pairing_session_id),
                (session.request_id, session.pairing_session_id)
            );
            reply.send(Ok(())).unwrap();
        });
        assert_eq!(response.data.unwrap(), json!({ "cancelled": true }));
        assert!(invokes.try_recv().is_err());
    }

    #[tokio::test]
    async fn cli_release_stop_missing_update_does_not_claim_cancellation() {
        // T1: only the generated Invoke reply is replaced; the CLI rejection mapping is real.
        let (dispatcher, mut invokes) = activated_dispatcher();
        let backend = tokio::spawn(async move {
            let Ivk::CancelCatalogUpdate(reply, params) = invokes.recv().await.unwrap() else {
                panic!("stop must target the original operation");
            };
            assert_eq!(params.operation_id, "expired-operation");
            reply.send(Ok(None)).unwrap();
        });
        let response = dispatcher
            .dispatch(request(CliCommand::Update(UpdateCommand::Stop {
                operation_id: "expired-operation".into(),
            })))
            .await;
        assert!(!response.ok, "an absent operation cannot acknowledge cancellation");
        assert!(response.data.is_none());
        let error = response.error.unwrap();
        assert_eq!(error.code, CliErrorCode::BackendError);
        assert!(error.message.contains("expired-operation") && error.message.contains("status"));
        backend.await.unwrap();
    }

    #[tokio::test]
    async fn remove_library_cli_reports_business_rejection_without_retrying() {
        for (backend_outcome, expected) in [
            (RemoveLibraryReturn::Removed, "removed"),
            (
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound),
                "not_found",
            ),
            (
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy),
                "root_busy",
            ),
        ] {
            let (dispatcher, mut invokes) = activated_dispatcher();
            let backend = tokio::spawn(async move {
                let Ivk::RemoveLibrary(reply, params) = invokes.recv().await.expect("receive invoke") else {
                    panic!("unexpected invoke variant");
                };
                assert_eq!(params.id, "library-child");
                reply.send(Ok(backend_outcome)).expect("return typed outcome");
            });
            let response = dispatcher
                .dispatch(request(CliCommand::Library(LibraryCommand::Remove {
                    library_id: "library-child".to_string(),
                })))
                .await;
            if expected == "removed" {
                assert!(response.ok);
                assert_eq!(response.data, Some(json!({ "outcome": expected })));
            } else {
                assert!(!response.ok, "a rejected removal must not report CLI success");
                assert_eq!(response.error.unwrap().code, CliErrorCode::BackendError);
            }
            backend.await.expect("backend task succeeds");
        }
    }

    #[tokio::test]
    async fn activated_dispatch_reports_setup_complete_and_rejects_setup_changes() {
        let (dispatcher, _invokes) = activated_dispatcher();
        let response = dispatcher
            .dispatch(request(CliCommand::Setup(SetupCommand::Status)))
            .await;

        assert!(response.ok);
        assert_eq!(response.data.unwrap()["completed"], true);

        let response = dispatcher
            .dispatch(request(CliCommand::Setup(SetupCommand::SetName {
                name: "Changed through setup".into(),
            })))
            .await;
        assert_eq!(response.error.expect("error response").code, CliErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn dispatcher_rejects_protocol_or_profile_mismatch() {
        let dispatcher = bootstrap_dispatcher();
        let mut wrong_schema = request(CliCommand::Service(ServiceCommand::Status));
        wrong_schema.schema_version += 1;
        let mut wrong_profile = request(CliCommand::Service(ServiceCommand::Status));
        wrong_profile.profile_hash = "profile-b".to_string();

        assert_eq!(
            dispatcher
                .dispatch(wrong_schema)
                .await
                .error
                .expect("schema error")
                .code,
            CliErrorCode::Unavailable
        );
        assert_eq!(
            dispatcher
                .dispatch(wrong_profile)
                .await
                .error
                .expect("profile error")
                .code,
            CliErrorCode::Unavailable
        );

        // A ready backend must reject an old envelope before even resolving a
        // target. Otherwise a version-1 peer can silently discard Select.host.
        let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
        let active = CliDispatcher::activated("profile-a", InvokeClient::new(sender), CancellationToken::new());
        let mut old_select = request(CliCommand::Zone(crate::cli::contract::ZoneCommand::Select {
            zone: "same-id".into(),
            host: Some(iroh::SecretKey::from_bytes(&[74; 32]).public()),
        }));
        old_select.schema_version = 1;
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), active.dispatch(old_select))
            .await
            .expect("version rejection does not wait for an Invoke")
            .error
            .expect("old schema is rejected");
        assert_eq!(error.code, CliErrorCode::Unavailable);
        assert!(error.message.contains("schema mismatch"));
        assert!(matches!(
            invokes.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn service_stop_enters_draining_and_rejects_new_business_requests() {
        let dispatcher = bootstrap_dispatcher();
        let stop = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Stop)))
            .await;
        let after = dispatcher
            .dispatch(request(CliCommand::Setup(SetupCommand::Status)))
            .await;

        assert!(stop.ok);
        assert_eq!(after.error.expect("draining error").code, CliErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn repeated_shutdown_trigger_is_idempotent() {
        let dispatcher = bootstrap_dispatcher();
        let first = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Stop)))
            .await;
        let second = dispatcher
            .dispatch(request(CliCommand::Service(ServiceCommand::Stop)))
            .await;

        assert!(first.ok);
        assert!(second.ok);
    }

    #[tokio::test]
    async fn activation_completion_cannot_reopen_a_draining_dispatcher() {
        let dispatcher = bootstrap_dispatcher();
        dispatcher.begin_draining().await;
        let (tx, _rx) = mpsc::channel(1);
        dispatcher.set_activated(InvokeClient::new(tx)).await;

        let response = dispatcher
            .dispatch(request(CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: None,
                cursor: None,
                limit: 50,
            })))
            .await;

        assert_eq!(response.error.expect("draining error").code, CliErrorCode::Unavailable);
    }

    #[tokio::test]
    async fn service_stop_is_not_blocked_by_an_in_flight_backend_request() {
        let (dispatcher, mut invokes) = activated_dispatcher();
        let in_flight_dispatcher = dispatcher.clone();
        let in_flight = tokio::spawn(async move {
            in_flight_dispatcher
                .dispatch(request(CliCommand::Library(LibraryCommand::List {
                    ids: Vec::new(),
                    scope: LibraryListScope::Any,
                    cursor: None,
                    limit: 50,
                })))
                .await
        });

        let Ivk::GetLibraryPage(reply, _) = invokes.recv().await.expect("receive invoke") else {
            panic!("unexpected invoke variant");
        };
        let stop = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            dispatcher.dispatch(request(CliCommand::Service(ServiceCommand::Stop))),
        )
        .await
        .expect("stop must not wait for the in-flight backend request");

        assert!(stop.ok);
        reply.send(Ok(Default::default())).expect("finish in-flight request");
        assert!(in_flight.await.expect("in-flight task succeeds").ok);
    }

    #[tokio::test]
    async fn commercial_device_login_commands_route_only_public_attempt_data() {
        let (dispatcher, mut invokes) = activated_dispatcher();
        let backend = tokio::spawn(async move {
            let Ivk::StartCommercialDeviceLogin(reply) = invokes.recv().await.expect("receive start") else {
                panic!("unexpected start invoke variant");
            };
            reply
                .send(Ok(CommercialDeviceLoginStart {
                    attempt_id: "attempt-a".to_string(),
                    user_code: "ABCD-EFGH".to_string(),
                    verification_uri: "https://example.test/activate".to_string(),
                    verification_uri_complete: None,
                    expires_at: 1_800_000_000,
                    poll_interval_seconds: 5,
                }))
                .expect("return start");

            let Ivk::PollCommercialDeviceLogin(reply, params) = invokes.recv().await.expect("receive poll") else {
                panic!("unexpected poll invoke variant");
            };
            assert_eq!(params.attempt_id, "attempt-a");
            reply
                .send(Ok(CommercialDeviceLoginPoll::Pending {
                    poll_interval_seconds: 10,
                }))
                .expect("return pending");

            let Ivk::CancelCommercialDeviceLogin(reply, params) = invokes.recv().await.expect("receive cancel") else {
                panic!("unexpected cancel invoke variant");
            };
            assert_eq!(params.attempt_id, "attempt-a");
            reply.send(Ok(())).expect("return cancel");
        });

        let start = dispatcher
            .dispatch(request(CliCommand::Commercial(CommercialCommand::LoginStart)))
            .await;
        let poll = dispatcher
            .dispatch(request(CliCommand::Commercial(CommercialCommand::LoginPoll {
                attempt_id: "attempt-a".to_string(),
            })))
            .await;
        let cancel = dispatcher
            .dispatch(request(CliCommand::Commercial(CommercialCommand::LoginCancel {
                attempt_id: "attempt-a".to_string(),
            })))
            .await;

        assert!(start.ok);
        assert_eq!(
            poll.data,
            Some(json!({ "status": "pending", "poll_interval_seconds": 10 }))
        );
        assert_eq!(cancel.data, Some(json!({ "cancelled": true })));
        backend.await.expect("backend task succeeds");
    }

    #[tokio::test]
    async fn commercial_activate_device_conflict_refreshed_returns_retry_error() {
        let (dispatcher, mut invokes) = activated_dispatcher();
        let refreshed = commercial_authorization_view();
        let complete = refreshed.clone();
        let backend = tokio::spawn(async move {
            let Ivk::EnableCommercialCurrentDevice(reply) = invokes.recv().await.expect("receive conflict invoke")
            else {
                panic!("unexpected invoke variant");
            };
            reply
                .send(Ok(CommercialAuthorizationMutationOutcome::ConflictRefreshed {
                    authorization: refreshed,
                }))
                .expect("return refreshed conflict");
            let Ivk::EnableCommercialCurrentDevice(reply) = invokes.recv().await.expect("receive complete invoke")
            else {
                panic!("unexpected invoke variant");
            };
            reply
                .send(Ok(CommercialAuthorizationMutationOutcome::Complete {
                    authorization: complete,
                }))
                .expect("return completed activation");
        });

        let conflict = dispatcher
            .dispatch(request(CliCommand::Commercial(CommercialCommand::ActivateDevice)))
            .await;
        let error = conflict.error.expect("retry error");
        assert_eq!(error.code, CliErrorCode::BackendError);
        assert_eq!(error.message, "账号状态已更新，请重新执行 account activate");
        assert!(!error.message.contains("account-sensitive"));
        assert!(!error.message.contains("device-sensitive"));
        assert!(!error.message.contains("revision"));

        let completed = dispatcher
            .dispatch(request(CliCommand::Commercial(CommercialCommand::ActivateDevice)))
            .await;
        assert_eq!(
            completed.data,
            Some(serde_json::to_value(commercial_authorization_view()).unwrap())
        );
        backend.await.expect("backend task succeeds");
    }

    // T1: substitute only Invoke replies to check inner business results cross
    // the real CLI dispatcher as failures, rather than successful JSON Results.
    #[tokio::test]
    async fn account_and_access_requests_preserve_business_rejection() {
        use lianyin_share::structs::commercial_authorization::AssistedActivationFailure;
        let (dispatcher, mut invokes) = activated_dispatcher();
        let backend = tokio::spawn(async move {
            let Ivk::StartAssistedActivation(reply, _) = invokes.recv().await.unwrap() else {
                panic!("start")
            };
            reply.send(Ok(Err(AssistedActivationFailure::Unsupported))).unwrap();
            let Ivk::CancelAssistedActivation(reply, _) = invokes.recv().await.unwrap() else {
                panic!("cancel")
            };
            reply.send(Ok(Err(AssistedActivationFailure::InvalidRequest))).unwrap();
            let Ivk::SendAccessRequest(reply, params) = invokes.recv().await.unwrap() else {
                panic!("access")
            };
            assert_eq!(params.requested_role, DeviceRole::Library);
            assert_eq!(params.requested_relation, UserRelation::Friend);
            reply.send(Ok(SendAccessRequestReturn::Forbidden)).unwrap();
        });
        for (command, code, reason) in [
            (
                CliCommand::Commercial(CommercialCommand::ActivationStart {
                    endpoint_id: "peer".into(),
                }),
                CliErrorCode::BackendError,
                "Unsupported",
            ),
            (
                CliCommand::Commercial(CommercialCommand::ActivationCancel {
                    operation_id: Uuid::from_u128(1).to_string(),
                }),
                CliErrorCode::InvalidArgument,
                "InvalidRequest",
            ),
            (
                CliCommand::Access(AccessCommand::Request {
                    endpoint_id: "peer".into(),
                    role: "library".into(),
                    relation: "friend".into(),
                    message: None,
                }),
                CliErrorCode::BackendError,
                "Forbidden",
            ),
        ] {
            let response = dispatcher.dispatch(request(command)).await;
            assert!(!response.ok);
            assert!(response.data.is_none());
            let error = response.error.unwrap();
            assert_eq!(error.code, code);
            assert!(error.message.contains(reason), "{}", error.message);
        }
        backend.await.unwrap();
    }
}
