use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[cfg(test)]
pub(crate) use types::attach_execution_tuple_allowed;

use dashmap::DashMap;
use lianyin_share::EndpointId;
use lianyin_share::structs::clock::{Generation, StreamId};
use lianyin_share::structs::device_sync_status::ParticipantEpoch;
use lianyin_share::structs::invoke::PendingHwOccupyClaimInfo;
use lianyin_share::structs::permission::Permissions;
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use ractor::{ActorRef, call};
use uuid::Uuid;

use crate::db::{AppDb, DeviceRestoreStoreError, OwnerDeviceRestoreMutation};
use crate::music_player::EndpointClockRegistryMessage;
use crate::music_player::{
    MusicPlayerController,
    types::{
        AttachedPcmStreamRuntime, DeviceId, DeviceOccupancy, DeviceUser, LocalDeviceMessage, SessionId,
        SessionLifecycleReason, StreamExecutionTuple,
    },
};
use lianyin_share::structs::player_state::{
    CleanupGeneration, DEFAULT_DEVICE_ID, DeviceConfigPersist, DeviceRestoreState, LocalShareIntent,
};

// ===== types module =====

#[cfg(not(feature = "local-preview"))]
mod precise_results;
#[cfg(not(feature = "local-preview"))]
mod stream_attach;
mod types;

// Re-exports for crate-level access (used by other files in the crate).
#[cfg(not(feature = "local-preview"))]
pub(crate) use stream_attach::{BeginStreamAttach, StreamAttachResult};
pub(crate) use types::{RetiredStreamBindings, execution_tuple_matches};

// Re-exports for public API (used by tests and other crates).
#[cfg(all(test, not(feature = "local-preview")))]
pub use types::DeviceSessionInsertResult;
pub use types::{
    AcquirePendingClaimResult, CancelPendingClaimResult, DeviceAdmissionGate, DeviceAdmissionMutationError,
    DeviceAdmissionSnapshot, DeviceSession, DeviceSessionState, DeviceSessions, OutgoingDeviceClaimRequest,
    PCM_STREAM_REGISTRY, PendingDeviceClaim, RemoteSessionReference,
};
#[cfg(not(feature = "local-preview"))]
pub use types::{EnqueuePendingClaimResult, PendingClaimCollision, SessionBindingValidation};

use types::{OutgoingDeviceClaimRequests, PendingClaimState, PendingDeviceClaims};

// ===== session module =====

/// Backend 内部单次控制目标解析结果。
/// 把 occupancy_device_id / actor_device_id 从公开设备身份里剥离出来，
/// 不作为新协议字段，不扩散到 share/API/emit 层。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedControlTarget {
    pub(crate) occupancy_device_id: String,
    pub(crate) actor_device_id: String,
}

mod session;

pub(crate) use session::now_unix_ms;
#[cfg(not(feature = "local-preview"))]
pub(crate) use session::{MarkSessionReleasingResult, RuntimeCleanupSessionDropResult};

// ===== claims module =====

mod claims;

// ===== endpoint_clock module =====

mod endpoint_clock;

// ===== DeviceAccessCoordinator struct + core methods =====

enum LocalDeviceInstanceResolution {
    Present(String),
    Absent,
    Unavailable(String),
}

/// 远端设备访问协调器。
///
/// Phase 2 先收拢 session 生命周期与统一清理入口；后续 claim / 审批状态继续并入这里。
pub struct DeviceAccessCoordinator {
    pub device_sessions: DeviceSessions,
    #[cfg(not(feature = "local-preview"))]
    pending_stream_attaches: parking_lot::Mutex<HashMap<String, stream_attach::StreamAttachSlot>>,
    #[cfg(not(feature = "local-preview"))]
    retired_precise_results: precise_results::RetiredPreciseOutputResults,
    pending_claims: PendingDeviceClaims,
    outgoing_claim_requests: OutgoingDeviceClaimRequests,
    permission_epochs: Arc<tokio::sync::Mutex<HashMap<EndpointId, u64>>>,
    endpoint_clock_registry: RwLock<Option<ActorRef<EndpointClockRegistryMessage>>>,
    admission_gates: DashMap<String, DeviceAdmissionGate>,
    admission_mutation_locks: DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    #[cfg(test)]
    force_revoke_commit_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    owner_projection_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    owner_claim_persist_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    claim_authority_check_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    admission_recheck_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    admission_pre_insert_pause: RwLock<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    #[cfg(test)]
    exact_unregister_failures_remaining: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    claim_resolution_notification_attempts:
        Arc<tokio::sync::Mutex<Vec<(Uuid, lianyin_share::structs::request::ClaimRequestResolutionKind)>>>,
    #[cfg(test)]
    claim_resolution_notification_results: Arc<tokio::sync::Mutex<Vec<(Uuid, bool)>>>,
}

impl DeviceAccessCoordinator {
    pub fn new() -> Self {
        Self {
            device_sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            #[cfg(not(feature = "local-preview"))]
            pending_stream_attaches: parking_lot::Mutex::default(),
            #[cfg(not(feature = "local-preview"))]
            retired_precise_results: precise_results::RetiredPreciseOutputResults::default(),
            pending_claims: Arc::new(tokio::sync::Mutex::new(PendingClaimState::default())),
            outgoing_claim_requests: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            permission_epochs: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            endpoint_clock_registry: RwLock::new(None),
            admission_gates: DashMap::new(),
            admission_mutation_locks: DashMap::new(),
            #[cfg(test)]
            force_revoke_commit_pause: RwLock::new(None),
            #[cfg(test)]
            owner_projection_pause: RwLock::new(None),
            #[cfg(test)]
            owner_claim_persist_pause: RwLock::new(None),
            #[cfg(test)]
            claim_authority_check_pause: RwLock::new(None),
            #[cfg(test)]
            admission_recheck_pause: RwLock::new(None),
            #[cfg(test)]
            admission_pre_insert_pause: RwLock::new(None),
            #[cfg(test)]
            exact_unregister_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            claim_resolution_notification_attempts: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            #[cfg(test)]
            claim_resolution_notification_results: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_admission_before_final_recheck(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .admission_recheck_pause
            .write()
            .expect("admission recheck pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    pub(crate) fn fail_next_exact_unregister(&self) {
        self.exact_unregister_failures_remaining
            .store(1, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) async fn wait_at_admission_final_recheck_if_configured(&self) {
        let pause = self
            .admission_recheck_pause
            .read()
            .expect("admission recheck pause lock poisoned")
            .clone();
        if let Some((entered, release)) = pause {
            entered.notify_one();
            release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_admission_before_session_insert(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .admission_pre_insert_pause
            .write()
            .expect("admission pre-insert pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    pub(crate) async fn wait_at_admission_pre_insert_if_configured(&self) {
        let pause = self
            .admission_pre_insert_pause
            .read()
            .expect("admission pre-insert pause lock poisoned")
            .clone();
        if let Some((entered, release)) = pause {
            entered.notify_one();
            release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_force_revoke_after_commit(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .force_revoke_commit_pause
            .write()
            .expect("force revoke pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    pub(crate) fn clear_force_revoke_after_commit_pause(&self) {
        self.force_revoke_commit_pause
            .write()
            .expect("force revoke pause lock poisoned")
            .take();
    }

    #[cfg(test)]
    pub(crate) fn pause_owner_projection_after_commit(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .owner_projection_pause
            .write()
            .expect("owner projection pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    pub(crate) fn clear_owner_projection_after_commit_pause(&self) {
        self.owner_projection_pause
            .write()
            .expect("owner projection pause lock poisoned")
            .take();
    }

    #[cfg(test)]
    pub(crate) async fn wait_owner_projection_after_commit_if_configured(&self) {
        let pause = self
            .owner_projection_pause
            .read()
            .expect("owner projection pause lock poisoned")
            .clone();
        if let Some((entered, release)) = pause {
            entered.notify_one();
            release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_owner_claim_before_persist(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .owner_claim_persist_pause
            .write()
            .expect("owner claim persist pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    pub(crate) fn clear_owner_claim_before_persist_pause(&self) {
        self.owner_claim_persist_pause
            .write()
            .expect("owner claim persist pause lock poisoned")
            .take();
    }

    #[cfg(test)]
    async fn wait_owner_claim_before_persist_if_configured(&self) {
        let pause = self
            .owner_claim_persist_pause
            .read()
            .expect("owner claim persist pause lock poisoned")
            .clone();
        if let Some((entered, release)) = pause {
            entered.notify_one();
            release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn pause_claim_after_authority_check(
        &self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        *self
            .claim_authority_check_pause
            .write()
            .expect("claim authority pause lock poisoned") = Some((entered, release));
    }

    #[cfg(test)]
    async fn wait_claim_after_authority_check_if_configured(&self) {
        let pause = self
            .claim_authority_check_pause
            .read()
            .expect("claim authority pause lock poisoned")
            .clone();
        if let Some((entered, release)) = pause {
            entered.notify_one();
            release.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn record_claim_resolution_notification_attempt(
        &self,
        request_id: Uuid,
        resolution: lianyin_share::structs::request::ClaimRequestResolutionKind,
    ) {
        self.claim_resolution_notification_attempts
            .lock()
            .await
            .push((request_id, resolution));
    }

    #[cfg(test)]
    pub(crate) async fn claim_resolution_notification_attempts(
        &self,
    ) -> Vec<(Uuid, lianyin_share::structs::request::ClaimRequestResolutionKind)> {
        self.claim_resolution_notification_attempts.lock().await.clone()
    }

    #[cfg(test)]
    pub(crate) async fn record_claim_resolution_notification_result(&self, request_id: Uuid, succeeded: bool) {
        self.claim_resolution_notification_results
            .lock()
            .await
            .push((request_id, succeeded));
    }

    #[cfg(test)]
    pub(crate) async fn claim_resolution_notification_results(&self) -> Vec<(Uuid, bool)> {
        self.claim_resolution_notification_results.lock().await.clone()
    }

    fn admission_mutation_lock(&self, stable_device_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.admission_mutation_locks
            .entry(stable_device_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    #[cfg(test)]
    pub(crate) async fn hold_admission_mutation_lease_for_test(
        &self,
        stable_device_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.admission_mutation_lock(stable_device_id).lock_owned().await
    }

    pub fn admission_snapshot(&self, stable_device_id: &str) -> DeviceAdmissionSnapshot {
        DeviceAdmissionSnapshot {
            stable_device_id: stable_device_id.to_string(),
            gate: self
                .admission_gates
                .get(stable_device_id)
                .map(|gate| gate.clone())
                .unwrap_or(DeviceAdmissionGate::Open),
        }
    }

    pub(crate) fn revoking_admission_snapshots(&self) -> Vec<DeviceAdmissionSnapshot> {
        self.admission_gates
            .iter()
            .filter_map(|entry| {
                matches!(entry.value(), DeviceAdmissionGate::Revoking { .. }).then(|| DeviceAdmissionSnapshot {
                    stable_device_id: entry.key().clone(),
                    gate: entry.value().clone(),
                })
            })
            .collect()
    }

    pub fn restore_admission_guards(&self, bootstrap: &crate::db::OwnerRestoreBootstrap) {
        self.admission_gates.clear();
        for device_id in &bootstrap.fence_required_device_ids {
            self.admission_gates
                .insert(device_id.clone(), DeviceAdmissionGate::AutoFenceRequired);
        }
        for (device_id, cleanup_generation) in &bootstrap.revoking_devices {
            self.admission_gates.insert(
                device_id.clone(),
                DeviceAdmissionGate::Revoking {
                    cleanup_generation: *cleanup_generation,
                    attempt: 0,
                    quarantine_fence_required: bootstrap.quarantined_device_ids.contains(device_id),
                },
            );
        }
        for device_id in &bootstrap.quarantined_device_ids {
            if !matches!(
                self.admission_snapshot(device_id).gate,
                DeviceAdmissionGate::Revoking { .. }
            ) {
                self.admission_gates
                    .insert(device_id.clone(), DeviceAdmissionGate::AutoFenceRequired);
            }
        }
    }

    fn map_restore_store_error(error: DeviceRestoreStoreError) -> DeviceAdmissionMutationError {
        match error {
            DeviceRestoreStoreError::RevisionConflict { current, .. } => DeviceAdmissionMutationError::Conflict {
                current_share_revision: current,
            },
            other => DeviceAdmissionMutationError::Retryable {
                message: other.to_string(),
            },
        }
    }

    fn gate_is_open(&self, stable_device_id: &str) -> Result<(), DeviceAdmissionMutationError> {
        let snapshot = self.admission_snapshot(stable_device_id);
        if snapshot.gate == DeviceAdmissionGate::Open {
            Ok(())
        } else {
            Err(DeviceAdmissionMutationError::Blocked(snapshot))
        }
    }

    fn persisted_admission_is_open(config: &DeviceConfigPersist) -> bool {
        matches!(config.restore_state, DeviceRestoreState::Valid)
            && config.share_intent == LocalShareIntent::Shared
            && config.runtime_cleanup_pending.is_none()
    }

    pub(crate) async fn claim_device_occupancy(
        &self,
        db: &AppDb,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        request_id: Uuid,
        requester_endpoint_id: EndpointId,
        expected: Vec<DeviceOccupancy>,
        next: DeviceOccupancy,
    ) -> Result<crate::music_player::types::OccupancyCompareResult, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        if !self
            .pending_claim_approval_is_current(request_id, stable_device_id)
            .await
        {
            return Err(DeviceAdmissionMutationError::PendingClaimRevoked { request_id });
        }
        self.claim_admitted_device_occupancy_under_lease(
            db,
            music_player_controller,
            stable_device_id,
            requester_endpoint_id,
            expected,
            next,
        )
        .await
    }

    async fn remove_exact_claim_occupancy(
        &self,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        claim_occupancy: DeviceOccupancy,
        phase: &str,
    ) -> Result<(), DeviceAdmissionMutationError> {
        match music_player_controller
            .compare_and_set_device_occupancy(
                stable_device_id.to_string(),
                vec![claim_occupancy],
                DeviceOccupancy::Free,
            )
            .await
        {
            Ok(
                crate::music_player::types::OccupancyCompareResult::Updated
                | crate::music_player::types::OccupancyCompareResult::Mismatch(_)
                | crate::music_player::types::OccupancyCompareResult::NotFound,
            ) => Ok(()),
            Err(error) => Err(DeviceAdmissionMutationError::Retryable {
                message: format!(
                    "{phase}: failed to prove stale claim occupancy was removed; retry claim cleanup before approval: {error}"
                ),
            }),
        }
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn claim_admitted_device_occupancy(
        &self,
        db: &AppDb,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        requester_endpoint_id: EndpointId,
        expected: Vec<DeviceOccupancy>,
        next: DeviceOccupancy,
    ) -> Result<crate::music_player::types::OccupancyCompareResult, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        self.claim_admitted_device_occupancy_under_lease(
            db,
            music_player_controller,
            stable_device_id,
            requester_endpoint_id,
            expected,
            next,
        )
        .await
    }

    async fn claim_admitted_device_occupancy_under_lease(
        &self,
        db: &AppDb,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        requester_endpoint_id: EndpointId,
        expected: Vec<DeviceOccupancy>,
        next: DeviceOccupancy,
    ) -> Result<crate::music_player::types::OccupancyCompareResult, DeviceAdmissionMutationError> {
        self.gate_is_open(stable_device_id)?;
        match db.get_device_config(stable_device_id.to_string()) {
            Ok(Some(config)) if Self::persisted_admission_is_open(&config) => {}
            Ok(_) => {
                return Err(DeviceAdmissionMutationError::Retryable {
                    message: "persisted device state is not remotely admissible".to_string(),
                });
            }
            Err(error) => {
                return Err(DeviceAdmissionMutationError::Retryable {
                    message: format!("failed to read persisted device state: {error}"),
                });
            }
        }

        let authority_before = db.get_device_admission_authority(&requester_endpoint_id.to_string());
        let has_permission_before = authority_before.as_ref().is_ok_and(|authority| {
            authority.as_ref().is_some_and(|authority| {
                authority
                    .effective_outbound_permissions
                    .contains(Permissions::HW_OCCUPY)
            })
        });
        if !has_permission_before {
            self.remove_exact_claim_occupancy(
                music_player_controller,
                stable_device_id,
                next.clone(),
                "before claim occupancy commit",
            )
            .await?;
            return match authority_before {
                Ok(_) => Err(DeviceAdmissionMutationError::PermissionRevoked { requester_endpoint_id }),
                Err(error) => Err(DeviceAdmissionMutationError::Retryable {
                    message: format!("failed to read requester admission authority: {error}"),
                }),
            };
        }

        #[cfg(test)]
        self.wait_claim_after_authority_check_if_configured().await;
        let compare = music_player_controller
            .compare_and_set_device_occupancy(stable_device_id.to_string(), expected, next.clone())
            .await
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to mutate device occupancy: {error}"),
            })?;
        if compare != crate::music_player::types::OccupancyCompareResult::Updated {
            return Ok(compare);
        }

        let authority_after = db.get_device_admission_authority(&requester_endpoint_id.to_string());
        if authority_after.as_ref().is_ok_and(|authority| {
            authority.as_ref().is_some_and(|authority| {
                authority
                    .effective_outbound_permissions
                    .contains(Permissions::HW_OCCUPY)
            })
        }) {
            return Ok(compare);
        }

        self.remove_exact_claim_occupancy(
            music_player_controller,
            stable_device_id,
            next,
            "after claim occupancy commit",
        )
        .await?;
        match authority_after {
            Ok(_) => Err(DeviceAdmissionMutationError::PermissionRevoked { requester_endpoint_id }),
            Err(error) => Err(DeviceAdmissionMutationError::Retryable {
                message: format!(
                    "requester admission authority became unavailable after claim commit; claim occupancy was compensated: {error}"
                ),
            }),
        }
    }

    pub(crate) async fn claim_owner_device(
        &self,
        db: &AppDb,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        runtime_device_id: &str,
    ) -> Result<crate::music_player::types::OccupancyCompareResult, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        db.get_device_config(stable_device_id.to_string())
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to read persisted owner device state: {error}"),
            })?
            .ok_or_else(|| DeviceAdmissionMutationError::Retryable {
                message: "persisted owner device state is missing".to_string(),
            })?;
        #[cfg(test)]
        self.wait_owner_claim_before_persist_if_configured().await;
        db.mutate_local_device_share_intent(stable_device_id.to_string(), LocalShareIntent::Private)
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to persist private owner device state: {error}"),
            })?;
        music_player_controller
            .compare_and_set_device_occupancy(
                runtime_device_id.to_string(),
                vec![DeviceOccupancy::Free, DeviceOccupancy::OccupiedSelf],
                DeviceOccupancy::OccupiedSelf,
            )
            .await
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to claim owner device occupancy: {error}"),
            })
    }

    pub(crate) async fn release_owner_device(
        &self,
        db: &AppDb,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        runtime_device_id: &str,
    ) -> Result<crate::music_player::types::OccupancyCompareResult, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        let snapshot = self.admission_snapshot(stable_device_id);
        if matches!(snapshot.gate, DeviceAdmissionGate::Revoking { .. }) {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        let config = db
            .get_device_config(stable_device_id.to_string())
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to read persisted owner device state: {error}"),
            })?
            .unwrap_or_else(|| DeviceConfigPersist::default_for_device(stable_device_id.to_string()));
        let result = music_player_controller
            .compare_and_set_device_occupancy(
                runtime_device_id.to_string(),
                vec![DeviceOccupancy::Free, DeviceOccupancy::OccupiedSelf],
                DeviceOccupancy::Free,
            )
            .await
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to release owner device occupancy: {error}"),
            })?;
        if !matches!(result, crate::music_player::types::OccupancyCompareResult::Updated) {
            return Ok(result);
        }
        if !config.allow_auto_restore && config.auto_restore_disable_pending {
            self.finalize_auto_restore_fence_locked(db, stable_device_id, config.share_revision)?;
        } else if snapshot.gate == DeviceAdmissionGate::AutoFenceRequired {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        db.mutate_local_device_share_intent(stable_device_id.to_string(), LocalShareIntent::Shared)
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to persist shared owner device state: {error}"),
            })?;
        Ok(result)
    }

    pub async fn set_device_auto_restore(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        expected_share_revision: u64,
        allow_auto_restore: bool,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        self.gate_is_open(stable_device_id)?;
        db.mutate_owner_device_restore(
            stable_device_id.to_string(),
            OwnerDeviceRestoreMutation::SetAutoRestore {
                expected_share_revision,
                allow_auto_restore,
            },
        )
        .map(|commit| commit.config)
        .map_err(Self::map_restore_store_error)
    }

    pub async fn finalize_auto_restore_fence(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        expected_share_revision: u64,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        self.finalize_auto_restore_fence_locked(db, stable_device_id, expected_share_revision)
    }

    fn finalize_auto_restore_fence_locked(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        expected_share_revision: u64,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let snapshot = self.admission_snapshot(stable_device_id);
        if !matches!(
            snapshot.gate,
            DeviceAdmissionGate::Open | DeviceAdmissionGate::AutoFenceRequired
        ) {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        if let Ok(Some(config)) = db.get_device_config(stable_device_id.to_string())
            && config.share_revision != expected_share_revision
        {
            return Err(DeviceAdmissionMutationError::Conflict {
                current_share_revision: config.share_revision,
            });
        }
        self.admission_gates
            .insert(stable_device_id.to_string(), DeviceAdmissionGate::AutoFenceRequired);
        match db.mutate_owner_device_restore(
            stable_device_id.to_string(),
            OwnerDeviceRestoreMutation::FinalizeAutoRestoreFence {
                expected_share_revision,
            },
        ) {
            Ok(commit) => {
                self.admission_gates.remove(stable_device_id);
                Ok(commit.config)
            }
            Err(error) => Err(Self::map_restore_store_error(error)),
        }
    }

    async fn resolve_local_device_instance(
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
    ) -> LocalDeviceInstanceResolution {
        match music_player_controller.get_committed_local_device_snapshot().await {
            Ok(snapshot) if stable_device_id == DEFAULT_DEVICE_ID => snapshot
                .default_projection
                .projection_instance_id
                .map(LocalDeviceInstanceResolution::Present)
                .unwrap_or(LocalDeviceInstanceResolution::Absent),
            Ok(snapshot) => snapshot
                .devices
                .into_iter()
                .find(|device| device.id == stable_device_id)
                .map(|device| LocalDeviceInstanceResolution::Present(device.device_instance_id))
                .unwrap_or(LocalDeviceInstanceResolution::Absent),
            Err(error) => LocalDeviceInstanceResolution::Unavailable(format!("{error:#}")),
        }
    }

    pub async fn begin_force_revoke_guarded(
        &self,
        music_player_controller: &MusicPlayerController,
        db: &AppDb,
        stable_device_id: &str,
        expected_instance_id: Option<&str>,
        expected_share_revision: u64,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        match Self::resolve_local_device_instance(music_player_controller, stable_device_id).await {
            LocalDeviceInstanceResolution::Present(current_instance_id) => {
                if expected_instance_id != Some(current_instance_id.as_str()) {
                    return Err(DeviceAdmissionMutationError::LocalDeviceInstanceChanged {
                        stable_device_id: stable_device_id.to_string(),
                    });
                }
            }
            LocalDeviceInstanceResolution::Absent => {}
            LocalDeviceInstanceResolution::Unavailable(message) => {
                return Err(DeviceAdmissionMutationError::RuntimeUnavailable { message });
            }
        }
        self.commit_force_revoke(db, stable_device_id, expected_share_revision)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn force_release_remote_occupant(
        &self,
        music_player_controller: &MusicPlayerController,
        db: &AppDb,
        stable_device_id: &str,
        expected_instance_id: Option<&str>,
        expected_share_revision: u64,
        expected_endpoint_id: EndpointId,
        expected_claim_request_id: Option<Uuid>,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        let snapshot = self.admission_snapshot(stable_device_id);
        if !matches!(
            snapshot.gate,
            DeviceAdmissionGate::Open | DeviceAdmissionGate::AutoFenceRequired
        ) {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        match Self::resolve_local_device_instance(music_player_controller, stable_device_id).await {
            LocalDeviceInstanceResolution::Present(current_instance_id) => {
                if expected_instance_id != Some(current_instance_id.as_str()) {
                    return Err(DeviceAdmissionMutationError::Conflict {
                        current_share_revision: expected_share_revision,
                    });
                }
            }
            LocalDeviceInstanceResolution::Absent => {
                return Err(DeviceAdmissionMutationError::RuntimeUnavailable {
                    message: "current local device instance is absent".to_string(),
                });
            }
            LocalDeviceInstanceResolution::Unavailable(message) => {
                return Err(DeviceAdmissionMutationError::RuntimeUnavailable { message });
            }
        }
        let mut config = db
            .get_device_config(stable_device_id.to_string())
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to read persisted owner device state: {error}"),
            })?
            .ok_or_else(|| DeviceAdmissionMutationError::Retryable {
                message: "persisted owner device state is missing".to_string(),
            })?;
        if config.share_revision != expected_share_revision
            || config.share_intent != LocalShareIntent::Shared
            || config.runtime_cleanup_pending.is_some()
            || !matches!(config.restore_state, DeviceRestoreState::Valid)
        {
            return Err(DeviceAdmissionMutationError::Conflict {
                current_share_revision: config.share_revision,
            });
        }
        let current_occupancy = music_player_controller
            .resolve_local_device_runtime(stable_device_id)
            .await
            .map_err(|error| DeviceAdmissionMutationError::RuntimeUnavailable {
                message: format!("failed to resolve current occupant: {error}"),
            })?
            .occupancy;
        let Some(DeviceOccupancy::OccupiedOther {
            owner_endpoint,
            owner_display_name,
            claim_request_id,
            claimed_at_ms,
        }) = current_occupancy
        else {
            return Err(DeviceAdmissionMutationError::Conflict {
                current_share_revision: config.share_revision,
            });
        };
        if owner_endpoint != expected_endpoint_id || claim_request_id != expected_claim_request_id {
            return Err(DeviceAdmissionMutationError::Conflict {
                current_share_revision: config.share_revision,
            });
        }
        let exact_occupancy = DeviceOccupancy::OccupiedOther {
            owner_endpoint,
            owner_display_name,
            claim_request_id,
            claimed_at_ms,
        };

        if !config.allow_auto_restore && config.auto_restore_disable_pending {
            config = self.finalize_auto_restore_fence_locked(db, stable_device_id, config.share_revision)?;
        } else if snapshot.gate == DeviceAdmissionGate::AutoFenceRequired {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        self.cleanup_occupant_sessions_under_lease(music_player_controller, stable_device_id, expected_endpoint_id)
            .await?;
        match music_player_controller
            .compare_and_set_device_occupancy(
                stable_device_id.to_string(),
                vec![exact_occupancy],
                DeviceOccupancy::Free,
            )
            .await
            .map_err(|error| DeviceAdmissionMutationError::Retryable {
                message: format!("failed to release current occupant: {error}"),
            })? {
            crate::music_player::types::OccupancyCompareResult::Updated => {
                if let Some(request_id) = expected_claim_request_id {
                    self.remove_pending_claim(request_id).await;
                }
                Ok(config)
            }
            crate::music_player::types::OccupancyCompareResult::Mismatch(_)
            | crate::music_player::types::OccupancyCompareResult::NotFound => {
                Err(DeviceAdmissionMutationError::Conflict {
                    current_share_revision: config.share_revision,
                })
            }
        }
    }

    #[cfg(test)]
    pub async fn begin_force_revoke(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        expected_share_revision: u64,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(stable_device_id);
        let _lease = mutation_lock.lock().await;
        self.commit_force_revoke(db, stable_device_id, expected_share_revision)
            .await
    }

    async fn commit_force_revoke(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        expected_share_revision: u64,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let commit = db
            .mutate_owner_device_restore(
                stable_device_id.to_string(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision,
                },
            )
            .map_err(Self::map_restore_store_error)?;
        let cleanup_generation =
            commit
                .config
                .runtime_cleanup_pending
                .ok_or_else(|| DeviceAdmissionMutationError::Retryable {
                    message: "force revoke commit did not include cleanup generation".to_string(),
                })?;
        self.admission_gates.insert(
            stable_device_id.to_string(),
            DeviceAdmissionGate::Revoking {
                cleanup_generation,
                attempt: 0,
                quarantine_fence_required: false,
            },
        );
        #[cfg(test)]
        {
            let pause = self
                .force_revoke_commit_pause
                .read()
                .expect("force revoke pause lock poisoned")
                .clone();
            if let Some((entered, release)) = pause {
                entered.notify_one();
                release.notified().await;
            }
        }
        Ok(commit.config)
    }

    async fn finish_cleanup_if_current(
        &self,
        db: &AppDb,
        stable_device_id: &str,
        cleanup_generation: CleanupGeneration,
    ) -> Result<DeviceConfigPersist, DeviceAdmissionMutationError> {
        let snapshot = self.admission_snapshot(stable_device_id);
        let quarantine_fence_required = match &snapshot.gate {
            DeviceAdmissionGate::Revoking {
                cleanup_generation: current,
                quarantine_fence_required,
                ..
            } if *current == cleanup_generation => *quarantine_fence_required,
            _ => return Err(DeviceAdmissionMutationError::Blocked(snapshot)),
        };
        let commit = db
            .mutate_owner_device_restore(
                stable_device_id.to_string(),
                OwnerDeviceRestoreMutation::ClearRuntimeCleanup { cleanup_generation },
            )
            .map_err(Self::map_restore_store_error)?;
        if quarantine_fence_required || matches!(commit.config.restore_state, DeviceRestoreState::Quarantined { .. }) {
            self.admission_gates
                .insert(stable_device_id.to_string(), DeviceAdmissionGate::AutoFenceRequired);
        } else {
            self.admission_gates.remove(stable_device_id);
        }
        Ok(commit.config)
    }

    pub fn set_endpoint_clock_registry(&self, endpoint_clock_registry: ActorRef<EndpointClockRegistryMessage>) {
        if let Ok(mut slot) = self.endpoint_clock_registry.write() {
            *slot = Some(endpoint_clock_registry);
        }
    }

    fn endpoint_clock_registry(&self) -> Option<ActorRef<EndpointClockRegistryMessage>> {
        self.endpoint_clock_registry.read().ok().and_then(|slot| slot.clone())
    }

    pub(crate) async fn remove_endpoint_clock_member(
        &self,
        endpoint_id: EndpointId,
        device_id: DeviceId,
    ) -> anyhow::Result<crate::music_player::EndpointClockMemberRemovalAck> {
        let registry = self
            .endpoint_clock_registry()
            .ok_or_else(|| anyhow::anyhow!("endpoint clock registry is unavailable"))?;
        ractor::call!(registry, |reply| EndpointClockRegistryMessage::RemoveMember {
            endpoint_id,
            device_id,
            reply: Some(reply),
        })
        .map_err(|error| anyhow::anyhow!("endpoint clock member removal ack failed: {error}"))
    }

    pub async fn current_permission_epoch(&self, endpoint_id: EndpointId) -> u64 {
        self.permission_epochs
            .lock()
            .await
            .get(&endpoint_id)
            .copied()
            .unwrap_or_default()
    }

    pub async fn invalidate_permission_epoch(&self, endpoint_id: EndpointId) -> u64 {
        let mut epochs = self.permission_epochs.lock().await;
        let epoch = epochs.entry(endpoint_id).or_insert(0);
        *epoch = epoch.saturating_add(1);
        *epoch
    }

    pub async fn invalidate_permission_epoch_if_current(&self, endpoint_id: EndpointId, expected_epoch: u64) -> bool {
        let mut epochs = self.permission_epochs.lock().await;
        let epoch = epochs.entry(endpoint_id).or_insert(0);
        if *epoch != expected_epoch {
            return false;
        }
        *epoch = epoch.saturating_add(1);
        true
    }

    pub async fn session_auth_epoch_is_current(&self, endpoint_id: EndpointId, session_auth_epoch: u64) -> bool {
        self.current_permission_epoch(endpoint_id).await == session_auth_epoch
    }
}

// ===== tests =====

#[cfg(all(test, not(feature = "local-preview")))]
#[path = "device_access/private_tests/tests.rs"]
mod tests;
