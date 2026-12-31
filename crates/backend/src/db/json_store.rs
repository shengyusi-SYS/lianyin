use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use iroh::SecretKey;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use tracing::{info, warn};

use lianyin_share::structs::{
    audio_format::VolumeSettings,
    bootstrap::SetupPermissionStore,
    commercial_authorization::{COMMERCIAL_AUTHORIZATION_STATE_VERSION, CommercialAuthorizationState},
    identity::{
        GrantEpochError, InboundTrust, LocalIdentity, OutboundTrust, PeerProfile, RelationshipConvergenceKind,
        RelationshipConvergenceOperation, RelationshipConvergenceStatus, RuntimeCleanupDirection, RuntimeCleanupIntent,
        RuntimeCleanupStatus, runtime_cleanup_priority, validate_runtime_cleanup_intent,
    },
    invoke::FactoryResetMode,
    network_policy::NetworkPolicy,
    permission::Permissions,
    player_state::{
        AudioQuality, CleanupGeneration, DeviceConfigPersist, DeviceId, DeviceRestoreQuarantineReason,
        DeviceRestoreState, LocalShareIntent, PlayerConfig, RemoteZoneDeviceRelation, ResumeEpochToken, VolumeMode,
        ZoneAuthoritySummary, ZoneConfig, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneId,
    },
    settings::{BackendSettings, FrontendSettings},
    setup_state::SetupState,
    sharing::SharingSettings,
    zone_control::{ZoneAccessError, ZoneQueueRef, ZoneTarget},
};

use super::RelationshipEpochError;
use super::{
    CommittedControlPlaneBaseline, DeviceAdmissionAuthoritySnapshot, DeviceConfigFileError, DeviceRestoreStoreError,
    LocalDeviceConfigMutation, LocalDeviceShareMutationError, NetworkPolicyPermissionCommit, OwnerDeviceRestoreCommit,
    OwnerDeviceRestoreMutation, OwnerRestoreBootstrap, PeerPermissionCommit, PeerPermissionMutationError,
    PeerPermissionMutationTarget, RuntimeCleanupClaimSnapshot,
};
use crate::music_player::types::{
    AuthorityCommitResult, CommittedAuthorityBundle, CommittedZoneSyncSnapshot, ZoneAuthorityCommitResult,
    ZoneOwnerCommit, ZoneOwnerCommitResult,
};

fn retain_zone_output_metadata(zone: &mut ZoneConfig) -> bool {
    let members = zone.member_device_ids();
    let count = |z: &ZoneConfig| z.output_device_names.len() + z.output_levels.len() + z.output_channels.len();
    let previous = count(zone);
    zone.output_device_names.retain(|id, _| members.contains(id));
    zone.output_levels.retain(|id, _| members.contains(id));
    zone.output_channels.retain(|id, _| members.contains(id));
    previous != count(zone)
}

pub(crate) mod audio_sources;
mod zone_clients;
mod zone_queue;
mod zone_selection;
mod zone_workspace;

// ━━ Unix permission helpers ━━

/// Set file permissions to owner-only (0o600).
#[cfg(unix)]
fn set_file_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to set owner-only permissions for {}", path.display()))
}

/// Set directory permissions to owner-only (0o700).
#[cfg(unix)]
fn set_dir_owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to set owner-only permissions for {}", path.display()))
}

#[cfg(not(unix))]
fn set_file_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn set_dir_owner_only(_path: &Path) -> Result<()> {
    Ok(())
}

/// Profile JSON managed by reset and startup permission convergence.
pub(crate) const FACTORY_RESET_FILES: &[&str] = &[
    "external_sources.json",
    "audio_sources.json",
    "peers.json",
    "player.json",
    "zones.json",
    "devices.json",
    "frontend.json",
    "logging.json",
    "backend.json",
    "owner_epoch.json",
    "sharing.json",
    "network_policy.json",
    "setup_state.json",
    "setup_permission_state.json",
    "commercial_authorization.json",
    "authority_bundle.json",
    "zone_sync_snapshots.json",
    "identity.json",
];

const RESET_MARKER: &str = "reset_in_progress";

#[derive(Clone, Copy, Serialize, serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum FactoryResetIntent {
    Settings {
        mode: FactoryResetMode,
    },
    // Also reads pending requests from before Settings introduced reset modes.
    CoverChoice {
        keep_covers: bool,
        clear_bootstrap_display_name: bool,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum FactoryResetMarker {
    Legacy,
    Requested(FactoryResetIntent),
}

#[derive(Clone)]
pub struct JsonStore {
    config_dir: PathBuf,
    /// Serialize all write operations to prevent read-modify-write races
    write_lock: Arc<Mutex<()>>,
    joined_zone_reads: super::zone_clients::JoinedZoneReadRegistry,
    audio_source_reads: super::read_leases::ReadLeases<(uuid::Uuid, iroh::EndpointId)>,
}

pub(crate) enum CommercialAuthorizationUpdate {
    Keep,
    Replace(CommercialAuthorizationState),
    Delete,
}

#[derive(Default, Serialize, serde::Deserialize)]
struct OwnerEpochState {
    current: u64,
}

fn supersede_lower_priority_runtime_cleanup_intents(peer: &mut PeerProfile, incoming: &RuntimeCleanupIntent) {
    let incoming_priority = runtime_cleanup_priority(incoming);
    for existing in &mut peer.runtime_cleanup_intents {
        if existing.endpoint_id == incoming.endpoint_id
            && !existing.status.is_terminal()
            && runtime_cleanup_priority(existing) < incoming_priority
        {
            existing.status = RuntimeCleanupStatus::Superseded;
            existing.updated_at_ms = incoming.updated_at_ms;
        }
    }
}

impl JsonStore {
    fn normalize_device_config_entry(entry: Value) -> Option<(DeviceConfigPersist, bool)> {
        let object = entry.as_object()?;
        let id = object.get("id")?.as_str()?.to_string();
        let mut config = DeviceConfigPersist::default_for_device(id);
        let mut changed = false;

        match object.get("name") {
            Some(Value::String(name)) => config.name = name.clone(),
            Some(_) | None => changed = true,
        }

        match object.get("nickname") {
            Some(Value::String(nickname)) => config.nickname = Some(nickname.clone()),
            Some(Value::Null) | None => {}
            Some(_) => changed = true,
        }

        match object.get("delay_ms") {
            Some(value) => match value.as_f64() {
                Some(delay_ms) => config.delay_ms = delay_ms.max(0.0) as f32,
                None => changed = true,
            },
            None => changed = true,
        }

        match object.get("enabled") {
            Some(Value::Bool(enabled)) => config.enabled = *enabled,
            Some(_) => changed = true,
            None => changed = true,
        }

        match object.get("direct") {
            Some(Value::Bool(direct)) => config.direct = *direct,
            Some(_) => changed = true,
            None => changed = true,
        }

        match object.get("volume_mode") {
            Some(value) => match serde_json::from_value::<VolumeMode>(value.clone()) {
                Ok(volume_mode) => config.volume_mode = volume_mode,
                Err(_) => changed = true,
            },
            None => changed = true,
        }

        match object.get("volume_settings") {
            Some(value) => match serde_json::from_value::<VolumeSettings>(value.clone()) {
                Ok(volume_settings) => config.volume_settings = volume_settings,
                Err(_) => changed = true,
            },
            None => changed = true,
        }

        match object.get("selected_quality") {
            Some(Value::Null) | None => {}
            Some(value) => match serde_json::from_value::<AudioQuality>(value.clone()) {
                Ok(selected_quality) => config.selected_quality = Some(selected_quality),
                Err(_) => changed = true,
            },
        }

        match object.get("share_intent") {
            Some(value) => match serde_json::from_value::<LocalShareIntent>(value.clone()) {
                Ok(share_intent) => config.share_intent = share_intent,
                Err(_) => changed = true,
            },
            None => changed = true,
        }

        for (field, destination) in [
            ("require_zone_membership", &mut config.require_zone_membership),
            ("allow_provider_join_zone", &mut config.allow_provider_join_zone),
        ] {
            match object.get(field) {
                Some(Value::Bool(enabled)) => *destination = *enabled,
                _ => changed = true,
            }
        }

        const OWNER_FIELDS: [&str; 6] = [
            "allow_auto_restore",
            "auto_restore_disable_pending",
            "share_revision",
            "resume_epoch_token",
            "runtime_cleanup_pending",
            "restore_state",
        ];
        let present_count = OWNER_FIELDS.iter().filter(|field| object.contains_key(**field)).count();
        if present_count == 0 {
            config.share_intent = LocalShareIntent::Private;
            changed = true;
        } else if present_count != OWNER_FIELDS.len() {
            config.share_intent = LocalShareIntent::Private;
            config.restore_state = DeviceRestoreState::Quarantined {
                reason: DeviceRestoreQuarantineReason::PartialOwnerFields,
            };
            changed = true;
        } else {
            let parsed = (
                serde_json::from_value::<bool>(object["allow_auto_restore"].clone()),
                serde_json::from_value::<bool>(object["auto_restore_disable_pending"].clone()),
                serde_json::from_value::<u64>(object["share_revision"].clone()),
                serde_json::from_value::<ResumeEpochToken>(object["resume_epoch_token"].clone()),
                serde_json::from_value(object["runtime_cleanup_pending"].clone()),
                serde_json::from_value::<DeviceRestoreState>(object["restore_state"].clone()),
            );
            match parsed {
                (Ok(allow), Ok(pending), Ok(revision), Ok(token), Ok(cleanup), Ok(state)) if revision > 0 => {
                    config.allow_auto_restore = allow;
                    config.auto_restore_disable_pending = pending;
                    config.share_revision = revision;
                    config.resume_epoch_token = token;
                    config.runtime_cleanup_pending = cleanup;
                    config.restore_state = state;
                    if matches!(state, DeviceRestoreState::Quarantined { .. }) {
                        config.share_intent = LocalShareIntent::Private;
                        config.allow_auto_restore = false;
                        changed = true;
                    }
                }
                (_, _, Ok(0), _, _, _) => {
                    config.share_intent = LocalShareIntent::Private;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::InvalidShareRevision,
                    };
                    changed = true;
                }
                (_, _, _, Err(_), _, _) => {
                    config.share_intent = LocalShareIntent::Private;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::InvalidResumeEpochToken,
                    };
                    changed = true;
                }
                _ => {
                    config.share_intent = LocalShareIntent::Private;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::PartialOwnerFields,
                    };
                    changed = true;
                }
            }
        }

        Some((config, changed))
    }

    fn load_device_configs_normalized_locked(&self) -> Result<Vec<DeviceConfigPersist>> {
        let path = self.file_path("devices.json");
        if !path.exists() {
            return Ok(Vec::new());
        }

        let data = fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        let parsed = serde_json::from_slice::<Value>(&data).map_err(|source| DeviceConfigFileError::MalformedJson {
            path: path.clone(),
            source,
        })?;

        let Value::Array(entries) = parsed else {
            return Err(DeviceConfigFileError::NonArray { path }.into());
        };

        let mut normalized = Vec::with_capacity(entries.len());
        let mut changed = false;

        for entry in entries {
            match Self::normalize_device_config_entry(entry) {
                Some((config, entry_changed)) => {
                    normalized.push(config);
                    changed |= entry_changed;
                }
                None => changed = true,
            }
        }

        if changed {
            self.save_inner("devices.json", &normalized)?;
        }

        Ok(normalized)
    }

    pub fn new(config_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&config_dir)
            .with_context(|| format!("Failed to create config dir: {}", config_dir.display()))?;
        // Harden directory permissions to owner-only
        set_dir_owner_only(&config_dir)?;
        Ok(Self {
            config_dir,
            write_lock: Arc::new(Mutex::new(())),
            joined_zone_reads: Default::default(),
            audio_source_reads: Default::default(),
        })
    }

    fn file_path(&self, name: &str) -> PathBuf {
        self.config_dir.join(name)
    }

    /// 读取 JSON 文件，文件不存在返回 None
    fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = self.file_path(name);
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        let value = serde_json::from_str(&data).with_context(|| format!("Failed to parse {}", path.display()))?;
        Ok(Some(value))
    }

    fn load_commercial_authorization_normalized_locked(&self) -> Result<Option<CommercialAuthorizationState>> {
        let path = self.file_path("commercial_authorization.json");
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
        let mut value: Value =
            serde_json::from_str(&data).with_context(|| format!("Failed to parse {}", path.display()))?;
        let supported_version =
            value.get("version").and_then(Value::as_u64) == Some(u64::from(COMMERCIAL_AUTHORIZATION_STATE_VERSION));
        let mut migrated = false;
        if supported_version
            && let Some(credential) = value.get_mut("credential").and_then(Value::as_object_mut)
            && !credential.contains_key("credential_id")
            && let Some(jti) = credential.get("jti").and_then(Value::as_str)
            && !jti.is_empty()
        {
            credential.insert("credential_id".into(), Value::String(jti.into()));
            migrated = true;
        }
        let state =
            serde_json::from_value(value.clone()).with_context(|| format!("Failed to parse {}", path.display()))?;
        if migrated {
            self.save_inner("commercial_authorization.json", &value)?;
        }
        Ok(Some(state))
    }

    /// 读取或返回默认值（首次访问时写入默认值到文件）
    fn load_or_default<T: DeserializeOwned + Serialize + Default>(&self, name: &str) -> Result<T> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        match self.load(name)? {
            Some(v) => Ok(v),
            None => {
                let default = T::default();
                self.save_inner(name, &default)?;
                Ok(default)
            }
        }
    }

    /// 原子写入 JSON 文件：temp -> set owner-only -> fsync -> rename（不获取锁，调用方负责持锁）
    fn save_inner<T: Serialize>(&self, name: &str, data: &T) -> Result<()> {
        let path = self.file_path(name);
        let tmp_path = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(data)?;

        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        // Harden permissions on the temp file before atomically renaming into place
        set_file_owner_only(&tmp_path)?;
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }

    /// 原子写入 JSON 文件（自动获取写锁）
    fn save<T: Serialize>(&self, name: &str, data: &T) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        self.save_inner(name, data)
    }

    /// 原子 load -> modify -> save：持写锁贯穿整个读/改/写周期，防止并发丢失更新
    fn update<T, F>(&self, name: &str, f: F) -> Result<T>
    where
        T: DeserializeOwned + Serialize + Default,
        F: FnOnce(&mut T) -> Result<()>,
    {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut data: T = self.load(name)?.unwrap_or_default();
        f(&mut data)?;
        self.save_inner(name, &data)?;
        Ok(data)
    }

    fn create_auth_identity(&self) -> LocalIdentity {
        let secret = SecretKey::generate();
        LocalIdentity::build(
            secret.public(),
            secret.to_bytes().to_vec(),
            lianyin_share::default_setup_display_name(),
            "".to_string(),
            lianyin_share::detect_device_type(),
        )
    }

    // ━━ identity.json ━━

    pub fn get_auth_identity(&self) -> Result<LocalIdentity> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;

        match self.load("identity.json")? {
            Some(identity) => Ok(identity),
            None => {
                let identity = self.create_auth_identity();
                self.save_inner("identity.json", &identity)?;
                info!("Generated new identity");
                Ok(identity)
            }
        }
    }

    pub fn update_auth_identity(&self, identity: &LocalIdentity) -> Result<()> {
        self.save("identity.json", identity)
    }

    pub fn update_auth_identity_with<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut LocalIdentity) -> Result<(bool, R)>,
    {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;

        let mut created = false;
        let mut identity = match self.load("identity.json")? {
            Some(identity) => identity,
            None => {
                created = true;
                self.create_auth_identity()
            }
        };

        let (changed, result) = f(&mut identity)?;
        if created || changed {
            self.save_inner("identity.json", &identity)?;
            if created {
                info!("Generated new identity");
            }
        }

        Ok(result)
    }

    pub(crate) fn load_commercial_authorization(&self) -> Result<Option<CommercialAuthorizationState>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        match self.load_commercial_authorization_normalized_locked() {
            Ok(state) => Ok(state),
            Err(error) if error.downcast_ref::<serde_json::Error>().is_some() => {
                warn!("commercial authorization state is unreadable; failing closed");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn update_commercial_authorization<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(Option<CommercialAuthorizationState>) -> Result<(CommercialAuthorizationUpdate, R)>,
    {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let current = self.load_commercial_authorization_normalized_locked()?;
        let (update, result) = f(current)?;
        match update {
            CommercialAuthorizationUpdate::Keep => {}
            CommercialAuthorizationUpdate::Replace(next) => {
                self.save_inner("commercial_authorization.json", &next)?;
            }
            CommercialAuthorizationUpdate::Delete => {
                self.remove_commercial_authorization_inner()?;
            }
        }
        Ok(result)
    }

    pub(crate) fn recover_commercial_authorization<F>(
        &self,
        candidate: &CommercialAuthorizationState,
        current_is_valid: F,
    ) -> Result<()>
    where
        F: FnOnce(&CommercialAuthorizationState) -> bool,
    {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        match self.load_commercial_authorization_normalized_locked() {
            Ok(Some(current)) if current_is_valid(&current) => {
                anyhow::bail!("commercial authorization recovery requires a corrupt current state");
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                anyhow::bail!("commercial authorization recovery requires an existing state");
            }
            Err(error) if error.downcast_ref::<serde_json::Error>().is_some() => {
                warn!("recovering malformed commercial authorization state from a trusted bootstrap");
            }
            Err(error) => return Err(error),
        }
        self.save_inner("commercial_authorization.json", candidate)
    }

    pub(crate) fn clear_commercial_authorization(&self) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        self.remove_commercial_authorization_inner()
    }

    fn remove_commercial_authorization_inner(&self) -> Result<()> {
        let path = self.config_dir.join("commercial_authorization.json");
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error)
                .with_context(|| format!("failed to clear commercial authorization state at {}", path.display())),
        }
    }

    // ━━ setup_state.json ━━

    pub fn get_setup_state(&self) -> Result<SetupState> {
        self.load_or_default("setup_state.json")
    }

    /// BootstrapLocal calls this only after explicit version validation.
    /// Hold the store lock across read/check/write, preserving the first record.
    pub(crate) fn complete_setup_with_license(&self) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut state: SetupState = self.load("setup_state.json")?.unwrap_or_default();
        if state.is_completed() {
            return Ok(());
        }
        state.mark_completed();
        state
            .license_acceptance
            .get_or_insert_with(|| lianyin_share::structs::setup_state::LicenseAcceptance {
                version: lianyin_share::license::LICENSE_VERSION.to_string(),
                accepted_at: chrono::Utc::now().timestamp() as u64,
            });
        self.save_inner("setup_state.json", &state)
    }

    pub fn save_setup_state(&self, state: &SetupState) -> Result<()> {
        self.save("setup_state.json", state)
    }

    // ━━ setup_permission_state.json ━━

    pub fn get_setup_permission_state(&self) -> Result<SetupPermissionStore> {
        self.load_or_default("setup_permission_state.json")
    }

    pub fn save_setup_permission_state(&self, store: &SetupPermissionStore) -> Result<()> {
        self.save("setup_permission_state.json", store)
    }

    // ━━ peers.json ━━

    pub fn get_peers(&self) -> Result<Vec<PeerProfile>> {
        Ok(self.load("peers.json")?.unwrap_or_default())
    }

    /// Initialize legacy timestamps once and remove expired automatic candidates atomically.
    pub fn clean_direct_addresses(&self, now: u64, online: &[iroh::EndpointId]) -> Result<Vec<PeerProfile>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut peers: Vec<PeerProfile> = self.load("peers.json")?.unwrap_or_default();
        let mut changed = false;
        for peer in &mut peers {
            for address in &mut peer.direct_addresses {
                if !address.manual && address.last_observed_at.is_none() {
                    address.last_observed_at = Some(now);
                    changed = true;
                }
            }
            // A live peer needs no fallback probe. Defer its pruning until it is offline.
            if !online.contains(&peer.public_key) {
                let before = peer.direct_addresses.len();
                peer.direct_addresses.retain(|address| !address.is_expired(now));
                changed |= before != peer.direct_addresses.len();
            }
        }
        if changed {
            self.save_inner("peers.json", &peers)?;
        }
        Ok(peers)
    }

    pub(crate) fn get_device_admission_authority(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<DeviceAdmissionAuthoritySnapshot>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let peers: Vec<PeerProfile> = self.load("peers.json")?.unwrap_or_default();
        let policy: NetworkPolicy = self.load("network_policy.json")?.unwrap_or_default();
        Ok(peers
            .iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| {
                let facts = peer.relationship_facts(&policy);
                DeviceAdmissionAuthoritySnapshot {
                    effective_outbound_permissions: facts.effective_outbound_permissions,
                    effective_remote_permissions: facts.effective_remote_permissions,
                    grant_epoch: peer.grant_epoch,
                }
            }))
    }

    pub fn save_peers(&self, peers: &[PeerProfile]) -> Result<()> {
        self.save("peers.json", &peers.to_vec())
    }

    /// 原子读/改/写 peers.json，闭包在写锁保护下执行
    pub fn update_peers<F>(&self, f: F) -> Result<Vec<PeerProfile>>
    where
        F: FnOnce(&mut Vec<PeerProfile>) -> Result<()>,
    {
        self.update("peers.json", f)
    }

    pub fn mutate_peer_effective_outbound_permissions<F>(
        &self,
        endpoint_id: &str,
        mutation: F,
    ) -> std::result::Result<PeerPermissionCommit, PeerPermissionMutationError>
    where
        F: FnOnce(&mut PeerPermissionMutationTarget<'_>) -> Result<Vec<RuntimeCleanupIntent>>,
    {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?;
        let peers: Vec<PeerProfile> = self
            .load("peers.json")
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?
            .unwrap_or_default();
        let policy: NetworkPolicy = self
            .load("network_policy.json")
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?
            .unwrap_or_default();
        let old_effective = peers
            .iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| peer.relationship_facts(&policy).effective_outbound_permissions)
            .unwrap_or_else(Permissions::empty);
        let old_operation_ids = peers
            .iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| {
                peer.relationship_operations
                    .iter()
                    .map(|operation| operation.operation_id)
                    .collect::<std::collections::HashSet<_>>()
            })
            .unwrap_or_default();
        let mut updated_peers = peers;
        let existing_peer = updated_peers
            .iter_mut()
            .find(|peer| peer.public_key.to_string() == endpoint_id);
        let mut target = PeerPermissionMutationTarget::new(endpoint_id, existing_peer, &policy);
        let intents = mutation(&mut target).map_err(|error| {
            if let Some(error) = error.downcast_ref::<GrantEpochError>().copied() {
                PeerPermissionMutationError::GrantEpoch(error)
            } else if let Some(error) = error.downcast_ref::<RelationshipEpochError>().copied() {
                PeerPermissionMutationError::RelationshipEpoch(error)
            } else {
                PeerPermissionMutationError::Mutation(error.to_string())
            }
        })?;
        if let Some(peer) = target.into_upsert() {
            updated_peers.push(peer);
        }
        let peer = updated_peers
            .iter_mut()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .ok_or_else(|| PeerPermissionMutationError::NotFound(endpoint_id.to_string()))?;
        let effective_permissions_changed =
            old_effective != peer.relationship_facts(&policy).effective_outbound_permissions;
        if effective_permissions_changed {
            let grant_epoch = peer.checked_advance_grant_epoch()?;
            for operation in &mut peer.relationship_operations {
                if !old_operation_ids.contains(&operation.operation_id)
                    && matches!(
                        operation.kind,
                        RelationshipConvergenceKind::RevokeOutbound
                            | RelationshipConvergenceKind::UnbindBound
                            | RelationshipConvergenceKind::BlockPeer
                    )
                {
                    operation.observed_grant_epoch = Some(grant_epoch);
                }
            }
        }
        let committed_peer = peer.clone();
        let mut cleanup_intents = Vec::new();
        for mut intent in intents {
            if intent.endpoint_id == endpoint_id
                && matches!(
                    intent.direction,
                    RuntimeCleanupDirection::Owner | RuntimeCleanupDirection::FullPeer
                )
            {
                intent.observed_grant_epoch = Some(committed_peer.grant_epoch);
            }
            validate_runtime_cleanup_intent(&intent)
                .map_err(|error| PeerPermissionMutationError::Mutation(error.to_string()))?;
            if intent.status == RuntimeCleanupStatus::InFlight {
                intent.status = RuntimeCleanupStatus::Pending;
            }
            let peer = updated_peers
                .iter_mut()
                .find(|peer| peer.public_key.to_string() == intent.endpoint_id)
                .ok_or_else(|| PeerPermissionMutationError::NotFound(intent.endpoint_id.clone()))?;
            if !peer
                .runtime_cleanup_intents
                .iter()
                .any(|existing| existing.cleanup_id == intent.cleanup_id)
            {
                supersede_lower_priority_runtime_cleanup_intents(peer, &intent);
                peer.runtime_cleanup_intents.push(intent.clone());
                cleanup_intents.push(intent);
            }
        }
        self.save_inner("peers.json", &updated_peers)
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?;
        self.refresh_audio_source_reader(&committed_peer, &policy);
        Ok(PeerPermissionCommit {
            peer: committed_peer,
            effective_permissions_changed,
            cleanup_intents,
        })
    }

    pub fn save_network_policy_with_peer_epoch_advances(
        &self,
        new_policy: &NetworkPolicy,
    ) -> std::result::Result<NetworkPolicyPermissionCommit, PeerPermissionMutationError> {
        self.save_network_policy_with_peer_epoch_advances_inner(new_policy, || {})
    }

    fn save_network_policy_with_peer_epoch_advances_inner<F>(
        &self,
        new_policy: &NetworkPolicy,
        after_peers_saved: F,
    ) -> std::result::Result<NetworkPolicyPermissionCommit, PeerPermissionMutationError>
    where
        F: FnOnce(),
    {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?;
        let old_policy: NetworkPolicy = self
            .load("network_policy.json")
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?
            .unwrap_or_default();
        let mut peers: Vec<PeerProfile> = self
            .load("peers.json")
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?
            .unwrap_or_default();
        let mut commits = Vec::new();
        for peer in &mut peers {
            let old_effective = peer.relationship_facts(&old_policy).effective_outbound_permissions;
            let new_effective = peer.relationship_facts(new_policy).effective_outbound_permissions;
            if old_effective != new_effective {
                peer.checked_advance_grant_epoch()?;
                commits.push(PeerPermissionCommit {
                    peer: peer.clone(),
                    effective_permissions_changed: true,
                    cleanup_intents: Vec::new(),
                });
            }
        }
        self.save_inner("peers.json", &peers)
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?;
        after_peers_saved();
        self.save_inner("network_policy.json", new_policy)
            .map_err(|error| PeerPermissionMutationError::Storage(error.to_string()))?;
        for commit in &commits {
            self.refresh_audio_source_reader(&commit.peer, new_policy);
        }
        Ok(NetworkPolicyPermissionCommit {
            previous_policy: old_policy,
            peers,
            peer_epoch_commits: commits,
        })
    }

    #[cfg(test)]
    fn save_network_policy_with_peer_epoch_advances_observed<F>(
        &self,
        new_policy: &NetworkPolicy,
        after_peers_saved: F,
    ) -> std::result::Result<NetworkPolicyPermissionCommit, PeerPermissionMutationError>
    where
        F: FnOnce(),
    {
        self.save_network_policy_with_peer_epoch_advances_inner(new_policy, after_peers_saved)
    }

    pub fn enqueue_relationship_operation(
        &self,
        endpoint_id: &str,
        operation: RelationshipConvergenceOperation,
    ) -> Result<()> {
        self.update_peer_and_enqueue_relationship_operation(endpoint_id, |_| Ok(Some(operation)))?;
        Ok(())
    }

    pub fn list_relationship_operations(&self) -> Result<Vec<RelationshipConvergenceOperation>> {
        let peers = self.get_peers()?;
        Ok(peers
            .into_iter()
            .flat_map(|peer| peer.relationship_operations)
            .collect())
    }

    pub fn update_relationship_operation<F>(
        &self,
        operation_id: uuid::Uuid,
        f: F,
    ) -> Result<Option<RelationshipConvergenceOperation>>
    where
        F: FnOnce(&mut RelationshipConvergenceOperation) -> Result<()>,
    {
        let mut updated = None;
        self.update_peers(|peers| {
            for peer in peers {
                if let Some(operation) = peer
                    .relationship_operations
                    .iter_mut()
                    .find(|operation| operation.operation_id == operation_id)
                {
                    f(operation)?;
                    updated = Some(operation.clone());
                    break;
                }
            }
            Ok(())
        })?;
        Ok(updated)
    }

    pub fn update_peer_and_enqueue_relationship_operation<F>(
        &self,
        endpoint_id: &str,
        f: F,
    ) -> Result<Option<RelationshipConvergenceOperation>>
    where
        F: FnOnce(&mut PeerProfile) -> Result<Option<RelationshipConvergenceOperation>>,
    {
        let endpoint_id = endpoint_id.to_string();
        let mut enqueued = None;
        self.update_peers(|peers| {
            let peer = peers
                .iter_mut()
                .find(|peer| peer.public_key.to_string() == endpoint_id)
                .ok_or_else(|| anyhow::anyhow!("peer not found: {}", endpoint_id))?;
            if let Some(mut operation) = f(peer)? {
                if operation.status == RelationshipConvergenceStatus::InFlight {
                    operation.status = RelationshipConvergenceStatus::Pending;
                }
                if !peer
                    .relationship_operations
                    .iter()
                    .any(|existing| existing.operation_id == operation.operation_id)
                {
                    peer.relationship_operations.push(operation.clone());
                }
                enqueued = Some(operation);
            }
            Ok(())
        })?;
        Ok(enqueued)
    }

    pub fn enqueue_runtime_cleanup_intent(&self, endpoint_id: &str, intent: RuntimeCleanupIntent) -> Result<()> {
        self.update_peer_and_enqueue_runtime_cleanup_intent(endpoint_id, |_| Ok(Some(intent)))?;
        Ok(())
    }

    pub fn list_runtime_cleanup_intents(&self) -> Result<Vec<RuntimeCleanupIntent>> {
        let peers = self.get_peers()?;
        Ok(peers
            .into_iter()
            .flat_map(|peer| peer.runtime_cleanup_intents)
            .collect())
    }

    pub fn list_non_terminal_runtime_cleanup_intents(&self) -> Result<Vec<RuntimeCleanupIntent>> {
        Ok(self
            .list_runtime_cleanup_intents()?
            .into_iter()
            .filter(|intent| !intent.status.is_terminal())
            .collect())
    }

    pub fn update_runtime_cleanup_intent<F>(&self, cleanup_id: uuid::Uuid, f: F) -> Result<Option<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut RuntimeCleanupIntent) -> Result<()>,
    {
        let mut updated = None;
        self.update_peers(|peers| {
            for peer in peers {
                if let Some(intent) = peer
                    .runtime_cleanup_intents
                    .iter_mut()
                    .find(|intent| intent.cleanup_id == cleanup_id)
                {
                    f(intent)?;
                    updated = Some(intent.clone());
                    break;
                }
            }
            Ok(())
        })?;
        Ok(updated)
    }

    pub fn recover_inflight_runtime_cleanup_intents(&self, now_ms: i64) -> Result<Vec<RuntimeCleanupIntent>> {
        let mut recovered = Vec::new();
        self.update_peers(|peers| {
            for peer in peers {
                for intent in &mut peer.runtime_cleanup_intents {
                    if intent.status == RuntimeCleanupStatus::InFlight {
                        intent.status = RuntimeCleanupStatus::FailedRetryable;
                        intent.updated_at_ms = now_ms;
                        recovered.push(intent.clone());
                    }
                }
            }
            Ok(())
        })?;
        Ok(recovered)
    }

    pub fn update_peer_and_enqueue_runtime_cleanup_intent<F>(
        &self,
        endpoint_id: &str,
        f: F,
    ) -> Result<Option<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut PeerProfile) -> Result<Option<RuntimeCleanupIntent>>,
    {
        let endpoint_id = endpoint_id.to_string();
        let mut enqueued = None;
        self.update_peers(|peers| {
            let peer = peers
                .iter_mut()
                .find(|peer| peer.public_key.to_string() == endpoint_id)
                .ok_or_else(|| anyhow::anyhow!("peer not found: {}", endpoint_id))?;
            if let Some(mut intent) = f(peer)? {
                validate_runtime_cleanup_intent(&intent)?;
                if intent.status == RuntimeCleanupStatus::InFlight {
                    intent.status = RuntimeCleanupStatus::Pending;
                }
                if !peer
                    .runtime_cleanup_intents
                    .iter()
                    .any(|existing| existing.cleanup_id == intent.cleanup_id)
                {
                    supersede_lower_priority_runtime_cleanup_intents(peer, &intent);
                    peer.runtime_cleanup_intents.push(intent.clone());
                    enqueued = Some(intent);
                }
            }
            Ok(())
        })?;
        Ok(enqueued)
    }

    pub fn update_peers_and_enqueue_runtime_cleanup_intents<F>(&self, f: F) -> Result<Vec<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut Vec<PeerProfile>) -> Result<Vec<RuntimeCleanupIntent>>,
    {
        let mut enqueued = Vec::new();
        self.update_peers(|peers| {
            let intents = f(peers)?;
            for mut intent in intents {
                validate_runtime_cleanup_intent(&intent)?;
                if intent.status == RuntimeCleanupStatus::InFlight {
                    intent.status = RuntimeCleanupStatus::Pending;
                }
                let peer = peers
                    .iter_mut()
                    .find(|peer| peer.public_key.to_string() == intent.endpoint_id)
                    .ok_or_else(|| anyhow::anyhow!("peer not found: {}", intent.endpoint_id))?;
                if !peer
                    .runtime_cleanup_intents
                    .iter()
                    .any(|existing| existing.cleanup_id == intent.cleanup_id)
                {
                    supersede_lower_priority_runtime_cleanup_intents(peer, &intent);
                    peer.runtime_cleanup_intents.push(intent.clone());
                    enqueued.push(intent);
                }
            }
            Ok(())
        })?;
        Ok(enqueued)
    }

    pub fn try_claim_runtime_cleanup_intent(
        &self,
        cleanup_id: uuid::Uuid,
        endpoint_id: &str,
        snapshot: RuntimeCleanupClaimSnapshot,
        now_ms: i64,
    ) -> Result<Option<RuntimeCleanupIntent>> {
        let endpoint_id = endpoint_id.to_string();
        let mut claimed = None;
        self.update_peers(|peers| {
            let Some(peer) = peers.iter_mut().find(|peer| peer.public_key.to_string() == endpoint_id) else {
                return Ok(());
            };

            let endpoint_has_inflight = peer.runtime_cleanup_intents.iter().any(|intent| {
                intent.cleanup_id != cleanup_id
                    && intent.endpoint_id == endpoint_id
                    && intent.status == RuntimeCleanupStatus::InFlight
            });
            if endpoint_has_inflight {
                return Ok(());
            }

            let Some(intent) = peer
                .runtime_cleanup_intents
                .iter_mut()
                .find(|intent| intent.cleanup_id == cleanup_id && intent.endpoint_id == endpoint_id)
            else {
                return Ok(());
            };

            if !matches!(
                intent.status,
                RuntimeCleanupStatus::Pending | RuntimeCleanupStatus::FailedRetryable
            ) {
                return Ok(());
            }
            if intent.status != snapshot.status
                || intent.attempts != snapshot.attempts
                || intent.next_attempt_after_ms != snapshot.next_attempt_after_ms
                || intent.next_attempt_after_ms > now_ms
            {
                return Ok(());
            }

            intent.status = RuntimeCleanupStatus::InFlight;
            intent.attempts = intent.attempts.saturating_add(1);
            intent.updated_at_ms = now_ms;
            claimed = Some(intent.clone());
            Ok(())
        })?;
        Ok(claimed)
    }

    /// 初始化自身 peer（仅在 peers.json 不存在时调用）
    pub fn init_self_peer(&self, identity: &LocalIdentity) -> Result<()> {
        if self.file_path("peers.json").exists() {
            return Ok(());
        }
        let peer = PeerProfile {
            public_key: identity.public_key,
            display_name: identity.display_name.clone(),
            alias: identity.alia.clone(),
            device_type: identity.device_type.clone(),
            outbound_trust: OutboundTrust::default(),
            permissions: Permissions::all(),
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust: InboundTrust::default(),
            remote_permissions: None,
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: None,
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        };
        self.save("peers.json", &vec![peer])
    }

    // ━━ player.json ━━

    pub fn get_player_config(&self) -> Result<PlayerConfig> {
        self.load_or_default("player.json")
    }

    pub fn update_player_config(&self, config: &PlayerConfig) -> Result<()> {
        self.save("player.json", config)
    }

    /// Read personal browsing; only a missing local record may adopt the legacy
    /// workspace selection. A retained stale record must never fall back again.
    pub(crate) fn get_zone_browse_queue(
        &self,
        target: &ZoneTarget,
        owns: impl Fn(&str) -> Result<bool>,
    ) -> Result<Option<String>> {
        let player = self.get_player_config()?;
        if let Some(queue) = player.browse_queues.iter().find(|queue| queue.target == *target) {
            return Ok(Some(queue.queue_id.clone()));
        }
        if self.get_auth_identity()?.public_key != target.host_endpoint_id {
            return Ok(None);
        }
        let legacy = self
            .get_zone_config(&target.zone_id)?
            .and_then(|zone| zone.workspace_state)
            .and_then(|workspace| workspace.current_queue_id);
        let legacy = match legacy {
            Some(id) if owns(&id)? => Some(id),
            _ => None,
        };
        if legacy.is_none() {
            return Ok(None);
        }
        let player = self.update("player.json", |player: &mut PlayerConfig| {
            if player.browse_queues.iter().any(|queue| queue.target == *target) {
                return Ok(());
            }
            // Re-read while holding the original JSON write lock.
            if let Some(workspace) = self
                .load::<Vec<ZoneConfig>>("zones.json")?
                .unwrap_or_default()
                .into_iter()
                .find(|zone| zone.id == target.zone_id)
                .and_then(|zone| zone.workspace_state)
                && let Some(queue_id) = workspace.current_queue_id
                && owns(&queue_id)?
            {
                player.browse_queues.push(ZoneQueueRef {
                    target: target.clone(),
                    queue_id,
                });
            }
            Ok(())
        })?;
        Ok(player
            .browse_queues
            .into_iter()
            .find(|queue| queue.target == *target)
            .map(|queue| queue.queue_id))
    }

    pub(crate) fn set_zone_browse_queue(
        &self,
        queue: &ZoneQueueRef,
        owns: impl FnOnce() -> Result<bool>,
    ) -> Result<()> {
        let local_endpoint_id = self.get_auth_identity()?.public_key;
        self.update("player.json", |player: &mut PlayerConfig| {
            if local_endpoint_id == queue.target.host_endpoint_id {
                self.load::<Vec<ZoneConfig>>("zones.json")?
                    .unwrap_or_default()
                    .into_iter()
                    .find(|zone| zone.id == queue.target.zone_id)
                    .ok_or(ZoneAccessError::ZoneGone)?;
                anyhow::ensure!(owns()?, ZoneAccessError::InvalidRequest);
            } else {
                let joined = player
                    .joined_zones
                    .iter()
                    .find(|joined| joined.target == queue.target)
                    .ok_or(ZoneAccessError::NotMember)?;
                self.validate_playback_membership(&queue.target, joined.membership_id)?;
            }
            player.browse_queues.retain(|existing| existing.target != queue.target);
            player.browse_queues.push(queue.clone());
            Ok(())
        })?;
        Ok(())
    }

    // ━━ zones.json: Vec<ZoneConfig> ━━

    pub fn get_zone_config(&self, zone_id: &ZoneId) -> Result<Option<ZoneConfig>> {
        let zones = self.load_zone_configs_normalized()?;
        Ok(zones.into_iter().find(|z| z.id == *zone_id))
    }

    pub fn get_all_zone_configs(&self) -> Result<Vec<ZoneConfig>> {
        self.load_zone_configs_normalized()
    }

    /// Merge an accepted device snapshot only into still-current Zone members.
    pub fn refresh_zone_output_names(
        &self,
        provider: Option<lianyin_share::EndpointId>,
        names: &[(DeviceId, String)],
    ) -> Result<Vec<ZoneId>> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let mut changed_zones = Vec::new();
        for zone in &mut zones {
            let previous_names = zone.output_device_names.clone();
            for (id, raw_name) in names {
                let member = match provider {
                    Some(provider) => zone.remote_device_relations.iter().any(|relation| {
                        relation.owner_endpoint_id == provider
                            && relation.stable_device_id == *id
                            && id
                                .strip_prefix(&format!("remote:{provider}:"))
                                .is_some_and(|device_id| !device_id.is_empty())
                    }),
                    None => !id.starts_with("remote:") && zone.device_ids.contains(id),
                };
                let name = lianyin_share::user_text::sanitize_remote_identity_display_name(raw_name);
                let remote_device_id = id
                    .strip_prefix("remote:")
                    .and_then(|id| id.split_once(':'))
                    .map(|(_, id)| id);
                if member
                    && !name.is_empty()
                    && name != *id
                    && remote_device_id != Some(name.as_str())
                    && zone.output_device_names.get(id) != Some(&name)
                {
                    zone.output_device_names.insert(id.clone(), name);
                }
            }
            if zone.output_device_names != previous_names {
                changed_zones.push(zone.id.clone());
            }
        }
        if !changed_zones.is_empty() {
            self.save_inner("zones.json", &zones)?;
        }
        Ok(changed_zones)
    }

    fn load_zone_configs_normalized(&self) -> Result<Vec<ZoneConfig>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let mut changed = false;
        for zone in &mut zones {
            let previous_len = zone.device_ids.len();
            zone.device_ids.retain(|device_id| {
                let Some(rest) = device_id.strip_prefix("remote:") else {
                    return true;
                };
                let Some((endpoint_id, remote_device_id)) = rest.split_once(':') else {
                    return true;
                };
                endpoint_id.parse::<lianyin_share::EndpointId>().is_err() || remote_device_id.is_empty()
            });
            changed |= zone.device_ids.len() != previous_len;
            changed |= retain_zone_output_metadata(zone);
        }
        // Normalization is a legacy-data repair, not a write on every read.
        if changed {
            self.save_inner("zones.json", &zones)?;
        }
        Ok(zones)
    }

    /// Compare the complete durable relation under the existing JSON write lock.
    pub(crate) fn commit_remote_zone_relation_if_current(
        &self,
        zone_id: &ZoneId,
        expected: Option<&RemoteZoneDeviceRelation>,
        relation: RemoteZoneDeviceRelation,
        join_request_id: Option<uuid::Uuid>,
    ) -> Result<bool> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let target_index = zones
            .iter()
            .position(|zone| &zone.id == zone_id)
            .context("zone not found")?;
        let matches = zones
            .iter()
            .flat_map(|zone| {
                zone.remote_device_relations
                    .iter()
                    .map(move |relation| (&zone.id, relation))
            })
            .filter(|(_, current)| current.stable_device_id == relation.stable_device_id)
            .collect::<Vec<_>>();
        let current = match expected {
            None => matches.is_empty(),
            Some(expected) => matches.len() == 1 && matches[0].0 == zone_id && matches[0].1 == expected,
        };
        if !current {
            return Ok(false);
        }
        let zone = &mut zones[target_index];
        if let Some(request_id) = join_request_id {
            self.validate_zone_join_relationship(zone, request_id)?;
            crate::music_player::client_members::commit_join(zone, request_id, Some(&relation))?;
        }
        if let Some(existing) = zone
            .remote_device_relations
            .iter_mut()
            .find(|existing| existing.stable_device_id == relation.stable_device_id)
        {
            *existing = relation;
        } else {
            zone.remote_device_relations.push(relation);
        }
        self.save_inner("zones.json", &zones)?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn commit_remote_zone_relation(&self, zone_id: &ZoneId, relation: RemoteZoneDeviceRelation) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            let target_index = zones
                .iter_mut()
                .position(|zone| &zone.id == zone_id)
                .context("zone not found")?;
            if zones.iter().enumerate().any(|(index, zone)| {
                index != target_index
                    && zone
                        .remote_device_relations
                        .iter()
                        .any(|existing| existing.stable_device_id == relation.stable_device_id)
            }) {
                anyhow::bail!(
                    "remote device relation {} already belongs to another zone",
                    relation.stable_device_id
                );
            }
            let zone = &mut zones[target_index];
            if let Some(existing) = zone
                .remote_device_relations
                .iter_mut()
                .find(|existing| existing.stable_device_id == relation.stable_device_id)
            {
                *existing = relation;
            } else {
                zone.remote_device_relations.push(relation);
            }
            Ok(())
        })?;
        Ok(())
    }

    #[cfg(test)]
    pub fn remove_remote_zone_relation(&self, zone_id: &ZoneId, stable_device_id: &DeviceId) -> Result<bool> {
        let mut removed = false;
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            let zone = zones
                .iter_mut()
                .find(|zone| &zone.id == zone_id)
                .context("zone not found")?;
            let previous_len = zone.remote_device_relations.len();
            zone.remote_device_relations
                .retain(|relation| &relation.stable_device_id != stable_device_id);
            removed = previous_len != zone.remote_device_relations.len();
            Ok(())
        })?;
        Ok(removed)
    }

    pub fn remove_terminal_remote_zone_member(
        &self,
        zone_id: &ZoneId,
        expected_relation: &RemoteZoneDeviceRelation,
    ) -> Result<super::TerminalRemoteMemberDeleteOutcome> {
        self.remove_remote_zone_member_if_current(zone_id, &expected_relation.stable_device_id, Some(expected_relation))
    }

    pub(crate) fn remove_remote_zone_member_if_current(
        &self,
        zone_id: &ZoneId,
        stable_device_id: &DeviceId,
        expected_relation: Option<&RemoteZoneDeviceRelation>,
    ) -> Result<super::TerminalRemoteMemberDeleteOutcome> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let matching_relations = zones
            .iter()
            .flat_map(|zone| {
                zone.remote_device_relations
                    .iter()
                    .map(move |relation| (&zone.id, relation))
            })
            .filter(|(_, relation)| &relation.stable_device_id == stable_device_id)
            .collect::<Vec<_>>();

        if matching_relations.is_empty() {
            return Ok(super::TerminalRemoteMemberDeleteOutcome::AlreadyAbsent);
        }
        let Some(expected_relation) = expected_relation else {
            return Ok(super::TerminalRemoteMemberDeleteOutcome::Conflict);
        };
        if matching_relations.len() != 1
            || matching_relations[0].0 != zone_id
            || matching_relations[0].1 != expected_relation
        {
            return Ok(super::TerminalRemoteMemberDeleteOutcome::Conflict);
        }

        let zone = zones
            .iter_mut()
            .find(|zone| &zone.id == zone_id)
            .context("zone not found after exact remote relation match")?;
        zone.remote_device_relations
            .retain(|relation| relation != expected_relation);
        zone.remove_output_metadata(stable_device_id);
        zone.device_ids.retain(|device_id| {
            if device_id != &expected_relation.stable_device_id {
                return true;
            }
            let Some(rest) = device_id.strip_prefix("remote:") else {
                return true;
            };
            let Some((endpoint_id, remote_device_id)) = rest.split_once(':') else {
                return true;
            };
            !(!remote_device_id.is_empty()
                && endpoint_id
                    .parse::<lianyin_share::EndpointId>()
                    .is_ok_and(|endpoint_id| endpoint_id == expected_relation.owner_endpoint_id))
        });
        self.save_inner("zones.json", &zones)?;
        Ok(super::TerminalRemoteMemberDeleteOutcome::Deleted)
    }

    pub fn save_zone_config(&self, config: ZoneConfig) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            if let Some(pos) = zones.iter().position(|zone| zone.id == config.id) {
                zones[pos] = config;
            } else {
                zones.push(config);
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn update_zone_audio_settings(
        &self,
        zone_id: &ZoneId,
        mixing: lianyin_share::structs::audio_input::ZoneMixingSettings,
    ) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            let zone = zones
                .iter_mut()
                .find(|zone| &zone.id == zone_id)
                .ok_or_else(|| anyhow::anyhow!("zone does not exist"))?;
            zone.mixing = mixing;
            Ok(())
        })
        .map(|_| ())
    }

    pub(crate) fn set_zone_output_level(&self, zone_id: &ZoneId, output: &str, percent: u8) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            let zone = zones
                .iter_mut()
                .find(|zone| &zone.id == zone_id)
                .ok_or(ZoneAccessError::ZoneGone)?;
            anyhow::ensure!(
                zone.member_device_ids().iter().any(|member| member == output),
                ZoneAccessError::StaleRevision
            );
            if percent == 100 {
                zone.output_levels.remove(output);
            } else {
                zone.output_levels.insert(output.to_owned(), percent);
            }
            Ok(())
        })
        .map(|_| ())
    }

    /// The Zone accepts the setting at the current control revision, before it rebuilds playback.
    pub(crate) fn set_zone_preference(
        &self,
        zone_id: &ZoneId,
        expected_revision: u64,
        preference: &lianyin_share::structs::player_state::ZonePreference,
    ) -> Result<bool> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let authority = self
            .get_committed_authority_bundle()?
            .context("committed control authority unavailable")?;
        if authority.snapshot.control_authority_revision != expected_revision {
            return Ok(false);
        }
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let zone = zones
            .iter_mut()
            .find(|zone| &zone.id == zone_id)
            .context("zone does not exist")?;
        use lianyin_share::structs::player_state::ZonePreference;
        match preference {
            ZonePreference::Transport(value) if zone.transport_preference != *value => {
                zone.transport_preference = *value
            }
            ZonePreference::Source(value) if zone.source_preference != *value => zone.source_preference = *value,
            ZonePreference::Channels(changes) => {
                let members = zone.member_device_ids();
                if changes.keys().any(|id| !members.contains(id)) {
                    return Ok(false);
                }
                if !lianyin_share::structs::player_state::apply_channel_changes(&mut zone.output_channels, changes) {
                    return Ok(true);
                }
            }
            _ => return Ok(true),
        }
        self.save_inner("zones.json", &zones)?;
        Ok(true)
    }

    pub fn save_zone_runtime_config(&self, mut config: ZoneConfig) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            if let Some(existing) = zones.iter_mut().find(|zone| zone.id == config.id) {
                config.transport_preference = existing.transport_preference;
                config.source_preference = existing.source_preference;
                config.mixing = existing.mixing;
                config.remote_device_relations = std::mem::take(&mut existing.remote_device_relations);
                config.workspace_state = existing.workspace_state.take();
                config.collaboration = std::mem::take(&mut existing.collaboration);
                config.output_device_names = std::mem::take(&mut existing.output_device_names);
                config.output_levels = std::mem::take(&mut existing.output_levels);
                config.output_channels = std::mem::take(&mut existing.output_channels);
                retain_zone_output_metadata(&mut config);
                *existing = config;
            } else {
                config.remote_device_relations.clear();
                config.collaboration = Default::default();
                zones.push(config);
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn delete_zone_config(&self, zone_id: &ZoneId) -> Result<()> {
        self.update("zones.json", |zones: &mut Vec<ZoneConfig>| {
            zones.retain(|zone| zone.id != *zone_id);
            Ok(())
        })?;
        Ok(())
    }

    // ━━ authority_bundle.json ━━

    pub fn get_committed_authority_bundle(&self) -> Result<Option<CommittedAuthorityBundle>> {
        self.load("authority_bundle.json")
    }

    pub fn save_committed_authority_bundle(&self, bundle: &CommittedAuthorityBundle) -> Result<()> {
        self.save("authority_bundle.json", bundle)
    }

    pub fn commit_zone_authority_summary(&self, summary: ZoneAuthoritySummary) -> Result<ZoneAuthorityCommitResult> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let zone_configs: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        if !zone_configs.iter().any(|config| config.id == summary.zone_id) {
            return Ok(ZoneAuthorityCommitResult::ZoneMissing);
        }

        let previous_bundle: Option<CommittedAuthorityBundle> = self.load("authority_bundle.json")?;
        let mut snapshot = previous_bundle
            .as_ref()
            .map(|bundle| bundle.snapshot.clone())
            .unwrap_or_else(ZoneControlAuthoritySnapshot::default);
        if let Some(current) = snapshot
            .summaries
            .iter_mut()
            .find(|current| current.zone_id == summary.zone_id)
        {
            *current = summary;
        } else {
            snapshot.summaries.push(summary);
            snapshot
                .summaries
                .sort_by(|left, right| left.zone_id.cmp(&right.zone_id));
        }
        // Runtime summaries never choose or clear this client's selected target.
        let (bundle, result) =
            crate::music_player::control_authority::prepare_authority_commit(previous_bundle.as_ref(), snapshot)?;
        if result.changed {
            self.save_inner("authority_bundle.json", &bundle)?;
        }
        Ok(ZoneAuthorityCommitResult::Committed(result))
    }

    pub(crate) fn commit_zone_owner_snapshot(
        &self,
        committed_sync: &CommittedZoneSyncSnapshot,
        summary: ZoneAuthoritySummary,
    ) -> Result<ZoneOwnerCommitResult> {
        let zone_id = &committed_sync.snapshot.zone_id;
        let snapshot_version = committed_sync.snapshot.snapshot_version;
        anyhow::ensure!(
            summary.zone_id == *zone_id,
            "zone owner commit zone mismatch: sync={}, authority={}",
            zone_id,
            summary.zone_id
        );
        anyhow::ensure!(
            summary.snapshot_version == Some(snapshot_version),
            "zone owner commit snapshot version mismatch: sync={}, authority={:?}",
            snapshot_version,
            summary.snapshot_version
        );

        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let zone_configs: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        if !zone_configs.iter().any(|config| config.id == *zone_id) {
            return Ok(ZoneOwnerCommitResult::ZoneMissing);
        }

        let mut zone_sync_snapshots: HashMap<ZoneId, CommittedZoneSyncSnapshot> =
            self.load("zone_sync_snapshots.json")?.unwrap_or_default();
        let previous_sync = zone_sync_snapshots.get(zone_id);
        if let Some(previous_sync) = previous_sync {
            let previous_version = previous_sync.snapshot.snapshot_version;
            anyhow::ensure!(
                previous_version <= snapshot_version,
                "stale zone owner sync commit: current={}, incoming={}",
                previous_version,
                snapshot_version
            );
            anyhow::ensure!(
                previous_version != snapshot_version || previous_sync == committed_sync,
                "conflicting zone owner sync payload at snapshot version {}",
                snapshot_version
            );
        }

        let previous_bundle: Option<CommittedAuthorityBundle> = self.load("authority_bundle.json")?;
        let committed_version = previous_bundle
            .as_ref()
            .and_then(|bundle| bundle.committed_zone_versions.get(zone_id))
            .copied();
        if let Some(committed_version) = committed_version {
            anyhow::ensure!(
                committed_version <= snapshot_version,
                "stale zone owner authority commit: current={}, incoming={}",
                committed_version,
                snapshot_version
            );
        }

        let sync_payload_changed = previous_sync != Some(committed_sync);
        let sync_changed = committed_version != Some(snapshot_version) || sync_payload_changed;
        if sync_payload_changed {
            zone_sync_snapshots.insert(zone_id.clone(), committed_sync.clone());
        }

        let mut snapshot = previous_bundle
            .as_ref()
            .map(|bundle| bundle.snapshot.clone())
            .unwrap_or_else(ZoneControlAuthoritySnapshot::default);
        if let Some(current) = snapshot
            .summaries
            .iter_mut()
            .find(|current| current.zone_id == summary.zone_id)
        {
            *current = summary;
        } else {
            snapshot.summaries.push(summary);
            snapshot
                .summaries
                .sort_by(|left, right| left.zone_id.cmp(&right.zone_id));
        }
        // Runtime summaries never choose or clear this client's selected target.
        let (bundle, authority) =
            crate::music_player::control_authority::prepare_authority_commit(previous_bundle.as_ref(), snapshot)?;

        anyhow::ensure!(
            !sync_changed || authority.changed || committed_version == Some(snapshot_version),
            "zone owner commit marker did not advance for snapshot version {}",
            snapshot_version
        );

        // The authority bundle is the publication commit marker. A failed authority save may
        // leave the sync checkpoint ahead; the next identical retry observes the marker lag and
        // republishes the pair only after the authority save succeeds.
        if sync_payload_changed {
            self.save_inner("zone_sync_snapshots.json", &zone_sync_snapshots)?;
        }
        if authority.changed {
            self.save_inner("authority_bundle.json", &bundle)?;
        }

        Ok(ZoneOwnerCommitResult::Committed(ZoneOwnerCommit {
            authority,
            sync_changed,
        }))
    }

    #[cfg(test)]
    pub fn commit_control_authority_state(
        &self,
        local_endpoint_id: lianyin_share::EndpointId,
        authority: ZoneControlAuthorityState,
    ) -> Result<AuthorityCommitResult> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let previous_bundle: Option<CommittedAuthorityBundle> = self.load("authority_bundle.json")?;
        let mut snapshot = previous_bundle
            .as_ref()
            .map(|bundle| bundle.snapshot.clone())
            .unwrap_or_else(ZoneControlAuthoritySnapshot::default);
        snapshot.local_endpoint_id = Some(local_endpoint_id);
        snapshot.authority = authority;
        let (bundle, result) =
            crate::music_player::control_authority::prepare_authority_commit(previous_bundle.as_ref(), snapshot)?;
        if result.changed {
            self.save_inner("authority_bundle.json", &bundle)?;
        }
        Ok(result)
    }

    // ━━ zone_sync_snapshots.json ━━

    pub fn get_committed_zone_sync_snapshot(&self, zone_id: &ZoneId) -> Result<Option<CommittedZoneSyncSnapshot>> {
        let snapshots: HashMap<ZoneId, CommittedZoneSyncSnapshot> =
            self.load("zone_sync_snapshots.json")?.unwrap_or_default();
        Ok(snapshots.get(zone_id).cloned())
    }

    pub fn get_all_committed_zone_sync_snapshots(&self) -> Result<HashMap<ZoneId, CommittedZoneSyncSnapshot>> {
        Ok(self.load("zone_sync_snapshots.json")?.unwrap_or_default())
    }

    pub fn get_committed_control_plane_baseline(&self) -> Result<CommittedControlPlaneBaseline> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let zone_configs = self.load("zones.json")?.unwrap_or_default();
        let authority_bundle = self.load("authority_bundle.json")?;
        let zone_sync_snapshots = self.load("zone_sync_snapshots.json")?.unwrap_or_default();
        Ok(CommittedControlPlaneBaseline {
            zone_configs,
            authority_bundle,
            zone_sync_snapshots,
        })
    }

    pub fn update_committed_control_plane<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(
            &mut Vec<ZoneConfig>,
            &mut Option<CommittedAuthorityBundle>,
            &mut HashMap<ZoneId, CommittedZoneSyncSnapshot>,
        ) -> Result<R>,
    {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut zone_configs: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let mut authority_bundle: Option<CommittedAuthorityBundle> = self.load("authority_bundle.json")?;
        let mut zone_sync_snapshots: HashMap<ZoneId, CommittedZoneSyncSnapshot> =
            self.load("zone_sync_snapshots.json")?.unwrap_or_default();

        let result = f(&mut zone_configs, &mut authority_bundle, &mut zone_sync_snapshots)?;

        for zone in &mut zone_configs {
            retain_zone_output_metadata(zone);
        }

        self.save_inner("zones.json", &zone_configs)?;
        match authority_bundle {
            Some(bundle) => self.save_inner("authority_bundle.json", &bundle)?,
            None => {
                let authority_path = self.file_path("authority_bundle.json");
                if authority_path.exists() {
                    fs::remove_file(&authority_path)
                        .with_context(|| format!("Failed to remove {}", authority_path.display()))?;
                }
            }
        }
        self.save_inner("zone_sync_snapshots.json", &zone_sync_snapshots)?;

        Ok(result)
    }

    pub fn save_committed_zone_sync_snapshot(&self, snapshot: &CommittedZoneSyncSnapshot) -> Result<()> {
        let zone_id = snapshot.snapshot.zone_id.clone();
        let snapshot = snapshot.clone();
        self.update(
            "zone_sync_snapshots.json",
            |snapshots: &mut HashMap<ZoneId, CommittedZoneSyncSnapshot>| {
                snapshots.insert(zone_id, snapshot);
                Ok(())
            },
        )?;
        Ok(())
    }

    pub fn delete_committed_zone_sync_snapshot(&self, zone_id: &ZoneId) -> Result<()> {
        self.update(
            "zone_sync_snapshots.json",
            |snapshots: &mut HashMap<ZoneId, CommittedZoneSyncSnapshot>| {
                snapshots.remove(zone_id);
                Ok(())
            },
        )?;
        Ok(())
    }

    // ━━ devices.json: Vec<DeviceConfigPersist> ━━

    pub fn get_device_config(&self, device_id: &DeviceId) -> Result<Option<DeviceConfigPersist>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let devices = self.load_device_configs_normalized_locked()?;
        Ok(devices.into_iter().find(|d| d.id == *device_id))
    }

    pub fn get_all_device_configs(&self) -> Result<Vec<DeviceConfigPersist>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        self.load_device_configs_normalized_locked()
    }

    #[cfg(test)]
    pub fn save_device_config(&self, mut config: DeviceConfigPersist) -> Result<()> {
        if matches!(config.restore_state, DeviceRestoreState::Quarantined { .. }) {
            config.share_intent = LocalShareIntent::Private;
            config.allow_auto_restore = false;
        }
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut devices = self.load_device_configs_normalized_locked()?;
        if let Some(pos) = devices.iter().position(|d| d.id == config.id) {
            devices[pos] = config;
        } else {
            devices.push(config);
        }
        self.save_inner("devices.json", &devices)
    }

    pub fn mutate_local_device_config(
        &self,
        device_id: &DeviceId,
        mutation: LocalDeviceConfigMutation,
    ) -> Result<DeviceConfigPersist> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut devices = self.load_device_configs_normalized_locked()?;
        let config = if let Some(config) = devices.iter_mut().find(|config| &config.id == device_id) {
            config
        } else {
            devices.push(DeviceConfigPersist::default_for_device(device_id.clone()));
            devices.last_mut().expect("newly inserted device config must exist")
        };

        match mutation {
            LocalDeviceConfigMutation::SetRequireZoneMembership(enabled) => config.require_zone_membership = enabled,
            LocalDeviceConfigMutation::SetAllowProviderJoinZone(enabled) => config.allow_provider_join_zone = enabled,
            LocalDeviceConfigMutation::SetDelayMs(delay_ms) => config.delay_ms = delay_ms,
            LocalDeviceConfigMutation::SetVolumeMode(volume_mode) => config.volume_mode = volume_mode,
            LocalDeviceConfigMutation::SetEnabled(enabled) => config.enabled = enabled,
            LocalDeviceConfigMutation::SetNickname(nickname) => config.nickname = nickname,
            LocalDeviceConfigMutation::SetSelectedQuality(quality) => config.selected_quality = quality,
        }

        let committed = config.clone();
        self.save_inner("devices.json", &devices)?;
        Ok(committed)
    }

    pub fn mutate_local_device_share_intent(
        &self,
        device_id: &DeviceId,
        share_intent: LocalShareIntent,
    ) -> std::result::Result<DeviceConfigPersist, LocalDeviceShareMutationError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| LocalDeviceShareMutationError::Storage(format!("Lock error: {error}")))?;
        let mut devices = self
            .load_device_configs_normalized_locked()
            .map_err(|error| LocalDeviceShareMutationError::Storage(error.to_string()))?;
        let config = if let Some(config) = devices.iter_mut().find(|config| &config.id == device_id) {
            config
        } else {
            devices.push(DeviceConfigPersist::default_for_device(device_id.clone()));
            devices.last_mut().expect("newly inserted device config must exist")
        };

        if share_intent == LocalShareIntent::Shared {
            if matches!(config.restore_state, DeviceRestoreState::Quarantined { .. }) {
                return Err(LocalDeviceShareMutationError::Quarantined);
            }
            if config.runtime_cleanup_pending.is_some() {
                return Err(LocalDeviceShareMutationError::CleanupPending);
            }
        }

        config.share_intent = share_intent;
        let committed = config.clone();
        self.save_inner("devices.json", &devices)
            .map_err(|error| LocalDeviceShareMutationError::Storage(error.to_string()))?;
        Ok(committed)
    }

    pub fn delete_device_config(&self, device_id: &DeviceId) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let mut devices = self.load_device_configs_normalized_locked()?;
        devices.retain(|d| d.id != *device_id);
        self.save_inner("devices.json", &devices)
    }

    fn owner_restore_bootstrap_for(devices: &[DeviceConfigPersist]) -> OwnerRestoreBootstrap {
        let mut bootstrap = OwnerRestoreBootstrap {
            remotely_admissible_device_ids: Vec::new(),
            fence_required_device_ids: Vec::new(),
            revoking_devices: Vec::new(),
            quarantined_device_ids: Vec::new(),
        };
        for device in devices {
            match device.restore_state {
                DeviceRestoreState::Quarantined { .. } => {
                    bootstrap.quarantined_device_ids.push(device.id.clone());
                    if let Some(cleanup_generation) = device.runtime_cleanup_pending {
                        bootstrap.revoking_devices.push((device.id.clone(), cleanup_generation));
                    }
                }
                DeviceRestoreState::Valid => {
                    if let Some(cleanup_generation) = device.runtime_cleanup_pending {
                        bootstrap.revoking_devices.push((device.id.clone(), cleanup_generation));
                    } else if device.auto_restore_disable_pending {
                        bootstrap.fence_required_device_ids.push(device.id.clone());
                    } else if device.share_intent == LocalShareIntent::Shared && device.allow_auto_restore {
                        bootstrap.remotely_admissible_device_ids.push(device.id.clone());
                    }
                }
            }
        }
        bootstrap
    }

    pub fn load_owner_restore_bootstrap(&self) -> Result<OwnerRestoreBootstrap> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let devices = self.load_device_configs_normalized_locked()?;
        Ok(Self::owner_restore_bootstrap_for(&devices))
    }

    pub fn mutate_owner_device_restore(
        &self,
        device_id: &DeviceId,
        mutation: OwnerDeviceRestoreMutation,
    ) -> std::result::Result<OwnerDeviceRestoreCommit, DeviceRestoreStoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
        let mut devices = self
            .load_device_configs_normalized_locked()
            .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
        let config = if let Some(config) = devices.iter_mut().find(|config| &config.id == device_id) {
            config
        } else if matches!(&mutation, OwnerDeviceRestoreMutation::SetAutoRestore { .. }) {
            devices.push(DeviceConfigPersist::default_for_device(device_id.clone()));
            devices
                .last_mut()
                .expect("newly inserted owner device config must exist")
        } else {
            return Err(DeviceRestoreStoreError::NotFound);
        };
        if matches!(config.restore_state, DeviceRestoreState::Quarantined { .. })
            && !matches!(&mutation, OwnerDeviceRestoreMutation::ClearRuntimeCleanup { .. })
        {
            return Err(DeviceRestoreStoreError::Quarantined);
        }
        match mutation {
            OwnerDeviceRestoreMutation::ObserveRevision {
                observed_share_revision,
            } => {
                if observed_share_revision > config.share_revision {
                    config.share_intent = LocalShareIntent::Private;
                    config.allow_auto_restore = false;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::ObservedRevisionAhead,
                    };
                }
            }
            OwnerDeviceRestoreMutation::SetAutoRestore {
                expected_share_revision,
                allow_auto_restore,
            } => {
                if expected_share_revision != config.share_revision {
                    return Err(DeviceRestoreStoreError::RevisionConflict {
                        expected: expected_share_revision,
                        current: config.share_revision,
                    });
                }
                if config.runtime_cleanup_pending.is_some() {
                    return Err(DeviceRestoreStoreError::TransitionBlocked);
                }
                config.allow_auto_restore = allow_auto_restore;
                config.auto_restore_disable_pending = !allow_auto_restore;
            }
            OwnerDeviceRestoreMutation::FinalizeAutoRestoreFence {
                expected_share_revision,
            } => {
                if expected_share_revision != config.share_revision {
                    return Err(DeviceRestoreStoreError::RevisionConflict {
                        expected: expected_share_revision,
                        current: config.share_revision,
                    });
                }
                if config.allow_auto_restore || !config.auto_restore_disable_pending {
                    return Err(DeviceRestoreStoreError::TransitionBlocked);
                }
                let Some(next_revision) = config.share_revision.checked_add(1) else {
                    config.share_intent = LocalShareIntent::Private;
                    config.allow_auto_restore = false;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::GenerationOverflow,
                    };
                    self.save_inner("devices.json", &devices)
                        .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
                    return Err(DeviceRestoreStoreError::Quarantined);
                };
                config.share_revision = next_revision;
                config.resume_epoch_token = ResumeEpochToken::generate();
                config.auto_restore_disable_pending = false;
            }
            OwnerDeviceRestoreMutation::ForcePrivate {
                expected_share_revision,
            } => {
                if expected_share_revision != config.share_revision {
                    return Err(DeviceRestoreStoreError::RevisionConflict {
                        expected: expected_share_revision,
                        current: config.share_revision,
                    });
                }
                let Some(next_revision) = config.share_revision.checked_add(1) else {
                    config.share_intent = LocalShareIntent::Private;
                    config.allow_auto_restore = false;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::GenerationOverflow,
                    };
                    self.save_inner("devices.json", &devices)
                        .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
                    return Err(DeviceRestoreStoreError::Quarantined);
                };
                let Some(cleanup_generation) = CleanupGeneration::new(next_revision) else {
                    config.share_intent = LocalShareIntent::Private;
                    config.allow_auto_restore = false;
                    config.restore_state = DeviceRestoreState::Quarantined {
                        reason: DeviceRestoreQuarantineReason::GenerationOverflow,
                    };
                    self.save_inner("devices.json", &devices)
                        .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
                    return Err(DeviceRestoreStoreError::Quarantined);
                };
                config.share_intent = LocalShareIntent::Private;
                config.auto_restore_disable_pending = false;
                config.share_revision = next_revision;
                config.resume_epoch_token = ResumeEpochToken::generate();
                config.runtime_cleanup_pending = Some(cleanup_generation);
            }
            OwnerDeviceRestoreMutation::ClearRuntimeCleanup { cleanup_generation } => {
                if config.runtime_cleanup_pending != Some(cleanup_generation) {
                    return Err(DeviceRestoreStoreError::CleanupGenerationConflict);
                }
                config.runtime_cleanup_pending = None;
            }
        }
        let committed = config.clone();
        self.save_inner("devices.json", &devices)
            .map_err(|error| DeviceRestoreStoreError::Storage(error.to_string()))?;
        Ok(OwnerDeviceRestoreCommit {
            config: committed,
            bootstrap: Self::owner_restore_bootstrap_for(&devices),
        })
    }

    // ━━ frontend.json ━━

    pub fn get_frontend_settings(&self) -> Result<FrontendSettings> {
        self.load_or_default("frontend.json")
    }

    pub fn set_frontend_settings(&self, settings: &FrontendSettings) -> Result<()> {
        self.save("frontend.json", settings)
    }

    pub fn update_frontend_settings<F>(&self, f: F) -> Result<FrontendSettings>
    where
        F: FnOnce(&mut FrontendSettings) -> Result<()>,
    {
        self.update("frontend.json", f)
    }

    // ━━ backend.json ━━

    pub fn get_backend_settings(&self) -> Result<BackendSettings> {
        self.load_or_default("backend.json")
    }

    pub fn set_backend_settings(&self, settings: &BackendSettings) -> Result<()> {
        let incoming = settings.clone();
        self.update_backend_settings(move |current| {
            *current = BackendSettings {
                catalog_update_policy: current.catalog_update_policy,
                congestion_control: current.congestion_control,
                ip_history_probe_enabled: current.ip_history_probe_enabled,
                enhanced_scan_enabled: current.enhanced_scan_enabled,
                audio_retention: current.audio_retention,
                skip_lossy_upscales: current.skip_lossy_upscales,
                assisted_activation_receiving_enabled: current.assisted_activation_receiving_enabled,
                ..incoming
            };
            Ok(())
        })
        .map(|_| ())
    }

    pub fn update_backend_settings<F>(&self, f: F) -> Result<BackendSettings>
    where
        F: FnOnce(&mut BackendSettings) -> Result<()>,
    {
        self.update("backend.json", f)
    }

    pub fn set_enhanced_scan_enabled(&self, enabled: bool) -> Result<BackendSettings> {
        self.update_backend_settings(|settings| {
            settings.enhanced_scan_enabled = enabled;
            Ok(())
        })
    }

    // ━━ owner_epoch.json ━━

    pub fn next_owner_epoch(&self) -> Result<u64> {
        let state: OwnerEpochState = self.update("owner_epoch.json", |state: &mut OwnerEpochState| {
            state.current = if state.current == 0 {
                1
            } else {
                state.current.saturating_add(1)
            };
            Ok(())
        })?;
        Ok(state.current)
    }

    // ━━ sharing.json ━━

    pub fn get_sharing_settings(&self) -> Result<SharingSettings> {
        self.load_or_default("sharing.json")
    }

    pub fn save_sharing_settings(&self, settings: &SharingSettings) -> Result<()> {
        self.save("sharing.json", settings)
    }

    // ━━ network_policy.json ━━

    pub fn get_network_policy(&self) -> Result<NetworkPolicy> {
        self.load_or_default("network_policy.json")
    }

    pub fn save_network_policy(&self, policy: &NetworkPolicy) -> Result<()> {
        self.save("network_policy.json", policy)
    }

    // ━━ 批量清理 ━━

    /// 清除所有设备配置
    pub fn clear_all_device_configs(&self) -> Result<usize> {
        let count = self.get_all_device_configs()?.len();
        self.save::<Vec<DeviceConfigPersist>>("devices.json", &vec![])?;
        Ok(count)
    }

    /// 清除所有区域配置
    pub fn clear_all_zone_configs(&self) -> Result<usize> {
        let count = self.get_all_zone_configs()?.len();
        self.save::<Vec<ZoneConfig>>("zones.json", &vec![])?;
        Ok(count)
    }

    /// Remove the JSON state covered by the accepted reset mode.
    pub(crate) fn factory_reset(&self, mode: Option<FactoryResetMode>) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;

        let mut removed = 0usize;
        for name in FACTORY_RESET_FILES {
            let keep = match *name {
                "identity.json" => mode != Some(FactoryResetMode::Full),
                "setup_state.json" | "commercial_authorization.json" => mode == Some(FactoryResetMode::Basic),
                _ => false,
            };
            if keep {
                continue;
            }
            let path = self.file_path(name);
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Already missing - idempotent, not an error
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("Failed to remove {}", path.display()));
                }
            }
        }

        info!(removed, "JSON factory reset complete");
        Ok(())
    }

    // ━━ 权限收敛 ━━

    /// Tighten permissions on all existing JSON files and the config directory.
    /// Invoked once at StorageOwner open (Step 4 of startup lifecycle).
    ///
    /// Core-state failures remain activation errors. A failure limited to the
    /// optional commercial state is returned as an isolated error kind so the
    /// commercial manager can fail closed without blocking free local startup.
    pub fn converge_existing_permissions(&self) -> Result<Option<ErrorKind>> {
        self.converge_existing_permissions_with(set_file_owner_only)
    }

    fn converge_existing_permissions_with<F>(&self, mut set_file_permissions: F) -> Result<Option<ErrorKind>>
    where
        F: FnMut(&Path) -> Result<()>,
    {
        // Tighten config dir first
        set_dir_owner_only(&self.config_dir)?;

        // Tighten all core JSON files (including identity.json - it also holds secrets).
        for name in FACTORY_RESET_FILES
            .iter()
            .copied()
            .filter(|name| *name != "commercial_authorization.json")
        {
            let path = self.file_path(name);
            if path.exists() {
                set_file_permissions(&path)?;
            }
        }

        let commercial_path = self.file_path("commercial_authorization.json");
        let commercial_failure_kind = if commercial_path.exists() {
            match set_file_permissions(&commercial_path) {
                Ok(()) => None,
                Err(error) => {
                    let kind = error
                        .chain()
                        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
                        .map(std::io::Error::kind)
                        .unwrap_or(ErrorKind::Other);
                    warn!(
                        error_kind = ?kind,
                        "commercial authorization permissions could not be converged; commercial access will fail closed"
                    );
                    Some(kind)
                }
            }
        } else {
            None
        };

        info!("Existing core permissions converged to owner-only");
        Ok(commercial_failure_kind)
    }

    // ━━ Factory-reset marker ━━

    /// Retain the legacy reset marker for existing callers without cover options.
    pub fn begin_factory_reset_marker(&self) -> Result<()> {
        self.begin_factory_reset_marker_inner(FactoryResetMarker::Legacy)
    }

    /// Publish the first accepted reset choice before shutdown can start.
    pub(crate) fn request_factory_reset(&self, intent: FactoryResetIntent) -> Result<()> {
        self.begin_factory_reset_marker_inner(FactoryResetMarker::Requested(intent))
    }

    fn begin_factory_reset_marker_inner(&self, requested: FactoryResetMarker) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        if self.load_factory_reset_marker_inner()?.is_some() {
            return Ok(());
        }
        // Reuse same-directory atomic publication, file sync and owner-only
        // permissions. Like other JSON saves, this does not sync the directory;
        // a surviving marker is retried idempotently on the next profile open.
        match requested {
            FactoryResetMarker::Legacy => self.save_inner(RESET_MARKER, &1_u8)?,
            FactoryResetMarker::Requested(intent) => self.save_inner(RESET_MARKER, &intent)?,
        }
        info!("Factory reset marker created");
        Ok(())
    }

    fn load_factory_reset_marker_inner(&self) -> Result<Option<FactoryResetMarker>> {
        let path = self.file_path(RESET_MARKER);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Failed to read factory reset marker"),
        };
        if bytes == b"1" {
            return Ok(Some(FactoryResetMarker::Legacy));
        }
        let intent = serde_json::from_slice(&bytes).context("Failed to parse factory reset intent")?;
        Ok(Some(FactoryResetMarker::Requested(intent)))
    }

    pub(crate) fn factory_reset_marker(&self) -> Result<Option<FactoryResetMarker>> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        self.load_factory_reset_marker_inner()
    }

    /// StorageOwner binds this store to <profile>/config.
    pub(crate) fn factory_reset_profile_dir(&self) -> Result<&Path> {
        self.config_dir
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Factory reset config directory has no profile parent"))
    }

    /// Remove the `reset_in_progress` marker after successful factory reset.
    pub fn clear_factory_reset_marker(&self) -> Result<()> {
        let _guard = self.write_lock.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let path = self.file_path(RESET_MARKER);
        match std::fs::remove_file(&path) {
            Ok(()) => {
                info!("Factory reset marker cleared");
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Already cleared - idempotent
                Ok(())
            }
            Err(e) => Err(e).with_context(|| format!("Failed to clear reset marker at {}", path.display())),
        }
    }
}

#[cfg(test)]
mod relationship_outbox_tests {
    use iroh::SecretKey;
    use lianyin_share::structs::identity::{
        DeviceType, InboundGrantTombstone, InboundTrust, OutboundTrust, RelationshipConvergenceKind,
        RelationshipConvergenceOperation, RelationshipConvergenceStatus, RuntimeCleanupDirection, RuntimeCleanupIntent,
        RuntimeCleanupReason, RuntimeCleanupScope, RuntimeCleanupStatus,
    };
    use lianyin_share::structs::permission::Permissions;

    use super::*;

    fn operation(endpoint_id: String, operation_id: uuid::Uuid) -> RelationshipConvergenceOperation {
        RelationshipConvergenceOperation {
            operation_id,
            endpoint_id,
            kind: RelationshipConvergenceKind::AccessibleRelinquish,
            observed_grant_epoch: Some(8),
            observed_trust_epoch: Some(0),
            observed_relationship_epoch: Some(0),
            status: RelationshipConvergenceStatus::Pending,
            attempts: 0,
            next_attempt_after_ms: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    fn peer(endpoint_id: iroh::PublicKey) -> PeerProfile {
        PeerProfile {
            public_key: endpoint_id,
            display_name: "peer".to_string(),
            alias: String::new(),
            device_type: DeviceType::Desktop,
            outbound_trust: OutboundTrust::Authorized,
            permissions: Permissions::empty(),
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust: InboundTrust::Authorized,
            remote_permissions: Some(Permissions::LIB_READ_META),
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: Some(8),
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        }
    }

    #[test]
    fn direct_address_ttl_persists_legacy_grace_and_preserves_manual_addresses() {
        use lianyin_share::structs::identity::DirectAddress;
        let dir = tempfile::tempdir().unwrap();
        let store = JsonStore::new(dir.path().to_path_buf()).unwrap();
        let mut peer = peer(SecretKey::generate().public());
        let legacy: DirectAddress =
            serde_json::from_str(r#"{"host":"192.0.2.1","port":12121,"manual":false}"#).unwrap();
        let mut manual = legacy.clone();
        manual.host = "192.0.2.2".into();
        manual.manual = true;
        peer.direct_addresses = vec![legacy, manual.clone()];
        store.save_peers(&[peer.clone()]).unwrap();
        assert_eq!(
            store.clean_direct_addresses(1000, &[]).unwrap()[0].direct_addresses[0].last_observed_at,
            Some(1000)
        );
        let reopened = JsonStore::new(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            reopened.clean_direct_addresses(605799, &[]).unwrap()[0]
                .direct_addresses
                .len(),
            2
        );
        // Keeping a live peer's candidates does not renew their recorded timestamp.
        assert_eq!(
            reopened.clean_direct_addresses(605800, &[peer.public_key]).unwrap()[0].direct_addresses[0]
                .last_observed_at,
            Some(1000)
        );
        assert_eq!(
            reopened.clean_direct_addresses(605800, &[]).unwrap()[0].direct_addresses,
            vec![manual.clone()]
        );
        assert_eq!(reopened.get_peers().unwrap()[0].direct_addresses, vec![manual]);
    }

    fn cleanup_intent(
        endpoint_id: String,
        cleanup_id: uuid::Uuid,
        status: RuntimeCleanupStatus,
    ) -> RuntimeCleanupIntent {
        RuntimeCleanupIntent {
            cleanup_id,
            endpoint_id,
            direction: RuntimeCleanupDirection::Owner,
            scope: RuntimeCleanupScope::Delta,
            reason: RuntimeCleanupReason::PermissionDowngraded,
            removed_permissions: Some(Permissions::LIB_READ_DETAIL),
            remove_subscriptions: false,
            observed_grant_epoch: Some(8),
            observed_remote_permission_epoch: Some(8),
            observed_relationship_epoch: Some(0),
            observed_session_generation: Some(0),
            observed_remote_device_cursor: None,
            observed_relay_permission_epoch: Some(0),
            observed_range_reader_generation: Some(0),
            reachability_observation_id: None,
            observed_offline_at_ms: None,
            status,
            attempts: 0,
            next_attempt_after_ms: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn network_policy_commit_holds_write_lock_across_peer_and_policy_saves() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let mut persisted = peer(SecretKey::generate().public());
        persisted.outbound_trust = OutboundTrust::Unknown;
        persisted.grant_epoch = 2;
        store.save_peers(&[persisted]).expect("save peer");

        store
            .save_network_policy_with_peer_epoch_advances_observed(&NetworkPolicy::public_library(), || {
                assert!(
                    store.write_lock.try_lock().is_err(),
                    "the peers-save to policy-save window must remain under the same write lock"
                );
            })
            .expect("commit policy");
    }

    #[test]
    fn device_admission_authority_snapshot_cannot_observe_cross_commit_hybrid() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_text = endpoint_id.to_string();
        let mut persisted = peer(endpoint_id);
        persisted.outbound_trust = OutboundTrust::Unknown;
        persisted.inbound_trust = InboundTrust::Unknown;
        persisted.grant_epoch = 2;
        store.save_peers(&[persisted]).expect("save peer");
        store.get_network_policy().expect("materialize old policy");

        let (writer_entered_tx, writer_entered_rx) = std::sync::mpsc::sync_channel(0);
        let (release_writer_tx, release_writer_rx) = std::sync::mpsc::sync_channel(0);
        let writer_store = store.clone();
        let writer = std::thread::spawn(move || {
            writer_store
                .save_network_policy_with_peer_epoch_advances_observed(&NetworkPolicy::public_library(), || {
                    writer_entered_tx.send(()).expect("signal peers committed");
                    release_writer_rx.recv().expect("release policy commit");
                })
                .expect("commit policy");
        });
        writer_entered_rx.recv().expect("writer reached peers-policy seam");

        let (reader_started_tx, reader_started_rx) = std::sync::mpsc::sync_channel(0);
        let (snapshot_tx, snapshot_rx) = std::sync::mpsc::sync_channel(0);
        let reader_store = store.clone();
        let reader = std::thread::spawn(move || {
            reader_started_tx.send(()).expect("signal reader start");
            snapshot_tx
                .send(
                    reader_store
                        .get_device_admission_authority(&endpoint_id_text)
                        .expect("read authority snapshot"),
                )
                .expect("send authority snapshot");
        });
        reader_started_rx.recv().expect("reader started");
        assert!(
            snapshot_rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(),
            "authority reader must remain blocked while the peer-policy commit is incomplete"
        );

        release_writer_tx.send(()).expect("release writer");
        writer.join().expect("writer thread");
        let snapshot = snapshot_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("coherent post-commit snapshot")
            .expect("peer exists");
        reader.join().expect("reader thread");

        assert_eq!(snapshot.grant_epoch, 3);
        assert_eq!(
            snapshot.effective_outbound_permissions,
            NetworkPolicy::public_library().normalized_unknown_default_permissions()
        );
    }

    #[test]
    fn network_policy_save_failure_retains_conservative_peer_epoch_advance() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let mut persisted = peer(endpoint_id);
        persisted.outbound_trust = OutboundTrust::Unknown;
        persisted.inbound_trust = InboundTrust::Unknown;
        persisted.grant_epoch = 6;
        store.save_peers(&[persisted]).expect("save peer");
        store.get_network_policy().expect("load old policy");
        let policy_path = store.file_path("network_policy.json");

        let result =
            store.save_network_policy_with_peer_epoch_advances_observed(&NetworkPolicy::public_library(), || {
                std::fs::remove_file(&policy_path).expect("remove old policy after peer save");
                std::fs::create_dir(&policy_path).expect("force policy save failure");
            });

        assert!(matches!(result, Err(PeerPermissionMutationError::Storage(_))));
        std::fs::remove_dir(&policy_path).expect("remove failure fixture");
        let reopened = JsonStore::new(temp_dir.path().to_path_buf()).expect("reopen store");
        let persisted = reopened
            .get_peers()
            .expect("load peers")
            .into_iter()
            .find(|peer| peer.public_key == endpoint_id)
            .expect("persisted peer");
        assert_eq!(persisted.grant_epoch, 7);
        assert!(
            reopened
                .get_network_policy()
                .expect("load policy")
                .normalized_unknown_default_permissions()
                .is_empty()
        );
    }

    #[test]
    fn accessible_relinquish_peer_tombstone_and_outbox_are_atomic_after_reload() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        let operation_id = uuid::Uuid::now_v7();
        let endpoint_id_str = endpoint_id.to_string();

        store
            .update_peer_and_enqueue_relationship_operation(&endpoint_id_str, |peer| {
                peer.inbound_tombstones.push(InboundGrantTombstone {
                    owner_endpoint_id: endpoint_id_str.clone(),
                    observed_grant_epoch: 8,
                    operation_id,
                    kind: RelationshipConvergenceKind::AccessibleRelinquish,
                });
                Ok(Some(operation(endpoint_id_str.clone(), operation_id)))
            })
            .expect("atomic update");

        let reloaded = JsonStore::new(temp_dir.path().to_path_buf()).expect("reload store");
        let peers = reloaded.get_peers().expect("reload peers");
        let peer = peers.iter().find(|peer| peer.public_key == endpoint_id).expect("peer");

        assert_eq!(peer.inbound_tombstones.len(), 1);
        assert_eq!(peer.relationship_operations.len(), 1);
        assert_eq!(peer.relationship_operations[0].operation_id, operation_id);
    }

    #[test]
    fn relationship_outbox_orphan_operation_is_not_created_without_peer_tombstone() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public().to_string();
        let operation_id = uuid::Uuid::now_v7();

        let err = store
            .update_peer_and_enqueue_relationship_operation(&endpoint_id, |_| {
                Ok(Some(operation(endpoint_id.clone(), operation_id)))
            })
            .unwrap_err();

        assert!(err.to_string().contains("peer not found"));
        assert!(store.list_relationship_operations().expect("list ops").is_empty());
    }

    #[test]
    fn runtime_cleanup_outbox_deduplicates_cleanup_id() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let cleanup_id = uuid::Uuid::now_v7();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");

        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(endpoint_id_str.clone(), cleanup_id, RuntimeCleanupStatus::Pending),
            )
            .expect("enqueue cleanup");
        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(endpoint_id_str.clone(), cleanup_id, RuntimeCleanupStatus::Pending),
            )
            .expect("deduplicate cleanup");

        let intents = store.list_runtime_cleanup_intents().expect("list intents");
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].cleanup_id, cleanup_id);
    }

    #[test]
    fn runtime_cleanup_single_enqueue_rejects_invalid_consumer_fence_before_persisting() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        let mut intent = cleanup_intent(
            endpoint_id_str.clone(),
            uuid::Uuid::now_v7(),
            RuntimeCleanupStatus::Pending,
        );
        intent.direction = RuntimeCleanupDirection::Consumer;
        intent.scope = RuntimeCleanupScope::Full;
        intent.reason = RuntimeCleanupReason::ConsumerGrantLost;
        intent.removed_permissions = None;
        intent.observed_remote_permission_epoch = None;

        let err = store
            .enqueue_runtime_cleanup_intent(&endpoint_id_str, intent)
            .expect_err("reject invalid consumer cleanup");

        assert!(
            err.to_string()
                .contains("consumer-side runtime cleanup requires observed_remote_permission_epoch")
        );
        assert!(store.list_runtime_cleanup_intents().expect("list intents").is_empty());
    }

    #[test]
    fn runtime_cleanup_single_update_rejects_invalid_full_peer_relationship_fence_before_persisting() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        let mut intent = cleanup_intent(
            endpoint_id_str.clone(),
            uuid::Uuid::now_v7(),
            RuntimeCleanupStatus::Pending,
        );
        intent.direction = RuntimeCleanupDirection::FullPeer;
        intent.scope = RuntimeCleanupScope::Full;
        intent.reason = RuntimeCleanupReason::BoundUnbound;
        intent.removed_permissions = None;
        intent.remove_subscriptions = true;
        intent.observed_relationship_epoch = None;

        let err = store
            .update_peer_and_enqueue_runtime_cleanup_intent(&endpoint_id_str, |_| Ok(Some(intent)))
            .expect_err("reject invalid full peer cleanup");

        assert!(
            err.to_string()
                .contains("BoundUnbound cleanup requires observed_relationship_epoch")
        );
        assert!(store.list_runtime_cleanup_intents().expect("list intents").is_empty());
    }

    #[test]
    fn runtime_cleanup_enqueue_facades_return_only_inserted_intents() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let single_cleanup_id = uuid::Uuid::now_v7();
        let multi_cleanup_id = uuid::Uuid::now_v7();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");

        let first_single = store
            .update_peer_and_enqueue_runtime_cleanup_intent(&endpoint_id_str, |_| {
                Ok(Some(cleanup_intent(
                    endpoint_id_str.clone(),
                    single_cleanup_id,
                    RuntimeCleanupStatus::Pending,
                )))
            })
            .expect("insert single");
        let second_single = store
            .update_peer_and_enqueue_runtime_cleanup_intent(&endpoint_id_str, |_| {
                Ok(Some(cleanup_intent(
                    endpoint_id_str.clone(),
                    single_cleanup_id,
                    RuntimeCleanupStatus::Pending,
                )))
            })
            .expect("dedupe single");

        let first_multi = store
            .update_peers_and_enqueue_runtime_cleanup_intents(|_| {
                Ok(vec![cleanup_intent(
                    endpoint_id_str.clone(),
                    multi_cleanup_id,
                    RuntimeCleanupStatus::Pending,
                )])
            })
            .expect("insert multi");
        let second_multi = store
            .update_peers_and_enqueue_runtime_cleanup_intents(|_| {
                Ok(vec![cleanup_intent(
                    endpoint_id_str.clone(),
                    multi_cleanup_id,
                    RuntimeCleanupStatus::Pending,
                )])
            })
            .expect("dedupe multi");

        assert!(first_single.is_some());
        assert!(second_single.is_none());
        assert_eq!(first_multi.len(), 1);
        assert!(second_multi.is_empty());
    }

    #[test]
    fn runtime_cleanup_claim_allows_one_inflight_per_endpoint() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let first_cleanup_id = uuid::Uuid::now_v7();
        let second_cleanup_id = uuid::Uuid::now_v7();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(endpoint_id_str.clone(), first_cleanup_id, RuntimeCleanupStatus::Pending),
            )
            .expect("enqueue first cleanup");
        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(
                    endpoint_id_str.clone(),
                    second_cleanup_id,
                    RuntimeCleanupStatus::Pending,
                ),
            )
            .expect("enqueue second cleanup");
        let intents = store.list_runtime_cleanup_intents().expect("list intents");
        let first_snapshot = intents
            .iter()
            .find(|intent| intent.cleanup_id == first_cleanup_id)
            .map(RuntimeCleanupClaimSnapshot::from_intent)
            .expect("first snapshot");
        let second_snapshot = intents
            .iter()
            .find(|intent| intent.cleanup_id == second_cleanup_id)
            .map(RuntimeCleanupClaimSnapshot::from_intent)
            .expect("second snapshot");

        let first_claim = store
            .try_claim_runtime_cleanup_intent(first_cleanup_id, &endpoint_id_str, first_snapshot, 2)
            .expect("claim first cleanup");
        let second_claim = store
            .try_claim_runtime_cleanup_intent(second_cleanup_id, &endpoint_id_str, second_snapshot, 3)
            .expect("claim second cleanup");

        assert_eq!(
            first_claim.map(|intent| intent.status),
            Some(RuntimeCleanupStatus::InFlight)
        );
        assert!(second_claim.is_none());
    }

    #[test]
    fn runtime_cleanup_claim_rejects_when_expected_snapshot_changed() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let cleanup_id = uuid::Uuid::now_v7();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(
                    endpoint_id_str.clone(),
                    cleanup_id,
                    RuntimeCleanupStatus::FailedRetryable,
                ),
            )
            .expect("enqueue cleanup");

        let scanned = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("scanned cleanup");
        let snapshot = RuntimeCleanupClaimSnapshot::from_intent(&scanned);
        store
            .update_runtime_cleanup_intent(cleanup_id, |intent| {
                intent.attempts = 2;
                intent.next_attempt_after_ms = 10;
                Ok(())
            })
            .expect("update cleanup");

        let claim = store
            .try_claim_runtime_cleanup_intent(cleanup_id, &endpoint_id_str, snapshot, 20)
            .expect("claim cleanup");
        let stored = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("stored cleanup");

        assert_eq!(scanned.attempts, 0);
        assert_eq!(scanned.next_attempt_after_ms, 0);
        assert!(claim.is_none());
        assert_eq!(stored.status, RuntimeCleanupStatus::FailedRetryable);
        assert_eq!(stored.attempts, 2);
        assert_eq!(stored.next_attempt_after_ms, 10);
    }

    #[test]
    fn runtime_cleanup_claim_rejects_when_expected_status_changed() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let cleanup_id = uuid::Uuid::now_v7();
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        store
            .enqueue_runtime_cleanup_intent(
                &endpoint_id_str,
                cleanup_intent(endpoint_id_str.clone(), cleanup_id, RuntimeCleanupStatus::Pending),
            )
            .expect("enqueue cleanup");

        let scanned = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("scanned cleanup");
        let snapshot = RuntimeCleanupClaimSnapshot::from_intent(&scanned);
        store
            .update_runtime_cleanup_intent(cleanup_id, |intent| {
                intent.status = RuntimeCleanupStatus::FailedRetryable;
                Ok(())
            })
            .expect("update cleanup");

        let claim = store
            .try_claim_runtime_cleanup_intent(cleanup_id, &endpoint_id_str, snapshot, 20)
            .expect("claim cleanup");
        let stored = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("stored cleanup");

        assert!(claim.is_none());
        assert_eq!(stored.status, RuntimeCleanupStatus::FailedRetryable);
        assert_eq!(stored.attempts, 0);
    }

    #[test]
    fn cleanup_outbox_failed_retryable_respects_next_attempt_backoff() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let cleanup_id = uuid::Uuid::now_v7();
        let mut intent = cleanup_intent(
            endpoint_id_str.clone(),
            cleanup_id,
            RuntimeCleanupStatus::FailedRetryable,
        );
        intent.attempts = 1;
        intent.next_attempt_after_ms = 50;
        let snapshot = RuntimeCleanupClaimSnapshot::from_intent(&intent);
        store.save_peers(&[peer(endpoint_id)]).expect("save peer");
        store
            .enqueue_runtime_cleanup_intent(&endpoint_id_str, intent)
            .expect("enqueue cleanup");

        let claim = store
            .try_claim_runtime_cleanup_intent(cleanup_id, &endpoint_id_str, snapshot, 49)
            .expect("claim cleanup");
        let stored = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("stored cleanup");

        assert!(claim.is_none());
        assert_eq!(stored.status, RuntimeCleanupStatus::FailedRetryable);
        assert_eq!(stored.attempts, 1);
        assert_eq!(stored.next_attempt_after_ms, 50);
    }

    #[test]
    fn runtime_cleanup_recover_inflight_marks_retryable() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::new(temp_dir.path().to_path_buf()).expect("json store");
        let endpoint_id = SecretKey::generate().public();
        let endpoint_id_str = endpoint_id.to_string();
        let cleanup_id = uuid::Uuid::now_v7();
        let mut stored_peer = peer(endpoint_id);
        stored_peer.runtime_cleanup_intents.push(cleanup_intent(
            endpoint_id_str,
            cleanup_id,
            RuntimeCleanupStatus::InFlight,
        ));
        store.save_peers(&[stored_peer]).expect("save peer");

        let recovered = store
            .recover_inflight_runtime_cleanup_intents(7)
            .expect("recover cleanup");
        let stored = store
            .list_runtime_cleanup_intents()
            .expect("list intents")
            .into_iter()
            .find(|intent| intent.cleanup_id == cleanup_id)
            .expect("stored cleanup");

        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status, RuntimeCleanupStatus::FailedRetryable);
        assert_eq!(stored.status, RuntimeCleanupStatus::FailedRetryable);
        assert_eq!(stored.updated_at_ms, 7);
    }

    fn owner_device_json(id: &str) -> serde_json::Value {
        serde_json::json!({"id":id,"name":id,"delay_ms":0.0,"enabled":true,"direct":false,
            "volume_mode":"Level","volume_settings":VolumeSettings::default(),
            "selected_quality":null,"share_intent":"Shared"})
    }

    #[test]
    fn owner_restore_legacy_group_initializes_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::write(
            temp.path().join("devices.json"),
            serde_json::to_vec(&vec![owner_device_json("device-a")])?,
        )?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let first = store.get_all_device_configs()?;
        let token = first[0].resume_epoch_token.clone();
        let second = store.get_all_device_configs()?;
        assert_eq!(second[0].share_intent, LocalShareIntent::Private);
        assert_eq!(second[0].share_revision, 1);
        assert!(token.matches(&second[0].resume_epoch_token));
        Ok(())
    }

    #[test]
    fn owner_restore_partial_group_is_durably_quarantined() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut raw = owner_device_json("device-a");
        raw["share_revision"] = serde_json::json!(7);
        fs::write(temp.path().join("devices.json"), serde_json::to_vec(&vec![raw])?)?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        assert_eq!(
            store.get_all_device_configs()?[0].restore_state,
            DeviceRestoreState::Quarantined {
                reason: DeviceRestoreQuarantineReason::PartialOwnerFields
            }
        );
        drop(store);
        let reopened = JsonStore::new(temp.path().to_path_buf())?;
        assert!(matches!(
            reopened.get_all_device_configs()?[0].restore_state,
            DeviceRestoreState::Quarantined { .. }
        ));
        Ok(())
    }

    #[test]
    fn owner_restore_revision_overflow_is_quarantined() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.share_revision = u64::MAX;
        config.share_intent = LocalShareIntent::Shared;
        store.save_device_config(config)?;
        let error = store
            .mutate_owner_device_restore(
                &"device-a".into(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: u64::MAX,
                },
            )
            .unwrap_err();
        assert!(matches!(error, crate::db::DeviceRestoreStoreError::Quarantined));
        assert!(matches!(
            store.get_device_config(&"device-a".into())?.unwrap().restore_state,
            DeviceRestoreState::Quarantined { .. }
        ));
        Ok(())
    }

    #[test]
    fn owner_restore_force_private_commits_generation_and_bootstrap_impact() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.share_intent = LocalShareIntent::Shared;
        config.allow_auto_restore = true;
        config.share_revision = 5;
        let previous_token = config.resume_epoch_token.clone();
        store.save_device_config(config)?;

        let commit = store
            .mutate_owner_device_restore(
                &"device-a".into(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: 5,
                },
            )
            .unwrap();

        assert_eq!(commit.config.share_intent, LocalShareIntent::Private);
        assert_eq!(commit.config.share_revision, 6);
        assert!(!previous_token.matches(&commit.config.resume_epoch_token));
        assert_eq!(commit.config.runtime_cleanup_pending, CleanupGeneration::new(6));
        assert_eq!(
            commit.bootstrap.revoking_devices,
            vec![("device-a".into(), CleanupGeneration::new(6).unwrap())]
        );
        Ok(())
    }

    #[test]
    fn force_private_preserves_auto_restore_preference() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.share_intent = LocalShareIntent::Shared;
        config.allow_auto_restore = true;
        config.auto_restore_disable_pending = true;
        config.share_revision = 5;
        store.save_device_config(config)?;

        let commit = store.mutate_owner_device_restore(
            &"device-a".into(),
            OwnerDeviceRestoreMutation::ForcePrivate {
                expected_share_revision: 5,
            },
        )?;

        assert!(commit.config.allow_auto_restore);
        assert!(!commit.config.auto_restore_disable_pending);
        assert_eq!(commit.config.share_intent, LocalShareIntent::Private);
        Ok(())
    }

    #[test]
    fn owner_restore_consecutive_force_private_cycles_allocate_monotonic_cleanup_generation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.share_intent = LocalShareIntent::Shared;
        config.allow_auto_restore = true;
        config.share_revision = 5;
        store.save_device_config(config)?;

        let first = store.mutate_owner_device_restore(
            &"device-a".into(),
            OwnerDeviceRestoreMutation::ForcePrivate {
                expected_share_revision: 5,
            },
        )?;
        let first_generation = first.config.runtime_cleanup_pending.unwrap().get();

        let mut next_cycle = first.config;
        next_cycle.share_intent = LocalShareIntent::Shared;
        next_cycle.allow_auto_restore = true;
        next_cycle.runtime_cleanup_pending = None;
        store.save_device_config(next_cycle)?;

        let second = store.mutate_owner_device_restore(
            &"device-a".into(),
            OwnerDeviceRestoreMutation::ForcePrivate {
                expected_share_revision: 6,
            },
        )?;
        let second_generation = second.config.runtime_cleanup_pending.unwrap().get();

        assert!(
            second_generation > first_generation,
            "each committed force-private cycle must allocate a newer cleanup generation"
        );
        Ok(())
    }

    #[test]
    fn owner_restore_observed_revision_ahead_is_durably_quarantined() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.share_intent = LocalShareIntent::Shared;
        store.save_device_config(config)?;
        let commit = store
            .mutate_owner_device_restore(
                &"device-a".into(),
                OwnerDeviceRestoreMutation::ObserveRevision {
                    observed_share_revision: 2,
                },
            )
            .unwrap();
        assert_eq!(commit.config.share_intent, LocalShareIntent::Private);
        assert!(matches!(
            commit.config.restore_state,
            DeviceRestoreState::Quarantined { .. }
        ));
        drop(store);
        let reopened = JsonStore::new(temp.path().to_path_buf())?;
        assert!(matches!(
            reopened.get_device_config(&"device-a".into())?.unwrap().restore_state,
            DeviceRestoreState::Quarantined { .. }
        ));
        Ok(())
    }

    fn zone_config(id: &str, device_ids: Vec<String>) -> ZoneConfig {
        ZoneConfig {
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: id.into(),
            name: id.into(),
            device_ids,
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            mixing: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: None,
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 0,
            manual_delay_ms: 0.0,
        }
    }

    #[test]
    fn remote_zone_relation_commits_and_deletes_as_one_record() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        store.save_zone_config(zone_config("zone-a", vec![]))?;
        let relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: "remote-device".into(),
            owner_endpoint_id: SecretKey::generate().public(),
            share_revision: 2,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 3,
        };
        store.commit_remote_zone_relation(&"zone-a".into(), relation.clone())?;
        assert_eq!(
            store
                .get_zone_config(&"zone-a".into())?
                .unwrap()
                .remote_device_relations,
            vec![relation]
        );
        assert!(store.remove_remote_zone_relation(&"zone-a".into(), &"remote-device".into())?);
        assert!(
            store
                .get_zone_config(&"zone-a".into())?
                .unwrap()
                .remote_device_relations
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn remote_zone_relation_delete_removes_only_matching_remote_legacy_member() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let endpoint = SecretKey::generate().public();
        let other_endpoint = SecretKey::generate().public();
        let stable_device_id = format!("remote:{endpoint}:speaker");
        let relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: stable_device_id.clone(),
            owner_endpoint_id: endpoint,
            share_revision: 2,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 3,
        };
        let mut zone = zone_config(
            "zone-a",
            vec![
                "local-device".into(),
                stable_device_id.clone(),
                format!("remote:{other_endpoint}:other-speaker"),
            ],
        );
        zone.remote_device_relations.push(relation.clone());
        store.save_zone_config(zone)?;

        assert_eq!(
            store.remove_terminal_remote_zone_member(&"zone-a".into(), &relation)?,
            crate::db::TerminalRemoteMemberDeleteOutcome::Deleted
        );
        let persisted: Vec<ZoneConfig> = serde_json::from_slice(&fs::read(temp.path().join("zones.json"))?)?;
        assert!(persisted[0].remote_device_relations.is_empty());
        assert_eq!(
            persisted[0].device_ids,
            vec![
                "local-device".to_string(),
                format!("remote:{other_endpoint}:other-speaker")
            ]
        );
        assert_eq!(
            store.remove_terminal_remote_zone_member(&"zone-a".into(), &relation)?,
            crate::db::TerminalRemoteMemberDeleteOutcome::AlreadyAbsent
        );
        Ok(())
    }

    #[test]
    fn terminal_remote_zone_relation_delete_conflict_preserves_new_relation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let endpoint = SecretKey::generate().public();
        let stable_device_id = format!("remote:{endpoint}:speaker");
        let expected = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: stable_device_id.clone(),
            owner_endpoint_id: endpoint,
            share_revision: 2,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 3,
        };
        let mut replacement = expected.clone();
        replacement.share_revision = 4;
        let mut zone = zone_config("zone-a", vec![stable_device_id]);
        zone.remote_device_relations.push(replacement);
        store.save_zone_config(zone)?;
        let zones_path = temp.path().join("zones.json");
        let before = fs::read(&zones_path)?;

        assert_eq!(
            store.remove_terminal_remote_zone_member(&"zone-a".into(), &expected)?,
            crate::db::TerminalRemoteMemberDeleteOutcome::Conflict
        );
        assert_eq!(fs::read(zones_path)?, before);
        Ok(())
    }

    #[test]
    fn remote_zone_relation_rejects_cross_zone_duplicate_without_writing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        store.save_zone_config(zone_config("zone-a", vec![]))?;
        store.save_zone_config(zone_config("zone-b", vec![]))?;
        let relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: "remote-device".into(),
            owner_endpoint_id: SecretKey::generate().public(),
            share_revision: 2,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 3,
        };
        store.commit_remote_zone_relation(&"zone-a".into(), relation.clone())?;
        let zones_path = temp.path().join("zones.json");
        let before_conflict = fs::read(&zones_path)?;

        let conflict = store.commit_remote_zone_relation(&"zone-b".into(), relation.clone());

        assert!(conflict.is_err(), "one stable device must not belong to two zones");
        assert_eq!(
            fs::read(&zones_path)?,
            before_conflict,
            "a rejected cross-zone relation must leave zones.json byte-for-byte unchanged"
        );
        store.commit_remote_zone_relation(&"zone-a".into(), relation)?;
        Ok(())
    }

    #[test]
    fn zone_runtime_config_save_preserves_committed_remote_relation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        store.save_zone_config(zone_config("zone-a", vec![]))?;
        let relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: "remote-device".into(),
            owner_endpoint_id: SecretKey::generate().public(),
            share_revision: 2,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 3,
        };
        store.commit_remote_zone_relation(&"zone-a".into(), relation.clone())?;

        let mut runtime_config = zone_config("zone-a", vec!["local-device".into()]);
        runtime_config.name = "updated-zone".into();
        runtime_config.volume = 0.5;
        store.save_zone_runtime_config(runtime_config)?;

        let persisted = store.get_zone_config(&"zone-a".into())?.unwrap();
        assert_eq!(persisted.name, "updated-zone");
        assert_eq!(persisted.device_ids, vec!["local-device"]);
        assert_eq!(persisted.remote_device_relations, vec![relation]);
        Ok(())
    }

    #[test]
    fn zone_output_metadata_survives_restart_and_runtime_save_until_membership_removed() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let provider = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let remote_id = format!("remote:{provider}:speaker");
        let relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: remote_id.clone(),
            owner_endpoint_id: provider,
            share_revision: 1,
            resume_epoch_token: ResumeEpochToken::generate(),
            captured_grant_epoch: 1,
        };
        store.save_zone_config(zone_config("zone-a", vec!["local".into()]))?;
        store.commit_remote_zone_relation(&"zone-a".into(), relation.clone())?;
        assert_eq!(
            store.refresh_zone_output_names(None, &[("local".into(), "Desk".into())])?,
            vec!["zone-a"]
        );
        assert!(
            store
                .refresh_zone_output_names(None, &[("local".into(), "Desk".into())])?
                .is_empty()
        );
        assert!(
            store
                .refresh_zone_output_names(Some(other), &[(remote_id.clone(), "Wrong".into())])?
                .is_empty()
        );
        assert!(
            !store
                .get_zone_config(&"zone-a".into())?
                .unwrap()
                .output_device_names
                .contains_key(&remote_id)
        );
        assert_eq!(
            store.refresh_zone_output_names(Some(provider), &[(remote_id.clone(), "Living room".into())])?,
            vec!["zone-a"]
        );
        use lianyin_share::structs::player_state::ZonePreference;
        let zone = "zone-a".to_owned();
        let mut authority = CommittedAuthorityBundle::default();
        authority.snapshot.control_authority_revision = 7;
        store.save_committed_authority_bundle(&authority)?;
        let map: lianyin_share::structs::audio_format::OutputChannelMap =
            serde_json::from_str(r#"{"1":["L"],"2":["L"]}"#)?;
        let wiring = ZonePreference::Channels(
            [
                ("local".into(), Some(map.clone())),
                (remote_id.clone(), Some(Default::default())),
            ]
            .into(),
        );
        assert!(store.set_zone_preference(&zone, 7, &wiring)?);
        // A stale output invalidates the whole edit. A failed write likewise
        // leaves both assignments intact. Unchanged wiring requires no write.
        assert!(!store.set_zone_preference(
            &zone,
            7,
            &ZonePreference::Channels([("local".into(), None), ("removed".into(), None)].into(),)
        )?);
        let blocked = temp.path().join("zones.json.tmp");
        std::fs::create_dir(&blocked)?;
        assert!(store.set_zone_preference(&zone, 7, &wiring)?);
        assert!(
            store
                .set_zone_preference(
                    &zone,
                    7,
                    &ZonePreference::Channels([("local".into(), None), (remote_id.clone(), None)].into(),)
                )
                .is_err()
        );
        std::fs::remove_dir(blocked)?;

        store.set_zone_output_level(&"zone-a".into(), "local", 60)?;
        store.set_zone_output_level(&"zone-a".into(), &remote_id, 75)?;
        store.refresh_zone_output_names(None, &[("local".into(), "Renamed desk".into())])?;
        store.save_zone_runtime_config(zone_config("zone-a", vec!["local".into()]))?;
        drop(store);

        let reopened = JsonStore::new(temp.path().to_path_buf())?;
        let persisted = reopened.get_zone_config(&"zone-a".into())?.unwrap();
        assert_eq!(
            persisted.output_device_names.get("local").map(String::as_str),
            Some("Renamed desk")
        );
        assert_eq!(persisted.output_channels["local"], map);
        assert!(persisted.output_channels[&remote_id].is_empty());
        assert_eq!(persisted.output_levels.get("local"), Some(&60));
        assert_eq!(persisted.output_levels.get(&remote_id), Some(&75));
        assert_eq!(
            persisted.output_device_names.get(&remote_id).map(String::as_str),
            Some("Living room")
        );
        reopened.remove_terminal_remote_zone_member(&"zone-a".into(), &relation)?;
        assert!(
            reopened
                .refresh_zone_output_names(Some(provider), &[(remote_id.clone(), "Late".into())])?
                .is_empty()
        );
        assert!(
            !reopened
                .get_zone_config(&"zone-a".into())?
                .unwrap()
                .output_device_names
                .contains_key(&remote_id)
        );
        assert_eq!(
            reopened.get_zone_config(&zone)?.unwrap().output_channels,
            [("local".to_owned(), map)].into()
        );
        reopened.save_zone_runtime_config(zone_config("zone-a", vec![]))?;
        let after_removal = reopened.get_zone_config(&"zone-a".into())?.unwrap();
        assert!(after_removal.output_device_names.is_empty());
        assert!(after_removal.output_levels.is_empty());
        assert!(after_removal.output_channels.is_empty());
        Ok(())
    }

    #[test]
    fn legacy_remote_device_id_is_removed_while_local_member_survives() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let endpoint = SecretKey::generate().public();
        let zone = zone_config(
            "zone-a",
            vec!["local-device".into(), format!("remote:{endpoint}:remote-device")],
        );
        fs::write(temp.path().join("zones.json"), serde_json::to_vec(&vec![zone])?)?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        assert_eq!(
            store.get_zone_config(&"zone-a".into())?.unwrap().device_ids,
            vec!["local-device"]
        );
        Ok(())
    }

    #[test]
    fn owner_auto_off_pending_bootstrap_reports_fence_required() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.auto_restore_disable_pending = true;
        store.save_device_config(config)?;
        assert_eq!(
            store.load_owner_restore_bootstrap()?.fence_required_device_ids,
            vec!["device-a"]
        );
        Ok(())
    }

    #[test]
    fn owner_cleanup_pending_survives_restart() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let mut config = DeviceConfigPersist::default_for_device("device-a".into());
        config.runtime_cleanup_pending = Some(CleanupGeneration::initial());
        store.save_device_config(config)?;
        drop(store);
        let reopened = JsonStore::new(temp.path().to_path_buf())?;
        assert_eq!(
            reopened
                .get_device_config(&"device-a".into())?
                .unwrap()
                .runtime_cleanup_pending,
            Some(CleanupGeneration::initial())
        );
        Ok(())
    }

    #[test]
    fn owner_persisted_projection_keeps_private_and_quarantined_devices_visible() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = JsonStore::new(temp.path().to_path_buf())?;
        let private = DeviceConfigPersist::default_for_device("private".into());
        let mut quarantined = DeviceConfigPersist::default_for_device("quarantined".into());
        quarantined.share_intent = LocalShareIntent::Shared;
        quarantined.allow_auto_restore = true;
        quarantined.restore_state = DeviceRestoreState::Quarantined {
            reason: DeviceRestoreQuarantineReason::ObservedRevisionAhead,
        };
        store.save_device_config(private)?;
        store.save_device_config(quarantined)?;
        let ids: Vec<_> = store
            .get_all_device_configs()?
            .into_iter()
            .map(|device| {
                assert_eq!(device.share_intent, LocalShareIntent::Private);
                device.id
            })
            .collect();
        assert_eq!(ids, vec!["private", "quarantined"]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use anyhow::Result;
    use iroh::SecretKey;
    use lianyin_share::structs::{
        audio_format::VolumeSettings,
        identity::DisplayNameSource,
        player_state::{
            LocalShareIntent, PlaybackLoopMode, PlaybackState, VolumeMode, ZoneAuthoritySummary, ZoneConfig,
            ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncSnapshot, ZoneSyncState,
            ZoneTransportPreference,
        },
        playlist_order::PersistedZoneWorkspaceState,
    };
    use serde_json::json;

    use crate::db::{AppDb, DeviceConfigFileError, TerminalRemoteMemberDeleteOutcome};
    use crate::music_player::types::{CommittedAuthorityBundle, CommittedZoneSyncSnapshot, ZoneOwnerCommitResult};

    use super::JsonStore;

    #[test]
    fn terminal_remote_member_delete_interface_compiles() {
        let _deleted = TerminalRemoteMemberDeleteOutcome::Deleted;
        let _already_absent = TerminalRemoteMemberDeleteOutcome::AlreadyAbsent;
        let _conflict = TerminalRemoteMemberDeleteOutcome::Conflict;
        let _json_method: fn(
            &JsonStore,
            &lianyin_share::structs::player_state::ZoneId,
            &lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        ) -> Result<TerminalRemoteMemberDeleteOutcome> = JsonStore::remove_terminal_remote_zone_member;
        let _app_method: fn(
            &AppDb,
            lianyin_share::structs::player_state::ZoneId,
            &lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        ) -> Result<TerminalRemoteMemberDeleteOutcome> = AppDb::remove_terminal_remote_zone_member;
    }

    fn temp_config_dir(test_name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        std::env::temp_dir().join(format!("lianyin-json-store-{test_name}-{unique}"))
    }

    fn authority_test_zone_config(zone_id: &str) -> ZoneConfig {
        ZoneConfig {
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: zone_id.to_string(),
            name: zone_id.to_string(),
            device_ids: Vec::new(),
            remote_device_relations: Vec::new(),
            collaboration: Default::default(),
            transport_preference: ZoneTransportPreference::Raw,
            source_preference: Default::default(),
            mixing: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: None,
            playback_state: PlaybackState::Stopped,
            play_cursor: None,
            workspace_state: None,
            sort_order: 0,
            manual_delay_ms: 0.0,
        }
    }

    fn authority_test_summary(zone_id: &str, snapshot_version: u64) -> ZoneAuthoritySummary {
        ZoneAuthoritySummary {
            zone_id: zone_id.to_string(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(snapshot_version),
            can_accept_controls: true,
            is_available: true,
        }
    }

    #[test]
    fn permission_convergence_isolates_only_commercial_file_failure() -> Result<()> {
        let config_dir = temp_config_dir("commercial-permission-isolation");
        let store = JsonStore::new(config_dir.clone())?;
        fs::write(config_dir.join("setup_state.json"), b"{}")?;
        fs::write(config_dir.join("commercial_authorization.json"), b"{}")?;

        let failure = store.converge_existing_permissions_with(|path| {
            if path.file_name().and_then(|name| name.to_str()) == Some("commercial_authorization.json") {
                return Err(
                    std::io::Error::new(ErrorKind::PermissionDenied, "synthetic commercial ACL failure").into(),
                );
            }
            Ok(())
        })?;

        assert_eq!(failure, Some(ErrorKind::PermissionDenied));
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn update_auth_identity_with_creates_identity_when_missing() -> Result<()> {
        let config_dir = temp_config_dir("create-identity");
        let store = JsonStore::new(config_dir.clone())?;

        let public_key = store.update_auth_identity_with(|identity| Ok((false, identity.public_key)))?;

        let persisted = store.get_auth_identity()?;
        assert_eq!(persisted.public_key, public_key);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn get_auth_identity_uses_conservative_default_display_name() -> Result<()> {
        let config_dir = temp_config_dir("default-identity-name");
        let store = JsonStore::new(config_dir.clone())?;

        let identity = store.get_auth_identity()?;

        assert_eq!(identity.display_name, "我的涟音设备");
        assert_eq!(identity.display_name_source, DisplayNameSource::Bootstrap);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn update_auth_identity_with_preserves_user_defined_name_against_later_bootstrap_attempt() -> Result<()> {
        let config_dir = temp_config_dir("preserve-user-name");
        let store = JsonStore::new(config_dir.clone())?;

        store.update_auth_identity_with(|identity| {
            identity.set_display_name("manual".to_string());
            Ok((true, ()))
        })?;

        let persisted = store.update_auth_identity_with(|identity| {
            let changed = if identity.allows_bootstrap_override() {
                identity.set_bootstrap_display_name("bluetooth".to_string());
                true
            } else {
                false
            };
            Ok((changed, identity.clone()))
        })?;

        assert_eq!(persisted.display_name, "manual");
        assert_eq!(persisted.display_name_source, DisplayNameSource::UserDefined);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn update_auth_identity_with_serializes_concurrent_manual_and_bootstrap_updates() -> Result<()> {
        let config_dir = temp_config_dir("serialize-concurrent-updates");
        let store = JsonStore::new(config_dir.clone())?;
        store.get_auth_identity()?;

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let rename_store = store.clone();
        let rename_thread = std::thread::spawn(move || -> Result<()> {
            rename_store.update_auth_identity_with(|identity| {
                entered_tx.send(()).expect("signal rename entered");
                release_rx.recv().expect("wait for bootstrap attempt");
                identity.set_display_name("manual".to_string());
                Ok((true, ()))
            })
        });

        entered_rx.recv().expect("wait for rename closure");

        let bootstrap_store = store.clone();
        let bootstrap_thread = std::thread::spawn(move || -> Result<bool> {
            bootstrap_store.update_auth_identity_with(|identity| {
                let can_override = identity.allows_bootstrap_override();
                if can_override {
                    identity.set_bootstrap_display_name("bluetooth".to_string());
                }
                Ok((can_override, can_override))
            })
        });

        release_tx.send(()).expect("release rename update");

        rename_thread.join().expect("join rename thread")?;
        let bootstrap_saw_bootstrap = bootstrap_thread.join().expect("join bootstrap thread")?;
        let persisted = store.get_auth_identity()?;

        assert!(!bootstrap_saw_bootstrap);
        assert_eq!(persisted.display_name, "manual");
        assert_eq!(persisted.display_name_source, DisplayNameSource::UserDefined);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn zone_config_workspace_state_roundtrips_in_json_store() -> Result<()> {
        let config_dir = temp_config_dir("zone-workspace-roundtrip");
        let store = JsonStore::new(config_dir.clone())?;
        let config = ZoneConfig {
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: "zone-a".to_string(),
            name: "Zone A".to_string(),
            device_ids: Vec::new(),
            remote_device_relations: Vec::new(),
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            mixing: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: None,
            playback_state: PlaybackState::Stopped,
            play_cursor: None,
            workspace_state: Some(PersistedZoneWorkspaceState {
                revision: 0,
                zone_id: "zone-a".to_string(),
                items: Vec::new(),
                current_queue_id: Some("queue-a".to_string()),
                last_active_queue_id: Some("queue-a".to_string()),
            }),
            sort_order: 0,
            manual_delay_ms: 0.0,
        };

        store.save_zone_config(config.clone())?;
        let loaded = store.get_zone_config(&"zone-a".to_string())?.unwrap();

        assert_eq!(loaded.workspace_state, config.workspace_state);
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn committed_authority_bundle_roundtrips_in_json_store() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        let bundle = CommittedAuthorityBundle {
            publication_revision: 7,
            snapshot: lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::test_harness::zone_target("").host_endpoint_id),
                control_authority_revision: 7,
                authority: lianyin_share::structs::player_state::ZoneControlAuthorityState::Frozen {
                    last_target: Some(crate::test_harness::zone_target("zone-a".to_string())),
                },
                summaries: Vec::new(),
            },
            committed_zone_versions: HashMap::from([("zone-a".to_string(), 3)]),
        };

        store.save_committed_authority_bundle(&bundle)?;
        let loaded = store.get_committed_authority_bundle()?.expect("authority bundle");

        assert_eq!(loaded, bundle);
        Ok(())
    }

    #[test]
    fn control_authority_bundle_defaults_missing_publication_revision() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        fs::write(
            config_dir.path().join("authority_bundle.json"),
            br#"{"snapshot":{"control_authority_revision":0,"authority":{"Frozen":{"last_zone_id":null}},"summaries":[]},"committed_zone_versions":{}}"#,
        )?;

        store.migrate_zone_selection_target(SecretKey::generate().public())?;
        let loaded = store
            .get_committed_authority_bundle()?
            .expect("legacy authority bundle");
        assert_eq!(loaded.publication_revision, 0);
        Ok(())
    }

    #[test]
    fn unified_supply_public_persisted_transport_survives_stale_controls_and_runtime_save() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = JsonStore::new(dir.path().to_owned())?;
        let stale_runtime = authority_test_zone_config("room");
        let zone = stale_runtime.id.clone();
        store.save_zone_config(stale_runtime.clone())?;
        let mut authority = CommittedAuthorityBundle::default();
        authority.snapshot.control_authority_revision = 7;
        store.save_committed_authority_bundle(&authority)?;
        use lianyin_share::structs::player_state::{ZonePreference, ZoneSourcePreference};
        assert_eq!(stale_runtime.source_preference, ZoneSourcePreference::HostLocalFirst);
        assert!(store.set_zone_preference(&zone, 7, &ZonePreference::Source(ZoneSourcePreference::QualityFirst))?);
        assert!(store.set_zone_preference(&zone, 7, &ZonePreference::Transport(ZoneTransportPreference::Opus))?);
        assert!(!store.set_zone_preference(
            &zone,
            6,
            &lianyin_share::structs::player_state::ZonePreference::Transport(ZoneTransportPreference::Pcm)
        )?);
        store.save_zone_runtime_config(stale_runtime)?;
        let reopened = JsonStore::new(dir.path().to_owned())?;
        let config = reopened.get_zone_config(&zone)?.unwrap();
        assert_eq!(config.source_preference, ZoneSourcePreference::QualityFirst);
        assert_eq!(config.transport_preference, ZoneTransportPreference::Opus);
        Ok(())
    }

    #[test]
    fn zone_shared_control_selection_survives_local_owner_publication() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = JsonStore::new(dir.path().to_owned())?;
        let local_host = SecretKey::generate().public();
        let remote = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: SecretKey::generate().public(),
            zone_id: "default".into(),
        };
        store.save_zone_config(authority_test_zone_config("default"))?;
        store.save_committed_authority_bundle(&CommittedAuthorityBundle {
            publication_revision: 12,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(local_host),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active { target: remote.clone() },
                summaries: vec![],
            },
            committed_zone_versions: HashMap::new(),
        })?;
        store.commit_zone_authority_summary(authority_test_summary("default", 3))?;
        let published = store.get_committed_authority_bundle()?.unwrap();
        assert_eq!(published.publication_revision, 13);
        assert_eq!(published.snapshot.control_authority_revision, 7);
        assert_eq!(published.snapshot.authority.target(), Some(&remote));
        assert_eq!(published.snapshot.active_local_zone_id(), None);
        assert_eq!(published.committed_zone_versions.get("default"), Some(&3));

        let local = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: local_host,
            zone_id: "default".into(),
        };
        let selected = store.select_zone_target(local_host, local.clone())?;
        assert!(selected.changed);
        assert_eq!(
            selected.publication.control_authority_revision, 8,
            "same logical ID on another host is a new selection"
        );
        assert_eq!(
            selected.publication.snapshot.active_local_zone_id().map(String::as_str),
            Some("default")
        );
        assert!(!store.select_zone_target(local_host, local)?.changed);
        Ok(())
    }

    #[test]
    fn zone_shared_control_selection_late_frozen_stop_preserves_new_selection() -> Result<()> {
        // T1: deterministically interleave the two real persistence operations.
        // No audio/Actor fixture is needed for the selection commit boundary.
        let dir = tempfile::tempdir()?;
        let store = JsonStore::new(dir.path().to_owned())?;
        store.save_zone_config(authority_test_zone_config("default"))?;
        let host = SecretKey::generate().public();
        let local = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: host,
            zone_id: "default".into(),
        };
        let frozen = ZoneControlAuthorityState::Frozen {
            last_target: Some(local),
        };
        let captured = store
            .commit_control_authority_state(host, frozen.clone())?
            .publication
            .snapshot;
        let remote = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: SecretKey::generate().public(),
            zone_id: "default".into(),
        };
        store.commit_control_authority_state(host, ZoneControlAuthorityState::Active { target: remote })?;
        let selected = store.get_committed_authority_bundle()?.unwrap();
        assert!(
            store.clear_frozen_zone_selection(&captured)?.is_none(),
            "an old Stop must not clear a later selection"
        );
        assert_eq!(store.get_committed_authority_bundle()?.unwrap(), selected);

        let current = store.commit_control_authority_state(host, frozen)?.publication.snapshot;
        assert!(
            store.clear_frozen_zone_selection(&captured)?.is_none(),
            "returning to the same target does not revive an old Stop"
        );
        assert!(matches!(
            store.commit_zone_authority_summary(authority_test_summary("default", 3))?,
            crate::music_player::types::ZoneAuthorityCommitResult::Committed(_)
        ));
        let cleared = store
            .clear_frozen_zone_selection(&current)?
            .expect("unchanged selection can be cleared");
        assert!(cleared.changed);
        let persisted = store.get_committed_authority_bundle()?.unwrap();
        assert_eq!(
            persisted.snapshot.authority,
            ZoneControlAuthorityState::Frozen { last_target: None }
        );
        assert_eq!(
            persisted.snapshot.control_authority_revision,
            current.control_authority_revision + 1
        );
        assert_eq!(
            persisted.committed_zone_versions.get("default"),
            Some(&3),
            "summary updates must survive the clear"
        );
        Ok(())
    }

    #[test]
    fn control_authority_commit_merges_one_zone_without_lost_update() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        store.save_zone_config(authority_test_zone_config("zone-a"))?;
        store.save_zone_config(authority_test_zone_config("zone-b"))?;
        let store = std::sync::Arc::new(store);
        let left = {
            let store = store.clone();
            std::thread::spawn(move || store.commit_zone_authority_summary(authority_test_summary("zone-a", 1)))
        };
        let right = {
            let store = store.clone();
            std::thread::spawn(move || store.commit_zone_authority_summary(authority_test_summary("zone-b", 1)))
        };
        left.join().expect("zone-a commit")?;
        right.join().expect("zone-b commit")?;

        let bundle = store.get_committed_authority_bundle()?.expect("authority bundle");
        assert_eq!(bundle.snapshot.summaries.len(), 2);
        assert!(
            bundle
                .snapshot
                .summaries
                .iter()
                .any(|summary| summary.zone_id == "zone-a")
        );
        assert!(
            bundle
                .snapshot
                .summaries
                .iter()
                .any(|summary| summary.zone_id == "zone-b")
        );
        Ok(())
    }

    #[test]
    fn control_authority_commit_assigns_monotonic_publication_revision() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        store.save_zone_config(authority_test_zone_config("zone-a"))?;

        let first = store.commit_zone_authority_summary(authority_test_summary("zone-a", 1))?;
        let second = store.commit_zone_authority_summary(authority_test_summary("zone-a", 2))?;
        let crate::music_player::types::ZoneAuthorityCommitResult::Committed(first) = first else {
            panic!("zone must exist")
        };
        let crate::music_player::types::ZoneAuthorityCommitResult::Committed(second) = second else {
            panic!("zone must exist")
        };
        assert_eq!(first.publication.publication_revision, 1);
        assert_eq!(second.publication.publication_revision, 2);
        Ok(())
    }

    #[test]
    fn control_authority_commit_owner_pair_validates_identity_version_and_payload() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        store.save_zone_config(authority_test_zone_config("zone-a"))?;
        let committed = CommittedZoneSyncSnapshot {
            snapshot: ZoneSyncSnapshot {
                zone_id: "zone-a".into(),
                snapshot_version: 2,
                transport_preference: ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                sync_state: ZoneSyncState::Disabled,
                ..ZoneSyncSnapshot::default()
            },
            participant_epochs: HashMap::new(),
        };

        let mismatch = store
            .commit_zone_owner_snapshot(&committed, authority_test_summary("zone-b", 2))
            .expect_err("zone identity mismatch must fail");
        assert!(mismatch.to_string().contains("zone mismatch"));

        let version_mismatch = store
            .commit_zone_owner_snapshot(&committed, authority_test_summary("zone-a", 1))
            .expect_err("summary version mismatch must fail");
        assert!(version_mismatch.to_string().contains("snapshot version mismatch"));

        let ZoneOwnerCommitResult::Committed(first) =
            store.commit_zone_owner_snapshot(&committed, authority_test_summary("zone-a", 2))?
        else {
            panic!("existing Zone owner pair must commit");
        };
        assert!(first.sync_changed);
        assert!(first.authority.changed);

        let mut stale = committed.clone();
        stale.snapshot.snapshot_version = 1;
        let stale_error = store
            .commit_zone_owner_snapshot(&stale, authority_test_summary("zone-a", 1))
            .expect_err("older owner facts must fail");
        assert!(stale_error.to_string().contains("stale zone owner sync commit"));

        let mut conflicting = committed.clone();
        conflicting.snapshot.participants.push("device-a".into());
        let conflict = store
            .commit_zone_owner_snapshot(&conflicting, authority_test_summary("zone-a", 2))
            .expect_err("same-version payload conflict must fail");
        assert!(conflict.to_string().contains("conflicting zone owner sync payload"));

        let mut missing = committed;
        missing.snapshot.zone_id = "zone-missing".into();
        assert!(matches!(
            store.commit_zone_owner_snapshot(&missing, authority_test_summary("zone-missing", 2))?,
            ZoneOwnerCommitResult::ZoneMissing
        ));
        Ok(())
    }

    #[test]
    fn control_authority_duplicate_commit_is_idempotent() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        store.save_zone_config(authority_test_zone_config("zone-a"))?;
        let summary = authority_test_summary("zone-a", 1);

        let first = store.commit_zone_authority_summary(summary.clone())?;
        let second = store.commit_zone_authority_summary(summary)?;
        let crate::music_player::types::ZoneAuthorityCommitResult::Committed(first) = first else {
            panic!("zone must exist")
        };
        let crate::music_player::types::ZoneAuthorityCommitResult::Committed(second) = second else {
            panic!("zone must exist")
        };
        assert!(first.changed);
        assert!(!second.changed);
        assert_eq!(first.publication, second.publication);
        Ok(())
    }

    #[test]
    fn control_authority_late_zone_commit_cannot_revive_deleted_summary() -> Result<()> {
        let config_dir = tempfile::tempdir()?;
        let store = JsonStore::new(config_dir.path().to_path_buf())?;
        store.save_zone_config(authority_test_zone_config("zone-a"))?;
        store.commit_zone_authority_summary(authority_test_summary("zone-a", 1))?;
        store.delete_zone_config(&"zone-a".to_string())?;
        let before = store.get_committed_authority_bundle()?;

        let result = store.commit_zone_authority_summary(authority_test_summary("zone-a", 2))?;
        assert!(matches!(
            result,
            crate::music_player::types::ZoneAuthorityCommitResult::ZoneMissing
        ));
        assert_eq!(store.get_committed_authority_bundle()?, before);
        Ok(())
    }

    #[test]
    fn committed_zone_sync_snapshot_roundtrips_in_json_store() -> Result<()> {
        let config_dir = temp_config_dir("zone-sync-snapshot-roundtrip");
        let store = JsonStore::new(config_dir.clone())?;
        let snapshot = CommittedZoneSyncSnapshot {
            snapshot: lianyin_share::structs::player_state::ZoneSyncSnapshot {
                zone_id: "zone-a".to_string(),
                snapshot_version: 9,
                ..Default::default()
            },
            participant_epochs: HashMap::from([("device-a".to_string(), 2)]),
        };

        store.save_committed_zone_sync_snapshot(&snapshot)?;
        let loaded = store
            .get_committed_zone_sync_snapshot(&"zone-a".to_string())?
            .expect("zone sync snapshot");
        let all = store.get_all_committed_zone_sync_snapshots()?;

        assert_eq!(loaded, snapshot);
        assert_eq!(all.get("zone-a"), Some(&snapshot));
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn legacy_zones_json_without_workspace_state_still_deserializes() -> Result<()> {
        let config_dir = temp_config_dir("legacy-zone-workspace");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("zones.json"),
            r#"[{"id":"zone-a","name":"Zone A","device_ids":[],"configured_sync_mode":"DirectRead","volume":1.0,"loop_mode":"RepeatQueue","playback_position":null,"playback_state":"Stopped","play_cursor":null,"sort_order":0}]"#,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        let loaded = store.get_zone_config(&"zone-a".to_string())?.unwrap();

        assert_eq!(loaded.loop_mode, PlaybackLoopMode::RepeatQueue);
        assert_eq!(loaded.workspace_state, None);
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn legacy_play_mode_zone_json_is_rejected_by_latest_schema() -> Result<()> {
        let config_dir = temp_config_dir("legacy-zone-play-mode-rejected");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("zones.json"),
            r#"[{"id":"zone-a","name":"Zone A","device_ids":[],"volume":1.0,"play_mode":"RepeatOne","playback_position":null,"playback_state":"Stopped","play_cursor":null,"sort_order":0}]"#,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        assert!(store.get_zone_config(&"zone-a".to_string()).is_err());
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn legacy_shuffle_repeat_zone_json_is_rejected_by_latest_schema() -> Result<()> {
        let config_dir = temp_config_dir("legacy-zone-shuffle-repeat-rejected");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("zones.json"),
            r#"[{"id":"zone-a","name":"Zone A","device_ids":[],"volume":1.0,"play_mode":"ShuffleRepeat","playback_position":null,"playback_state":"Stopped","play_cursor":null,"sort_order":0}]"#,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        assert!(store.get_zone_config(&"zone-a".to_string()).is_err());
        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn get_all_device_configs_rebuilds_missing_share_intent_as_private() -> Result<()> {
        let config_dir = temp_config_dir("missing-share-intent");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("devices.json"),
            serde_json::to_string_pretty(&json!([
                {
                    "id": "device-a",
                    "name": "Device A",
                    "delay_ms": 12.0,
                    "enabled": true,
                    "direct": false,
                    "volume_mode": "Level",
                    "volume_settings": VolumeSettings::default(),
                    "selected_quality": null
                }
            ]))?,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        let devices = store.get_all_device_configs()?;

        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].share_intent, LocalShareIntent::Private);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn get_device_config_rebuilds_invalid_share_intent_as_private() -> Result<()> {
        let config_dir = temp_config_dir("invalid-share-intent");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("devices.json"),
            serde_json::to_string_pretty(&json!([
                {
                    "id": "device-a",
                    "name": "Device A",
                    "delay_ms": 0.0,
                    "enabled": true,
                    "direct": false,
                    "volume_mode": "Level",
                    "volume_settings": VolumeSettings::default(),
                    "selected_quality": null,
                    "share_intent": "Legacy"
                }
            ]))?,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        let device = store.get_device_config(&"device-a".to_string())?.unwrap();

        assert_eq!(device.share_intent, LocalShareIntent::Private);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn normalized_device_configs_are_written_back_after_rebuild() -> Result<()> {
        let config_dir = temp_config_dir("device-normalize-writeback");
        fs::create_dir_all(&config_dir)?;
        let devices_path = config_dir.join("devices.json");
        fs::write(
            &devices_path,
            serde_json::to_string_pretty(&json!([
                {
                    "id": "device-a",
                    "name": "Device A",
                    "delay_ms": 0.0,
                    "enabled": true,
                    "direct": false,
                    "volume_mode": "Level",
                    "volume_settings": VolumeSettings::default(),
                    "selected_quality": null
                }
            ]))?,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        let _ = store.get_all_device_configs()?;
        let written_back: serde_json::Value = serde_json::from_str(&fs::read_to_string(&devices_path)?)?;

        assert_eq!(written_back[0]["share_intent"], json!("Private"));

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn mixed_legacy_device_configs_only_fail_close_share_intent_and_keep_safe_fields() -> Result<()> {
        let config_dir = temp_config_dir("mixed-legacy-device-configs");
        fs::create_dir_all(&config_dir)?;
        fs::write(
            config_dir.join("devices.json"),
            serde_json::to_string_pretty(&json!([
                {
                    "id": "device-a",
                    "name": "Desk",
                    "nickname": "Nearfield",
                    "delay_ms": 18.5,
                    "enabled": false,
                    "direct": true,
                    "volume_mode": "System",
                    "volume_settings": VolumeSettings::default(),
                    "selected_quality": null
                },
                {
                    "id": "device-b",
                    "name": "Living Room",
                    "delay_ms": 0.0,
                    "enabled": true,
                    "direct": false,
                    "volume_mode": "Level",
                    "volume_settings": VolumeSettings::default(),
                    "selected_quality": null,
                    "share_intent": "Shared"
                }
            ]))?,
        )?;
        let store = JsonStore::new(config_dir.clone())?;

        let devices = store.get_all_device_configs()?;
        let first = devices.iter().find(|device| device.id == "device-a").unwrap();
        let second = devices.iter().find(|device| device.id == "device-b").unwrap();

        assert_eq!(first.share_intent, LocalShareIntent::Private);
        assert_eq!(first.name, "Desk");
        assert_eq!(first.nickname.as_deref(), Some("Nearfield"));
        assert_eq!(first.delay_ms, 18.5);
        assert!(!first.enabled);
        assert!(first.direct);
        assert_eq!(first.volume_mode, VolumeMode::System);
        assert_eq!(second.share_intent, LocalShareIntent::Private);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn malformed_devices_json_returns_error_without_replacing_original_bytes() -> Result<()> {
        let config_dir = temp_config_dir("malformed-devices-json");
        fs::create_dir_all(&config_dir)?;
        let devices_path = config_dir.join("devices.json");
        let original = b"{not-json";
        fs::write(&devices_path, original)?;
        let store = JsonStore::new(config_dir.clone())?;

        let error = store.get_all_device_configs().unwrap_err();

        assert!(matches!(
            error.downcast_ref::<DeviceConfigFileError>(),
            Some(DeviceConfigFileError::MalformedJson { path, .. }) if path == &devices_path
        ));
        assert_eq!(fs::read(&devices_path)?, original);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }

    #[test]
    fn non_array_devices_json_returns_error_without_replacing_original_bytes() -> Result<()> {
        let config_dir = temp_config_dir("non-array-devices-json");
        fs::create_dir_all(&config_dir)?;
        let devices_path = config_dir.join("devices.json");
        let original = br#"{"device":"not-an-array"}"#;
        fs::write(&devices_path, original)?;
        let store = JsonStore::new(config_dir.clone())?;

        let error = store.get_all_device_configs().unwrap_err();

        assert!(matches!(
            error.downcast_ref::<DeviceConfigFileError>(),
            Some(DeviceConfigFileError::NonArray { path }) if path == &devices_path
        ));
        assert_eq!(fs::read(&devices_path)?, original);

        fs::remove_dir_all(config_dir)?;
        Ok(())
    }
}

impl JsonStore {
    pub(crate) fn external_sources(&self) -> Result<crate::external_source::ExternalSourceStore> {
        Ok(self.load("external_sources.json")?.unwrap_or_default())
    }
    pub(crate) fn update_external_sources(
        &self,
        change: impl FnOnce(&mut crate::external_source::ExternalSourceStore) -> Result<()>,
    ) -> Result<()> {
        self.update("external_sources.json", change)?;
        Ok(())
    }

    /// Keep creation and recovery under the existing JSON write lock. Readers
    /// still require a committed SQLite root before a binding can supply bytes.
    pub(crate) fn create_external_binding(
        &self,
        root: &str,
        binding: crate::external_source::ExternalLibraryBinding,
        valid_root: impl Fn(&str) -> Result<bool>,
        create_root: impl FnOnce(lianyin_share::structs::external_source::ExternalSourceKind, bool) -> Result<()>,
    ) -> Result<String> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("JSON lock poisoned"))?;
        let mut sources = self.external_sources()?;
        let stale = sources
            .libraries
            .keys()
            .map(|id| Ok((id.clone(), valid_root(id)?)))
            .collect::<Result<Vec<_>>>()?;
        for (id, valid) in stale {
            if !valid {
                sources.libraries.remove(&id);
            }
        }
        if let Some((id, _)) = sources
            .libraries
            .iter()
            .find(|(_, existing)| existing.source_id == binding.source_id && existing.scope == binding.scope)
        {
            let id = id.clone();
            self.save_inner("external_sources.json", &sources)?;
            return Ok(id);
        }
        let kind = sources
            .connections
            .get(&binding.source_id)
            .context("external connection unavailable")?
            .connection
            .kind;
        let auto_update = binding.auto_update;
        sources.libraries.insert(root.to_owned(), binding);
        self.save_inner("external_sources.json", &sources)?;
        if let Err(error) = create_root(kind, auto_update) {
            sources.libraries.remove(root);
            if let Err(compensation) = self.save_inner("external_sources.json", &sources) {
                return Err(error.context(format!("external binding compensation failed: {compensation}")));
            }
            return Err(error);
        }
        Ok(root.to_owned())
    }

    pub(crate) fn remove_external_connection(&self, id: &str, valid_root: impl Fn(&str) -> Result<bool>) -> Result<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("JSON lock poisoned"))?;
        let mut sources = self.external_sources()?;
        let bindings = sources
            .libraries
            .iter()
            .filter(|(_, binding)| binding.source_id == id)
            .map(|(root, _)| root.clone())
            .collect::<Vec<_>>();
        let mut in_use = false;
        for root in bindings {
            if valid_root(&root)? {
                in_use = true;
            } else {
                sources.libraries.remove(&root);
            }
        }
        if !in_use {
            sources.connections.remove(id);
        }
        self.save_inner("external_sources.json", &sources)?;
        anyhow::ensure!(
            !in_use,
            lianyin_share::structs::external_source::ExternalSourceError::InUse
        );
        Ok(())
    }
}
