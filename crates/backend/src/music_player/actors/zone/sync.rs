//! Zone 辅助方法
//!
//! 包含音轨加载、播放列表管理、状态持久化等辅助功能。

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use lianyin_share::EndpointId;
use lianyin_share::structs::clock::EndpointClockBinding;
use lianyin_share::structs::emit::ZoneSyncChangedMsg;
use lianyin_share::structs::player_state::{
    ExcludedDeviceInfo, ExclusionReason, OutputFeedback, PlaybackState, PreciseSyncFailure, ZoneAuthoritySummary,
    ZoneCapabilitySnapshot, ZoneSyncSnapshot, ZoneSyncState,
};
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use ractor::{ActorRef, call};

use super::{RestoreStepOutcome, Zone, ZoneState};
use crate::music_player::actors::device_manager::parse_remote_device_id;
use crate::music_player::actors::endpoint_clock_registry::EndpointClockRegistryMessage;
use crate::music_player::types::{
    CommittedZoneSyncSnapshot, DeviceEligibilityResult, DeviceId, DeviceLostReason, DeviceManagerMessage,
    LocalDeviceMessage, PreciseExecutionEvent, PreciseParticipantFailure, RuntimeBindingIdentity,
    ZoneOwnerCommitResult,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncRefreshPolicy {
    Runtime,
    OwnerTransition,
    ColdRestore,
}

pub(super) struct ZoneOwnerCommitReceipt {
    pub(super) committed_sync: CommittedZoneSyncSnapshot,
    pub(super) summary: ZoneAuthoritySummary,
    pub(super) publication: lianyin_share::structs::emit::ControlAuthorityChangedMsg,
    pub(super) authority_changed: bool,
    sync_changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ZoneOwnerPublicationError {
    #[error("Zone sync publication timed out after owner commit")]
    SyncTimedOut,
    #[error("control authority publication timed out after owner commit")]
    AuthorityTimedOut,
    #[cfg(test)]
    #[error("injected owner publication failure")]
    Injected,
}

impl Zone {
    /// Release the execution's membership, keeping the last observed binding
    /// for comparison when DeviceManager next recomputes eligibility.
    pub(super) fn retire_participant_projection(state: &mut ZoneState, device_id: &str) {
        state.participants.retain(|id| id != device_id);
        state.participant_epochs.remove(device_id);
    }

    fn exclusion_reason_without_runtime_binding(result: &DeviceEligibilityResult) -> ExclusionReason {
        result.exclusion_reason.unwrap_or(ExclusionReason::Unavailable)
    }

    fn execution_active(state: &ZoneState) -> bool {
        let hub = &state.zone_audio_hub;
        // Normal Pausing still presents the retiring execution as active.
        // A failed operation's retained cleanup is not effective playback.
        hub.committed_execution().is_some()
            || hub
                .teardown_transaction()
                .is_some_and(|transaction| transaction.pending_operation.is_some())
    }

    fn exclusion_reason_from_device_lost_reason(reason: &DeviceLostReason) -> ExclusionReason {
        match reason {
            DeviceLostReason::PermissionRevoked => ExclusionReason::PermissionRevoked,
            DeviceLostReason::Preempted => ExclusionReason::OccupiedOther,
            DeviceLostReason::Disabled => ExclusionReason::Disabled,
            DeviceLostReason::RuntimeRouteChanged => ExclusionReason::RuntimeRouteChanged,
            DeviceLostReason::RemoteSessionInvalid => ExclusionReason::LeaseExpired,
            DeviceLostReason::RemoteDefaultOutputUnavailable => ExclusionReason::RemoteDefaultOutputUnavailable,
            DeviceLostReason::LocalRemoved
            | DeviceLostReason::LocalRemovedProven { .. }
            | DeviceLostReason::LocalRuntimeError(_)
            | DeviceLostReason::HeadphonesDisconnected { .. }
            | DeviceLostReason::RemoteOffline
            | DeviceLostReason::RemoteDeviceGone
            | DeviceLostReason::RemoteRuntimeUnavailable
            | DeviceLostReason::DefaultSwitched
            | DeviceLostReason::DefaultSwitchedProven { .. } => ExclusionReason::Unavailable,
        }
    }

    #[cfg(test)]
    fn sorted_device_ids(ids: impl Iterator<Item = DeviceId>) -> Vec<DeviceId> {
        let mut ids: Vec<_> = ids.collect();
        ids.sort();
        ids
    }

    pub(super) fn merge_excluded_devices(state: &ZoneState, participants: &[DeviceId]) -> Vec<ExcludedDeviceInfo> {
        let mut excluded = state.excluded_devices.clone();
        excluded
            .retain(|device| state.device_ids.contains(&device.device_id) && !participants.contains(&device.device_id));

        for device_id in state
            .device_ids
            .iter()
            .filter(|device_id| !participants.contains(*device_id))
        {
            if excluded.iter().all(|device| &device.device_id != device_id) {
                excluded.push(ExcludedDeviceInfo::new(device_id.clone(), ExclusionReason::Unavailable));
            }
        }

        excluded.sort_by(|left, right| left.device_id.cmp(&right.device_id));
        excluded
    }

    // Compare exactly what persistence accepts, excluding only the allocated version.
    fn sync_snapshot_content(mut snapshot: CommittedZoneSyncSnapshot) -> CommittedZoneSyncSnapshot {
        snapshot.snapshot.snapshot_version = 0;
        snapshot
    }

    /// Read the committed owner's identity, never the refreshed eligibility roster.
    /// Both notification paths deliver these facts to the original failure consumer.
    pub(super) fn precise_removed_participant_failures(
        state: &ZoneState,
        removed: &[(DeviceId, DeviceLostReason)],
    ) -> Vec<PreciseExecutionEvent> {
        let Some(execution) = state.zone_audio_hub.committed_execution() else {
            return Vec::new();
        };
        removed
            .iter()
            .filter_map(|(device_id, _)| {
                if !execution.participants.contains(device_id) {
                    return None;
                }
                let fact = state.zone_audio_hub.participant_liveness(device_id)?;
                Some(PreciseExecutionEvent::ParticipantFailed {
                    execution_id: execution.execution_id,
                    authority_revision: execution.authority_revision,
                    device_id: device_id.clone(),
                    participant_epoch: fact.scope.participant_epoch,
                    failure: PreciseParticipantFailure::RouteInvalidated,
                })
            })
            .collect()
    }

    pub(super) fn participant_binding_fingerprint(
        device_id: &str,
        runtime_binding_identity: Option<&RuntimeBindingIdentity>,
        active_device: Option<&ActorRef<LocalDeviceMessage>>,
    ) -> u64 {
        let mut hasher = DefaultHasher::new();
        device_id.hash(&mut hasher);
        runtime_binding_identity.hash(&mut hasher);
        active_device
            .map(|device| device.get_id().to_string())
            .hash(&mut hasher);
        hasher.finish()
    }

    #[cfg(test)]
    pub(super) fn participant_binding_fingerprint_from_execution(
        device_id: &str,
        execution_binding_identity: Option<&crate::music_player::types::ExecutionBindingIdentity>,
        active_device: Option<&ActorRef<LocalDeviceMessage>>,
    ) -> u64 {
        let runtime_binding_identity = execution_binding_identity
            .map(crate::music_player::types::ExecutionBindingIdentity::to_runtime_binding_identity);
        Self::participant_binding_fingerprint(device_id, runtime_binding_identity.as_ref(), active_device)
    }

    #[cfg(test)]
    pub(super) fn fallback_runtime_binding_identity(device_id: &str) -> RuntimeBindingIdentity {
        // 保持 Phase 1 legacy 行为: fallback 不携带 occupancy_device_id,
        // 避免在 orchestration restore/handoff 路径上无意改变 renderer_session_id 的 hash 输入。
        RuntimeBindingIdentity {
            device_id: device_id.to_string(),
            ..Default::default()
        }
    }

    /// 按 endpoint_id 聚合远端 participant 列表，生成 EndpointClockBinding 列表。
    ///
    /// 输入必须来自 Zone 当前 participant 真相（`state.participants`），
    /// 禁止从 authority/UI 缓存反推。
    pub(super) fn endpoint_clock_bindings_for_participants(participants: &[DeviceId]) -> Vec<EndpointClockBinding> {
        let mut map: HashMap<EndpointId, Vec<DeviceId>> = HashMap::new();
        for device_id in participants {
            let Some((endpoint_id_str, _)) = parse_remote_device_id(device_id) else {
                continue;
            };
            let Ok(endpoint_id) = endpoint_id_str.parse::<EndpointId>() else {
                tracing::warn!(
                    device_id,
                    "无法从 remote device_id 解析 endpoint_id，跳过 clock binding 同步"
                );
                continue;
            };
            map.entry(endpoint_id).or_default().push(device_id.clone());
        }
        map.into_iter()
            .map(|(endpoint_id, member_device_ids)| EndpointClockBinding {
                endpoint_id,
                member_device_ids,
            })
            .collect()
    }

    /// 对 registry 做最小差量同步：为新加入/存在的远端 endpoint 发 UpsertBinding，
    /// 为已移除的远端 device 发 RemoveMember。
    ///
    /// - 绑定来源只能是 `participants`（Zone 当前 participant 真相），不可从其他缓存反推。
    /// - 该函数是同步的（`registry.cast()` 不需要 await）。
    pub(super) fn sync_endpoint_clock_registry_from_participants(
        participants: &[DeviceId],
        previous_participants: &[DeviceId],
        registry: &ActorRef<EndpointClockRegistryMessage>,
    ) {
        // Step 1: 为已移除的远端 device 发 RemoveMember
        for prev_device_id in previous_participants {
            if participants.contains(prev_device_id) {
                continue;
            }
            let Some((endpoint_id_str, _)) = parse_remote_device_id(prev_device_id) else {
                continue;
            };
            let Ok(endpoint_id) = endpoint_id_str.parse::<EndpointId>() else {
                continue;
            };
            let _ = registry.cast(EndpointClockRegistryMessage::RemoveMember {
                endpoint_id,
                device_id: prev_device_id.clone(),
                reply: None,
            });
        }

        // Step 2: 为当前 endpoint 发 UpsertBinding（包含完整 member 列表）
        for binding in Self::endpoint_clock_bindings_for_participants(participants) {
            let _ = registry.cast(EndpointClockRegistryMessage::UpsertBinding { binding });
        }
    }

    pub(super) fn rebuild_zone_audio_timeline(
        state: &mut ZoneState,
        transport_metadata: TransportProfileMetadata,
        started_at_monotonic_ms: u64,
    ) {
        state
            .zone_audio_hub
            .rebuild_timeline(transport_metadata.clone(), started_at_monotonic_ms);
    }

    pub(super) fn monotonic_ms() -> u64 {
        (crate::music_player::sync::monotonic_clock::monotonic_usec() / 1000) as u64
    }

    fn persist_committed_sync_snapshot(state: &ZoneState) {
        if state.suppress_committed_sync_persistence || super::startup_persistence_aborted(state) {
            return;
        }
        let snapshot = Self::build_committed_sync_snapshot(state);
        if let Err(error) = crate::db::AppDb::get().save_committed_zone_sync_snapshot(&snapshot) {
            tracing::warn!(zone_id = %state.zone_id, error = %error, "持久化 Zone 同步快照失败");
        }
    }

    pub(super) fn restore_committed_sync_snapshot(state: &mut ZoneState, committed: CommittedZoneSyncSnapshot) {
        let baseline = Self::sync_snapshot_content(committed.clone());
        let snapshot = committed.snapshot;
        if snapshot.zone_id != state.zone_id {
            tracing::warn!(state_zone_id = %state.zone_id, snapshot_zone_id = %snapshot.zone_id, "忽略 Zone 同步快照：zone_id 不匹配");
            return;
        }

        state.zone_audio_hub.set_sync_failure(snapshot.sync_failure);
        state.sync_state = snapshot.sync_state;
        state.participants = snapshot
            .participants
            .into_iter()
            .filter(|device_id| state.device_ids.contains(device_id))
            .collect();
        state.excluded_devices = snapshot
            .excluded_devices
            .into_iter()
            .filter(|device| state.device_ids.contains(&device.device_id))
            // An old route notification or admission is not a fact in this process.
            .map(|device| ExcludedDeviceInfo::new(device.device_id, device.reason))
            .collect();
        state.snapshot_version = state.snapshot_version.max(snapshot.snapshot_version);
        state.participant_epochs = committed
            .participant_epochs
            .into_iter()
            .filter(|(device_id, _)| state.device_ids.contains(device_id))
            .collect();
        state.participant_binding_fingerprints.clear();
        // Keep the persisted content as the comparison baseline: membership filtering
        // or unavailable runtime facts must receive a new version on the next commit.
        state.last_versioned_sync_snapshot = Some(baseline);
        // Task 2: restore 路径下同步 endpoint clock binding（previous 视为空，只做 UpsertBinding）
        if let Some(registry) = &state.endpoint_clock_registry {
            Self::sync_endpoint_clock_registry_from_participants(&state.participants, &[], registry);
        }
    }

    #[cfg(test)]
    pub(super) fn commit_sync_snapshot(
        state: &mut ZoneState,
        previous_participants: &[DeviceId],
        previous_binding_fingerprints: &HashMap<DeviceId, u64>,
    ) -> bool {
        Self::commit_sync_snapshot_with_persistence(state, previous_participants, previous_binding_fingerprints, true)
    }

    fn commit_sync_snapshot_with_persistence(
        state: &mut ZoneState,
        previous_participants: &[DeviceId],
        previous_binding_fingerprints: &HashMap<DeviceId, u64>,
        persist: bool,
    ) -> bool {
        state.participants.sort();
        state.participants.dedup();
        state
            .excluded_devices
            .sort_by(|left, right| left.device_id.cmp(&right.device_id));
        state
            .excluded_devices
            .dedup_by(|left, right| left.device_id == right.device_id && left.reason == right.reason);

        for device_id in &state.participants {
            let binding_changed =
                previous_binding_fingerprints.get(device_id) != state.participant_binding_fingerprints.get(device_id);
            if !state.participant_epochs.contains_key(device_id) {
                state.participant_epochs.insert(device_id.clone(), 1);
                tracing::info!(
                    zone = %state.name,
                    device_id,
                    epoch = 1,
                    "participant_epoch: 新参与者初始化"
                );
            } else if !previous_participants.contains(device_id) {
                let next_epoch = state.participant_epochs.get(device_id).copied().unwrap_or(0) + 1;
                state.participant_epochs.insert(device_id.clone(), next_epoch);
                tracing::info!(
                    zone = %state.name,
                    device_id,
                    epoch = next_epoch,
                    "participant_epoch: 重新加入参与者 bump"
                );
            } else if binding_changed {
                let next_epoch = state.participant_epochs.get(device_id).copied().unwrap_or(0) + 1;
                state.participant_epochs.insert(device_id.clone(), next_epoch);
                tracing::info!(
                    zone = %state.name,
                    device_id,
                    epoch = next_epoch,
                    prev_fingerprint = ?previous_binding_fingerprints.get(device_id),
                    new_fingerprint = ?state.participant_binding_fingerprints.get(device_id),
                    "participant_epoch: binding 变化 bump"
                );
            }
        }
        state
            .participant_epochs
            .retain(|device_id, _| state.participants.contains(device_id));
        state
            .participant_binding_fingerprints
            .retain(|device_id, _| state.participants.contains(device_id));

        // Eligibility publication does not create or retire an execution.

        let committed_changed = Self::commit_owner_snapshot_version(state);
        // Task 2: 用 participant 真相驱动 endpoint clock binding 生命周期
        if let Some(registry) = &state.endpoint_clock_registry {
            Self::sync_endpoint_clock_registry_from_participants(&state.participants, previous_participants, registry);
        }
        if persist {
            Self::persist_committed_sync_snapshot(state);
        }
        committed_changed
    }

    fn commit_owner_snapshot_version(state: &mut ZoneState) -> bool {
        let content = Self::sync_snapshot_content(Self::build_committed_sync_snapshot(state));
        if state.last_versioned_sync_snapshot.as_ref() == Some(&content) {
            return false;
        }
        state.snapshot_version = state.snapshot_version.saturating_add(1);
        state.last_versioned_sync_snapshot = Some(content);
        true
    }

    pub(super) async fn commit_and_publish_zone_sync_snapshot(
        state: &mut ZoneState,
    ) -> anyhow::Result<(
        CommittedZoneSyncSnapshot,
        ZoneAuthoritySummary,
        lianyin_share::structs::emit::ControlAuthorityChangedMsg,
        bool,
    )> {
        if super::startup_persistence_aborted(state) {
            anyhow::bail!("startup owner commit aborted")
        }
        let startup_abort_fence = state.startup_abort_fence.clone();
        let _owner_commit_permit = startup_abort_fence.acquire_owner_commit_permit().await?;
        Self::commit_and_publish_zone_sync_snapshot_admitted(state).await
    }

    pub(super) async fn commit_and_publish_zone_sync_snapshot_admitted(
        state: &mut ZoneState,
    ) -> anyhow::Result<(
        CommittedZoneSyncSnapshot,
        ZoneAuthoritySummary,
        lianyin_share::structs::emit::ControlAuthorityChangedMsg,
        bool,
    )> {
        let receipt = Self::commit_zone_owner_projection_admitted(state)?;
        Self::publish_zone_owner_commit(state, &receipt)
            .await
            .map_err(anyhow::Error::new)?;
        Ok((
            receipt.committed_sync,
            receipt.summary,
            receipt.publication,
            receipt.authority_changed,
        ))
    }

    pub(super) async fn commit_zone_owner_projection(state: &mut ZoneState) -> anyhow::Result<ZoneOwnerCommitReceipt> {
        if super::startup_persistence_aborted(state) {
            anyhow::bail!("startup owner commit aborted")
        }
        let startup_abort_fence = state.startup_abort_fence.clone();
        let _owner_commit_permit = startup_abort_fence.acquire_owner_commit_permit().await?;
        Self::commit_zone_owner_projection_admitted(state)
    }

    pub(super) fn commit_zone_owner_projection_admitted(
        state: &mut ZoneState,
    ) -> anyhow::Result<ZoneOwnerCommitReceipt> {
        Self::commit_owner_snapshot_version(state);
        let committed_sync = Self::build_committed_sync_snapshot(state);
        let accepts_pending_intent = state.source_preparation.replacement.is_some()
            || (Self::has_uncommitted_selection(state)
                && !committed_sync.snapshot.capability.eligible_device_ids.is_empty());
        let summary = crate::music_player::control_authority::project_zone_authority_with_pending_intent(
            committed_sync.snapshot.clone(),
            Some(state.playback_state),
            accepts_pending_intent,
        );
        match crate::db::AppDb::get().commit_zone_owner_snapshot(&committed_sync, summary.clone())? {
            ZoneOwnerCommitResult::Committed(result) => {
                let publication = result.authority.publication.clone();
                Ok(ZoneOwnerCommitReceipt {
                    committed_sync,
                    summary,
                    publication,
                    authority_changed: result.authority.changed,
                    sync_changed: result.sync_changed,
                })
            }
            ZoneOwnerCommitResult::ZoneMissing => {
                anyhow::bail!("zone owner startup commit target is missing")
            }
        }
    }

    pub(super) async fn publish_zone_owner_commit(
        state: &ZoneState,
        receipt: &ZoneOwnerCommitReceipt,
    ) -> Result<(), ZoneOwnerPublicationError> {
        Self::publish_zone_owner_commit_with_policy(state, receipt, false).await
    }

    pub(super) async fn publish_output_route_ready_owner_commit(
        state: &ZoneState,
        receipt: &ZoneOwnerCommitReceipt,
    ) -> Result<(), ZoneOwnerPublicationError> {
        Self::publish_zone_owner_commit_with_policy(state, receipt, true).await
    }

    async fn publish_zone_owner_commit_with_policy(
        state: &ZoneState,
        receipt: &ZoneOwnerCommitReceipt,
        force: bool,
    ) -> Result<(), ZoneOwnerPublicationError> {
        #[cfg(test)]
        if super::fail_owner_publication_for_test() {
            return Err(ZoneOwnerPublicationError::Injected);
        }
        Self::publish_shared_state(state);
        if let Some(emit_sender) = &state.emit_sender {
            if force || receipt.sync_changed {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    emit_sender.zone_sync_changed(ZoneSyncChangedMsg {
                        snapshot: receipt.committed_sync.snapshot.clone(),
                    }),
                )
                .await
                .map_err(|_| ZoneOwnerPublicationError::SyncTimedOut)?;
            }
            if force || receipt.authority_changed {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    emit_sender.control_authority_changed(receipt.publication.clone()),
                )
                .await
                .map_err(|_| ZoneOwnerPublicationError::AuthorityTimedOut)?;
            }
        }
        Ok(())
    }

    pub(super) async fn emit_zone_sync_snapshot(state: &mut ZoneState) {
        if let Err(error) = Self::commit_and_publish_zone_sync_snapshot(state).await {
            tracing::warn!(zone_id = %state.zone_id, error = %error, "持久化 authority summary 失败");
        }
    }

    pub(super) async fn emit_device_topology_snapshot(state: &mut ZoneState) {
        Self::publish_output_snapshot(state, false).await;
    }

    /// A playback transition can accompany either the roster change or its
    /// later release proof. Publish once against the resulting committed view.
    pub(super) async fn emit_output_transition(state: &mut ZoneState) {
        Self::record_player_control(state);
        Self::publish_output_snapshot(state, true).await;
    }

    async fn publish_output_snapshot(state: &mut ZoneState, include_playback: bool) {
        let result = async {
            let (committed_sync, summary, authority, authority_changed) =
                Self::commit_and_publish_zone_sync_snapshot(state).await?;
            let snapshot = &committed_sync.snapshot;
            let excluded_count = |reason| {
                snapshot
                    .excluded_devices
                    .iter()
                    .filter(|excluded| excluded.reason == reason)
                    .count()
            };
            tracing::info!(
                event = "zone_topology_authority_projected",
                playback_state = ?state.playback_state,
                transport_preference = ?snapshot.transport_preference,
                execution_active = snapshot.execution_active,
                sync_state = ?snapshot.sync_state,
                snapshot_version = snapshot.snapshot_version,
                configured_device_count = state.device_ids.len(),
                active_device_count = state.active_devices.len(),
                eligible_device_count = snapshot.capability.eligible_device_ids.len(),
                participant_count = snapshot.participants.len(),
                excluded_device_count = snapshot.excluded_devices.len(),
                occupied_other_count = excluded_count(ExclusionReason::OccupiedOther),
                capability_mismatch_count = excluded_count(ExclusionReason::CapabilityMismatch),
                permission_revoked_count = excluded_count(ExclusionReason::PermissionRevoked),
                lease_expired_count = excluded_count(ExclusionReason::LeaseExpired),
                disabled_count = excluded_count(ExclusionReason::Disabled),
                runtime_route_changed_count = excluded_count(ExclusionReason::RuntimeRouteChanged),
                unavailable_count = excluded_count(ExclusionReason::Unavailable),
                summary_is_available = summary.is_available,
                summary_can_accept_controls = summary.can_accept_controls,
                authority_changed,
                "projected topology authority from the committed Zone owner snapshot"
            );
            if !include_playback && !authority_changed {
                return Ok::<(), anyhow::Error>(());
            }
            let Some(zone_id) = authority.snapshot.active_local_zone_id() else {
                return Ok(());
            };
            if zone_id != &state.zone_id {
                return Ok(());
            }
            let Some(emit_sender) = state.emit_sender.clone() else {
                return Ok(());
            };

            let mut player_state = Self::build_player_state_snapshot_for_revision(
                state,
                None,
                authority.snapshot.control_authority_revision,
            );
            player_state.control_authority_publication_revision = Some(authority.publication_revision);
            player_state.zone_sync_snapshot_version = Some(committed_sync.snapshot.snapshot_version);
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                emit_sender.player_state_changed(player_state),
            )
            .await
            .map_err(|_| anyhow::anyhow!("topology player publication timed out"))?;
            Ok(())
        }
        .await;

        if let Err(error) = result {
            tracing::warn!(
                zone_id = %state.zone_id,
                error = %error,
                "topology authority/player publication failed"
            );
        }
    }

    pub(super) fn update_excluded_devices_from_runtime(
        state: &mut ZoneState,
        removed: &[(DeviceId, DeviceLostReason)],
        added: &[DeviceId],
        _current_default_route_holder_zone_id: Option<&str>,
    ) {
        let added_device_ids: std::collections::HashSet<_> = added.iter().cloned().collect();

        state
            .excluded_devices
            .retain(|device| !added_device_ids.contains(&device.device_id));

        for (device_id, reason) in removed {
            if !state.device_ids.contains(device_id) {
                continue;
            }
            if let DeviceLostReason::HeadphonesDisconnected { version } = reason {
                state
                    .output_routes
                    .headphones_disconnected
                    .insert(device_id.clone(), *version);
            }
            if added_device_ids.contains(device_id) {
                continue;
            }
            let exclusion = ExcludedDeviceInfo::new(
                device_id.clone(),
                Self::exclusion_reason_from_device_lost_reason(reason),
            );
            if let Some(existing) = state
                .excluded_devices
                .iter_mut()
                .find(|device| device.device_id == *device_id)
            {
                *existing = exclusion;
            } else {
                state.excluded_devices.push(exclusion);
            }
        }
        state
            .excluded_devices
            .sort_by(|left, right| left.device_id.cmp(&right.device_id));
    }

    #[cfg(test)]
    pub(super) fn refresh_sync_snapshot(state: &mut ZoneState) -> bool {
        let previous_participants = state.participants.clone();
        let previous_binding_fingerprints = state.participant_binding_fingerprints.clone();
        state.participants = Self::sorted_device_ids(
            state
                .active_devices
                .keys()
                .filter(|device_id| state.device_ids.contains(*device_id))
                .cloned(),
        );
        state.participant_binding_fingerprints = state
            .participants
            .iter()
            .map(|device_id| {
                let fallback_identity = Self::fallback_runtime_binding_identity(device_id);
                let fingerprint = Self::participant_binding_fingerprint(
                    device_id,
                    Some(&fallback_identity),
                    state.active_devices.get(device_id),
                );
                (device_id.clone(), fingerprint)
            })
            .collect();
        state.participant_runtime_binding_identities = state
            .participants
            .iter()
            .map(|device_id| {
                let fallback_identity = Self::fallback_runtime_binding_identity(device_id);
                (device_id.clone(), fallback_identity)
            })
            .collect();
        state.excluded_devices = Self::merge_excluded_devices(state, &state.participants);
        // Preserve Locked state across participant roster changes: adding or
        // removing participants should not downgrade an established sync.
        if state.sync_state != ZoneSyncState::Locked {
            state.sync_state = {
                if state.participants.is_empty() {
                    ZoneSyncState::Frozen
                } else {
                    ZoneSyncState::Degraded
                }
            };
        }
        Self::commit_sync_snapshot(state, &previous_participants, &previous_binding_fingerprints)
    }

    pub(super) async fn refresh_sync_snapshot_from_device_manager(state: &mut ZoneState) -> bool {
        matches!(
            Self::try_refresh_sync_snapshot_from_device_manager(state).await,
            RestoreStepOutcome::SucceededChanged
        )
    }

    pub(super) async fn try_refresh_sync_snapshot_from_device_manager(state: &mut ZoneState) -> RestoreStepOutcome {
        Self::try_refresh_sync_snapshot_from_device_manager_with_policy(state, SyncRefreshPolicy::Runtime)
            .await
            .0
    }

    pub(super) async fn try_refresh_sync_snapshot_from_device_manager_for_restore(
        state: &mut ZoneState,
    ) -> RestoreStepOutcome {
        Self::try_refresh_sync_snapshot_from_device_manager_with_policy(state, SyncRefreshPolicy::ColdRestore)
            .await
            .0
    }

    pub(super) async fn try_refresh_sync_snapshot_from_device_manager_for_owner_transition(
        state: &mut ZoneState,
    ) -> (RestoreStepOutcome, Vec<DeviceId>) {
        Self::try_refresh_sync_snapshot_from_device_manager_with_policy(state, SyncRefreshPolicy::OwnerTransition).await
    }

    async fn try_refresh_sync_snapshot_from_device_manager_with_policy(
        state: &mut ZoneState,
        policy: SyncRefreshPolicy,
    ) -> (RestoreStepOutcome, Vec<DeviceId>) {
        let Some(device_manager) = state.device_manager.clone() else {
            tracing::warn!(zone = %state.name, "DeviceManager eligibility unavailable; precise eligibility fails closed");
            return (RestoreStepOutcome::Failed, Vec::new());
        };

        let eligibility = match call!(device_manager, |reply| DeviceManagerMessage::GetDeviceEligibility {
            zone_id: state.zone_id.clone(),
            device_ids: state.device_ids.clone(),

            reply,
        }) {
            Ok(results) => results,
            Err(error) => {
                tracing::warn!(zone = %state.name, error = %error, "读取 DeviceManager eligibility 失败，按 fail-closed 处理");
                return (RestoreStepOutcome::Failed, Vec::new());
            }
        };

        Self::apply_sync_eligibility_with_policy(state, eligibility, policy)
    }

    pub(super) fn apply_owner_transition_sync_eligibility(
        state: &mut ZoneState,
        eligibility: Vec<crate::music_player::types::DeviceEligibilityResult>,
    ) -> (RestoreStepOutcome, Vec<DeviceId>) {
        Self::apply_sync_eligibility_with_policy(state, eligibility, SyncRefreshPolicy::OwnerTransition)
    }

    pub(super) fn apply_supply_sync_eligibility(
        state: &mut ZoneState,
        mut eligibility: Vec<crate::music_player::types::DeviceEligibilityResult>,
    ) {
        // Device eligibility describes the session, not ownership of the old
        // execution. Use the same exclusion and release wake as explicit Play.
        let blocked = Self::precise_cleanup_conflicts(state, &state.device_ids);
        for output in &mut eligibility {
            output.eligible &= !blocked.contains(&output.device_id);
        }
        state.precise_cleanup_reassessment.extend(blocked);
        Self::apply_sync_eligibility_with_policy(state, eligibility, SyncRefreshPolicy::Runtime);
    }

    pub(super) fn has_retryable_output_failure(state: &ZoneState) -> bool {
        state.playback_state == PlaybackState::Error
            && matches!(
                state.zone_audio_hub.sync_failure(),
                Some(PreciseSyncFailure::NoReadyParticipants | PreciseSyncFailure::AllParticipantsFailed)
            )
    }

    fn apply_sync_eligibility_with_policy(
        state: &mut ZoneState,
        eligibility: Vec<crate::music_player::types::DeviceEligibilityResult>,
        policy: SyncRefreshPolicy,
    ) -> (RestoreStepOutcome, Vec<DeviceId>) {
        let previous_participants = state.participants.clone();
        let previous_binding_fingerprints = state.participant_binding_fingerprints.clone();
        let previous_excluded_devices = state.excluded_devices.clone();

        let mut participants = Vec::new();
        let mut participant_binding_fingerprints = HashMap::new();
        let mut participant_runtime_binding_identities = HashMap::new();
        let mut excluded_devices = Vec::new();

        let mut eligible_device_ids = eligibility
            .iter()
            .filter_map(|result| result.eligible.then_some(result.device_id.clone()))
            .collect::<Vec<_>>();
        eligible_device_ids.sort();
        eligible_device_ids.dedup();
        let eligibility_by_device: HashMap<_, _> = eligibility
            .into_iter()
            .map(|result| (result.device_id.clone(), result))
            .collect();
        state.output_routes.headphones_disconnected.clear();
        for device_id in state.device_ids.clone() {
            let Some(result) = eligibility_by_device.get(&device_id) else {
                excluded_devices.push(ExcludedDeviceInfo::new(device_id, ExclusionReason::Unavailable));
                continue;
            };
            if let Some(version) = result.restricted_route_version {
                state
                    .output_routes
                    .headphones_disconnected
                    .insert(device_id.clone(), Some(version));
            }
            let Some(runtime_binding_identity) = result.runtime_binding_identity.clone() else {
                excluded_devices.push(ExcludedDeviceInfo::new(
                    device_id,
                    Self::exclusion_reason_without_runtime_binding(result),
                ));
                continue;
            };
            let previous_exclusion = previous_excluded_devices
                .iter()
                .find(|device| device.device_id == device_id)
                .cloned();

            if policy == SyncRefreshPolicy::ColdRestore
                && result.eligible
                && !state.active_devices.contains_key(&device_id)
            {
                excluded_devices.push(ExcludedDeviceInfo::new(device_id, ExclusionReason::Unavailable));
                continue;
            }

            if result.eligible
                && !state.active_devices.contains_key(&device_id)
                && let Some(previous_exclusion) = previous_exclusion.clone()
            {
                excluded_devices.push(previous_exclusion);
                continue;
            }

            if result.eligible && state.active_devices.contains_key(&device_id) {
                let fingerprint = Self::participant_binding_fingerprint(
                    &device_id,
                    Some(&runtime_binding_identity),
                    state.active_devices.get(&device_id),
                );
                participant_binding_fingerprints.insert(device_id.clone(), fingerprint);
                participant_runtime_binding_identities.insert(device_id.clone(), runtime_binding_identity);
                participants.push(device_id);
                continue;
            }

            if result.eligible {
                if previous_participants.contains(&device_id) {
                    let fingerprint =
                        Self::participant_binding_fingerprint(&device_id, Some(&runtime_binding_identity), None);
                    participant_binding_fingerprints.insert(device_id.clone(), fingerprint);
                    participant_runtime_binding_identities.insert(device_id.clone(), runtime_binding_identity);
                    participants.push(device_id);
                    continue;
                }

                if let Some(previous_exclusion) = previous_exclusion {
                    excluded_devices.push(previous_exclusion);
                }
                continue;
            }

            let reason = result.exclusion_reason.unwrap_or(ExclusionReason::Unavailable);
            excluded_devices.push(ExcludedDeviceInfo::new(device_id, reason));
        }

        state.participants = participants;
        state.participant_binding_fingerprints = participant_binding_fingerprints;
        state.participant_runtime_binding_identities = participant_runtime_binding_identities;
        state.excluded_devices = excluded_devices;
        // Runtime refresh preserves an established lock while actors churn. Cold restore has no
        // live execution proof yet, so it must recompute from actors activated in this boot.
        if policy == SyncRefreshPolicy::ColdRestore || state.sync_state != ZoneSyncState::Locked {
            state.sync_state = {
                if state.participants.is_empty() {
                    ZoneSyncState::Frozen
                } else if state.excluded_devices.is_empty() {
                    ZoneSyncState::Locked
                } else {
                    ZoneSyncState::Degraded
                }
            };
        }

        // An eligible output can restore explicit Play even after automatic
        // recovery expired. The failed execution stays retired at its cursor.
        if Self::has_retryable_output_failure(state)
            && !state.participants.is_empty()
            && state.zone_audio_hub.committed_execution().is_none()
            && state
                .zone_audio_hub
                .teardown_transaction()
                .is_none_or(|transaction| transaction.pending_operation.is_none())
            && !state.zone_audio_hub.has_pending_continuation()
            && state.precise_playback_admission.is_none()
            && !Self::partition_precise_targets(state, &state.participants).0.is_empty()
            && state.ready_precise_operation.is_none()
            && state.source_preparation.replacement.is_none()
        {
            state.zone_audio_hub.set_sync_failure(None);
            state.playback_state = PlaybackState::Paused;
            state.pause_reason = None;
            state.sync_state = ZoneSyncState::Disabled;
        }

        // Eligibility describes possible participants, not a recovered execution.
        // Preserve failure until an explicit operation establishes playback.
        if state.playback_state == PlaybackState::Error {
            state.sync_state = ZoneSyncState::Frozen;
        }

        let persist = policy == SyncRefreshPolicy::Runtime;
        let outcome = if Self::commit_sync_snapshot_with_persistence(
            state,
            &previous_participants,
            &previous_binding_fingerprints,
            persist,
        ) {
            RestoreStepOutcome::SucceededChanged
        } else {
            RestoreStepOutcome::SucceededUnchanged
        };
        if policy == SyncRefreshPolicy::ColdRestore && state.participants.is_empty() {
            (RestoreStepOutcome::Closed, eligible_device_ids)
        } else {
            (outcome, eligible_device_ids)
        }
    }

    // Runtime facts belong only to the current binding. Do not use the saved
    // transport preference, or copy output diagnostics into the control-plane DB.
    pub(super) fn audio_path(
        state: &ZoneState,
        participants: &[DeviceId],
    ) -> Option<Box<lianyin_share::structs::player_state::AudioPath>> {
        use crate::music_player::quality::QualityEvent;
        use lianyin_share::structs::player_state::{AudioPath, AudioPathOutput};

        let execution = state.zone_audio_hub.committed_execution()?;
        let mut path = None;
        for id in participants {
            let Some(output) = state.precise_outputs.get(id) else {
                continue;
            };
            let Some(QualityEvent::OutputBound {
                execution_id,
                source_id,
                actual_supply,
                transport,
                ..
            }) = output.observation.as_ref().map(|fact| fact.event())
            else {
                continue;
            };
            if *execution_id != execution.execution_id
                || Self::current_producer_id(state) != Some(*source_id)
                || output.execution.stream_id != execution.stream_id
                || output.execution.generation != execution.generation
            {
                continue;
            }
            let path = path.get_or_insert_with(|| {
                let track = state.track_for(*source_id);
                AudioPath {
                    execution_id: *execution_id,
                    source_id: *source_id,
                    source: track.and_then(|track| track.source_format.clone()),
                    source_endpoint_id: track.and_then(|_| state.file_provider()),
                    decoded_rate_hz: track.map(|track| track.sample_rate).filter(|rate| *rate > 0),
                    mixing: state.audio_inputs.mixing(),
                    supply: *actual_supply,
                    rate_hz: transport.sample_rate_hz,
                    channels: transport.channels,
                    outputs: Vec::with_capacity(participants.len()),
                }
            });
            path.outputs.push(AudioPathOutput {
                device_id: id.clone(),
                device_format: output.device_format.clone(),
            });
        }
        path.map(Box::new)
    }

    /// The same members drive both the public roster and last-output decisions.
    /// Eligibility is the fallback only until an execution owns the roster.
    pub(super) fn participating_outputs(state: &ZoneState) -> impl Iterator<Item = &DeviceId> {
        let committed = state.zone_audio_hub.committed_execution();
        committed
            .map_or(state.participants.as_slice(), |execution| {
                execution.participants.as_slice()
            })
            .iter()
            .filter(move |id| {
                (committed.is_none() || state.device_ids.contains(id))
                    && !state.zone_audio_hub.participant_is_fenced(id)
            })
    }

    pub(super) fn build_zone_sync_snapshot(state: &ZoneState) -> ZoneSyncSnapshot {
        let has_fenced_members = state
            .device_ids
            .iter()
            .any(|id| state.zone_audio_hub.participant_is_fenced(id));
        let committed = state.zone_audio_hub.committed_execution().is_some();
        let protected = &state.output_routes.headphones_disconnected;
        // An idle eligibility roster can include a protected output. Never
        // change admission or the committed execution based on a display fact.
        let participants: Vec<_> = Self::participating_outputs(state)
            .filter(|id| committed || !protected.contains_key(*id))
            .cloned()
            .collect();
        let mut excluded_devices = if committed || has_fenced_members || !protected.is_empty() {
            Self::merge_excluded_devices(state, &participants)
        } else {
            state.excluded_devices.clone()
        };
        for device in &mut excluded_devices {
            device.resume_version = protected.get(&device.device_id).copied().flatten();
            device.feedback = if protected.contains_key(&device.device_id)
                && matches!(
                    device.reason,
                    ExclusionReason::Unavailable | ExclusionReason::RuntimeRouteChanged
                ) {
                Some(OutputFeedback::HeadphonesDisconnected)
            } else {
                Self::member_admission_feedback(state, &device.device_id)
            };
        }
        let sync_state = if (has_fenced_members || (committed && !excluded_devices.is_empty()))
            && state.sync_state == ZoneSyncState::Locked
        {
            ZoneSyncState::Degraded
        } else {
            state.sync_state
        };
        let has_remote_participants = state.participants.iter().any(|id| id.starts_with("remote:"));
        let eligible_device_ids: Vec<_> = state
            .device_ids
            .iter()
            .filter(|device_id| {
                state
                    .excluded_devices
                    .iter()
                    .all(|excluded| &excluded.device_id != *device_id)
            })
            .cloned()
            .collect();
        let execution_active = Self::execution_active(state);
        ZoneSyncSnapshot {
            audio_path: None,
            zone_id: state.zone_id.clone(),
            snapshot_version: state.snapshot_version,
            transport_preference: state.transport_preference,
            source_preference: state.source_preference,
            execution_active,
            sync_failure: state.zone_audio_hub.sync_failure(),
            sync_state,
            participants,
            excluded_devices,
            capability: ZoneCapabilitySnapshot {
                eligible_device_ids: eligible_device_ids.clone(),
                supports_precise_sync: !eligible_device_ids.is_empty()
                    && eligible_device_ids.len() == state.device_ids.len(),
                has_remote_participants,
            },
            out_of_sync_devices: Vec::new(),
            max_deviation_ms: None,
        }
    }

    pub(super) fn build_committed_sync_snapshot(state: &ZoneState) -> CommittedZoneSyncSnapshot {
        CommittedZoneSyncSnapshot {
            snapshot: Self::build_zone_sync_snapshot(state),
            participant_epochs: state.participant_epochs.clone(),
        }
    }
}

#[cfg(test)]
mod tests {

    use super::Zone;
    use crate::music_player::types::DeviceEligibilityResult;
    use lianyin_share::structs::player_state::ExclusionReason;

    #[test]
    fn missing_runtime_binding_preserves_device_manager_exclusion_reason() {
        let result = DeviceEligibilityResult {
            device_id: "physical-output".to_string(),
            exclusion_reason: Some(ExclusionReason::CapabilityMismatch),
            ..Default::default()
        };

        assert_eq!(
            Zone::exclusion_reason_without_runtime_binding(&result),
            ExclusionReason::CapabilityMismatch,
        );
    }
}
