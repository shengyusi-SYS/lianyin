//! DeviceManager - 设备管理 Actor
//!
//! # 功能职责
//!
//! DeviceManager 负责枚举和管理本地音频输出设备，是设备管理的中心组件。
//!
//! 主要功能：
//! - 枚举所有本地音频输出设备（使用 cpal）
//! - 管理 LocalDevice Actor 的生命周期（懒加载）
//! - 处理设备模式切换（独占/共享）
//! - 支持"默认设备"概念（DEFAULT_DEVICE_ID），自动跟随系统默认输出
//! - 设备热插拔处理：通知 ZoneManager 进行设备更新
//!
//! # 架构说明
//!
//! DeviceManager 维护设备 ID 到运行时信息的映射，包括：
//! - 设备的静态信息（名称、支持的格式等）
//! - 设备的运行时状态（模式、LocalDevice Actor 引用）
//! - cpal 设备引用（用于创建 LocalDevice）
//!
//! LocalDevice Actor 采用懒加载策略，仅在首次被请求时创建。
//!
//! # 默认设备
//!
//! 当请求 `DEFAULT_DEVICE_ID` 时，DeviceManager 会使用显式取得并租赁的系统默认输出 handle 创建
//! LocalDevice；下游不会再次查询默认设备。
//! 当系统默认设备变化时，下次请求会自动重建 LocalDevice。
//!
//! # 模块结构
//!
//! - `enumerate` — cpal 设备枚举和过滤
//! - `lifecycle` — 设备生命周期管理（创建/刷新/可用性检查）

mod enumerate;
mod lifecycle;
mod output_membership;
mod output_route_policy;
mod output_route_resume;
#[cfg(not(feature = "local-preview"))]
mod remote_proxy;
pub(crate) use output_route_policy::SharedOutputRoutePolicy;

use anyhow::Result;
use lianyin_share::EndpointId;
use lianyin_share::structs::identity::RuntimeCleanupRemoteDeviceCursor;
use lianyin_share::structs::player_state::{DEFAULT_DEVICE_ID, DeviceOccupancy, DeviceStatus, ExclusionReason};
use lianyin_share::structs::request::GetOutputDevicesResponse;
use ractor::{Actor, ActorProcessingErr, ActorRef, ActorStatus};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::task::JoinHandle;

use crate::music_player::types::{
    AudioDeviceInfo, CommittedLocalDeviceSnapshot, ControlEligibilityRevision, DefaultDeviceProjectionSnapshot,
    DeviceBusy, DeviceBusyOwner, DeviceEligibilityResult, DeviceId, DeviceLostReason, DeviceManagerMessage,
    DeviceRuntimeHandle, DeviceUser, EndpointRecoveryApply, EndpointRecoveryGeneration, ExecutionBindingIdentity,
    LocalDeviceMessage, LocalSnapshotUnavailable, OutputSlotCleanupHandoffOutcome, OutputSlotReservation,
    PendingPreciseAttachAttempt, PendingPreciseReservationAcquire, PreciseOutputReservation, ProxyIncarnation,
    RemoteClockProbeTargets, RemoteDeviceProxyErrorKind, RemotePermissionAuthorityStamp, RemoteRelationCommitError,
    RemoteRelationReadiness, RemoteRelationResumeAttempt, RemoteRelationResumeOutcome, RendererOutputScope,
    RuntimeAdmissionBlock, RuntimeAdmissionState, RuntimeBindingIdentity, SessionId, StreamExecutionTuple,
    TerminalRemoteRelationCleanupStage, VolumeSettings, ZoneId, ZoneManagerMessage,
};

pub(crate) struct OutputSlotReservationIssuer(());

#[cfg(feature = "local-preview")]
impl DeviceManager {
    // Persisted remote IDs must never fall through to local device creation.
    async fn get_or_create_remote_proxy(
        _state: &mut DeviceManagerState,
        _myself: &ActorRef<DeviceManagerMessage>,
        _global_device_id: &str,
    ) -> Option<ActorRef<LocalDeviceMessage>> {
        None
    }
}

struct SharedDefaultActivation {
    revision: u64,
    replies: Vec<ractor::RpcReplyPort<Option<String>>>,
}

#[cfg(test)]
pub(crate) type TestDefaultActivation =
    Arc<dyn Fn(u64) -> Option<lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke> + Send + Sync>;

struct TerminalRemoteRelationRemoval {
    message: lianyin_share::structs::emit::DeviceRestoreChangedMsg,
}
#[cfg(target_os = "android")]
use enumerate::{AndroidProjectionCandidate, choose_android_projection_fallback_device_id};
use enumerate::{enumerate_default_output, enumerate_physical_devices};

mod helpers;
mod relation_recovery;
use relation_recovery::{Event as RecoveryEvent, RecoveryMachine};

mod state;

// Re-exports
pub(crate) use helpers::{
    EstablishedRemoteDeviceSession, REMOTE_DEVICE_PREFIX, RemoteDeviceEntry, RemoteProxyEntry,
    RemoteRelationConvergence, RemoteRelationPhase, RemoteSnapshotCursor, TerminalRemoteRelationCleanupProgress,
    build_remote_device_info, make_remote_device_id, parse_remote_device_id, should_apply_remote_snapshot,
    should_skip_runtime_cleanup_remote_device_removal,
};
pub(crate) use state::DeviceManagerState;

struct EnumeratedLocalDeviceInfo {
    id: DeviceId,
    name: String,
    device_type: cpal::DeviceType,
    description: cpal::DeviceDescription,
    supported_output_configs: Option<Vec<cpal::SupportedStreamConfigRange>>,
    default_output_config: Option<cpal::SupportedStreamConfig>,
    direct_capable: bool,
    supports_exclusive: bool,
    volume_settings: VolumeSettings,
}

struct EnumeratedLocalRuntimeInfo {
    info: EnumeratedLocalDeviceInfo,
    occupancy: DeviceOccupancy,
    #[cfg(not(test))]
    cpal_device: cpal::Device,
    #[cfg(test)]
    cpal_device: Option<cpal::Device>,
    #[cfg(feature = "sync-kernel")]
    canonical_identity: super::local_device::renderer_binding::CanonicalOutputIdentity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeviceRefreshTrigger {
    TopologyNotified,
    OutputInvalidated,
    AudioSessionChanged,
    Poll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefaultRouteAdmission {
    Unavailable,
    Ready,
    Rebuilding,
    BlockedTermination,
}

/// The manager owns the join proof, but never waits for a live child from its
/// mailbox: that child may need this mailbox to release its reservation.
struct LocalDeviceJoin {
    handle: JoinHandle<()>,
    stop_started: Option<tokio::time::Instant>,
    runtime_error: Option<String>,
    runtime_error_reported: bool,
}

impl From<JoinHandle<()>> for LocalDeviceJoin {
    fn from(handle: JoinHandle<()>) -> Self {
        Self {
            handle,
            stop_started: None,
            runtime_error: None,
            runtime_error_reported: false,
        }
    }
}

impl LocalDeviceJoin {
    fn request_stop(&mut self) {
        self.stop_started.get_or_insert_with(tokio::time::Instant::now);
    }

    fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    fn overdue(&self) -> bool {
        self.stop_started
            .is_some_and(|started| started.elapsed() >= std::time::Duration::from_secs(2))
    }
}

impl std::future::Future for LocalDeviceJoin {
    type Output = Result<(), tokio::task::JoinError>;

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        std::pin::Pin::new(&mut self.handle).poll(cx)
    }
}

/// 设备运行时信息
///
/// 存储设备的静态信息和运行时状态。
struct DeviceRuntimeInfo {
    /// 设备静态信息（用于 API 响应）
    info: AudioDeviceInfo,
    /// 设备占用状态
    occupancy: DeviceOccupancy,
    /// cpal 设备引用（用于创建 LocalDevice）
    #[cfg(not(test))]
    cpal_device: cpal::Device,
    #[cfg(test)]
    cpal_device: Option<cpal::Device>,
    /// Canonical route/lease owner for the current physical output generation.
    #[cfg(feature = "sync-kernel")]
    output_route: super::local_device::output_slot::SharedOutputRoute,
    /// LocalDevice Actor 引用（懒创建，首次请求时创建）
    local_device: Option<ActorRef<LocalDeviceMessage>>,
    local_device_handle: Option<LocalDeviceJoin>,
}

impl DeviceRuntimeInfo {
    fn cpal_device(&self) -> Option<cpal::Device> {
        #[cfg(not(test))]
        {
            Some(self.cpal_device.clone())
        }
        #[cfg(test)]
        {
            self.cpal_device.clone()
        }
    }
}

struct PendingPhysicalTermination {
    actor_id: Option<ractor::ActorId>,
    #[cfg(feature = "sync-kernel")]
    output_route: super::local_device::output_slot::SharedOutputRoute,
    #[cfg(feature = "sync-kernel")]
    route_generation: super::local_device::renderer_binding::RouteGeneration,
    local_device_handle: Option<LocalDeviceJoin>,
    missing_join_proof: bool,
}

/// DeviceManager Actor
///
/// 管理所有本地音频输出设备。
pub struct DeviceManager;

struct DefaultProjectionDisplayDevice {
    device: Option<AudioDeviceInfo>,
    is_inferred: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DefaultRouteReconcileAction {
    remove_runtime_route: bool,
    add_runtime_route: bool,
}

impl DeviceManager {
    /// Publish only after the existing durable owner has committed the change.
    fn publish_shared_zone_state(state: &DeviceManagerState, zone_id: &ZoneId) {
        if let Some(manager) = &state.zone_manager {
            if let Err(error) = manager.cast(ZoneManagerMessage::PublishSharedState {
                zone_id: zone_id.clone(),
            }) {
                tracing::warn!(%error, "committed Zone observation could not be enqueued");
            }
        }
    }

    async fn handle_local_runtime_error(state: &mut DeviceManagerState, device_id: DeviceId, error: String) {
        let runtime = state.devices.get(&device_id);
        let occupancy = runtime.map(|runtime| runtime.occupancy.clone());
        let had_local_actor = runtime.and_then(|runtime| runtime.local_device.as_ref()).is_some();
        let active_user_count = state.device_users.get(&device_id).map_or(0, |users| users.len());
        let mut public_instance_rotated = false;
        tracing::error!(
            device_id,
            %error,
            known_device = runtime.is_some(),
            ?occupancy,
            had_local_actor,
            active_user_count,
            has_zone_manager = state.zone_manager.is_some(),
            has_emit_sender = state.emit_sender.is_some(),
            "LocalDevice 运行时错误，标记设备为错误态"
        );
        if device_id == DEFAULT_DEVICE_ID {
            let actor = state.default_local_device.clone();
            #[cfg(feature = "sync-kernel")]
            DeviceManager::capture_default_rebuild_generation(state);
            DeviceManager::fence_default_route_for_rebuild(state);
            if DeviceManager::request_and_consume_local_exit(
                actor,
                &mut state.default_local_device_handle,
                "default device runtime error",
            )
            .await
            {
                DeviceManager::invalidate_default_projection_after_error(state);
            } else {
                if let Some(join) = state.default_local_device_handle.as_mut() {
                    join.runtime_error = Some(error);
                    if join.overdue() {
                        DeviceManager::block_default_route_on_unproved_termination(state);
                    }
                    return;
                }
                DeviceManager::block_default_route_on_unproved_termination(state);
            }
        } else if let Some(runtime) = state.devices.get_mut(&device_id) {
            let actor = runtime.local_device.clone();
            if DeviceManager::request_and_consume_local_exit(
                actor,
                &mut runtime.local_device_handle,
                "physical device runtime error",
            )
            .await
            {
                public_instance_rotated = DeviceManager::invalidate_local_runtime_binding(runtime);
            } else if let Some(join) = runtime.local_device_handle.as_mut() {
                join.runtime_error = Some(error);
                return;
            }
        }
        tracing::warn!(
            device_id,
            public_instance_rotated,
            "local runtime invalidated after runtime error"
        );
        // 清空占用
        state.device_users.remove(&device_id);
        // 清理指向已失效 actor 的远端 DeviceSession
        if let Some(device_access_coordinator) = state.device_access_coordinator.clone() {
            let released_users = device_access_coordinator
                .cleanup_sessions_for_device_without_controller(&device_id)
                .await;
            Self::unregister_device_users_for_sessions(state, released_users);
        }
        Self::publish_local_runtime_error(state, device_id, error).await;
    }

    async fn publish_local_runtime_error(state: &mut DeviceManagerState, device_id: DeviceId, error: String) {
        if let Some(zm) = &state.zone_manager {
            if let Err(cast_error) = zm.cast(ZoneManagerMessage::DevicesUpdated {
                removed: vec![(device_id.clone(), DeviceLostReason::LocalRuntimeError(error))],
                added: vec![],
                fenced_zone_lifetimes: HashMap::new(),
            }) {
                tracing::error!(device_id, error = %cast_error, "LocalDevice 运行时错误转发到 ZoneManager 失败");
            }
        }
        if let Some(emit) = &state.emit_sender {
            emit.devices_changed(()).await;
        }
        Self::commit_local_snapshot_if_ready(state, true);
    }

    async fn finish_local_runtime_errors(state: &mut DeviceManagerState) {
        // Failure feedback and exit proof are independent. A device can remain
        // enumerated while its original task is still stuck in cleanup.
        let mut completed = Vec::new();
        let mut overdue = Vec::new();
        let mut collect = |device_id: DeviceId, join: &mut LocalDeviceJoin| {
            if let Some(error) = &join.runtime_error {
                if join.is_finished() {
                    completed.push((device_id, error.clone()));
                } else if join.overdue() && !join.runtime_error_reported {
                    overdue.push((device_id, error.clone()));
                    join.runtime_error_reported = true;
                }
            }
        };
        if let Some(join) = &mut state.default_local_device_handle {
            collect(DEFAULT_DEVICE_ID.to_string(), join);
        }
        for (device_id, runtime) in &mut state.devices {
            if let Some(join) = &mut runtime.local_device_handle {
                collect(device_id.clone(), join);
            }
        }
        for (device_id, error) in overdue {
            Self::publish_local_runtime_error(state, device_id, error).await;
        }
        // Settle before enumeration can replace the original runtime owner.
        for (device_id, error) in completed {
            Self::handle_local_runtime_error(state, device_id, error).await;
        }
    }

    pub(crate) fn canonical_output_identity(
        runtime_binding_identity: &RuntimeBindingIdentity,
        default_device_id: Option<&DeviceId>,
        system_logical_default: bool,
    ) -> Option<DeviceId> {
        if runtime_binding_identity.device_id == DEFAULT_DEVICE_ID {
            if system_logical_default {
                return Some(DEFAULT_DEVICE_ID.to_string());
            }
            return runtime_binding_identity
                .occupancy_device_id
                .clone()
                .or_else(|| default_device_id.cloned());
        }
        runtime_binding_identity
            .occupancy_device_id
            .clone()
            .or_else(|| Some(runtime_binding_identity.device_id.clone()))
    }

    fn acquire_output_slot(
        state: &mut DeviceManagerState,
        runtime_binding_identity: &RuntimeBindingIdentity,
        output_scope: &RendererOutputScope,
        execution: StreamExecutionTuple,
    ) -> std::result::Result<(OutputSlotReservation, bool), ExclusionReason> {
        let canonical_output_identity = Self::canonical_output_identity(
            runtime_binding_identity,
            state.default_device_id.as_ref(),
            cfg!(any(target_os = "android", target_os = "ios")),
        )
        .ok_or(ExclusionReason::LeaseExpired)?;
        if let Some(existing) = state.precise_output_reservations.get(output_scope) {
            return if existing.matches_attempt(output_scope, execution)
                && existing.canonical_output_identity() == canonical_output_identity
            {
                Ok((existing.clone(), false))
            } else {
                Err(ExclusionReason::OccupiedOther)
            };
        }
        let reservation = PreciseOutputReservation::issue(
            &OutputSlotReservationIssuer(()),
            canonical_output_identity,
            output_scope.clone(),
            execution,
        );
        state
            .precise_output_reservations
            .insert(output_scope.clone(), reservation.clone());
        Ok((reservation, true))
    }

    fn reconcile_precise_output_reservation_attempt(
        state: &mut DeviceManagerState,
        output_scope: &RendererOutputScope,
        runtime_binding_identity: &RuntimeBindingIdentity,
        execution: StreamExecutionTuple,
    ) -> OutputSlotCleanupHandoffOutcome {
        let Some(canonical) = Self::canonical_output_identity(
            runtime_binding_identity,
            state.default_device_id.as_ref(),
            cfg!(any(target_os = "android", target_os = "ios")),
        ) else {
            // An acquire with the same identity cannot have committed without a
            // canonical output identity, so this is idempotently clean.
            return OutputSlotCleanupHandoffOutcome::AlreadyReleased;
        };
        match state.precise_output_reservations.get(output_scope) {
            Some(current)
                if current.matches_attempt(output_scope, execution)
                    && current.canonical_output_identity() == canonical =>
            {
                state.precise_output_reservations.remove(output_scope);
                OutputSlotCleanupHandoffOutcome::Released
            }
            None => OutputSlotCleanupHandoffOutcome::AlreadyReleased,
            Some(_) => OutputSlotCleanupHandoffOutcome::Stale,
        }
    }
    fn complete_remote_session_release(
        myself: &ActorRef<DeviceManagerMessage>,
        state: &mut DeviceManagerState,
        device_id: &DeviceId,
        incarnation: ProxyIncarnation,
        session_id: &str,
        actor_id: Option<ractor::ActorId>,
    ) {
        if let Some(failure) = state.clear_remote_release_failure(device_id, incarnation, session_id)
            && let Some(reservation) = failure.output_reservation
        {
            let _ = myself.cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                reservation,
                reply: None,
            });
        }
        // Do not resolve identity through remote_proxies: a replacement may already own that entry.
        if let Some(actor_id) = actor_id
            && let Some(zones) = &state.zone_manager
        {
            let _ = zones.cast(ZoneManagerMessage::RemoteSessionReleased { actor_id });
        }
        if let Some(actor_id) = actor_id {
            Self::finish_recovering_session_release(myself, state, device_id, actor_id, incarnation);
        }
    }

    fn finish_recovering_session_release(
        myself: &ActorRef<DeviceManagerMessage>,
        state: &mut DeviceManagerState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
        incarnation: ProxyIncarnation,
    ) {
        let Some(entry) = state.remote_relation_convergence.get_mut(device_id) else {
            return;
        };
        if !entry
            .recovery
            .send(RecoveryEvent::SessionReleased { actor_id, incarnation })
            .accepted
        {
            return;
        }
        let endpoint_id = entry.relation.owner_endpoint_id;
        Self::wake_remote_relations(state, myself, endpoint_id, Some(device_id));
    }

    fn begin_terminal_remote_relation_removal(
        state: &mut DeviceManagerState,
        attempt: RemoteRelationResumeAttempt,
        outcome: &RemoteRelationResumeOutcome,
    ) -> Option<TerminalRemoteRelationRemoval> {
        let RemoteRelationResumeOutcome::Rejected(rejected) = outcome else {
            return None;
        };
        if rejected.action != lianyin_share::structs::request::DeviceRestoreAction::TerminalRemoveRelation {
            return None;
        }

        let device_id = attempt.relation.stable_device_id.clone();
        let owner_endpoint_id = attempt.relation.owner_endpoint_id;
        let terminal_revision = rejected
            .current_share_revision
            .unwrap_or(attempt.relation.share_revision);
        let response = lianyin_share::structs::request::DeviceSessionResponse::Rejected(rejected.clone());
        state
            .complete_remote_relation_terminal(attempt, response, false)
            .then_some(TerminalRemoteRelationRemoval {
                message: lianyin_share::structs::emit::DeviceRestoreChangedMsg {
                    scope: lianyin_share::structs::emit::DeviceRestoreChangeScope::RemoteRelation {
                        owner_endpoint_id,
                        stable_device_id: device_id,
                    },
                    share_revision: terminal_revision,
                },
            })
    }

    fn terminal_cleanup_completion_message(
        attempt: RemoteRelationResumeAttempt,
        stage: TerminalRemoteRelationCleanupStage,
    ) -> DeviceManagerMessage {
        DeviceManagerMessage::CompleteTerminalRemoteRelationCleanup {
            zone_id: attempt.zone_id,
            relation: attempt.relation,
            device_instance_id: attempt.device_instance_id,
            recovery_generation: attempt.recovery_generation,
            control_revision: attempt.control_revision,
            request_generation: attempt.request_generation,
            wake_revision: attempt.wake_revision,
            stage,
        }
    }

    fn schedule_terminal_remote_relation_zone_removal(
        myself: ActorRef<DeviceManagerMessage>,
        state: &mut DeviceManagerState,
        attempt: RemoteRelationResumeAttempt,
    ) -> bool {
        if !state.begin_terminal_relation_cleanup(&attempt, TerminalRemoteRelationCleanupProgress::ZoneRemoval) {
            return false;
        }
        let device_id = attempt.relation.stable_device_id.clone();

        let Some(zone_manager) = state.zone_manager.clone() else {
            tracing::warn!(device_id, "terminal relation cleanup waiting for ZoneManager");
            state.reset_terminal_relation_cleanup_retry(&attempt);
            return false;
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let enqueued = zone_manager
            .cast(ZoneManagerMessage::RetireTerminalRemoteRelationFromZone {
                zone_id: attempt.zone_id.clone(),
                device_id,
                reply: ractor::RpcReplyPort::from(reply_tx),
            })
            .is_ok();
        tokio::spawn(async move {
            let succeeded = enqueued
                && tokio::time::timeout(std::time::Duration::from_secs(10), reply_rx)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_some_and(|result| result.is_ok());
            let _ = myself.cast(Self::terminal_cleanup_completion_message(
                attempt,
                TerminalRemoteRelationCleanupStage::ZoneRemoved { succeeded },
            ));
        });
        true
    }

    fn schedule_terminal_remote_relation_clock_removal(
        myself: ActorRef<DeviceManagerMessage>,
        state: &mut DeviceManagerState,
        attempt: RemoteRelationResumeAttempt,
    ) -> bool {
        if !state.begin_terminal_relation_cleanup(&attempt, TerminalRemoteRelationCleanupProgress::ClockRemoval) {
            return false;
        }
        let device_id = attempt.relation.stable_device_id.clone();
        let Some(coordinator) = state.device_access_coordinator.clone() else {
            tracing::warn!(device_id, "terminal relation cleanup waiting for clock registry");
            state.reset_terminal_relation_cleanup_retry(&attempt);
            return false;
        };
        tokio::spawn(async move {
            let stage = match coordinator
                .remove_endpoint_clock_member(attempt.relation.owner_endpoint_id, device_id)
                .await
            {
                Ok(ack) => TerminalRemoteRelationCleanupStage::ClockMemberRemoved {
                    target_absent: ack.target_absent,
                    remaining_member_count: ack.remaining_member_count,
                },
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "terminal relation cleanup waiting for clock removal acknowledgement"
                    );
                    TerminalRemoteRelationCleanupStage::ClockMemberRemoved {
                        target_absent: false,
                        remaining_member_count: 0,
                    }
                }
            };
            let _ = myself.cast(Self::terminal_cleanup_completion_message(attempt, stage));
        });
        true
    }

    fn complete_terminal_remote_relation_persistence(
        state: &mut DeviceManagerState,
        attempt: RemoteRelationResumeAttempt,
        target_absent: bool,
    ) -> bool {
        if !target_absent
            || !state.begin_terminal_relation_cleanup(&attempt, TerminalRemoteRelationCleanupProgress::Persistence)
        {
            state.reset_terminal_relation_cleanup_retry(&attempt);
            return false;
        }
        let device_id = attempt.relation.stable_device_id.clone();
        let outcome = match crate::db::AppDb::get()
            .remove_terminal_remote_zone_member(attempt.zone_id.clone(), &attempt.relation)
        {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(
                    device_id,
                    error = %error,
                    "terminal relation persistence delete failed; keeping cleanup pending"
                );
                state.reset_terminal_relation_cleanup_retry(&attempt);
                return false;
            }
        };
        if outcome == crate::db::TerminalRemoteMemberDeleteOutcome::Deleted {
            Self::publish_shared_zone_state(state, &attempt.zone_id);
        }
        let completed = state.complete_terminal_relation_delete_for(&attempt, outcome);
        if completed {
            // Zone exact cleanup and durable relation deletion are both proven.
            // Only now retire the communication/session owner. Proxy post_stop
            // uses the existing durable session-release retry handoff.
            let proxy_owned = if let Some(proxy) = state.remote_proxies.remove(&device_id) {
                proxy
                    .actor
                    .stop(Some("terminal remote relation cleanup complete".to_string()));
                true
            } else {
                false
            };
            let detached_session = state.take_established_remote_session(&device_id);
            if !proxy_owned {
                Self::release_detached_remote_sessions(detached_session.into_iter().collect());
            }
        } else {
            state.reset_terminal_relation_cleanup_retry(&attempt);
        }
        completed
    }

    fn schedule_remote_session_release_retries(
        myself: ActorRef<DeviceManagerMessage>,
        state: &mut DeviceManagerState,
    ) -> usize {
        let retries = state.begin_remote_release_retries(DeviceManagerState::release_failure_now_ms());
        let scheduled = retries.len();
        for retry in retries {
            let myself = myself.clone();
            tokio::spawn(async move {
                let result = retry.release_capability.release(&retry.session_id).await;
                let _ = myself.cast(DeviceManagerMessage::CompleteRemoteSessionReleaseRetry {
                    device_id: retry.device_id,
                    proxy_incarnation: retry.proxy_incarnation,
                    session_id: retry.session_id,
                    result,
                });
            });
        }
        scheduled
    }

    fn has_default_projection(state: &DeviceManagerState) -> bool {
        state.default_route_admission == DefaultRouteAdmission::Ready && state.default_projection_instance_id.is_some()
    }

    async fn finish_default_replacement_requests(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
    ) {
        state
            .default_replacement_replies
            .retain(|(_, reply)| !reply.is_closed());
        if state.default_replacement_replies.is_empty()
            || state.default_route_admission == DefaultRouteAdmission::Rebuilding
        {
            return;
        }
        let successor = if state.default_route_admission == DefaultRouteAdmission::Ready {
            Self::get_or_create_default_local_device(state, myself).await
        } else {
            None
        };
        for (zone_id, reply) in std::mem::take(&mut state.default_replacement_replies) {
            // Transfer usage before replying: NOISY must still see this output
            // between successor delivery and the candidate's first binding.
            let acquired = successor.is_some() && Self::try_acquire_default_route_for_zone(state, &zone_id).0.is_ok();
            let delivered = reply.send(if acquired { successor.clone() } else { None }).is_ok();
            if acquired && !delivered {
                if let Some(users) = state.device_users.get_mut(DEFAULT_DEVICE_ID) {
                    users.remove(&DeviceUser::Zone(zone_id));
                }
                Self::refresh_default_route_holder_projection(state);
            }
        }
        Self::commit_local_snapshot_if_ready(state, true);
    }

    fn clear_default_local_device_if_matches(state: &mut DeviceManagerState, actor_id: ractor::ActorId) {
        if let Some(ref default_actor) = state.default_local_device
            && default_actor.get_id() == actor_id
        {
            state.default_local_device = None;
            state.default_local_device_handle = None;
            #[cfg(feature = "sync-kernel")]
            {
                state.default_local_device_route_generation = None;
            }
        }
    }

    fn derived_default_route_holder_projection(state: &DeviceManagerState) -> Option<ZoneId> {
        if !Self::has_default_projection(state)
            || matches!(state.default_occupancy, DeviceOccupancy::OccupiedOther { .. })
        {
            return None;
        }

        let mut zone_users = state
            .device_users
            .get(DEFAULT_DEVICE_ID)?
            .iter()
            .filter_map(|user| match user {
                DeviceUser::Zone(zone_id) => Some(zone_id.clone()),
                DeviceUser::RemoteSession { .. } => None,
            });
        let only = zone_users.next()?;
        zone_users.next().is_none().then_some(only)
    }

    fn refresh_default_route_holder_projection(state: &mut DeviceManagerState) {
        state.default_route_holder_zone_id = Self::derived_default_route_holder_projection(state);
    }

    fn clear_default_zone_users(state: &mut DeviceManagerState, keep_zone_id: Option<&str>) {
        let Some(users) = state.device_users.get_mut(DEFAULT_DEVICE_ID) else {
            return;
        };

        users.retain(|user| match user {
            DeviceUser::Zone(zone_id) => keep_zone_id == Some(zone_id.as_str()),
            DeviceUser::RemoteSession { .. } => true,
        });

        if users.is_empty() {
            state.device_users.remove(DEFAULT_DEVICE_ID);
        }
    }

    fn default_busy(owner: DeviceBusyOwner, busy_users: Vec<DeviceUser>) -> DeviceBusy {
        DeviceBusy { owner, busy_users }
    }

    fn busy_users_for_device(state: &DeviceManagerState, device_id: &str) -> Vec<DeviceUser> {
        state
            .device_users
            .get(device_id)
            .map(|users| users.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn busy_owner_from_occupancy(occupancy: &DeviceOccupancy) -> DeviceBusyOwner {
        match occupancy {
            DeviceOccupancy::OccupiedOther { owner_endpoint, .. } => DeviceBusyOwner::Remote(*owner_endpoint),
            DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf => DeviceBusyOwner::Local,
        }
    }

    fn reconcile_default_route_after_occupancy_change(
        state: &mut DeviceManagerState,
        previous_occupancy: &DeviceOccupancy,
    ) -> DefaultRouteReconcileAction {
        if !Self::has_default_projection(state) || previous_occupancy == &state.default_occupancy {
            return DefaultRouteReconcileAction::default();
        }

        let had_zone_users = state
            .device_users
            .get(DEFAULT_DEVICE_ID)
            .is_some_and(|users| users.iter().any(|user| matches!(user, DeviceUser::Zone(_))));
        let mut action = DefaultRouteReconcileAction::default();

        match &state.default_occupancy {
            DeviceOccupancy::OccupiedOther { .. } => {
                if had_zone_users {
                    Self::clear_default_zone_users(state, None);
                    action.remove_runtime_route = true;
                }
            }
            DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf => {
                action.add_runtime_route = matches!(previous_occupancy, DeviceOccupancy::OccupiedOther { .. });
            }
        }
        Self::refresh_default_route_holder_projection(state);

        action
    }

    async fn notify_default_route_reconcile(state: &mut DeviceManagerState, action: DefaultRouteReconcileAction) {
        if !action.remove_runtime_route && !action.add_runtime_route {
            return;
        }

        let removed = if action.remove_runtime_route {
            vec![(DEFAULT_DEVICE_ID.to_string(), DeviceLostReason::RuntimeRouteChanged)]
        } else {
            Vec::new()
        };
        let (added, fenced_zone_lifetimes) = if action.add_runtime_route {
            match Self::record_output_route_ready_edge(state, DEFAULT_DEVICE_ID) {
                Some(fences) => (
                    vec![DEFAULT_DEVICE_ID.to_string()],
                    HashMap::from([(DEFAULT_DEVICE_ID.to_string(), fences)]),
                ),
                None => (Vec::new(), HashMap::new()),
            }
        } else {
            (Vec::new(), HashMap::new())
        };
        if let Some(zone_manager) = &state.zone_manager {
            let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                removed,
                added,
                fenced_zone_lifetimes,
            });
        }
    }

    async fn handle_default_occupancy_change(
        state: &mut DeviceManagerState,
        previous_occupancy: DeviceOccupancy,
        changed: bool,
    ) {
        let action = Self::reconcile_default_route_after_occupancy_change(state, &previous_occupancy);
        if changed && let Some(emit_sender) = &state.emit_sender {
            emit_sender.devices_changed(()).await;
        }
        Self::notify_default_route_reconcile(state, action).await;
    }

    fn try_acquire_default_route_for_zone(
        state: &mut DeviceManagerState,
        zone_id: &ZoneId,
    ) -> (Result<(), DeviceBusy>, DefaultRouteReconcileAction) {
        if !Self::has_default_projection(state) {
            return (
                Err(Self::default_busy(DeviceBusyOwner::Local, Vec::new())),
                DefaultRouteReconcileAction::default(),
            );
        }

        let occupancy = state.default_occupancy.clone();
        if matches!(occupancy, DeviceOccupancy::OccupiedOther { .. }) {
            return (
                Err(Self::default_busy(
                    Self::busy_owner_from_occupancy(&occupancy),
                    Self::busy_users_for_device(state, DEFAULT_DEVICE_ID),
                )),
                DefaultRouteReconcileAction::default(),
            );
        }

        state
            .device_users
            .entry(DEFAULT_DEVICE_ID.to_string())
            .or_default()
            .insert(DeviceUser::Zone(zone_id.clone()));
        Self::refresh_default_route_holder_projection(state);

        (Ok(()), DefaultRouteReconcileAction::default())
    }

    fn default_projection_display_device(state: &DeviceManagerState) -> DefaultProjectionDisplayDevice {
        if let Some(device) = state
            .default_device_id
            .as_ref()
            .and_then(|device_id| state.devices.get(device_id))
        {
            return DefaultProjectionDisplayDevice {
                device: Some(device.info.clone()),
                is_inferred: false,
            };
        }

        #[cfg(target_os = "ios")]
        if let Some(device) = state.default_cpal_device.as_ref() {
            use cpal::traits::DeviceTrait;
            if let Ok(description) = device.description() {
                return DefaultProjectionDisplayDevice {
                    device: Some(AudioDeviceInfo {
                        id: DEFAULT_DEVICE_ID.to_string(),
                        device_instance_id: state.default_projection_instance_id.clone().unwrap_or_default(),
                        name: "System Default".to_string(),
                        device_type: description.device_type(),
                        description,
                        supported_output_configs: None,
                        default_output_config: None,
                        direct_capable: false,
                        supports_exclusive: false,
                        volume_settings: VolumeSettings::default(),
                    }),
                    // This describes the system route, never a physical endpoint.
                    is_inferred: true,
                };
            }
        }

        #[cfg(target_os = "android")]
        {
            let candidates: Vec<AndroidProjectionCandidate> = state
                .devices
                .values()
                .map(|runtime| AndroidProjectionCandidate {
                    id: runtime.info.id.clone(),
                    name: runtime.info.name.clone(),
                    device_type: runtime.info.device_type,
                })
                .collect();
            if let Some(fallback_device_id) = choose_android_projection_fallback_device_id(&candidates) {
                tracing::trace!(
                    virtual_default_device_id = ?state.default_device_id,
                    fallback_device_id = %fallback_device_id,
                    "Android 默认投影改用物理回退端点"
                );
                return DefaultProjectionDisplayDevice {
                    device: state
                        .devices
                        .get(&fallback_device_id)
                        .map(|runtime| runtime.info.clone()),
                    is_inferred: true,
                };
            }
        }

        DefaultProjectionDisplayDevice {
            device: None,
            is_inferred: false,
        }
    }

    fn build_default_device_projection_snapshot(state: &DeviceManagerState) -> DefaultDeviceProjectionSnapshot {
        if !Self::has_default_projection(state) {
            return DefaultDeviceProjectionSnapshot {
                default_device: None,
                display_device_is_inferred: false,
                projection_instance_id: None,
                occupancy_device_id: None,
                current_holder_zone_id: None,
            };
        }

        let display_device = Self::default_projection_display_device(state);
        let default_device = display_device.device;

        let occupancy_device_id =
            if cfg!(any(target_os = "android", target_os = "ios")) || state.local_audio_session.is_some() {
                Some(DEFAULT_DEVICE_ID.to_owned())
            } else {
                default_device.as_ref().map(|device| device.id.clone())
            };

        DefaultDeviceProjectionSnapshot {
            default_device,
            display_device_is_inferred: display_device.is_inferred,
            projection_instance_id: state.default_projection_instance_id.clone(),
            occupancy_device_id,
            current_holder_zone_id: Self::derived_default_route_holder_projection(state),
        }
    }

    fn local_device_occupancies(state: &DeviceManagerState) -> HashMap<DeviceId, DeviceOccupancy> {
        let mut occupancies = state
            .devices
            .iter()
            .map(|(device_id, runtime)| (device_id.clone(), runtime.occupancy.clone()))
            .collect::<HashMap<_, _>>();
        if Self::has_default_projection(state) {
            occupancies.insert(DEFAULT_DEVICE_ID.to_string(), state.default_occupancy.clone());
        }
        occupancies
    }

    fn default_output_channels(
        projection: &DefaultDeviceProjectionSnapshot,
        logical_format: Option<cpal::SupportedStreamConfig>,
    ) -> Option<u16> {
        // Android opens the logical default. A guessed physical device can
        // supply a label, never the width of this stream.
        if let Some(config) = logical_format {
            return Some(config.channels());
        }
        projection
            .default_device
            .as_ref()
            .filter(|_| !projection.display_device_is_inferred)
            .and_then(|device| device.default_output_config.as_ref())
            .map(|config| config.channels())
    }

    fn build_committed_local_snapshot(state: &DeviceManagerState) -> CommittedLocalDeviceSnapshot {
        let mut devices = state
            .devices
            .values()
            .map(|runtime| runtime.info.clone())
            .collect::<Vec<_>>();
        devices.sort_by(|left, right| left.id.cmp(&right.id));
        let default_projection = Self::build_default_device_projection_snapshot(state);
        let logical_format = if cfg!(target_os = "android") && Self::has_default_projection(state) {
            use cpal::traits::DeviceTrait;
            state
                .default_cpal_device
                .as_ref()
                .and_then(|device| device.default_output_config().ok())
        } else {
            None
        };
        CommittedLocalDeviceSnapshot {
            #[cfg(test)]
            test_ios_logical_default: state.local_audio_session.is_some(),
            output_route_policies: state
                .output_route_policies
                .iter()
                .map(|(id, policy)| {
                    (
                        id.clone(),
                        policy
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .snapshot(),
                    )
                })
                .collect(),
            devices,
            occupancies: Self::local_device_occupancies(state),
            default_occupancy: state.default_occupancy.clone(),
            default_output_channels: Self::default_output_channels(&default_projection, logical_format),
            default_projection,
        }
    }

    pub(super) fn mark_local_enumeration_unavailable(state: &mut DeviceManagerState) {
        state.enumeration_ready = false;
    }

    fn commit_local_snapshot_if_ready(state: &mut DeviceManagerState, publish_change: bool) {
        if !state.enumeration_ready || !state.share_intent_ready {
            return;
        }

        let first_commit = state.committed_local_snapshot.is_none();
        state.committed_local_snapshot = Some(Self::build_committed_local_snapshot(state));
        if state.default_activation.as_ref().is_some_and(|pending| {
            state.local_audio_session.is_some_and(|observation| {
                observation.available && pending.revision.checked_add(1) == Some(observation.revision)
            })
        }) && matches!(
            state.default_route_admission,
            DefaultRouteAdmission::Ready | DefaultRouteAdmission::Unavailable
        ) && let Some(pending) = state.default_activation.take()
        {
            let instance = Self::shared_default_instance(state);
            for reply in pending.replies {
                let _ = reply.send(instance.clone());
            }
        }
        if !first_commit && !publish_change {
            return;
        }
        let db = crate::db::AppDb::get();
        match db.get_all_device_configs() {
            Ok(configs) => {
                let configs: HashMap<_, _> = configs.into_iter().map(|config| (config.id.clone(), config)).collect();
                let snapshot = state
                    .committed_local_snapshot
                    .as_ref()
                    .expect("snapshot just committed");
                #[allow(unused_mut)]
                let mut names: Vec<_> = snapshot
                    .devices
                    .iter()
                    .filter_map(|device| {
                        let name = configs
                            .get(&device.id)
                            .and_then(|config| config.nickname.as_deref())
                            .filter(|name| !name.trim().is_empty())
                            .unwrap_or(&device.name);
                        (name != device.id).then(|| (device.id.clone(), name.to_string()))
                    })
                    .collect();
                #[cfg(target_os = "android")]
                if let Some(device) = snapshot.default_projection.default_device.as_ref()
                    && !snapshot.default_projection.display_device_is_inferred
                {
                    let name = configs
                        .get(DEFAULT_DEVICE_ID)
                        .and_then(|config| config.nickname.as_deref())
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(&device.name);
                    if name != DEFAULT_DEVICE_ID {
                        names.push((DEFAULT_DEVICE_ID.to_string(), name.to_string()));
                    }
                }
                match db.refresh_zone_output_names(None, &names) {
                    Ok(zones) => {
                        if !zones.is_empty()
                            && let Some(sender) = state.emit_sender.clone()
                        {
                            // This event carries no snapshot: a late hint rereads current state.
                            tokio::spawn(async move { sender.devices_changed(()).await });
                        }
                        for zone_id in zones {
                            Self::publish_shared_zone_state(state, &zone_id);
                        }
                    }
                    Err(error) => tracing::warn!(%error, "could not persist local Zone output names"),
                }
            }
            Err(error) => tracing::warn!(%error, "could not read output nicknames for Zone names"),
        }
        if state.ready_notification_pending {
            return;
        }

        let published = state
            .endpoint_server
            .as_ref()
            .is_some_and(|endpoint_server| endpoint_server.notify_committed_snapshot_ready());
        if !published {
            state.ready_notification_pending = true;
        }
    }

    fn committed_local_snapshot(
        state: &DeviceManagerState,
    ) -> Result<CommittedLocalDeviceSnapshot, LocalSnapshotUnavailable> {
        if let Some(snapshot) = state.committed_local_snapshot.as_ref() {
            return Ok(snapshot.clone());
        }
        if !state.share_intent_ready {
            return Err(LocalSnapshotUnavailable::Initializing);
        }
        Err(LocalSnapshotUnavailable::RuntimeUnavailable)
    }

    fn flush_committed_snapshot_ready_notification(state: &mut DeviceManagerState) {
        if !state.ready_notification_pending || state.committed_local_snapshot.is_none() {
            return;
        }
        if state
            .endpoint_server
            .as_ref()
            .is_some_and(|endpoint_server| endpoint_server.notify_committed_snapshot_ready())
        {
            state.ready_notification_pending = false;
        }
    }

    fn build_execution_binding_identity(state: &DeviceManagerState, device_id: &str) -> ExecutionBindingIdentity {
        if device_id == DEFAULT_DEVICE_ID {
            let snapshot = Self::build_default_device_projection_snapshot(state);
            return ExecutionBindingIdentity {
                device_id: device_id.to_string(),
                public_binding_instance_id: snapshot
                    .default_device
                    .as_ref()
                    .map(|device| device.device_instance_id.clone()),
                default_projection_instance_id: snapshot.projection_instance_id,
                occupancy_device_id: snapshot.occupancy_device_id,
                holder_zone_id: snapshot.current_holder_zone_id,
            };
        }

        if let Some(runtime) = state.devices.get(device_id) {
            return ExecutionBindingIdentity {
                device_id: device_id.to_string(),
                public_binding_instance_id: Some(runtime.info.device_instance_id.clone()),
                default_projection_instance_id: None,
                occupancy_device_id: Some(device_id.to_string()),
                holder_zone_id: None,
            };
        }

        if let Some(remote) = state.remote_devices.get(device_id) {
            return ExecutionBindingIdentity {
                device_id: device_id.to_string(),
                public_binding_instance_id: remote.info.device_instance_id.clone(),
                default_projection_instance_id: None,
                occupancy_device_id: Some(device_id.to_string()),
                holder_zone_id: None,
            };
        }

        ExecutionBindingIdentity {
            device_id: device_id.to_string(),
            ..Default::default()
        }
    }

    fn build_runtime_binding_identity(state: &DeviceManagerState, device_id: &str) -> RuntimeBindingIdentity {
        Self::build_execution_binding_identity(state, device_id).to_runtime_binding_identity()
    }

    fn occupancy_for_device(state: &DeviceManagerState, device_id: &str) -> Option<DeviceOccupancy> {
        if device_id == DEFAULT_DEVICE_ID {
            return Self::has_default_projection(state).then(|| state.default_occupancy.clone());
        }
        if let Some(runtime) = state.devices.get(device_id) {
            return Some(runtime.occupancy.clone());
        }
        state
            .remote_devices
            .get(device_id)
            .map(|remote| remote.info.occupancy.clone())
    }

    fn claim_allowed_for_device(state: &DeviceManagerState, device_id: &str) -> Option<bool> {
        if device_id == DEFAULT_DEVICE_ID || state.devices.contains_key(device_id) {
            return Some(true);
        }
        state
            .remote_devices
            .get(device_id)
            .map(|remote| remote.info.claim_allowed)
    }

    fn local_runtime_exclusion(runtime_present: bool, _display_direct_capable: bool) -> Option<ExclusionReason> {
        if !runtime_present {
            Some(ExclusionReason::Unavailable)
        } else {
            None
        }
    }

    fn resolve_device_eligibility(
        state: &DeviceManagerState,
        zone_id: &str,
        device_id: &str,
    ) -> DeviceEligibilityResult {
        let restricted_route_version = Self::output_route_policy(state, device_id)
            .filter(|policy| policy.headphones_disconnected)
            .map(|policy| policy.version);
        let Some(occupancy) = Self::occupancy_for_device(state, device_id) else {
            return DeviceEligibilityResult {
                device_id: device_id.to_string(),
                exclusion_reason: Some(ExclusionReason::Unavailable),
                restricted_route_version,
                ..Default::default()
            };
        };
        let runtime_binding_identity = Self::build_runtime_binding_identity(state, device_id);

        let occupied_by_other = match (state.remote_devices.get(device_id), &state.endpoint_server) {
            (Some(remote), Some(endpoint)) => occupancy.is_occupied_by_other(remote.endpoint_id, endpoint.id()),
            _ => matches!(occupancy, DeviceOccupancy::OccupiedOther { .. }),
        };
        // HW_OCCUPY only authorizes explicit claim/release. Playback checks its
        // HW_CONTROL-backed session below, after resolving the viewer's occupancy.
        let mut exclusion_reason = occupied_by_other.then_some(ExclusionReason::OccupiedOther);

        if exclusion_reason.is_none() {
            exclusion_reason = if device_id == DEFAULT_DEVICE_ID {
                if state.default_local_device.is_none() || state.default_route_admission != DefaultRouteAdmission::Ready
                {
                    Some(ExclusionReason::RuntimeRouteChanged)
                } else {
                    None
                }
            } else if let Some(runtime) = state.devices.get(device_id) {
                Self::local_runtime_exclusion(runtime.local_device.is_some(), runtime.info.direct_capable)
            } else if let Some(remote) = state.remote_devices.get(device_id) {
                if state.unavailable_default_relation(zone_id, device_id).is_some() {
                    Some(ExclusionReason::RemoteDefaultOutputUnavailable)
                } else if !remote.info.enabled
                    || !matches!(
                        remote.info.status,
                        DeviceStatus::Connected | DeviceStatus::Ready | DeviceStatus::Playing
                    )
                {
                    Some(ExclusionReason::Disabled)
                } else if state.remote_relation_quarantine.contains(device_id)
                    || state.remote_relation_mutation_leases.contains_key(device_id)
                {
                    Some(ExclusionReason::LeaseExpired)
                } else if !state
                    .remote_relation_convergence
                    .get(device_id)
                    .is_some_and(|entry| entry.zone_id == zone_id && entry.phase() == RemoteRelationPhase::Active)
                {
                    Some(ExclusionReason::LeaseExpired)
                } else if !Self::remote_endpoint_execution_allowed(state, remote.endpoint_id)
                    && !Self::remote_binding_available_during_recovery(state, device_id)
                {
                    Some(ExclusionReason::PermissionRevoked)
                } else if !state.remote_proxies.contains_key(device_id) {
                    Some(ExclusionReason::RuntimeRouteChanged)
                } else {
                    None
                }
            } else {
                Some(ExclusionReason::Unavailable)
            };
        }

        DeviceEligibilityResult {
            device_id: device_id.to_string(),
            eligible: exclusion_reason.is_none(),
            restricted_route_version,
            exclusion_reason,
            runtime_binding_identity: exclusion_reason.is_none().then_some(runtime_binding_identity),
        }
    }

    fn advance_endpoint_recovery(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
    ) -> bool {
        if let Some(current) = state.remote_recovery_generations.get(&endpoint_id) {
            if *current > recovery_generation {
                return false;
            }
            if *current == recovery_generation {
                return true;
            }
        }

        // An in-flight Resume captured the previous network generation. It
        // cannot commit after this publication, so leave the next verified
        // snapshot free to start a current attempt. Existing sessions, pending
        // attachment and exact release/cleanup owners keep their own lifetimes.
        for entry in state.remote_relation_convergence.values_mut() {
            if entry.relation.owner_endpoint_id == endpoint_id
                && matches!(entry.phase(), RemoteRelationPhase::AwaitingResume { .. })
            {
                entry.recovery.send(RecoveryEvent::Deactivate);
            }
        }

        if let Some(RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
            begin_generation: _,
            observed_owner_epoch,
            reported_owner_epoch,
            cleanup_completed,
        })) = state.remote_runtime_admission.get(&endpoint_id).copied()
        {
            state
                .remote_recovery_generations
                .insert(endpoint_id, recovery_generation);
            if !cleanup_completed {
                Self::schedule_remote_owner_epoch_recovery(
                    state,
                    myself,
                    endpoint_id,
                    recovery_generation,
                    observed_owner_epoch,
                    reported_owner_epoch,
                );
            }
            return true;
        }

        if matches!(
            state.remote_runtime_admission.get(&endpoint_id),
            Some(RuntimeAdmissionState::Ready)
                | Some(RuntimeAdmissionState::AwaitingSnapshot(
                    RuntimeAdmissionBlock::ConnectionRecovery
                ))
        ) {
            state
                .remote_recovery_generations
                .insert(endpoint_id, recovery_generation);
            state.remote_runtime_admission.insert(
                endpoint_id,
                RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::ConnectionRecovery),
            );
            return true;
        }

        Self::stop_remote_endpoint_proxies(state, endpoint_id, "remote endpoint recovery generation advanced");
        state
            .remote_recovery_generations
            .insert(endpoint_id, recovery_generation);
        state.remote_proxy_incarnation_watermarks.retain(|device_id, _| {
            parse_remote_device_id(device_id).and_then(|(candidate, _)| candidate.parse::<EndpointId>().ok())
                != Some(endpoint_id)
        });
        state.remote_runtime_admission.insert(
            endpoint_id,
            RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::RuntimeUnavailable),
        );
        true
    }

    fn endpoint_recovery_is_current(
        state: &DeviceManagerState,
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
    ) -> bool {
        state.remote_enumerate_eligibility.get(&endpoint_id) == Some(&true)
            && state
                .remote_recovery_generations
                .get(&endpoint_id)
                .is_some_and(|current| *current == recovery_generation)
    }

    fn remote_endpoint_execution_allowed(state: &DeviceManagerState, endpoint_id: EndpointId) -> bool {
        state.remote_enumerate_eligibility.get(&endpoint_id) == Some(&true)
            && state
                .remote_control_eligibility
                .get(&endpoint_id)
                .is_some_and(|(allowed, _)| *allowed)
            && state.remote_runtime_admission.get(&endpoint_id) == Some(&RuntimeAdmissionState::Ready)
    }

    fn remote_binding_available_during_recovery(state: &DeviceManagerState, device_id: &str) -> bool {
        let Some(remote) = state.remote_devices.get(device_id) else {
            return false;
        };
        let endpoint_id = remote.endpoint_id;
        if state.remote_runtime_admission.get(&endpoint_id)
            != Some(&RuntimeAdmissionState::AwaitingSnapshot(
                RuntimeAdmissionBlock::ConnectionRecovery,
            ))
            || state.remote_enumerate_eligibility.get(&endpoint_id) != Some(&true)
            || state.remote_relation_quarantine.contains(device_id)
            || state.remote_relation_mutation_leases.contains_key(device_id)
            || !state
                .remote_relation_convergence
                .get(device_id)
                .is_some_and(|relation| {
                    relation.relation.owner_endpoint_id == endpoint_id
                        && relation.phase() == RemoteRelationPhase::Active
                })
        {
            return false;
        }
        let Some((true, revision)) = state.remote_control_eligibility.get(&endpoint_id) else {
            return false;
        };
        state.remote_proxies.get(device_id).is_some_and(|proxy| {
            proxy.control_revision == *revision
                && state.remote_proxy_incarnation_watermarks.get(device_id) == Some(&proxy.incarnation)
                && proxy.actor.get_status() >= ActorStatus::Starting
                && proxy.actor.get_status() < ActorStatus::Draining
        }) && state.established_remote_session(device_id).is_none_or(|session| {
            session.endpoint_id == endpoint_id
                && !session.session_id.is_empty()
                && Some(session.device_instance_id.as_str()) == remote.info.device_instance_id.as_deref()
                && session.share_revision == remote.info.share_revision
        })
    }

    fn remote_proxy_session_is_current(
        state: &DeviceManagerState,
        device_id: &str,
        proxy: &RemoteProxyEntry,
        revision: ControlEligibilityRevision,
    ) -> bool {
        proxy.control_revision == revision
            && state.remote_proxy_incarnation_watermarks.get(device_id) == Some(&proxy.incarnation)
            && proxy.actor.get_status() >= ActorStatus::Starting
            && proxy.actor.get_status() < ActorStatus::Draining
    }

    fn has_current_remote_device_session(state: &DeviceManagerState, endpoint_id: EndpointId) -> bool {
        let Some((true, revision)) = state.remote_control_eligibility.get(&endpoint_id).copied() else {
            return false;
        };
        state.remote_devices.iter().any(|(device_id, entry)| {
            entry.endpoint_id == endpoint_id
                && (Self::remote_endpoint_execution_allowed(state, endpoint_id)
                    || Self::remote_binding_available_during_recovery(state, device_id))
                && (state.established_remote_session(device_id).is_some_and(|session| {
                    session.endpoint_id == endpoint_id
                        && !session.session_id.is_empty()
                        && Some(session.device_instance_id.as_str()) == entry.info.device_instance_id.as_deref()
                        && session.share_revision == entry.info.share_revision
                }) || state
                    .remote_proxies
                    .get(device_id)
                    .is_some_and(|proxy| Self::remote_proxy_session_is_current(state, device_id, proxy, revision)))
        })
    }

    fn stop_remote_endpoint_proxies(
        state: &mut DeviceManagerState,
        endpoint_id: EndpointId,
        reason: &str,
    ) -> Vec<DeviceId> {
        Self::deactivate_remote_relations_for_endpoint(state, endpoint_id);
        let ids: Vec<DeviceId> = state
            .remote_proxies
            .keys()
            .filter(|device_id| {
                state
                    .remote_devices
                    .get(*device_id)
                    .is_some_and(|entry| entry.endpoint_id == endpoint_id)
            })
            .cloned()
            .collect();
        for device_id in &ids {
            if let Some(proxy) = state.remote_proxies.remove(device_id) {
                proxy.actor.stop(Some(reason.to_string()));
            }
        }
        ids
    }

    fn forget_terminated_remote_proxy(state: &mut DeviceManagerState, actor_id: ractor::ActorId) {
        let device_id = state
            .remote_proxies
            .iter()
            .find(|(_, proxy)| proxy.actor.get_id() == actor_id)
            .map(|(device_id, _)| device_id.clone());
        if let Some(device_id) = device_id {
            state.remote_proxies.remove(&device_id);
            Self::deactivate_remote_relation(state, &device_id);
        }
    }

    fn mark_remote_runtime_unavailable_state(
        state: &mut DeviceManagerState,
        endpoint_id: EndpointId,
        block: RuntimeAdmissionBlock,
        stop_reason: &str,
    ) {
        state
            .remote_runtime_admission
            .insert(endpoint_id, RuntimeAdmissionState::AwaitingSnapshot(block));
        let stopped = Self::stop_remote_endpoint_proxies(state, endpoint_id, stop_reason);
        if !stopped.is_empty()
            && let Some(zone_manager) = &state.zone_manager
        {
            let removed = stopped
                .into_iter()
                .map(|device_id| (device_id, DeviceLostReason::RemoteRuntimeUnavailable))
                .collect();
            if let Err(error) = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                removed,
                added: vec![],
                fenced_zone_lifetimes: HashMap::new(),
            }) {
                tracing::error!(endpoint_id = %endpoint_id, error = %error, "failed to publish remote runtime unavailable");
            }
        }
    }

    fn schedule_remote_owner_epoch_recovery(
        state: &DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        observed_owner_epoch: Option<u64>,
        reported_owner_epoch: u64,
    ) {
        match (
            state.endpoint_server.as_ref(),
            state.remote_permission_authority_stamps.get(&endpoint_id).copied(),
        ) {
            (Some(endpoint_server), Some(authority_stamp)) => {
                let endpoint_server = endpoint_server.clone();
                let device_manager = myself.clone();
                tokio::spawn(async move {
                    let cleanup_completed = endpoint_server
                        .recover_endpoint_owner_epoch(
                            endpoint_id,
                            recovery_generation,
                            authority_stamp,
                            reported_owner_epoch,
                        )
                        .await;
                    if let Err(error) = device_manager.cast(DeviceManagerMessage::CompleteRemoteOwnerEpochRecovery {
                        endpoint_id,
                        recovery_generation,
                        authority_stamp,
                        observed_owner_epoch,
                        reported_owner_epoch,
                        cleanup_completed,
                    }) {
                        tracing::warn!(
                            endpoint_id = %endpoint_id,
                            recovery_generation = recovery_generation.0,
                            reported_owner_epoch,
                            cleanup_completed,
                            error = %error,
                            "owner-epoch narrow cleanup result could not re-enter DeviceManager"
                        );
                    }
                });
            }
            (None, _) => tracing::warn!(
                endpoint_id = %endpoint_id,
                recovery_generation = recovery_generation.0,
                reported_owner_epoch,
                "owner-epoch recovery cannot start without EndpointServer; runtime remains unavailable"
            ),
            (_, None) => tracing::warn!(
                endpoint_id = %endpoint_id,
                recovery_generation = recovery_generation.0,
                reported_owner_epoch,
                "owner-epoch recovery cannot start without current authority stamp; runtime remains unavailable"
            ),
        }
    }

    fn begin_remote_owner_epoch_recovery(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        reported_owner_epoch: u64,
        stop_reason: &str,
    ) -> bool {
        if state.remote_recovery_generations.get(&endpoint_id) != Some(&recovery_generation) {
            return false;
        }
        let observed_owner_epoch = state
            .remote_snapshot_cursors
            .get(&endpoint_id)
            .map(|cursor| cursor.owner_epoch);
        Self::mark_remote_runtime_unavailable_state(
            state,
            endpoint_id,
            RuntimeAdmissionBlock::OwnerEpochRecovery {
                begin_generation: recovery_generation,
                observed_owner_epoch,
                reported_owner_epoch,
                cleanup_completed: false,
            },
            stop_reason,
        );
        Self::schedule_remote_owner_epoch_recovery(
            state,
            myself,
            endpoint_id,
            recovery_generation,
            observed_owner_epoch,
            reported_owner_epoch,
        );
        true
    }

    fn remote_callback_endpoint_id(state: &DeviceManagerState, device_id: &DeviceId) -> Option<EndpointId> {
        state
            .remote_devices
            .get(device_id)
            .map(|entry| entry.endpoint_id)
            .or_else(|| {
                parse_remote_device_id(device_id).and_then(|(endpoint_id, _)| endpoint_id.parse::<EndpointId>().ok())
            })
    }

    fn wake_remote_relations_for_endpoint(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
    ) {
        Self::wake_remote_relations(state, myself, endpoint_id, None);
    }

    fn wake_remote_relations(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
        only_device: Option<&str>,
    ) {
        if state.remote_runtime_admission.get(&endpoint_id) != Some(&RuntimeAdmissionState::Ready)
            || !state
                .remote_control_eligibility
                .get(&endpoint_id)
                .is_some_and(|(allowed, _)| *allowed)
        {
            return;
        }
        let Some(endpoint_server) = state.endpoint_server.clone() else {
            return;
        };
        for (device_id, entry) in &mut state.remote_relation_convergence {
            if entry.relation.owner_endpoint_id == endpoint_id
                && only_device.is_none_or(|selected| selected == device_id)
            {
                entry.recovery.send(RecoveryEvent::Wake);
            }
        }
        let previous_wake_revision = state
            .remote_relation_wake_revisions
            .get(&endpoint_id)
            .copied()
            .unwrap_or_default();
        let awaiting_resume_count = state
            .remote_relation_convergence
            .values()
            .filter(|entry| {
                entry.relation.owner_endpoint_id == endpoint_id
                    && matches!(entry.phase(), RemoteRelationPhase::AwaitingResume { .. })
            })
            .count();
        let wake_revision = if awaiting_resume_count > 0 {
            let Some(wake_revision) = state.remote_relation_wake_revisions.get(&endpoint_id).copied() else {
                tracing::error!(
                    endpoint_id = %endpoint_id,
                    awaiting_resume_count,
                    "Remote relation resume is in flight without an endpoint wake revision"
                );
                return;
            };
            // A wake does not replace an AwaitingResume attempt. Keep the
            // endpoint revision stable so duplicate startup/reconnect
            // snapshots cannot invalidate the only request that may converge.
            tracing::debug!(
                event = "remote_relation_wake_coalesced_with_inflight_resume",
                endpoint_id = %endpoint_id,
                previous_wake_revision,
                wake_revision,
                awaiting_resume_count,
                "Coalesced remote relation wake with in-flight resume requests"
            );
            wake_revision
        } else {
            match state.advance_remote_relation_wake_revision(endpoint_id) {
                Ok(wake_revision) => wake_revision,
                Err(detached_sessions) => {
                    Self::release_detached_remote_sessions(detached_sessions);
                    return;
                }
            }
        };
        if let Some(zone_manager) = state.zone_manager.clone() {
            for (zone_id, device_id, attach_token) in state.awaiting_remote_relation_attaches(endpoint_id) {
                if only_device.is_some_and(|selected| selected != device_id) {
                    continue;
                }
                Self::schedule_remote_relation_attach(
                    state,
                    myself.clone(),
                    zone_manager.clone(),
                    zone_id,
                    device_id,
                    attach_token,
                );
            }
        }
        let device_ids: Vec<DeviceId> = state
            .remote_relation_convergence
            .iter()
            .filter(|(_, entry)| {
                entry.relation.owner_endpoint_id == endpoint_id && entry.phase() == RemoteRelationPhase::Inactive
            })
            .map(|(device_id, _)| device_id.clone())
            .filter(|device_id| only_device.is_none_or(|selected| selected == device_id))
            .collect();

        for device_id in device_ids {
            let instance = state
                .remote_devices
                .get(&device_id)
                .and_then(|entry| entry.info.device_instance_id.clone());
            let explicit_prepare = instance.is_none()
                && state.has_current_default_preparation(&device_id)
                && state
                    .remote_relation_convergence
                    .get(&device_id)
                    .is_some_and(|entry| state.unavailable_default_relation(&entry.zone_id, &device_id).is_some());
            let Some(instance_id) = instance.or_else(|| explicit_prepare.then(String::new)) else {
                continue;
            };
            let Some(attempt) =
                state.begin_remote_relation_resume(&device_id, endpoint_id, &instance_id, wake_revision)
            else {
                continue;
            };
            let Some((_, remote_device_id)) = parse_remote_device_id(&device_id) else {
                let _ = state.complete_remote_relation_retryable(attempt);
                continue;
            };
            let request = lianyin_share::structs::request::DeviceSessionRequest {
                zone_target: Some(lianyin_share::structs::zone_control::ZoneTarget {
                    zone_id: attempt.zone_id.clone(),
                    host_endpoint_id: endpoint_server.id(),
                }),
                zone_join: None,
                mode: if explicit_prepare {
                    lianyin_share::structs::request::DeviceSessionRequestMode::ExplicitResume {
                        share_revision: attempt.relation.share_revision,
                        resume_epoch_token: attempt.relation.resume_epoch_token.clone(),
                        captured_grant_epoch: attempt.relation.captured_grant_epoch,
                    }
                } else {
                    lianyin_share::structs::request::DeviceSessionRequestMode::AutomaticResume {
                        share_revision: attempt.relation.share_revision,
                        resume_epoch_token: attempt.relation.resume_epoch_token.clone(),
                        captured_grant_epoch: attempt.relation.captured_grant_epoch,
                    }
                },
                stable_device_id: remote_device_id.to_string(),
                device_instance_id: instance_id,
            };
            Self::schedule_zone_output_resume(myself.clone(), endpoint_server.clone(), attempt, request);
        }
    }

    async fn dispatch_remote_relation_resume_completion(
        actor: ActorRef<DeviceManagerMessage>,
        completion: DeviceManagerMessage,
    ) {
        // AutomaticResume may return a session already owned by a successor.
        // An undelivered response is not a provisional-session release grant.
        // Leave unclaimed sessions to Owner's same-endpoint reconciliation.
        let _ = actor.cast(completion);
    }

    pub(crate) fn classify_remote_relation_resume_result(
        result: std::result::Result<
            lianyin_share::structs::request::DeviceSessionResponse,
            crate::endpoint_client::DeviceSessionRequestError,
        >,
    ) -> RemoteRelationResumeOutcome {
        match result {
            Ok(lianyin_share::structs::request::DeviceSessionResponse::ResumeEstablished {
                session_id,
                share_revision,
                prepared_output,
            }) => RemoteRelationResumeOutcome::Established {
                session_id,
                share_revision,
                prepared_output,
            },
            Err(crate::endpoint_client::DeviceSessionRequestError::Rejected(rejected)) => {
                RemoteRelationResumeOutcome::Rejected(rejected)
            }
            Err(error) if error.rejects_zone_target() => RemoteRelationResumeOutcome::ProviderUpgradeRequired,
            Ok(_) | Err(_) => RemoteRelationResumeOutcome::Retryable,
        }
    }

    async fn complete_remote_relation_established(
        state: &mut DeviceManagerState,
        mut attempt: RemoteRelationResumeAttempt,
        session_id: String,
        share_revision: u64,
        prepared_output: Option<lianyin_share::structs::request::PreparedDefaultOutput>,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
    ) -> Option<(ZoneId, DeviceId, uuid::Uuid)> {
        let device_id = attempt.relation.stable_device_id.clone();
        let zone_id = attempt.zone_id.clone();
        if let Some(output) = prepared_output.as_ref() {
            if share_revision != attempt.relation.share_revision
                || !state.remote_relation_attempt_is_current(&attempt)
                || !state.has_current_default_preparation(&device_id)
                || !state.accept_prepared_default_output(&attempt.relation, output)
            {
                return None;
            }
            attempt.device_instance_id.clone_from(&output.device_instance_id);
        }
        let response = lianyin_share::structs::request::DeviceSessionResponse::ResumeEstablished {
            session_id,
            share_revision,
            prepared_output,
        };
        if state.complete_remote_relation_resume(attempt, response, release_capability.clone()) {
            let attach_token = state
                .remote_relation_attach_token(&device_id)
                .expect("successful resume installs an attach token");
            return Some((zone_id, device_id, attach_token));
        }
        // A stale response can name the new ExplicitBind session, including
        // before its local registration. Only accepted local ownership permits
        // retirement; the response's exact ID alone is insufficient evidence.
        None
    }

    fn schedule_remote_relation_attach(
        state: &mut DeviceManagerState,
        device_manager: ActorRef<DeviceManagerMessage>,
        zone_manager: ActorRef<ZoneManagerMessage>,
        zone_id: ZoneId,
        device_id: DeviceId,
        attach_token: uuid::Uuid,
    ) {
        let Some(entry) = state.remote_relation_convergence.get_mut(&device_id) else {
            return;
        };
        if entry.phase() != (RemoteRelationPhase::AwaitingAttach { attach_token })
            || !entry.recovery.send(RecoveryEvent::Attach).attach
        {
            return;
        }
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let enqueued = zone_manager
            .cast(ZoneManagerMessage::AddDeviceToZone {
                zone_id: zone_id.clone(),
                device_id: device_id.clone(),
                reply: ractor::RpcReplyPort::from(reply_tx),
            })
            .is_ok();
        tracing::debug!(event = "remote_relation_attach_started", %attach_token, zone_id = %zone_id, enqueued,
            "Remote relation attachment scheduled");
        tokio::spawn(async move {
            let succeeded = enqueued
                && tokio::time::timeout(std::time::Duration::from_secs(10), reply_rx)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_some_and(|result| result.is_ok());
            let _ = device_manager.cast(DeviceManagerMessage::CompleteRemoteRelationAttach {
                device_id,
                attach_token,
                succeeded,
            });
        });
    }

    fn schedule_remote_relation_authority_reconcile(state: &DeviceManagerState, zone_id: ZoneId, device_id: DeviceId) {
        let Some(zone_manager) = state.zone_manager.clone() else {
            tracing::warn!("post-attach Zone authority reconcile skipped because ZoneManager is unavailable");
            return;
        };
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if zone_manager
            .cast(ZoneManagerMessage::ReconcileAttachedDevice {
                zone_id,
                device_id,
                reply: ractor::RpcReplyPort::from(reply_tx),
            })
            .is_err()
        {
            tracing::warn!("post-attach Zone authority reconcile could not be enqueued");
            return;
        }
        tokio::spawn(async move {
            let succeeded = tokio::time::timeout(std::time::Duration::from_secs(10), reply_rx)
                .await
                .ok()
                .and_then(Result::ok)
                .is_some_and(|result| result.is_ok());
            if !succeeded {
                tracing::warn!("post-attach Zone authority reconcile did not complete successfully");
            }
        });
    }

    async fn compensate_detached_remote_session<F, Fut, E>(release: F)
    where
        F: Fn() -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::result::Result<(), E>> + Send + 'static,
        E: Send + 'static,
    {
        if release().await.is_ok() {
            return;
        }
        tokio::spawn(async move {
            for _ in 0..4 {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                if release().await.is_ok() {
                    return;
                }
            }
            tracing::warn!("detached remote session release compensation exhausted");
        });
    }

    fn release_detached_remote_sessions(sessions: Vec<EstablishedRemoteDeviceSession>) {
        for session in sessions {
            tokio::spawn(async move {
                Self::compensate_detached_remote_session(move || {
                    let release_capability = session.release_capability.clone();
                    let session_id = session.session_id.clone();
                    async move { release_capability.release(&session_id).await }
                })
                .await;
            });
        }
    }

    fn deactivate_remote_relations_for_endpoint(state: &mut DeviceManagerState, endpoint_id: EndpointId) {
        let sessions = state.deactivate_remote_relations_for_endpoint(endpoint_id);
        Self::release_detached_remote_sessions(sessions);
    }

    fn deactivate_remote_relation(state: &mut DeviceManagerState, device_id: &str) {
        let sessions = state.deactivate_remote_relation(device_id).into_iter().collect();
        Self::release_detached_remote_sessions(sessions);
    }

    fn notify_recovered_remote_bindings(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
    ) {
        let Some((true, revision)) = state.remote_control_eligibility.get(&endpoint_id) else {
            return;
        };
        let revision = *revision;
        state.rearm_recovering_session_releases(endpoint_id);
        Self::schedule_remote_session_release_retries(myself.clone(), state);
        let bindings = state
            .remote_proxies
            .iter()
            .filter_map(|(device_id, proxy)| {
                (proxy.control_revision == revision
                    && state
                        .remote_devices
                        .get(device_id)
                        .is_some_and(|entry| entry.endpoint_id == endpoint_id))
                .then(|| (device_id.clone(), proxy.actor.get_id()))
            })
            .collect::<Vec<_>>();
        if !bindings.is_empty()
            && let Some(manager) = &state.zone_manager
        {
            let _ = manager.cast(ZoneManagerMessage::RemoteBindingsRecovered { bindings });
        }
    }

    async fn apply_endpoint_recovery(
        state: &mut DeviceManagerState,
        myself: &ActorRef<DeviceManagerMessage>,
        endpoint_id: EndpointId,
        client_name: String,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        snapshot: GetOutputDevicesResponse,
    ) -> EndpointRecoveryApply {
        if state.remote_recovery_generations.get(&endpoint_id) != Some(&recovery_generation) {
            tracing::info!(
                event = "remote_device_snapshot_discarded",
                endpoint_id = %endpoint_id,
                reason = "generation_changed",
                recovery_generation = recovery_generation.0,
                current_generation = ?state.remote_recovery_generations.get(&endpoint_id),
                admission = ?state.remote_runtime_admission.get(&endpoint_id),
                incoming_owner_epoch = snapshot.owner_epoch,
                incoming_sequence = snapshot.sequence,
                current_cursor = ?state.remote_snapshot_cursors.get(&endpoint_id),
                "remote device snapshot not applied"
            );
            return EndpointRecoveryApply::StaleGeneration;
        }
        if state.remote_enumerate_eligibility.get(&endpoint_id) != Some(&true)
            || state.remote_permission_authority_stamps.get(&endpoint_id) != Some(&authority_stamp)
        {
            tracing::info!(
                event = "remote_device_snapshot_discarded",
                endpoint_id = %endpoint_id,
                reason = "authority_changed",
                recovery_generation = recovery_generation.0,
                current_generation = ?state.remote_recovery_generations.get(&endpoint_id),
                admission = ?state.remote_runtime_admission.get(&endpoint_id),
                incoming_owner_epoch = snapshot.owner_epoch,
                incoming_sequence = snapshot.sequence,
                current_cursor = ?state.remote_snapshot_cursors.get(&endpoint_id),
                "remote device snapshot not applied"
            );
            return EndpointRecoveryApply::StaleAuthority;
        }
        if state.remote_runtime_admission.get(&endpoint_id)
            == Some(&RuntimeAdmissionState::AwaitingSnapshot(
                RuntimeAdmissionBlock::SessionInvalid,
            ))
        {
            tracing::info!(
                event = "remote_device_snapshot_discarded",
                endpoint_id = %endpoint_id,
                reason = "session_invalid_requires_revalidation",
                recovery_generation = recovery_generation.0,
                current_generation = ?state.remote_recovery_generations.get(&endpoint_id),
                admission = ?state.remote_runtime_admission.get(&endpoint_id),
                incoming_owner_epoch = snapshot.owner_epoch,
                incoming_sequence = snapshot.sequence,
                current_cursor = ?state.remote_snapshot_cursors.get(&endpoint_id),
                "remote device snapshot not applied"
            );
            return EndpointRecoveryApply::SessionRevalidationRequired;
        }

        let incoming_cursor = RemoteSnapshotCursor {
            owner_epoch: snapshot.owner_epoch,
            sequence: snapshot.sequence,
        };
        let admission_before = state.remote_runtime_admission.get(&endpoint_id).copied();
        if let Some(RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
            begin_generation,
            observed_owner_epoch,
            reported_owner_epoch,
            cleanup_completed,
        })) = admission_before
            && (!cleanup_completed
                || match observed_owner_epoch {
                    Some(observed) => incoming_cursor.owner_epoch <= observed,
                    None => recovery_generation <= begin_generation,
                }
                || incoming_cursor.owner_epoch < reported_owner_epoch)
        {
            tracing::info!(
                event = "remote_device_snapshot_discarded",
                endpoint_id = %endpoint_id,
                reason = "owner_epoch_recovery_pending",
                recovery_generation = recovery_generation.0,
                current_generation = ?state.remote_recovery_generations.get(&endpoint_id),
                admission = ?state.remote_runtime_admission.get(&endpoint_id),
                incoming_owner_epoch = snapshot.owner_epoch,
                incoming_sequence = snapshot.sequence,
                current_cursor = ?state.remote_snapshot_cursors.get(&endpoint_id),
                "remote device snapshot not applied"
            );
            return EndpointRecoveryApply::StaleCursor;
        }
        let current_cursor = state.remote_snapshot_cursors.get(&endpoint_id).copied();
        let same_cursor = current_cursor == Some(incoming_cursor);
        let admission_closed = admission_before != Some(RuntimeAdmissionState::Ready);
        let rebuild_runtime = admission_closed
            && admission_before
                != Some(RuntimeAdmissionState::AwaitingSnapshot(
                    RuntimeAdmissionBlock::ConnectionRecovery,
                ));
        if current_cursor.is_some()
            && !same_cursor
            && !should_apply_remote_snapshot(current_cursor, incoming_cursor.owner_epoch, incoming_cursor.sequence)
        {
            tracing::info!(
                event = "remote_device_snapshot_discarded",
                endpoint_id = %endpoint_id,
                reason = "older_cursor",
                recovery_generation = recovery_generation.0,
                current_generation = ?state.remote_recovery_generations.get(&endpoint_id),
                admission = ?state.remote_runtime_admission.get(&endpoint_id),
                incoming_owner_epoch = snapshot.owner_epoch,
                incoming_sequence = snapshot.sequence,
                current_cursor = ?state.remote_snapshot_cursors.get(&endpoint_id),
                "remote device snapshot not applied"
            );
            return EndpointRecoveryApply::StaleCursor;
        }
        if same_cursor && !admission_closed {
            // A fresh verified GET can have an unchanged roster version. Do not
            // reapply its payload, but deliver its communication fact to the old owner.
            Self::notify_recovered_remote_bindings(state, myself, endpoint_id);
            return EndpointRecoveryApply::StaleCursor;
        }

        let old_ids: HashSet<DeviceId> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
            .map(|(device_id, _)| device_id.clone())
            .collect();
        let logical_default_id = make_remote_device_id(&endpoint_id, DEFAULT_DEVICE_ID);
        let old_instance_ids: HashMap<DeviceId, Option<String>> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
            .map(|(device_id, entry)| (device_id.clone(), entry.info.device_instance_id.clone()))
            .collect();
        let old_claimed_by_self_ids: HashSet<DeviceId> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| {
                entry.endpoint_id == endpoint_id
                    && matches!(
                        (&state.endpoint_server, &entry.info.occupancy),
                        (Some(endpoint_server), DeviceOccupancy::OccupiedOther { owner_endpoint, .. })
                            if *owner_endpoint == endpoint_server.id()
                    )
            })
            .map(|(device_id, _)| device_id.clone())
            .collect();

        let owner_epoch_grew = current_cursor.is_some_and(|current| incoming_cursor.owner_epoch > current.owner_epoch);
        let old_delays: HashMap<_, _> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
            .map(|(id, entry)| (id.clone(), entry.info.delay_ms))
            .collect();
        let old_route_policies: HashMap<_, _> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
            .map(|(id, entry)| (id.clone(), entry.info.output_route_policy))
            .collect();
        let mut new_ids = old_ids.clone();
        let mut new_instance_ids = old_instance_ids.clone();
        if !same_cursor {
            new_ids.clear();
            new_instance_ids.clear();
            let default_id = make_remote_device_id(&endpoint_id, DEFAULT_DEVICE_ID);
            let preserve_prepared = state
                .prepared_default_output_cursors
                .get(&endpoint_id)
                .is_some_and(|prepared| {
                    prepared.owner_epoch == incoming_cursor.owner_epoch && prepared.sequence > incoming_cursor.sequence
                });
            if preserve_prepared {
                if let Some(current) = state.remote_devices.get(&default_id) {
                    new_ids.insert(default_id.clone());
                    new_instance_ids.insert(default_id.clone(), current.info.device_instance_id.clone());
                }
            } else {
                state.prepared_default_output_cursors.remove(&endpoint_id);
            }
            state
                .remote_devices
                .retain(|id, entry| entry.endpoint_id != endpoint_id || (preserve_prepared && id == &default_id));
            for device in snapshot.devices {
                let global_id = make_remote_device_id(&endpoint_id, &device.id);
                if preserve_prepared && global_id == default_id {
                    continue;
                }
                new_ids.insert(global_id.clone());
                new_instance_ids.insert(global_id.clone(), device.device_instance_id.clone());
                state.remote_devices.insert(
                    global_id,
                    RemoteDeviceEntry {
                        info: device,
                        endpoint_id,
                        client_name: client_name.clone(),
                    },
                );
            }
            state.remote_snapshot_cursors.insert(endpoint_id, incoming_cursor);
            let names: Vec<_> = state
                .remote_devices
                .iter()
                .filter_map(|(id, entry)| {
                    if entry.endpoint_id != endpoint_id {
                        return None;
                    }
                    let device = &entry.info;
                    let name = device
                        .nickname
                        .as_deref()
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or(&device.name);
                    (name != device.id).then(|| (id.clone(), name.to_string()))
                })
                .collect();
            match crate::db::AppDb::get().refresh_zone_output_names(Some(endpoint_id), &names) {
                Ok(zones) => {
                    for zone_id in zones {
                        Self::publish_shared_zone_state(state, &zone_id);
                    }
                }
                Err(error) => tracing::warn!(%error, "could not persist remote Zone output names"),
            }
        }

        let replacement_ids: HashSet<DeviceId> = old_ids
            .intersection(&new_ids)
            .filter(|device_id| {
                let default_became_available = parse_remote_device_id(device_id)
                    .is_some_and(|(_, stable)| stable == DEFAULT_DEVICE_ID)
                    && old_instance_ids.get(*device_id).is_some_and(Option::is_none)
                    && new_instance_ids.get(*device_id).is_some_and(Option::is_some);
                owner_epoch_grew
                    || (!default_became_available
                        && old_instance_ids.get(*device_id) != new_instance_ids.get(*device_id))
            })
            .cloned()
            .collect();
        let reclaimed_ids: HashSet<DeviceId> = old_claimed_by_self_ids
            .iter()
            .filter(|device_id| new_ids.contains(*device_id))
            .filter(|device_id| !replacement_ids.contains(*device_id))
            .filter(|device_id| {
                state
                    .remote_devices
                    .get(*device_id)
                    .is_some_and(|entry| matches!(entry.info.occupancy, DeviceOccupancy::Free))
            })
            .cloned()
            .collect();

        let mut removed_by_id = HashMap::<DeviceId, DeviceLostReason>::new();
        let mut added = Vec::<DeviceId>::new();
        if rebuild_runtime {
            let reason = match admission_before {
                Some(RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::SessionInvalid)) => {
                    DeviceLostReason::RemoteSessionInvalid
                }
                _ => DeviceLostReason::RemoteRuntimeUnavailable,
            };
            removed_by_id.extend(old_ids.iter().cloned().map(|device_id| (device_id, reason.clone())));
            added.extend(new_ids.iter().cloned());
        } else {
            removed_by_id.extend(old_ids.difference(&new_ids).cloned().map(|device_id| {
                let reason = if old_claimed_by_self_ids.contains(&device_id) {
                    DeviceLostReason::RemoteSessionInvalid
                } else {
                    DeviceLostReason::RemoteDeviceGone
                };
                (device_id, reason)
            }));
            removed_by_id.extend(replacement_ids.iter().cloned().map(|device_id| {
                let reason = if owner_epoch_grew {
                    DeviceLostReason::RemoteSessionInvalid
                } else if state
                    .remote_relation_convergence
                    .get(&device_id)
                    .is_some_and(|entry| state.unavailable_default_relation(&entry.zone_id, &device_id).is_some())
                {
                    DeviceLostReason::RemoteDefaultOutputUnavailable
                } else {
                    DeviceLostReason::RemoteDeviceGone
                };
                (device_id, reason)
            }));
            removed_by_id.extend(
                reclaimed_ids
                    .iter()
                    .cloned()
                    .map(|device_id| (device_id, DeviceLostReason::RemoteSessionInvalid)),
            );
            added.extend(new_ids.difference(&old_ids).cloned());
            added.extend(replacement_ids.iter().cloned());
            added.extend(
                old_ids
                    .intersection(&new_ids)
                    .filter(|id| {
                        parse_remote_device_id(id).is_some_and(|(_, stable)| stable == DEFAULT_DEVICE_ID)
                            && old_instance_ids.get(*id).is_some_and(Option::is_none)
                            && new_instance_ids.get(*id).is_some_and(Option::is_some)
                    })
                    .cloned(),
            );
        }

        let stop_ids: Vec<DeviceId> = if rebuild_runtime {
            old_ids.iter().cloned().collect()
        } else {
            removed_by_id.keys().cloned().collect()
        };
        // Policy changes isolate/reassess only the output. They do not revoke
        // the remote relation or replace an otherwise current proxy/session.
        for device_id in old_ids.intersection(&new_ids) {
            let previous = old_route_policies.get(device_id).copied().flatten();
            let current = state
                .remote_devices
                .get(device_id)
                .and_then(|entry| entry.info.output_route_policy);
            if previous == current {
                continue;
            }
            if let Some(policy) = current.filter(|policy| policy.headphones_disconnected) {
                removed_by_id
                    .entry(device_id.clone())
                    .or_insert(DeviceLostReason::HeadphonesDisconnected {
                        version: Some(policy.version),
                    });
            } else if previous.is_some_and(|policy| policy.headphones_disconnected)
                && current.is_some_and(|policy| !policy.headphones_disconnected)
            {
                added.push(device_id.clone());
            }
        }
        let changed_delays = old_ids
            .intersection(&new_ids)
            .filter(|id| !rebuild_runtime && !removed_by_id.contains_key(*id))
            .filter_map(|id| {
                let device = &state.remote_devices[id].info;
                if old_delays.get(id) == Some(&device.delay_ms) {
                    return None;
                }
                let relation = state.remote_relation_convergence.get(id)?;
                Some((relation.zone_id.clone(), id.clone(), device.delay_ms))
            })
            .collect::<Vec<_>>();
        for device_id in stop_ids {
            Self::deactivate_remote_relation(state, &device_id);
            if let Some(proxy) = state.remote_proxies.remove(&device_id) {
                proxy
                    .actor
                    .stop(Some("remote endpoint recovery replaced runtime".to_string()));
            }
        }

        let mut removed: Vec<(DeviceId, DeviceLostReason)> = removed_by_id.into_iter().collect();
        removed.sort_by(|left, right| left.0.cmp(&right.0));
        let (direct_zone_added, _relation_resume_wakes) = state.partition_devices_updated_additions(added);
        added = direct_zone_added;
        added.sort();
        added.dedup();
        let needs_zone_event = rebuild_runtime || !removed.is_empty() || !added.is_empty();
        // A newer authoritative snapshot can change display metadata or occupancy
        // without changing device IDs. Keep the existing UI refresh semantics while
        // independently suppressing empty Zone liveness events above.
        let snapshot_committed = !same_cursor;

        let result = if needs_zone_event {
            let closed_state = admission_before
                .filter(|state| {
                    !matches!(
                        state,
                        RuntimeAdmissionState::Ready
                            | RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::ConnectionRecovery)
                    )
                })
                .unwrap_or(RuntimeAdmissionState::AwaitingSnapshot(
                    RuntimeAdmissionBlock::RuntimeUnavailable,
                ));
            state.remote_runtime_admission.insert(endpoint_id, closed_state);
            let cast_result = state
                .zone_manager
                .as_ref()
                .ok_or_else(|| "ZoneManager is unavailable".to_string())
                .and_then(|zone_manager| {
                    zone_manager
                        .cast(ZoneManagerMessage::DevicesUpdated {
                            removed,
                            added,
                            fenced_zone_lifetimes: HashMap::new(),
                        })
                        .map_err(|error| error.to_string())
                });
            match cast_result {
                Ok(()) => {
                    state
                        .remote_runtime_admission
                        .insert(endpoint_id, RuntimeAdmissionState::Ready);
                    EndpointRecoveryApply::Applied
                }
                Err(error) => {
                    tracing::error!(
                        endpoint_id = %endpoint_id,
                        recovery_generation = recovery_generation.0,
                        %error,
                        "endpoint recovery could not enqueue runtime replacement"
                    );
                    EndpointRecoveryApply::ZoneUnavailable
                }
            }
        } else {
            state
                .remote_runtime_admission
                .insert(endpoint_id, RuntimeAdmissionState::Ready);
            EndpointRecoveryApply::Applied
        };

        if snapshot_committed && let Some(emit_sender) = &state.emit_sender {
            emit_sender.devices_changed(()).await;
        }
        if result == EndpointRecoveryApply::Applied {
            if let Some(zones) = &state.zone_manager {
                if !same_cursor
                    && (rebuild_runtime || owner_epoch_grew || !old_ids.contains(&logical_default_id))
                    && state
                        .remote_relation_convergence
                        .get(&logical_default_id)
                        .is_some_and(|entry| {
                            state
                                .unavailable_default_relation(&entry.zone_id, &logical_default_id)
                                .is_some()
                        })
                {
                    // A cold, already bound default has no actor to replace
                    // and no instance for automatic resume. Publish its
                    // standby fact through the ordinary Zone topology path.
                    let _ = zones.cast(ZoneManagerMessage::DevicesUpdated {
                        removed: vec![(logical_default_id, DeviceLostReason::RemoteDefaultOutputUnavailable)],
                        added: Vec::new(),
                        fenced_zone_lifetimes: HashMap::new(),
                    });
                }
                for (zone_id, device_id, delay_ms) in changed_delays {
                    if let Err(error) = zones.cast(ZoneManagerMessage::SetDeviceDelay {
                        zone_id,
                        device_id,
                        delay_ms,
                    }) {
                        tracing::warn!(%error, "remote device delay handoff failed");
                    }
                }
            }
            Self::wake_remote_relations_for_endpoint(state, myself, endpoint_id);
            Self::notify_recovered_remote_bindings(state, myself, endpoint_id);
        }
        result
    }

    fn retire_removed_relation(state: &mut DeviceManagerState, zone_id: &str, device_id: &DeviceId) {
        state.remote_relation_mutation_leases.remove(device_id);
        let proxy_owned = if let Some(proxy) = state.remote_proxies.remove(device_id) {
            proxy
                .actor
                .stop(Some(format!("remote device removed from zone {zone_id}")));
            true
        } else {
            false
        };
        state.remote_relation_convergence.remove(device_id);
        let detached = state.take_established_remote_session(device_id);
        if !proxy_owned {
            Self::release_detached_remote_sessions(detached.into_iter().collect());
        }
    }

    async fn remove_outgoing_remote_endpoint_devices(
        state: &mut DeviceManagerState,
        endpoint_id: EndpointId,
        reason: DeviceLostReason,
    ) {
        Self::deactivate_remote_relations_for_endpoint(state, endpoint_id);
        state.prepared_default_output_cursors.remove(&endpoint_id);
        let removed_ids: Vec<DeviceId> = state
            .remote_devices
            .iter()
            .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &removed_ids {
            state.remote_devices.remove(id);
        }
        for id in &removed_ids {
            if let Some(proxy) = state.remote_proxies.remove(id) {
                proxy.actor.stop(Some(format!("远端代理停止：{reason}")));
            }
        }

        // This projection owns devices we may enumerate/control on the peer.
        // Incoming RemoteSession users belong to DeviceAccessCoordinator's
        // fenced session teardown and exact unregister, not this direction.

        if removed_ids.is_empty() {
            return;
        }
        if let Some(zone_manager) = &state.zone_manager {
            let removed = removed_ids
                .iter()
                .cloned()
                .map(|device_id| (device_id, reason.clone()))
                .collect();
            let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                removed,
                added: vec![],
                fenced_zone_lifetimes: HashMap::new(),
            });
        }
        if let Some(emit_sender) = &state.emit_sender {
            emit_sender.devices_changed(()).await;
        }
    }
}

#[ractor::async_trait]
impl Actor for DeviceManager {
    type Msg = DeviceManagerMessage;
    type State = DeviceManagerState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("DeviceManager 启动");

        let host = cpal::default_host();
        let enumeration = enumerate_physical_devices(&host);
        let enumeration_ready = enumeration.is_ok();
        let enumerated_devices = match enumeration {
            Ok(enumeration) => enumeration,
            Err(error) => {
                tracing::warn!(error = %error, "initial output-device enumeration unavailable");
                HashMap::new()
            }
        };
        let devices: HashMap<DeviceId, DeviceRuntimeInfo> = enumerated_devices
            .into_iter()
            .map(|(device_id, runtime)| (device_id, DeviceManager::build_local_runtime_from_enumeration(runtime)))
            .collect();
        let default_output = match enumerate_default_output(&host) {
            Ok(default_output) => default_output,
            Err(error) => {
                tracing::warn!(error = %error, "initial default output unavailable");
                None
            }
        };
        let default_device_id = default_output.as_ref().map(|default| default.id.clone());
        let default_cpal_device = default_output.as_ref().and_then(|default| {
            DeviceManager::default_output_device_from_descriptor(cfg!(target_os = "windows"), default, |id| {
                devices.get(id).and_then(DeviceRuntimeInfo::cpal_device)
            })
        });
        #[cfg(feature = "sync-kernel")]
        let default_output_route = default_output
            .as_ref()
            .and_then(|default| DeviceManager::default_output_route_from_descriptor(default, &devices, None));
        #[cfg(feature = "sync-kernel")]
        let default_route_ready = default_cpal_device.is_some() && default_output_route.is_some();
        #[cfg(not(feature = "sync-kernel"))]
        let default_route_ready = default_cpal_device.is_some();
        let default_projection_instance_id = default_device_id
            .as_ref()
            .filter(|_| default_route_ready)
            .map(|_| DeviceManager::new_default_projection_instance_id());

        tracing::info!(device_count = devices.len(), ?default_device_id, "枚举设备完成");

        let mut state = DeviceManagerState {
            file_feeds: Default::default(),
            local_audio_session: None,
            default_activation: None,
            #[cfg(test)]
            test_default_activation: None,
            output_route_policies: Default::default(),
            enumeration_ready,
            share_intent_ready: false,
            committed_local_snapshot: None,
            ready_notification_pending: false,
            devices,
            pending_physical_terminations: HashMap::new(),
            default_device_id,
            default_cpal_device,
            #[cfg(feature = "sync-kernel")]
            default_output_route,
            #[cfg(feature = "sync-kernel")]
            default_rebuild_generation: None,
            #[cfg(feature = "sync-kernel")]
            output_route_failure_delivery_outbox: Default::default(),
            default_replacement_replies: Vec::new(),
            default_route_admission: if default_route_ready {
                DefaultRouteAdmission::Ready
            } else {
                DefaultRouteAdmission::Unavailable
            },
            host,
            emit_sender: None,
            default_local_device: None,
            default_local_device_handle: None,
            #[cfg(feature = "sync-kernel")]
            default_local_device_route_generation: None,
            default_projection_instance_id: default_projection_instance_id.clone(),
            default_occupancy: DeviceOccupancy::OccupiedSelf,
            default_route_holder_zone_id: None,
            device_users: HashMap::new(),
            precise_output_reservations: HashMap::new(),
            pending_precise_attaches: HashMap::new(),
            zone_manager: None,
            remote_devices: HashMap::new(),
            remote_snapshot_cursors: HashMap::new(),
            prepared_default_output_cursors: HashMap::new(),
            remote_recovery_generations: HashMap::new(),
            remote_enumerate_eligibility: HashMap::new(),
            remote_control_eligibility: HashMap::new(),
            remote_runtime_admission: HashMap::new(),
            remote_permission_authority_stamps: HashMap::new(),
            remote_proxies: HashMap::new(),
            remote_established_sessions: HashMap::new(),
            remote_relation_convergence: HashMap::new(),
            remote_relation_quarantine: HashSet::new(),
            remote_relation_wake_revisions: HashMap::new(),
            remote_relation_request_generation_watermarks: HashMap::new(),
            remote_relation_mutation_leases: HashMap::new(),
            remote_proxy_incarnation_watermarks: HashMap::new(),
            remote_release_failures: HashMap::new(),
            endpoint_server: None,
            relay_store: None,
            device_access_coordinator: None,
            device_runtime_cleanup_retry_sender: None,
            actor_instance_counter: 0,
            default_local_device_instance_id: None,
        };
        if !enumeration_ready {
            Self::mark_local_enumeration_unavailable(&mut state);
        }
        Ok(state)
    }

    #[tracing::instrument(skip_all, name = "device_manager")]
    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            DeviceManagerMessage::SetEmitSender { emit_sender } => {
                tracing::debug!("DeviceManager: 设置 EmitSender");
                state.emit_sender = Some(emit_sender);
            }

            DeviceManagerMessage::SetDeviceAccessCoordinator {
                device_access_coordinator,
            } => {
                state.device_access_coordinator = Some(device_access_coordinator);
            }
            DeviceManagerMessage::SetDeviceRuntimeCleanupRetrySender { cleanup_retry_sender } => {
                state.device_runtime_cleanup_retry_sender = Some(cleanup_retry_sender);
            }

            DeviceManagerMessage::CommitLocalShareIntentBaseline { reply } => {
                state.share_intent_ready = true;
                Self::commit_local_snapshot_if_ready(state, false);
                let _ = reply.send(());
            }

            DeviceManagerMessage::FlushCommittedSnapshotReadyNotification { reply } => {
                Self::flush_committed_snapshot_ready_notification(state);
                let _ = reply.send(());
            }

            DeviceManagerMessage::GetCommittedLocalDeviceSnapshot(reply) => {
                let _ = reply.send(Self::committed_local_snapshot(state));
            }

            DeviceManagerMessage::ListDevices(reply) => {
                let devices: Vec<AudioDeviceInfo> = state.devices.values().map(|d| d.info.clone()).collect();
                let _ = reply.send(devices);
            }

            DeviceManagerMessage::RefreshDevices => {
                tracing::debug!("DeviceManager: 刷新设备列表");
                Self::retry_output_route_failure_deliveries(state, &myself);
                Self::refresh_devices(state, &myself, DeviceRefreshTrigger::TopologyNotified).await;
            }

            DeviceManagerMessage::ReplaceDefaultOutput {
                zone_id,
                expected_actor_id,
                reply,
            } => {
                if !reply.is_closed() {
                    let needs_rebuild = state.default_route_admission == DefaultRouteAdmission::Ready
                        && state
                            .default_local_device
                            .as_ref()
                            .is_none_or(|actor| actor.get_id() == expected_actor_id);
                    state.default_replacement_replies.push((zone_id, reply));
                    if needs_rebuild {
                        Self::refresh_devices(state, &myself, DeviceRefreshTrigger::OutputInvalidated).await;
                    }
                }
            }

            DeviceManagerMessage::AudioOutputBecameNoisy => {
                Self::handle_audio_output_became_noisy(state, &myself).await;
            }
            DeviceManagerMessage::ReportLocalAudioSession { observation, reply } => {
                Self::report_local_session_observation(state, &myself, observation).await;
                let _ = reply.send(());
            }
            DeviceManagerMessage::PrepareSharedDefaultOutput { reply } => {
                Self::prepare_shared_default_output(state, &myself, reply).await;
            }
            DeviceManagerMessage::SharedDefaultActivationFinished {
                expected_revision,
                observation,
            } => {
                // An older activation cannot settle or replace a newer attempt.
                if state
                    .default_activation
                    .as_ref()
                    .is_some_and(|pending| pending.revision == expected_revision)
                {
                    if let Some(observation) = observation {
                        Self::report_local_session_observation(state, &myself, observation).await;
                    }
                    if state.local_audio_session.is_some_and(|session| {
                        session.available && expected_revision.checked_add(1) == Some(session.revision)
                    }) && matches!(
                        state.default_route_admission,
                        DefaultRouteAdmission::Rebuilding | DefaultRouteAdmission::BlockedTermination
                    ) {
                        // The existing retirement owner will commit its Ready
                        // or Unavailable result. The original RPC stays bounded.
                        return Ok(());
                    }
                    if let Some(pending) = state.default_activation.take() {
                        let instance = Self::shared_default_instance(state);
                        for reply in pending.replies {
                            let _ = reply.send(instance.clone());
                        }
                    }
                }
            }
            DeviceManagerMessage::GetOutputRouteResumeTargets {
                zone_id,
                device_ids,
                may_prepare_default,
                reply,
            } => {
                let targets = device_ids
                    .into_iter()
                    .filter_map(|device_id| {
                        use crate::music_player::types::OutputRouteResumeTarget;
                        if may_prepare_default && state.unavailable_default_relation(&zone_id, &device_id).is_some() {
                            return Some(OutputRouteResumeTarget::UnavailableRemoteDefault(device_id));
                        }
                        let policy = Self::output_route_policy(state, &device_id)?;
                        let remote = device_id.starts_with(helpers::REMOTE_DEVICE_PREFIX);
                        policy.headphones_disconnected.then(|| OutputRouteResumeTarget::Policy {
                            device_id,
                            policy,
                            remote,
                        })
                    })
                    .collect();
                let _ = reply.send(targets);
            }
            DeviceManagerMessage::OutputRoutePolicyChanged { device_id, snapshot } => {
                if state.output_route_policies.get(&device_id).is_some_and(|policy| {
                    policy
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .snapshot()
                        == snapshot
                }) {
                    Self::commit_local_snapshot_if_ready(state, true);
                }
            }
            DeviceManagerMessage::ResumeOutputRoute {
                device_id,
                observed_version,
                expected_actor_id,
                expected_session_id,
                reply,
            } => {
                let current_actor = if device_id == DEFAULT_DEVICE_ID {
                    state.default_local_device.as_ref()
                } else {
                    state
                        .devices
                        .get(&device_id)
                        .and_then(|runtime| runtime.local_device.as_ref())
                };
                if expected_actor_id
                    .is_some_and(|expected| current_actor.is_none_or(|actor| actor.get_id() != expected))
                {
                    let _ = reply.send(None);
                    return Ok(());
                }
                let coordinator = state.device_access_coordinator.clone();
                let session_guard = if let Some(session_id) = expected_session_id {
                    let Some(coordinator) = coordinator.as_ref() else {
                        let _ = reply.send(None);
                        return Ok(());
                    };
                    let sessions = coordinator.device_sessions.lock().await;
                    if !sessions.get(&session_id).is_some_and(|session| {
                        session.device_id == device_id
                            && Some(session.device.get_id()) == expected_actor_id
                            && !matches!(
                                session.state,
                                crate::device_access::DeviceSessionState::Releasing { .. }
                            )
                    }) {
                        let _ = reply.send(None);
                        return Ok(());
                    }
                    Some(sessions)
                } else {
                    None
                };
                if reply.is_closed() {
                    return Ok(());
                }
                let snapshot = state.output_route_policies.get(&device_id).map(|policy| {
                    let mut policy = policy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    policy.resume(observed_version);
                    policy.snapshot()
                });
                drop(session_guard);
                Self::commit_local_snapshot_if_ready(state, snapshot.is_some());
                let _ = reply.send(Some(snapshot.unwrap_or_default()));
            }

            DeviceManagerMessage::GetDefaultDevice(reply) => {
                let device = Self::build_default_device_projection_snapshot(state).default_device;
                let _ = reply.send(device);
            }

            DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot(reply) => {
                let snapshot = Self::build_default_device_projection_snapshot(state);
                let _ = reply.send(snapshot);
            }

            DeviceManagerMessage::GetLocalDeviceOccupancies(reply) => {
                let _ = reply.send(Self::local_device_occupancies(state));
            }

            DeviceManagerMessage::ConfirmSessionRuntimeAbsent { session_id, reply } => {
                // A projected-away actor without join proof can still own output.
                let mut absent = state.pending_physical_terminations.is_empty()
                    && !state.device_users.values().any(|users| {
                        users.iter().any(|user| {
                        matches!(user, DeviceUser::RemoteSession { session_id: current, .. } if current == &session_id)
                    })
                    });
                let mut actors = HashMap::new();
                for actor in state
                    .devices
                    .values()
                    .filter_map(|runtime| runtime.local_device.as_ref())
                    .chain(state.default_local_device.iter())
                {
                    actors.insert(actor.get_id(), actor.clone());
                }
                if absent {
                    for actor in actors.values() {
                        let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                            ractor::call!(actor, |reply| LocalDeviceMessage::ListRemotePipelineSessions { reply })
                        })
                        .await;
                        if !matches!(result, Ok(Ok(sessions)) if !sessions.iter().any(|id| id.as_ref() == session_id.as_str()))
                        {
                            absent = false;
                            break;
                        }
                    }
                }
                let _ = reply.send(absent);
            }

            DeviceManagerMessage::ResolveLocalDeviceRuntime { device_id, reply } => {
                let (actor, occupancy) = if device_id == DEFAULT_DEVICE_ID {
                    (
                        state.default_local_device.clone(),
                        Self::has_default_projection(state).then(|| state.default_occupancy.clone()),
                    )
                } else {
                    (
                        state
                            .devices
                            .get(&device_id)
                            .and_then(|runtime| runtime.local_device.clone()),
                        state.devices.get(&device_id).map(|runtime| runtime.occupancy.clone()),
                    )
                };
                let remote_users = state.device_users.get(&device_id).map_or_else(Vec::new, |users| {
                    users
                        .iter()
                        .filter(|user| matches!(user, DeviceUser::RemoteSession { .. }))
                        .cloned()
                        .collect()
                });
                let _ = reply.send(crate::music_player::types::LocalDeviceRuntimeResolution {
                    actor,
                    occupancy,
                    remote_users,
                });
            }

            DeviceManagerMessage::GetDeviceEligibility {
                zone_id,
                device_ids,

                reply,
            } => {
                let results: Vec<_> = device_ids
                    .iter()
                    .map(|device_id| Self::resolve_device_eligibility(state, &zone_id, device_id))
                    .collect();
                for result in results.iter().filter(|result| !result.eligible) {
                    let device_kind = if result.device_id == DEFAULT_DEVICE_ID {
                        "default"
                    } else if result.device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                        "remote"
                    } else {
                        "physical"
                    };
                    let device_present = if result.device_id == DEFAULT_DEVICE_ID {
                        Self::has_default_projection(state)
                    } else if result.device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                        state.remote_devices.contains_key(&result.device_id)
                    } else {
                        state.devices.contains_key(&result.device_id)
                    };
                    let runtime_actor_present = if result.device_id == DEFAULT_DEVICE_ID {
                        state.default_local_device.is_some()
                    } else if result.device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                        state.remote_proxies.contains_key(&result.device_id)
                    } else {
                        state
                            .devices
                            .get(&result.device_id)
                            .is_some_and(|runtime| runtime.local_device.is_some())
                    };
                    let occupancy_class = match Self::occupancy_for_device(state, &result.device_id) {
                        Some(DeviceOccupancy::Free) => "free",
                        Some(DeviceOccupancy::OccupiedSelf) => "occupied_self",
                        Some(DeviceOccupancy::OccupiedOther { .. }) => "occupied_other",
                        None => "missing",
                    };
                    let direct_capable = if result.device_id == DEFAULT_DEVICE_ID {
                        state
                            .default_device_id
                            .as_deref()
                            .and_then(|device_id| state.devices.get(device_id))
                            .map(|runtime| runtime.info.direct_capable)
                    } else if let Some(runtime) = state.devices.get(&result.device_id) {
                        Some(runtime.info.direct_capable)
                    } else {
                        state
                            .remote_devices
                            .get(&result.device_id)
                            .map(|remote| remote.info.direct_capable)
                    };
                    let physical_admission_available = (device_kind == "physical")
                        .then(|| Self::physical_runtime_admission_available(state, &result.device_id));
                    tracing::info!(
                        event = "device_eligibility_rejected",

                        device_kind,
                        device_present,
                        runtime_actor_present,
                        occupancy_class,
                        ?direct_capable,
                        claim_allowed = ?Self::claim_allowed_for_device(state, &result.device_id),
                        ?physical_admission_available,
                        exclusion_reason = ?result.exclusion_reason,
                        runtime_binding_identity_present = result.runtime_binding_identity.is_some(),
                        "DeviceManager rejected a Zone device eligibility request"
                    );
                }
                let _ = reply.send(results);
            }

            DeviceManagerMessage::AcquirePreciseOutputReservation {
                output_scope,
                runtime_binding_identity,
                execution,
                reply,
            } => {
                let result = Self::acquire_output_slot(state, &runtime_binding_identity, &output_scope, execution)
                    .map(|(reservation, _)| reservation);
                let _ = reply.send(result);
            }

            DeviceManagerMessage::ReconcilePreciseOutputReservationAttempt {
                output_scope,
                runtime_binding_identity,
                execution,
                reply,
            } => {
                let outcome = Self::reconcile_precise_output_reservation_attempt(
                    state,
                    &output_scope,
                    &runtime_binding_identity,
                    execution,
                );
                if let Some(reply) = reply {
                    let _ = reply.send(outcome);
                }
            }

            DeviceManagerMessage::AcquirePendingPreciseOutputReservation { device, attempt, reply } => {
                let key = (attempt.session_id.clone(), attempt.execution);
                let scope_valid = attempt.output_scope.session_id() == attempt.session_id;
                let result = if !scope_valid {
                    Err(ExclusionReason::LeaseExpired)
                } else if let Some(pending) = state.pending_precise_attaches.get(&key) {
                    let canonical_matches = Self::canonical_output_identity(
                        &attempt.runtime_binding_identity,
                        state.default_device_id.as_ref(),
                        cfg!(any(target_os = "android", target_os = "ios")),
                    )
                    .is_some_and(|canonical| canonical == pending.reservation.canonical_output_identity());
                    if pending.attempt == attempt
                        && pending.device.get_id().to_string() == attempt.device_actor_id
                        && canonical_matches
                    {
                        Ok(PendingPreciseReservationAcquire::ExistingAmbiguous(
                            pending.reservation.clone(),
                        ))
                    } else {
                        Err(ExclusionReason::OccupiedOther)
                    }
                } else {
                    Self::acquire_output_slot(
                        state,
                        &attempt.runtime_binding_identity,
                        &attempt.output_scope,
                        attempt.execution,
                    )
                    .map(|(reservation, created)| {
                        state.pending_precise_attaches.insert(
                            key,
                            state::PendingPreciseAttach {
                                device,
                                attempt,
                                reservation: reservation.clone(),
                            },
                        );
                        if created {
                            PendingPreciseReservationAcquire::NewlyCreated(reservation)
                        } else {
                            PendingPreciseReservationAcquire::ExistingAmbiguous(reservation)
                        }
                    })
                };
                let _ = reply.send(result);
            }

            DeviceManagerMessage::CompletePendingPreciseAttach {
                attempt,
                reservation,
                reply,
            } => {
                let key = (attempt.session_id.clone(), attempt.execution);
                let completed = state
                    .pending_precise_attaches
                    .get(&key)
                    .is_some_and(|pending| pending.attempt == attempt && pending.reservation == reservation)
                    && state
                        .precise_output_reservations
                        .get(reservation.output_scope())
                        .is_some_and(|current| current == &reservation)
                    && state.pending_precise_attaches.remove(&key).is_some();
                let _ = reply.send(completed);
            }

            DeviceManagerMessage::ReleasePendingPreciseAttach {
                attempt,
                reservation,
                reply,
            } => {
                let key = (attempt.session_id.clone(), attempt.execution);
                let matches = state
                    .pending_precise_attaches
                    .get(&key)
                    .is_some_and(|pending| pending.attempt == attempt && pending.reservation == reservation);
                let released = if matches {
                    if state
                        .precise_output_reservations
                        .get(reservation.output_scope())
                        .is_some_and(|current| current == &reservation)
                    {
                        state.precise_output_reservations.remove(reservation.output_scope());
                    }
                    state.pending_precise_attaches.remove(&key);
                    true
                } else {
                    false
                };
                let _ = reply.send(released);
            }

            DeviceManagerMessage::InspectPendingPreciseAttach {
                session_id,
                execution,
                device_actor_id,
                device_actor_instance_id,
                reply,
            } => {
                let pending = state
                    .pending_precise_attaches
                    .get(&(session_id, execution))
                    .filter(|pending| {
                        pending.attempt.device_actor_id == device_actor_id
                            && pending.attempt.device_actor_instance_id == device_actor_instance_id
                            && pending.device.get_id().to_string() == device_actor_id
                    })
                    .map(|pending| (pending.attempt.clone(), pending.reservation.clone()));
                let _ = reply.send(pending);
            }

            DeviceManagerMessage::RemoteRendererClockReady {
                endpoint_id,
                ready_sessions,
            } => {
                if let Some((true, revision)) = state.remote_control_eligibility.get(&endpoint_id).copied() {
                    for (device_id, proxy) in &state.remote_proxies {
                        if state
                            .remote_devices
                            .get(device_id)
                            .is_some_and(|device| device.endpoint_id == endpoint_id)
                            && (Self::remote_endpoint_execution_allowed(state, endpoint_id)
                                || Self::remote_binding_available_during_recovery(state, device_id))
                            && Self::remote_proxy_session_is_current(state, device_id, proxy, revision)
                        {
                            let _ = proxy.actor.cast(LocalDeviceMessage::RemoteRendererClockReady {
                                ready_sessions: ready_sessions.clone(),
                            });
                        }
                    }
                }
            }

            DeviceManagerMessage::HasCurrentRemoteDeviceSession { endpoint_id, reply } => {
                let _ = reply.send(Self::has_current_remote_device_session(state, endpoint_id));
            }

            DeviceManagerMessage::ValidatePreciseOutputReservation { reservation, reply } => {
                let result = if !reservation.is_precise() {
                    Err(ExclusionReason::OccupiedOther)
                } else {
                    match state.precise_output_reservations.get(reservation.output_scope()) {
                        Some(current) if current == &reservation => Ok(()),
                        Some(_) => Err(ExclusionReason::OccupiedOther),
                        None => Err(ExclusionReason::LeaseExpired),
                    }
                };
                let _ = reply.send(result);
            }

            DeviceManagerMessage::ReleasePreciseOutputReservation { reservation, reply } => {
                let released = reservation.is_precise()
                    && state
                        .precise_output_reservations
                        .get(reservation.output_scope())
                        .is_some_and(|current| current == &reservation)
                    && state
                        .precise_output_reservations
                        .remove(reservation.output_scope())
                        .is_some();
                if let Some(reply) = reply {
                    let _ = reply.send(released);
                }
            }

            DeviceManagerMessage::HandoffOutputSlotCleanup { handoff, reply } => {
                let output_scope = handoff.reservation.output_scope().clone();
                let owner_kind = match &handoff.teardown_proof {
                    crate::music_player::types::OutputSlotTeardownProof::LocalDevice { .. } => "local_device",
                    crate::music_player::types::OutputSlotTeardownProof::RemoteProxy { .. } => "remote_proxy",
                };
                let outcome = if handoff.reservation.is_precise() {
                    match state.precise_output_reservations.get(&output_scope) {
                        Some(current) if current == &handoff.reservation => {
                            state.precise_output_reservations.remove(&output_scope);
                            OutputSlotCleanupHandoffOutcome::Released
                        }
                        None => OutputSlotCleanupHandoffOutcome::AlreadyReleased,
                        Some(_) => OutputSlotCleanupHandoffOutcome::Stale,
                    }
                } else {
                    OutputSlotCleanupHandoffOutcome::Stale
                };
                tracing::debug!(owner_kind, ?outcome, "resolved output-slot cleanup ownership handoff");
                if let Some(reply) = reply {
                    let _ = reply.send(outcome);
                }
            }

            DeviceManagerMessage::GetDevice { device_id, reply } => {
                let device = if device_id == DEFAULT_DEVICE_ID {
                    Self::build_default_device_projection_snapshot(state).default_device
                } else {
                    state.devices.get(&device_id).map(|d| d.info.clone())
                };
                let _ = reply.send(device);
            }

            DeviceManagerMessage::SetDeviceOccupancy { device_id, occupancy } => {
                if device_id == DEFAULT_DEVICE_ID {
                    let previous_occupancy = state.default_occupancy.clone();
                    let changed = previous_occupancy != occupancy;
                    state.default_occupancy = occupancy.clone();
                    tracing::debug!(device_id, ?occupancy, changed, "更新逻辑默认设备占用状态");
                    Self::handle_default_occupancy_change(state, previous_occupancy, changed).await;
                    Self::commit_local_snapshot_if_ready(state, changed);
                } else if let Some(runtime) = state.devices.get_mut(&device_id) {
                    let changed = runtime.occupancy != occupancy;
                    runtime.occupancy = occupancy.clone();
                    tracing::debug!(device_id, ?occupancy, changed, "更新设备占用状态");
                    if changed && let Some(emit_sender) = &state.emit_sender {
                        emit_sender.devices_changed(()).await;
                    }
                    Self::commit_local_snapshot_if_ready(state, changed);
                } else {
                    tracing::warn!(device_id, ?occupancy, "SetDeviceOccupancy for unknown device");
                }
            }

            DeviceManagerMessage::CompareAndSetDeviceOccupancy {
                device_id,
                expected,
                occupancy,
                reply,
            } => {
                let result = if device_id == DEFAULT_DEVICE_ID {
                    if !Self::has_default_projection(state) {
                        tracing::warn!(
                            device_id,
                            ?occupancy,
                            "CompareAndSetDeviceOccupancy for unknown logical default device"
                        );
                        crate::music_player::types::OccupancyCompareResult::NotFound
                    } else if expected.iter().any(|current| current == &state.default_occupancy) {
                        let previous_occupancy = state.default_occupancy.clone();
                        let changed = previous_occupancy != occupancy;
                        state.default_occupancy = occupancy.clone();
                        tracing::debug!(
                            device_id,
                            ?occupancy,
                            changed,
                            "compare_and_set_device_occupancy updated logical default"
                        );
                        Self::handle_default_occupancy_change(state, previous_occupancy, changed).await;
                        crate::music_player::types::OccupancyCompareResult::Updated
                    } else {
                        crate::music_player::types::OccupancyCompareResult::Mismatch(state.default_occupancy.clone())
                    }
                } else if let Some(runtime) = state.devices.get_mut(&device_id) {
                    if expected.iter().any(|current| current == &runtime.occupancy) {
                        let changed = runtime.occupancy != occupancy;
                        runtime.occupancy = occupancy.clone();
                        tracing::debug!(
                            device_id,
                            ?occupancy,
                            changed,
                            "compare_and_set_device_occupancy updated"
                        );
                        if changed && let Some(emit_sender) = &state.emit_sender {
                            emit_sender.devices_changed(()).await;
                        }
                        crate::music_player::types::OccupancyCompareResult::Updated
                    } else {
                        crate::music_player::types::OccupancyCompareResult::Mismatch(runtime.occupancy.clone())
                    }
                } else {
                    tracing::warn!(device_id, ?occupancy, "CompareAndSetDeviceOccupancy for unknown device");
                    crate::music_player::types::OccupancyCompareResult::NotFound
                };
                if matches!(&result, crate::music_player::types::OccupancyCompareResult::Updated) {
                    Self::commit_local_snapshot_if_ready(state, true);
                }
                let _ = reply.send(result);
            }

            DeviceManagerMessage::GetLocalDevice { device_id, reply } => {
                let previous_default_projection = state.default_projection_instance_id.clone();
                if device_id.starts_with(REMOTE_DEVICE_PREFIX)
                    && state
                        .remote_proxies
                        .get(&device_id)
                        .is_some_and(|proxy| proxy.actor.get_status() >= ActorStatus::Stopping)
                {
                    state.remote_proxies.remove(&device_id);
                }
                let local_device = if device_id == DEFAULT_DEVICE_ID {
                    // 请求默认设备的 LocalDevice
                    Self::get_or_create_default_local_device(state, &myself).await
                } else if device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                    // 请求远程设备的代理 Actor
                    Self::get_or_create_remote_proxy(state, &myself, &device_id).await
                } else {
                    Self::get_or_create_local_device(state, &myself, &device_id).await
                };
                if device_id == DEFAULT_DEVICE_ID && previous_default_projection != state.default_projection_instance_id
                {
                    Self::commit_local_snapshot_if_ready(state, true);
                }
                let _ = reply.send(local_device);
            }

            DeviceManagerMessage::CommitExistingRemoteZoneMembership {
                zone_id,
                relation,
                join_request_id,
                recovery_attempt,
                reply,
            } => {
                if recovery_attempt
                    .as_ref()
                    .is_some_and(|attempt| !state.remote_relation_attempt_is_current(attempt))
                {
                    let _ = reply.send(Ok(None));
                    return Ok(());
                }
                let db = crate::db::AppDb::get();
                let mut resolved = relation.clone();
                resolved.membership = match join_request_id {
                    Some(request_id) => lianyin_share::structs::player_state::RemoteOutputMembership::Member {
                        membership_id: db
                            .zone_control_member(&zone_id, relation.owner_endpoint_id)
                            .map(|member| member.membership_id)
                            .unwrap_or(request_id),
                    },
                    None => lianyin_share::structs::player_state::RemoteOutputMembership::Independent,
                };
                let result = db.commit_remote_zone_relation_if_current(
                    &zone_id,
                    Some(&relation),
                    resolved.clone(),
                    join_request_id,
                );
                if matches!(&result, Ok(true)) {
                    if let Some(entry) = state.remote_relation_convergence.get_mut(&relation.stable_device_id)
                        && entry.relation == relation
                    {
                        entry.relation = resolved.clone();
                    }
                    Self::publish_shared_zone_state(state, &zone_id);
                }
                let _ = reply.send(result.map(|committed| committed.then_some(resolved)));
            }
            DeviceManagerMessage::RegisterCommittedRemoteDeviceSession {
                zone_id,
                expected_relation,
                relation,
                device_instance_id,
                prepared_default,
                session_id,
                release_capability,
                mutation_token,
                join_request_id,
                reply,
            } => {
                use crate::music_player::types::RemoteRelationCommitError;
                let device_id = &relation.stable_device_id;
                let current_token = state
                    .remote_relation_mutation_leases
                    .get(device_id)
                    .is_some_and(|(token, deadline)| *token == mutation_token && *deadline > std::time::Instant::now());
                if !current_token || state.remote_relation_delete_pending(device_id) {
                    let _ = reply.send(Err(RemoteRelationCommitError::StaleOperation));
                    return Ok(());
                }
                // Explicit binding commits a new session, unlike access to an
                // already valid binding. Check admission before persisting it;
                // the caller releases the provisional owner session on error.
                if state.remote_runtime_admission.get(&relation.owner_endpoint_id)
                    != Some(&RuntimeAdmissionState::Ready)
                {
                    let _ = reply.send(Err(RemoteRelationCommitError::RuntimeNotReady));
                    return Ok(());
                }
                if let Some(output) = prepared_default
                    && !state.accept_prepared_default_output(&relation, &output)
                {
                    let _ = reply.send(Err(RemoteRelationCommitError::RuntimeNotReady));
                    return Ok(());
                }
                match crate::db::AppDb::get().commit_remote_zone_relation_if_current(
                    &zone_id,
                    expected_relation.as_ref(),
                    relation.clone(),
                    join_request_id,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        let _ = reply.send(Err(RemoteRelationCommitError::RelationChanged));
                        return Ok(());
                    }
                    Err(error) => {
                        let _ = reply.send(Err(RemoteRelationCommitError::Persistence(error)));
                        return Ok(());
                    }
                }
                // Persistence already committed both membership and relation. Publish
                // even when installation fails or the original RPC receiver disappears.
                Self::publish_shared_zone_state(state, &zone_id);
                let detached_sessions =
                    state.prepare_committed_remote_relation_replacement(&zone_id, &relation, mutation_token);
                Self::release_detached_remote_sessions(detached_sessions);
                let installed = state.register_committed_remote_relation(
                    zone_id,
                    relation,
                    device_instance_id,
                    session_id,
                    release_capability,
                    mutation_token,
                );
                let _ = reply.send(Ok(installed));
            }

            DeviceManagerMessage::ReserveRemoteRelationMutation { device_id, reply } => {
                let _ = reply.send(state.reserve_remote_relation_mutation(&device_id));
            }

            DeviceManagerMessage::CancelRemoteRelationMutation {
                device_id,
                mutation_token,
            } => {
                state.cancel_remote_relation_mutation(&device_id, mutation_token);
            }

            DeviceManagerMessage::PrepareExistingExplicitRemoteRelation {
                zone_id,
                relation,
                reply,
            } => {
                let device_id = relation.stable_device_id.clone();
                let prepared =
                    state.prepare_existing_explicit_remote_relation(&crate::db::AppDb::get(), zone_id, relation);
                if prepared == crate::music_player::types::ExplicitRemoteRelationPreparation::Blocked
                    && state.remote_relation_quarantine.contains(&device_id)
                    && let Some(session) = state.take_established_remote_session(&device_id)
                {
                    Self::release_detached_remote_sessions(vec![session]);
                }
                let _ = reply.send(prepared);
            }

            DeviceManagerMessage::EnsureCommittedRemoteRelation {
                zone_id,
                relation,
                reply,
            } => {
                let endpoint_id = relation.owner_endpoint_id;
                let device_id = relation.stable_device_id.clone();
                let ensured = state.ensure_committed_remote_relation(&crate::db::AppDb::get(), zone_id, relation);
                if ensured && state.remote_relation_is_inactive_or_awaiting(&device_id) {
                    Self::wake_remote_relations(state, &myself, endpoint_id, Some(&device_id));
                } else if !ensured
                    && state.remote_relation_quarantine.contains(&device_id)
                    && let Some(session) = state.take_established_remote_session(&device_id)
                {
                    Self::release_detached_remote_sessions(vec![session]);
                }
                let _ = reply.send(ensured);
            }

            DeviceManagerMessage::PrepareRemoteDefaultForPlay {
                zone_id,
                device_id,
                cancellation,
                reply,
            } => {
                if cancellation.is_cancelled() || state.unavailable_default_relation(&zone_id, &device_id).is_none() {
                    let _ = reply.send(false);
                    return Ok(());
                }
                let entry = state
                    .remote_relation_convergence
                    .get_mut(&device_id)
                    .expect("validated relation");
                let endpoint = entry.relation.owner_endpoint_id;
                entry.readiness_waiters.retain_mut(|waiter| {
                    !waiter.reply.is_closed()
                        && !matches!(&waiter.kind,
                            helpers::RemoteRelationWait::DefaultPreparation(old) if old.is_cancelled()
                        )
                });
                entry.readiness_waiters.push(helpers::RemoteRelationWaiter {
                    kind: helpers::RemoteRelationWait::DefaultPreparation(cancellation),
                    reply,
                });
                Self::wake_remote_relations(state, &myself, endpoint, Some(&device_id));
            }
            DeviceManagerMessage::ResumeRemoteRelationOutputRoute {
                zone_id,
                device_id,
                resume,
                reply,
            } => {
                Self::begin_remote_output_route_resume(state, &myself, zone_id, device_id, resume, reply).await;
            }
            DeviceManagerMessage::RemoteRelationOutputRouteResumed {
                device_id,
                operation_id,
                actor_id,
                incarnation,
                released,
            } => {
                Self::complete_remote_output_route_resume(
                    state,
                    &myself,
                    device_id,
                    operation_id,
                    actor_id,
                    incarnation,
                    released,
                )
                .await;
            }

            DeviceManagerMessage::EnsureRemoteRelationReady {
                zone_id,
                device_id,
                readiness,
                wait_for_recovery,
                reply,
            } => {
                let Some(entry) = state
                    .remote_relation_convergence
                    .get_mut(&device_id)
                    .filter(|entry| entry.zone_id == zone_id)
                else {
                    let _ = reply.send(false);
                    return Ok(());
                };
                match entry.phase() {
                    RemoteRelationPhase::Active => {
                        let _ = reply.send(true);
                    }
                    RemoteRelationPhase::AwaitingAttach { attach_token } => {
                        if readiness == RemoteRelationReadiness::SessionEstablished {
                            // Output preparation may itself require a control
                            // operation (explicit Play clearing NOISY).
                            let _ = reply.send(true);
                            return Ok(());
                        }
                        let Some(zone_manager) = state.zone_manager.clone() else {
                            let _ = reply.send(false);
                            return Ok(());
                        };
                        entry.readiness_waiters.retain(|waiter| !waiter.reply.is_closed());
                        entry.readiness_waiters.push(helpers::RemoteRelationWaiter {
                            kind: helpers::RemoteRelationWait::Ready {
                                readiness,
                                attach_token: Some(attach_token),
                                wait_for_recovery,
                            },
                            reply,
                        });
                        if wait_for_recovery {
                            // An explicit Resume changed admission conditions.
                            // Retain that fact if an earlier Attach is still running.
                            entry.recovery.send(RecoveryEvent::Wake);
                        }
                        Self::schedule_remote_relation_attach(
                            state,
                            myself.clone(),
                            zone_manager,
                            zone_id,
                            device_id,
                            attach_token,
                        );
                    }
                    RemoteRelationPhase::Inactive
                    | RemoteRelationPhase::AwaitingResume { .. }
                    | RemoteRelationPhase::AwaitingSessionRelease
                        if wait_for_recovery =>
                    {
                        // A user route-resume operation may arrive while the
                        // original owner is finishing release/resume. Keep its
                        // reply on that same relation until the requested stage;
                        // replacement/removal still drops waiters.
                        let endpoint = entry.relation.owner_endpoint_id;
                        entry.readiness_waiters.retain(|waiter| !waiter.reply.is_closed());
                        entry.readiness_waiters.push(helpers::RemoteRelationWaiter {
                            kind: helpers::RemoteRelationWait::Ready {
                                readiness,
                                attach_token: None,
                                wait_for_recovery,
                            },
                            reply,
                        });
                        Self::wake_remote_relations(state, &myself, endpoint, Some(&device_id));
                    }
                    _ => {
                        let _ = reply.send(false);
                    }
                }
            }

            DeviceManagerMessage::DeviceChanged { added, removed } => {
                tracing::info!(?added, ?removed, "设备热插拔");
                // 收到热插拔通知后刷新设备列表
                Self::refresh_devices(state, &myself, DeviceRefreshTrigger::TopologyNotified).await;
            }

            DeviceManagerMessage::RegisterDeviceUsage { device_id, user } => {
                tracing::debug!(device_id, ?user, "注册设备使用");
                let is_default = device_id == DEFAULT_DEVICE_ID;
                state.device_users.entry(device_id).or_default().insert(user);
                if is_default {
                    Self::refresh_default_route_holder_projection(state);
                }
                Self::commit_local_snapshot_if_ready(state, true);
            }

            DeviceManagerMessage::UnregisterDeviceUsage { device_id, user } => {
                tracing::debug!(device_id, ?user, "注销设备使用");
                if let Some(users) = state.device_users.get_mut(&device_id) {
                    users.remove(&user);
                    if users.is_empty() {
                        state.device_users.remove(&device_id);
                    }
                }
                if device_id == DEFAULT_DEVICE_ID {
                    if let DeviceUser::Zone(zone_id) = &user {
                        // Cancellation retires delayed acquisition too; worker
                        // abort does not synchronously close its reply receiver.
                        state
                            .default_replacement_replies
                            .retain(|(requester, _)| requester != zone_id);
                    }
                    Self::refresh_default_route_holder_projection(state);
                }
                Self::commit_local_snapshot_if_ready(state, true);
            }

            DeviceManagerMessage::CheckDeviceAvailable {
                device_id,
                requesting_zone_id,
                reply,
            } => {
                let available = Self::is_device_available(state, &device_id, &requesting_zone_id);
                let _ = reply.send(available);
            }

            DeviceManagerMessage::TryAcquireForUser { device_id, user, reply } => {
                if device_id == DEFAULT_DEVICE_ID
                    && let DeviceUser::Zone(zone_id) = &user
                {
                    let (result, action) = Self::try_acquire_default_route_for_zone(state, zone_id);
                    let succeeded = result.is_ok();
                    let _ = reply.send(result);
                    Self::notify_default_route_reconcile(state, action).await;
                    if succeeded {
                        Self::commit_local_snapshot_if_ready(state, true);
                    }
                    return Ok(());
                }

                if device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                    let allowed = state.remote_devices.get(&device_id).is_some_and(|entry| {
                        Self::remote_endpoint_execution_allowed(state, entry.endpoint_id)
                            || (state
                                .device_users
                                .get(&device_id)
                                .is_some_and(|users| users.contains(&user))
                                && Self::remote_binding_available_during_recovery(state, &device_id))
                    });
                    if !allowed {
                        let _ = reply.send(Err(DeviceBusy {
                            owner: DeviceBusyOwner::Local,
                            busy_users: Vec::new(),
                        }));
                        return Ok(());
                    }
                } else if device_id != DEFAULT_DEVICE_ID {
                    let pending_physical_termination = !Self::physical_runtime_admission_available(state, &device_id);
                    if !state.devices.contains_key(&device_id) || pending_physical_termination {
                        // Pending termination retains its users as cleanup responsibility
                        // until the stored actor join proves terminal release.
                        if !pending_physical_termination {
                            state.device_users.remove(&device_id);
                        }
                        let _ = reply.send(Err(DeviceBusy {
                            owner: DeviceBusyOwner::Local,
                            busy_users: Vec::new(),
                        }));
                        return Ok(());
                    }
                }

                // 幂等：同一 user 再次 acquire 直接 Ok
                let already_held = state
                    .device_users
                    .get(&device_id)
                    .map(|s| s.contains(&user))
                    .unwrap_or(false);
                if already_held {
                    let _ = reply.send(Ok(()));
                    Self::commit_local_snapshot_if_ready(state, true);
                } else {
                    let occupancy = if device_id == DEFAULT_DEVICE_ID {
                        if !Self::has_default_projection(state) {
                            let _ = reply.send(Err(DeviceBusy {
                                owner: DeviceBusyOwner::Local,
                                busy_users: Vec::new(),
                            }));
                            return Ok(());
                        }
                        state.default_occupancy.clone()
                    } else {
                        state
                            .devices
                            .get(&device_id)
                            .map(|d| d.occupancy.clone())
                            .unwrap_or_default()
                    };

                    let ok = match (&user, &occupancy) {
                        (DeviceUser::Zone(_), DeviceOccupancy::Free) => true,
                        (DeviceUser::RemoteSession { .. }, DeviceOccupancy::Free) => true,
                        (DeviceUser::Zone(_), DeviceOccupancy::OccupiedSelf) => true,
                        (DeviceUser::Zone(_), DeviceOccupancy::OccupiedOther { .. }) => false,
                        (DeviceUser::RemoteSession { .. }, DeviceOccupancy::OccupiedSelf) => false,
                        (
                            DeviceUser::RemoteSession { endpoint_id, .. },
                            DeviceOccupancy::OccupiedOther { owner_endpoint, .. },
                        ) => endpoint_id == owner_endpoint,
                    };

                    if ok {
                        state.device_users.entry(device_id).or_default().insert(user);
                        let _ = reply.send(Ok(()));
                        Self::commit_local_snapshot_if_ready(state, true);
                    } else {
                        let busy_users: Vec<DeviceUser> = state
                            .device_users
                            .get(&device_id)
                            .map(|s| s.iter().cloned().collect())
                            .unwrap_or_default();
                        let owner = match occupancy {
                            DeviceOccupancy::OccupiedOther { owner_endpoint, .. } => {
                                DeviceBusyOwner::Remote(owner_endpoint)
                            }
                            DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf => DeviceBusyOwner::Local,
                        };
                        let _ = reply.send(Err(DeviceBusy { owner, busy_users }));
                    }
                }
            }

            DeviceManagerMessage::DeviceDisabled { device_id } => {
                // Sprint-2 完整实现；Sprint-1 仅占位以保证 match 完整
                tracing::debug!(device_id, "DeviceDisabled (placeholder, Sprint-2 will handle)");
                let _ = device_id;
            }

            DeviceManagerMessage::MarkDeviceError { device_id, error } => {
                Self::handle_local_runtime_error(state, device_id, error).await;
            }

            DeviceManagerMessage::NotifyRemoteProxyError {
                device_id,
                recovery_generation,
                proxy_incarnation,
                control_revision,
                kind,
            } => {
                tracing::warn!(
                    device_id,
                    %kind,
                    has_proxy = state.remote_proxies.contains_key(&device_id),
                    has_zone_manager = state.zone_manager.is_some(),
                    "RemoteDeviceProxy 上报错误"
                );

                let Some(callback_endpoint_id) = Self::remote_callback_endpoint_id(state, &device_id) else {
                    return Ok(());
                };
                let registered_callback_is_current = state.remote_proxies.get(&device_id).is_some_and(|entry| {
                    entry.incarnation == proxy_incarnation && entry.control_revision == control_revision
                }) && state.remote_control_eligibility.get(&callback_endpoint_id)
                    == Some(&(true, control_revision));
                if !registered_callback_is_current {
                    tracing::debug!(
                        device_id,
                        recovery_generation = recovery_generation.0,
                        proxy_incarnation = proxy_incarnation.0,
                        control_revision = control_revision.0,
                        "ignore stale registered proxy callback"
                    );
                    return Ok(());
                }

                // The registered proxy outlives network publications. Its callback belongs
                // to that proxy, while any follow-up recovery belongs to the current network run.
                let Some(recovery_generation) = state.remote_recovery_generations.get(&callback_endpoint_id).copied()
                else {
                    return Ok(());
                };

                match kind {
                    RemoteDeviceProxyErrorKind::SessionInvalid => {
                        Self::deactivate_remote_relations_for_endpoint(state, callback_endpoint_id);
                        if let Some(proxy) = state.remote_proxies.remove(&device_id) {
                            proxy.actor.stop(Some("remote session invalid".to_string()));
                        }
                        state.remote_runtime_admission.insert(
                            callback_endpoint_id,
                            RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::SessionInvalid),
                        );
                        if let Some(zm) = &state.zone_manager {
                            let _ = zm.cast(ZoneManagerMessage::DevicesUpdated {
                                removed: vec![(device_id.clone(), DeviceLostReason::RemoteSessionInvalid)],
                                added: vec![],
                                fenced_zone_lifetimes: HashMap::new(),
                            });
                        }
                        if let Some(endpoint_server) = state.endpoint_server.as_ref() {
                            endpoint_server.schedule_endpoint_revalidation(callback_endpoint_id);
                        }
                    }
                    RemoteDeviceProxyErrorKind::EpochRecoveryRequired(owner_epoch) => {
                        Self::begin_remote_owner_epoch_recovery(
                            state,
                            &myself,
                            callback_endpoint_id,
                            recovery_generation,
                            owner_epoch,
                            "remote owner epoch recovery required",
                        );
                    }
                    RemoteDeviceProxyErrorKind::ResponseParseFailure => {
                        Self::mark_remote_runtime_unavailable_state(
                            state,
                            callback_endpoint_id,
                            RuntimeAdmissionBlock::RuntimeUnavailable,
                            "remote control response parse failure",
                        );
                        if let Some(endpoint_server) = state.endpoint_server.as_ref() {
                            endpoint_server.schedule_endpoint_recovery_wake_for_generation(
                                callback_endpoint_id,
                                recovery_generation,
                            );
                        } else {
                            tracing::warn!(
                                endpoint_id = %callback_endpoint_id,
                                recovery_generation = recovery_generation.0,
                                "response parse recovery cannot wake without EndpointServer; runtime remains unavailable"
                            );
                        }
                    }
                    RemoteDeviceProxyErrorKind::Forbidden => {
                        state
                            .remote_control_eligibility
                            .insert(callback_endpoint_id, (false, control_revision));
                        let stopped = Self::stop_remote_endpoint_proxies(
                            state,
                            callback_endpoint_id,
                            "remote control permission denied",
                        );
                        if !stopped.is_empty()
                            && let Some(zm) = &state.zone_manager
                        {
                            let removed = stopped
                                .into_iter()
                                .map(|id| (id, DeviceLostReason::PermissionRevoked))
                                .collect();
                            let _ = zm.cast(ZoneManagerMessage::DevicesUpdated {
                                removed,
                                added: vec![],
                                fenced_zone_lifetimes: HashMap::new(),
                            });
                        }
                    }
                    RemoteDeviceProxyErrorKind::TransportFailure => {
                        state.remote_runtime_admission.insert(
                            callback_endpoint_id,
                            RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::SessionInvalid),
                        );
                        if let Some(endpoint_server) = state.endpoint_server.as_ref() {
                            endpoint_server.schedule_endpoint_revalidation(callback_endpoint_id);
                        }
                        tracing::debug!(
                            device_id,
                            %kind,
                            "RemoteDeviceProxy transport failure scheduled endpoint revalidation"
                        );
                    }
                    RemoteDeviceProxyErrorKind::Other { .. } => {
                        tracing::debug!(
                            device_id,
                            %kind,
                            "RemoteDeviceProxy non-fatal error, logging only"
                        );
                    }
                }
            }

            DeviceManagerMessage::NotifyRemoteProxyReleaseFailed {
                actor_id,
                device_id,
                proxy_incarnation,
                session_id,
                release_capability,
                output_reservation,
                status,
                category,
                retryable,
                message,
            } => {
                state.record_remote_release_failure(
                    actor_id,
                    device_id.clone(),
                    proxy_incarnation,
                    session_id.clone(),
                    release_capability,
                    output_reservation,
                    status,
                    category,
                    retryable,
                    message,
                );
                let Some(failure) = state.remote_release_failure(&device_id, proxy_incarnation, &session_id) else {
                    return Ok(());
                };
                tracing::warn!(
                    device_id,
                    attempts = failure.attempts,
                    status = ?failure.status,
                    category = %failure.category,
                    retryable = failure.retryable,
                    next_retry_after_ms = ?failure.next_retry_after_ms,
                    "RemoteDeviceProxy release failure recorded for retry/terminal handling"
                );
                if status == Some(404) {
                    // Absence is a relation recovery input, not a fabricated
                    // RemoteSessionReleased/output teardown proof.
                    Self::finish_recovering_session_release(&myself, state, &device_id, actor_id, proxy_incarnation);
                }
            }

            DeviceManagerMessage::CompleteRemoteSessionReleaseRetry {
                device_id,
                proxy_incarnation,
                session_id,
                result,
            } => {
                if state
                    .remote_release_failure(&device_id, proxy_incarnation, &session_id)
                    .is_none()
                {
                    tracing::debug!(device_id, "ignore stale remote session release retry completion");
                    return Ok(());
                }
                match result {
                    Ok(()) => {
                        let actor_id = state
                            .remote_release_failure(&device_id, proxy_incarnation, &session_id)
                            .map(|f| f.actor_id);
                        Self::complete_remote_session_release(
                            &myself,
                            state,
                            &device_id,
                            proxy_incarnation,
                            &session_id,
                            actor_id,
                        );
                        tracing::info!(device_id, session_id, "remote session release retry succeeded");
                    }
                    Err(error) => {
                        let (status, category, retryable) = match &error {
                            crate::endpoint_client::DeviceSessionReleaseError::RetryableTransport => (
                                None,
                                crate::music_player::types::RemoteReleaseFailureCategory::Transport,
                                true,
                            ),
                            crate::endpoint_client::DeviceSessionReleaseError::RetryableProtocol { status } => (
                                Some(status.as_u16()),
                                crate::music_player::types::RemoteReleaseFailureCategory::RetryableStatus,
                                true,
                            ),
                            crate::endpoint_client::DeviceSessionReleaseError::TerminalStatus { status } => (
                                Some(status.as_u16()),
                                crate::music_player::types::RemoteReleaseFailureCategory::TerminalStatus,
                                false,
                            ),
                        };
                        let updated = state.complete_remote_release_retry_failure(
                            &device_id,
                            proxy_incarnation,
                            &session_id,
                            status,
                            category,
                            retryable,
                            error.to_string(),
                        );
                        tracing::warn!(
                            device_id,
                            session_id,
                            error = %error,
                            updated,
                            "remote session release retry failed"
                        );
                        if updated
                            && status == Some(404)
                            && let Some(actor_id) = state
                                .remote_release_failure(&device_id, proxy_incarnation, &session_id)
                                .map(|failure| failure.actor_id)
                        {
                            Self::finish_recovering_session_release(
                                &myself,
                                state,
                                &device_id,
                                actor_id,
                                proxy_incarnation,
                            );
                        }
                    }
                }
            }

            DeviceManagerMessage::RemoteProxyDetached { actor_id } => {
                if let Some(zones) = &state.zone_manager {
                    let _ = zones.cast(ZoneManagerMessage::RemoteProxyDetached { actor_id });
                }
            }

            DeviceManagerMessage::NotifyRemoteProxyReleaseSucceeded {
                actor_id,
                device_id,
                proxy_incarnation,
                session_id,
            } => {
                Self::complete_remote_session_release(
                    &myself,
                    state,
                    &device_id,
                    proxy_incarnation,
                    &session_id,
                    Some(actor_id),
                );
            }

            DeviceManagerMessage::StopRemoteDeviceProxy { device_id, reason } => {
                tracing::info!(device_id, reason, "停止远端设备代理");
                Self::deactivate_remote_relation(state, &device_id);
                if let Some(proxy) = state.remote_proxies.remove(&device_id) {
                    proxy.actor.stop(Some(reason));
                } else {
                    tracing::debug!(device_id, "StopRemoteDeviceProxy ignored for inactive proxy");
                }
            }

            DeviceManagerMessage::CommitRemoteRelationRemoval {
                zone_id,
                device_id,
                expected_relation,
                reply,
            } => {
                match crate::db::AppDb::get().remove_remote_zone_member_if_current(
                    &zone_id,
                    &device_id,
                    expected_relation.as_ref(),
                ) {
                    Ok(crate::db::TerminalRemoteMemberDeleteOutcome::Conflict) => {
                        let _ = reply.send(Err(RemoteRelationCommitError::RelationChanged));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(RemoteRelationCommitError::Persistence(error)));
                    }
                    Ok(outcome) => {
                        if outcome == crate::db::TerminalRemoteMemberDeleteOutcome::Deleted {
                            Self::publish_shared_zone_state(state, &zone_id);
                        }
                        // Explicit durable removal ends this relation, including an
                        // earlier automatic terminal-removal attempt. Late completions
                        // remain fenced by their original attempt identity.
                        Self::retire_removed_relation(state, &zone_id, &device_id);
                        let _ = reply.send(Ok(()));
                    }
                }
            }

            DeviceManagerMessage::RemoveZoneClient {
                zone_id,
                client,
                membership_id,
                reply,
            } => {
                let result = crate::db::AppDb::get().remove_zone_client(&zone_id, client, membership_id);
                if let Ok(relations) = &result {
                    // No await between durable revocation and invalidating the
                    // captured runtime: a new registration cannot interleave here.
                    for relation in relations {
                        Self::retire_removed_relation(state, &zone_id, &relation.stable_device_id);
                    }
                }
                let _ = reply.send(result);
            }

            DeviceManagerMessage::StartMonitoring => {
                tracing::info!("DeviceManager: 启动设备监控轮询（每 2 秒）");
                let myself_clone = myself.clone();
                tokio::spawn(async move {
                    let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
                    loop {
                        interval.tick().await;
                        if myself_clone.cast(DeviceManagerMessage::PollDevices).is_err() {
                            // Actor 已停止，退出轮询
                            break;
                        }
                    }
                });
            }

            DeviceManagerMessage::PollDevices => {
                Self::retry_output_route_failure_deliveries(state, &myself);
                let expired_mutation_leases = state.expire_remote_relation_mutation_leases(std::time::Instant::now());
                if expired_mutation_leases > 0 {
                    tracing::warn!(
                        expired_mutation_leases,
                        "expired abandoned remote relation mutation leases"
                    );
                }
                for attempt in state.terminal_relation_cleanup_attempts() {
                    match state.terminal_relation_cleanup_progress(&attempt) {
                        Some(TerminalRemoteRelationCleanupProgress::ZoneRemoval) => {
                            Self::schedule_terminal_remote_relation_zone_removal(myself.clone(), state, attempt);
                        }
                        Some(TerminalRemoteRelationCleanupProgress::ClockRemoval) => {
                            Self::schedule_terminal_remote_relation_clock_removal(myself.clone(), state, attempt);
                        }
                        Some(TerminalRemoteRelationCleanupProgress::Persistence) => {
                            Self::complete_terminal_remote_relation_persistence(state, attempt, true);
                        }
                        None => {}
                    }
                }
                Self::schedule_remote_session_release_retries(myself.clone(), state);
                if let (Some(coordinator), Some(cleanup_retry_sender)) = (
                    state.device_access_coordinator.as_ref(),
                    state.device_runtime_cleanup_retry_sender.as_ref(),
                ) {
                    for snapshot in coordinator.revoking_admission_snapshots() {
                        if let crate::device_access::DeviceAdmissionGate::Revoking { cleanup_generation, .. } =
                            snapshot.gate
                        {
                            cleanup_retry_sender.try_enqueue((snapshot.stable_device_id, cleanup_generation));
                        }
                    }
                }
                Self::refresh_devices(state, &myself, DeviceRefreshTrigger::Poll).await;
            }

            DeviceManagerMessage::SetZoneManager { zone_manager } => {
                tracing::debug!("DeviceManager: 设置 ZoneManager 引用");
                state.zone_manager = Some(zone_manager);
                Self::retry_output_route_failure_deliveries(state, &myself);
            }

            DeviceManagerMessage::RetryOutputRouteFailureDeliveries => {
                Self::retry_output_route_failure_deliveries(state, &myself);
            }

            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(envelope) => {
                if Self::acknowledge_output_route_delivery(state, &envelope) {
                    Self::retry_output_route_failure_deliveries(state, &myself);
                } else {
                    tracing::warn!("stale or wrong output route delivery acknowledgement ignored");
                }
            }

            DeviceManagerMessage::OutputRouteReadyPrepared(envelope) => {
                if !Self::prepare_output_route_ready(state, &envelope) {
                    tracing::warn!("stale output route Ready preparation ignored");
                }
            }

            DeviceManagerMessage::OutputRouteDeliveriesTerminated(termination) => {
                Self::terminate_output_route_deliveries(state, termination);
            }

            DeviceManagerMessage::OutputRouteLifetimeRetirementCompleted(termination) => {
                if !Self::complete_zone_lifetime_retirement(state, &termination) {
                    tracing::warn!("stale output route lifetime retirement completion ignored");
                }
            }

            DeviceManagerMessage::RecoverFailedRemoteBinding { device_id, actor_id } => {
                let Some(proxy) = state
                    .remote_proxies
                    .get(&device_id)
                    .filter(|proxy| proxy.actor.get_id() == actor_id)
                    .cloned()
                else {
                    return Ok(());
                };
                let Some(endpoint_id) = state.remote_devices.get(&device_id).map(|device| device.endpoint_id) else {
                    return Ok(());
                };
                // Connection revalidation blocks replacement admission, not
                // retirement of a session already confirmed to have failed.
                if !matches!(
                    state.remote_runtime_admission.get(&endpoint_id),
                    Some(
                        RuntimeAdmissionState::Ready
                            | RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::ConnectionRecovery)
                    )
                ) || state.remote_control_eligibility.get(&endpoint_id) != Some(&(true, proxy.control_revision))
                {
                    return Ok(());
                }
                let Some(entry) = state.remote_relation_convergence.get_mut(&device_id) else {
                    return Ok(());
                };
                if !matches!(
                    entry.phase(),
                    RemoteRelationPhase::Active | RemoteRelationPhase::AwaitingAttach { .. }
                ) || !entry
                    .recovery
                    .send(RecoveryEvent::ReleaseSession {
                        actor_id,
                        incarnation: proxy.incarnation,
                    })
                    .accepted
                {
                    return Ok(());
                }
                // Enter the waiting phase before stopping the actor: another
                // snapshot cannot Resume the session still owned by post_stop.
                entry
                    .readiness_waiters
                    .retain_mut(|waiter| waiter.retain_for_session_handoff());
                state.remote_proxies.remove(&device_id);
                proxy.actor.stop(Some("recover failed playback session".into()));
            }

            DeviceManagerMessage::RevalidateRemoteBinding { device_id, actor_id } => {
                if let Some(proxy) = state.remote_proxies.get(&device_id)
                    && proxy.actor.get_id() == actor_id
                    && let Some(remote) = state.remote_devices.get(&device_id)
                    && state.remote_control_eligibility.get(&remote.endpoint_id)
                        == Some(&(true, proxy.control_revision))
                    && let Some(generation) = state.remote_recovery_generations.get(&remote.endpoint_id).copied()
                    && let Some(endpoint) = &state.endpoint_server
                {
                    endpoint.schedule_endpoint_recovery_wake_for_generation(remote.endpoint_id, generation);
                }
            }

            DeviceManagerMessage::WakeEndpointRecoveryAfterClockProbe {
                endpoint_id,
                generation,
            } => {
                if Self::endpoint_recovery_is_current(state, endpoint_id, generation)
                    && state
                        .remote_control_eligibility
                        .get(&endpoint_id)
                        .is_some_and(|(allowed, _)| *allowed)
                    && let Some(endpoint) = &state.endpoint_server
                {
                    endpoint.schedule_endpoint_recovery_wake_for_generation(endpoint_id, generation);
                }
            }

            DeviceManagerMessage::AdvanceEndpointRecovery {
                endpoint_id,
                recovery_generation,
                reply,
            } => {
                let accepted = Self::advance_endpoint_recovery(state, &myself, endpoint_id, recovery_generation);
                let _ = reply.send(accepted);
            }

            DeviceManagerMessage::ApplyEndpointRecovery {
                endpoint_id,
                client_name,
                recovery_generation,
                authority_stamp,
                snapshot,
                reply,
            } => {
                let result = Self::apply_endpoint_recovery(
                    state,
                    &myself,
                    endpoint_id,
                    client_name,
                    recovery_generation,
                    authority_stamp,
                    snapshot,
                )
                .await;
                let _ = reply.send(result);
            }

            DeviceManagerMessage::BeginRemoteOwnerEpochRecovery {
                endpoint_id,
                recovery_generation,
                authority_stamp,
                reported_owner_epoch,
                reply,
            } => {
                let accepted = state.remote_permission_authority_stamps.get(&endpoint_id) == Some(&authority_stamp)
                    && Self::begin_remote_owner_epoch_recovery(
                        state,
                        &myself,
                        endpoint_id,
                        recovery_generation,
                        reported_owner_epoch,
                        "recovery GET requires remote owner epoch recovery",
                    );
                let _ = reply.send(accepted);
            }

            DeviceManagerMessage::CompleteRemoteOwnerEpochRecovery {
                endpoint_id,
                recovery_generation,
                authority_stamp,
                observed_owner_epoch,
                reported_owner_epoch,
                cleanup_completed,
            } => {
                let Some(RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
                    begin_generation,
                    ..
                })) = state.remote_runtime_admission.get(&endpoint_id).copied()
                else {
                    return Ok(());
                };
                let pending_block = RuntimeAdmissionBlock::OwnerEpochRecovery {
                    begin_generation,
                    observed_owner_epoch,
                    reported_owner_epoch,
                    cleanup_completed: false,
                };
                let current = state.remote_recovery_generations.get(&endpoint_id) == Some(&recovery_generation)
                    && state.remote_permission_authority_stamps.get(&endpoint_id) == Some(&authority_stamp)
                    && state.remote_runtime_admission.get(&endpoint_id)
                        == Some(&RuntimeAdmissionState::AwaitingSnapshot(pending_block));
                if !current {
                    tracing::debug!(
                        endpoint_id = %endpoint_id,
                        recovery_generation = recovery_generation.0,
                        ?authority_stamp,
                        ?observed_owner_epoch,
                        reported_owner_epoch,
                        cleanup_completed,
                        "ignore stale owner-epoch narrow cleanup result"
                    );
                    return Ok(());
                }
                if !cleanup_completed {
                    tracing::warn!(
                        endpoint_id = %endpoint_id,
                        recovery_generation = recovery_generation.0,
                        ?observed_owner_epoch,
                        reported_owner_epoch,
                        "owner-epoch narrow cleanup did not complete; runtime remains unavailable"
                    );
                    return Ok(());
                }

                state.remote_runtime_admission.insert(
                    endpoint_id,
                    RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
                        begin_generation,
                        observed_owner_epoch,
                        reported_owner_epoch,
                        cleanup_completed: true,
                    }),
                );
                if let Some(endpoint_server) = state.endpoint_server.as_ref() {
                    endpoint_server.schedule_endpoint_recovery_wake_for_generation(endpoint_id, recovery_generation);
                } else {
                    tracing::warn!(
                        endpoint_id = %endpoint_id,
                        recovery_generation = recovery_generation.0,
                        ?observed_owner_epoch,
                        reported_owner_epoch,
                        "owner-epoch narrow cleanup completed but EndpointServer is unavailable; runtime remains unavailable"
                    );
                }
            }

            DeviceManagerMessage::RejectEndpointRecoveryPermission {
                endpoint_id,
                recovery_generation,
                authority_stamp,
                reply,
            } => {
                let accepted = state.remote_recovery_generations.get(&endpoint_id) == Some(&recovery_generation)
                    && state.remote_permission_authority_stamps.get(&endpoint_id) == Some(&authority_stamp);
                if accepted {
                    state.remote_enumerate_eligibility.insert(endpoint_id, false);
                    if !matches!(
                        state.remote_runtime_admission.get(&endpoint_id),
                        Some(RuntimeAdmissionState::AwaitingSnapshot(
                            RuntimeAdmissionBlock::OwnerEpochRecovery { .. }
                        ))
                    ) {
                        state.remote_runtime_admission.insert(
                            endpoint_id,
                            RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::RuntimeUnavailable),
                        );
                    }
                    let roster_ids: Vec<DeviceId> = state
                        .remote_devices
                        .iter()
                        .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
                        .map(|(device_id, _)| device_id.clone())
                        .collect();
                    Self::stop_remote_endpoint_proxies(state, endpoint_id, "remote enumerate permission rejected");
                    if !roster_ids.is_empty()
                        && let Some(zone_manager) = &state.zone_manager
                    {
                        let removed = roster_ids
                            .into_iter()
                            .map(|device_id| (device_id, DeviceLostReason::PermissionRevoked))
                            .collect();
                        if let Err(error) = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                            removed,
                            added: vec![],
                            fenced_zone_lifetimes: HashMap::new(),
                        }) {
                            tracing::error!(
                                endpoint_id = %endpoint_id,
                                recovery_generation = recovery_generation.0,
                                error = %error,
                                "failed to enqueue permission-rejection runtime removal"
                            );
                        }
                    }
                }
                let _ = reply.send(accepted);
            }

            DeviceManagerMessage::ProjectRemoteHardwarePermission {
                endpoint_id,
                enumerate_allowed,
                control_allowed,
                revision,
                authority_stamp,
                reply,
            } => {
                if state
                    .remote_control_eligibility
                    .get(&endpoint_id)
                    .is_some_and(|(_, current_revision)| *current_revision >= revision)
                {
                    tracing::debug!(
                        endpoint_id = %endpoint_id,
                        control_revision = revision.0,
                        "skip stale or duplicate remote hardware permission projection"
                    );
                    let _ = reply.send(());
                    return Ok(());
                }

                let authority_changed =
                    state.remote_permission_authority_stamps.get(&endpoint_id) != Some(&authority_stamp);

                state
                    .remote_enumerate_eligibility
                    .insert(endpoint_id, enumerate_allowed);
                state
                    .remote_control_eligibility
                    .insert(endpoint_id, (control_allowed, revision));
                state
                    .remote_permission_authority_stamps
                    .insert(endpoint_id, authority_stamp);
                if authority_changed {
                    Self::deactivate_remote_relations_for_endpoint(state, endpoint_id);
                }
                if let Some(RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
                    begin_generation,
                    observed_owner_epoch,
                    reported_owner_epoch,
                    cleanup_completed,
                })) = state.remote_runtime_admission.get(&endpoint_id).copied()
                {
                    let cleanup_completed = cleanup_completed && !authority_changed;
                    state.remote_runtime_admission.insert(
                        endpoint_id,
                        RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::OwnerEpochRecovery {
                            begin_generation,
                            observed_owner_epoch,
                            reported_owner_epoch,
                            cleanup_completed,
                        }),
                    );
                    if enumerate_allowed
                        && control_allowed
                        && !cleanup_completed
                        && let Some(generation) = state.remote_recovery_generations.get(&endpoint_id).copied()
                    {
                        Self::schedule_remote_owner_epoch_recovery(
                            state,
                            &myself,
                            endpoint_id,
                            generation,
                            observed_owner_epoch,
                            reported_owner_epoch,
                        );
                    }
                } else if enumerate_allowed && authority_changed {
                    state.remote_runtime_admission.insert(
                        endpoint_id,
                        RuntimeAdmissionState::AwaitingSnapshot(RuntimeAdmissionBlock::RuntimeUnavailable),
                    );
                }

                if !enumerate_allowed {
                    Self::remove_outgoing_remote_endpoint_devices(
                        state,
                        endpoint_id,
                        DeviceLostReason::PermissionRevoked,
                    )
                    .await;
                } else if !control_allowed {
                    let stopped = Self::stop_remote_endpoint_proxies(
                        state,
                        endpoint_id,
                        "remote control permission projection closed",
                    );
                    if !stopped.is_empty()
                        && let Some(zone_manager) = &state.zone_manager
                    {
                        let removed = stopped
                            .into_iter()
                            .map(|device_id| (device_id, DeviceLostReason::PermissionRevoked))
                            .collect();
                        let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                            removed,
                            added: vec![],
                            fenced_zone_lifetimes: HashMap::new(),
                        });
                    }
                } else {
                    let superseded_proxy_ids: Vec<DeviceId> = state
                        .remote_proxies
                        .iter()
                        .filter(|(device_id, proxy)| {
                            proxy.control_revision != revision
                                && state
                                    .remote_devices
                                    .get(*device_id)
                                    .is_some_and(|entry| entry.endpoint_id == endpoint_id)
                        })
                        .map(|(device_id, _)| device_id.clone())
                        .collect();
                    for device_id in &superseded_proxy_ids {
                        Self::deactivate_remote_relation(state, device_id);
                        if let Some(proxy) = state.remote_proxies.remove(device_id) {
                            proxy
                                .actor
                                .stop(Some("remote control authority revision replaced".to_string()));
                        }
                    }
                    if !superseded_proxy_ids.is_empty()
                        && let Some(zone_manager) = &state.zone_manager
                    {
                        let removed = superseded_proxy_ids
                            .into_iter()
                            .map(|device_id| (device_id, DeviceLostReason::RemoteSessionInvalid))
                            .collect();
                        let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                            removed,
                            added: vec![],
                            fenced_zone_lifetimes: HashMap::new(),
                        });
                    }
                }

                tracing::debug!(
                    endpoint_id = %endpoint_id,
                    enumerate_allowed,
                    control_allowed,
                    control_revision = revision.0,
                    ?authority_stamp,
                    "project remote hardware permission gates"
                );
                let _ = reply.send(());
            }

            DeviceManagerMessage::MarkRemoteRuntimeUnavailable {
                endpoint_id,
                recovery_generation,
                reply,
            } => {
                let accepted = Self::endpoint_recovery_is_current(state, endpoint_id, recovery_generation);
                if accepted {
                    Self::mark_remote_runtime_unavailable_state(
                        state,
                        endpoint_id,
                        RuntimeAdmissionBlock::RuntimeUnavailable,
                        "remote runtime unavailable",
                    );
                }
                let _ = reply.send(accepted);
            }

            DeviceManagerMessage::GetRemoteClockProbeTargets { endpoint_id, reply } => {
                let Some((true, revision)) = state.remote_control_eligibility.get(&endpoint_id).copied() else {
                    let _ = reply.send(RemoteClockProbeTargets::default());
                    return Ok(());
                };
                let bindings = state
                    .remote_proxies
                    .iter()
                    .filter_map(|(device_id, proxy)| {
                        let device = state.remote_devices.get(device_id)?;
                        (device.endpoint_id == endpoint_id
                            && proxy.actor.get_status() < ActorStatus::Stopping
                            && proxy.control_revision == revision)
                            .then(|| (device_id.clone(), proxy.actor.get_id()))
                    })
                    .collect();
                let generation = state.remote_recovery_generations.get(&endpoint_id).copied();
                let _ = reply.send(RemoteClockProbeTargets { generation, bindings });
            }
            DeviceManagerMessage::GetDeviceRuntime { device_id, reply } => {
                let runtime = if device_id.starts_with(REMOTE_DEVICE_PREFIX) {
                    state.remote_devices.get(&device_id).and_then(|remote_device| {
                        let endpoint_id = remote_device.endpoint_id;
                        if !Self::remote_endpoint_execution_allowed(state, endpoint_id) {
                            return None;
                        }
                        let current_revision = state.remote_control_eligibility.get(&endpoint_id)?.1;
                        state
                            .remote_proxies
                            .get(&device_id)
                            .filter(|entry| entry.control_revision == current_revision)
                            .map(|entry| DeviceRuntimeHandle {
                                actor: entry.actor.clone(),
                                proxy_incarnation: Some(entry.incarnation),
                            })
                    })
                } else {
                    state.devices.get(&device_id).and_then(|runtime| {
                        runtime.local_device.as_ref().map(|actor| DeviceRuntimeHandle {
                            actor: actor.clone(),
                            proxy_incarnation: None,
                        })
                    })
                };
                let _ = reply.send(runtime);
            }

            DeviceManagerMessage::ResetRemoteSnapshotCursor {
                endpoint_id,
                authority_stamp,
                reason,
                reply,
            } => {
                let accepted = state.remote_permission_authority_stamps.get(&endpoint_id) == Some(&authority_stamp);
                if accepted {
                    state.remote_snapshot_cursors.remove(&endpoint_id);
                    state.prepared_default_output_cursors.remove(&endpoint_id);
                }
                tracing::debug!(endpoint_id = %endpoint_id, ?reason, accepted, "reset remote snapshot cursor");
                let _ = reply.send(accepted);
            }

            DeviceManagerMessage::SetEndpointServer {
                endpoint_server,
                relay_store,
            } => {
                tracing::debug!("DeviceManager: EndpointServer 引用已设置");
                let _ = state.restore_remote_relations_from_db(&crate::db::AppDb::get());
                state.endpoint_server = Some(endpoint_server);
                state.relay_store = Some(relay_store);
            }

            DeviceManagerMessage::CompleteRemoteRelationResume {
                zone_id,
                relation,
                device_instance_id,
                recovery_generation,
                control_revision,
                request_generation,
                wake_revision,
                release_capability,
                outcome,
            } => {
                let attempt = RemoteRelationResumeAttempt {
                    zone_id,
                    relation,
                    device_instance_id,
                    recovery_generation,
                    control_revision,
                    request_generation,
                    wake_revision,
                };
                let finished_attempt = attempt.clone();
                let device_id = &finished_attempt.relation.stable_device_id;
                let current_request = state.remote_relation_attempt_is_current(&finished_attempt);
                let outcome = if finished_attempt.device_instance_id.is_empty()
                    && !state.has_current_default_preparation(device_id)
                {
                    RemoteRelationResumeOutcome::Retryable
                } else {
                    outcome
                };
                let mut prepared_session = false;
                match outcome {
                    RemoteRelationResumeOutcome::Rejected(rejected)
                        if rejected.action
                            == lianyin_share::structs::request::DeviceRestoreAction::TerminalRemoveRelation =>
                    {
                        let outcome = RemoteRelationResumeOutcome::Rejected(rejected);
                        let cleanup_attempt = attempt.clone();
                        if let Some(removal) = Self::begin_terminal_remote_relation_removal(state, attempt, &outcome) {
                            let TerminalRemoteRelationRemoval { message, .. } = removal;
                            if let Some(emit_sender) = &state.emit_sender {
                                emit_sender.device_restore_changed(message).await;
                            }
                            Self::schedule_terminal_remote_relation_zone_removal(
                                myself.clone(),
                                state,
                                cleanup_attempt,
                            );
                        }
                    }
                    RemoteRelationResumeOutcome::Established {
                        session_id,
                        share_revision,
                        prepared_output,
                    } => {
                        let device_id = attempt.relation.stable_device_id.clone();
                        if let Some((zone_id, device_id, attach_token)) = Self::complete_remote_relation_established(
                            state,
                            attempt,
                            session_id,
                            share_revision,
                            prepared_output,
                            release_capability,
                        )
                        .await
                            && let Some(zone_manager) = state.zone_manager.clone()
                        {
                            prepared_session = true;
                            Self::drive_remote_output_route_resume(state, &myself, &device_id).await;
                            Self::schedule_remote_relation_attach(
                                state,
                                myself.clone(),
                                zone_manager,
                                zone_id,
                                device_id,
                                attach_token,
                            );
                        } else if state.remote_relation_is_inactive_or_awaiting(&device_id) {
                            tracing::debug!(
                                "late or mismatched automatic resume result ignored without installing session"
                            );
                        }
                    }
                    RemoteRelationResumeOutcome::ProviderUpgradeRequired => {
                        if let Some(emit) = state.emit_sender.clone()
                            && let Some(warning) = state.recovery_upgrade_warning(&attempt)
                        {
                            emit.warning(warning).await;
                        }
                    }
                    RemoteRelationResumeOutcome::Rejected(_) | RemoteRelationResumeOutcome::Retryable => {}
                }
                // Every result ends its own request even when its payload is
                // stale. The existing request identity check leaves successor
                // requests, accepted sessions and terminal cleanup untouched.
                let endpoint_id = finished_attempt.relation.owner_endpoint_id;
                let device_id = finished_attempt.relation.stable_device_id.clone();
                if current_request {
                    state.finish_default_preparation(&device_id, prepared_session);
                }
                if state.complete_remote_relation_retryable(finished_attempt) {
                    Self::wake_remote_relations(state, &myself, endpoint_id, Some(&device_id));
                }
            }

            DeviceManagerMessage::CompleteTerminalRemoteRelationCleanup {
                zone_id,
                relation,
                device_instance_id,
                recovery_generation,
                control_revision,
                request_generation,
                wake_revision,
                stage,
            } => {
                let attempt = RemoteRelationResumeAttempt {
                    zone_id,
                    relation,
                    device_instance_id,
                    recovery_generation,
                    control_revision,
                    request_generation,
                    wake_revision,
                };
                if state.terminal_relation_cleanup_attempt_is_current(&attempt) {
                    match stage {
                        TerminalRemoteRelationCleanupStage::ZoneRemoved { succeeded } => {
                            if succeeded
                                && state.advance_terminal_relation_cleanup(
                                    &attempt,
                                    TerminalRemoteRelationCleanupProgress::ZoneRemoval,
                                    TerminalRemoteRelationCleanupProgress::ClockRemoval,
                                )
                            {
                                // The current relation is still quarantined. Zone consumed
                                // the remote owner's absence proof; release only this
                                // relation's source-side reservations, leaving detached
                                // session release responsibility with its existing owner.
                                state.precise_output_reservations.retain(|scope, _| {
                                    scope.is_local()
                                        || scope.zone_id != attempt.zone_id
                                        || scope.participant_id != attempt.relation.stable_device_id
                                });
                                Self::schedule_terminal_remote_relation_clock_removal(myself.clone(), state, attempt);
                            } else {
                                state.reset_terminal_relation_cleanup_retry(&attempt);
                            }
                        }
                        TerminalRemoteRelationCleanupStage::ClockMemberRemoved {
                            target_absent,
                            remaining_member_count,
                        } => {
                            tracing::debug!(
                                device_id = attempt.relation.stable_device_id,
                                remaining_member_count,
                                "terminal relation clock removal acknowledged"
                            );
                            if target_absent
                                && state.advance_terminal_relation_cleanup(
                                    &attempt,
                                    TerminalRemoteRelationCleanupProgress::ClockRemoval,
                                    TerminalRemoteRelationCleanupProgress::Persistence,
                                )
                            {
                                Self::complete_terminal_remote_relation_persistence(state, attempt, true);
                            } else {
                                state.reset_terminal_relation_cleanup_retry(&attempt);
                            }
                        }
                    }
                }
            }

            DeviceManagerMessage::CompleteRemoteRelationAttach {
                device_id,
                attach_token,
                succeeded,
            } => {
                if let Some(zone_id) = state.complete_remote_relation_attach(&device_id, attach_token, succeeded) {
                    tracing::debug!(event = "remote_relation_attach_completed", %attach_token, zone_id = %zone_id, succeeded,
                        retry_from_retained_wake = !succeeded, "Remote relation attachment completed");
                    if succeeded {
                        if let Some(server) = state.endpoint_server.clone() {
                            let zone = zone_id.clone();
                            let device = device_id.clone();
                            tokio::spawn(async move {
                                if let Err(error) = server.settle_attached_zone_output_recovery(zone, device).await {
                                    tracing::debug!(%error, "Zone recovery output result publication failed");
                                }
                            });
                        }
                        Self::schedule_remote_relation_authority_reconcile(state, zone_id, device_id);
                    } else if let Some(endpoint_id) = state
                        .remote_relation_convergence
                        .get(&device_id)
                        .map(|entry| entry.relation.owner_endpoint_id)
                    {
                        // Consuming a retained wake still checks current endpoint
                        // admission and permission; it cannot wake sibling relations.
                        Self::wake_remote_relations(state, &myself, endpoint_id, Some(&device_id));
                    }
                }
            }

            DeviceManagerMessage::RemoveRemoteDevicesWithRuntimeCleanupFence {
                endpoint_id,
                observed_cursor,
                reason,
            } => {
                let current_cursor = state.remote_snapshot_cursors.get(&endpoint_id).copied().map(|cursor| {
                    RuntimeCleanupRemoteDeviceCursor {
                        owner_epoch: cursor.owner_epoch,
                        sequence: cursor.sequence,
                    }
                });
                let stale_removal = should_skip_runtime_cleanup_remote_device_removal(
                    state.remote_snapshot_cursors.get(&endpoint_id).copied(),
                    observed_cursor,
                );

                if stale_removal {
                    tracing::debug!(
                        endpoint_id = %endpoint_id,
                        ?current_cursor,
                        ?observed_cursor,
                        "skip runtime cleanup remote device removal for newer cursor"
                    );
                } else {
                    tracing::info!(endpoint_id = %endpoint_id, ?reason, "remove remote devices with runtime cleanup fence");
                    Self::deactivate_remote_relations_for_endpoint(state, endpoint_id);
                    let removed_ids: Vec<DeviceId> = state
                        .remote_devices
                        .iter()
                        .filter(|(_, entry)| entry.endpoint_id == endpoint_id)
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in &removed_ids {
                        state.remote_devices.remove(id);
                    }
                    for id in &removed_ids {
                        if let Some(proxy) = state.remote_proxies.remove(id) {
                            proxy.actor.stop(Some(format!("Remote device proxy stopped: {reason}")));
                        }
                    }
                    let mut empty_devices: Vec<DeviceId> = Vec::new();
                    for (device_id, users) in state.device_users.iter_mut() {
                        users.retain(
                            |u| !matches!(u, DeviceUser::RemoteSession { endpoint_id: eid, .. } if *eid == endpoint_id),
                        );
                        if users.is_empty() {
                            empty_devices.push(device_id.clone());
                        }
                    }
                    for id in empty_devices {
                        state.device_users.remove(&id);
                    }
                    if !removed_ids.is_empty() {
                        if let Some(zone_manager) = &state.zone_manager {
                            let removed: Vec<(DeviceId, DeviceLostReason)> =
                                removed_ids.iter().cloned().map(|id| (id, reason.clone())).collect();
                            let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                                removed,
                                added: vec![],
                                fenced_zone_lifetimes: HashMap::new(),
                            });
                        }
                        if let Some(emit_sender) = &state.emit_sender {
                            emit_sender.devices_changed(()).await;
                        }
                    }
                }
            }

            DeviceManagerMessage::GetRemoteDeviceSnapshotCursor { endpoint_id, reply } => {
                let cursor = state.remote_snapshot_cursors.get(&endpoint_id).copied().map(|cursor| {
                    RuntimeCleanupRemoteDeviceCursor {
                        owner_epoch: cursor.owner_epoch,
                        sequence: cursor.sequence,
                    }
                });
                let _ = reply.send(cursor);
            }
            DeviceManagerMessage::GetRemoteRelationDeletePending {
                owner_endpoint_id,
                stable_device_id,
                reply,
            } => {
                let _ = reply.send(state.remote_relation_delete_pending_for(owner_endpoint_id, &stable_device_id));
            }

            DeviceManagerMessage::ListAllDevices(reply) => {
                let remote_devices: Vec<_> = state
                    .remote_devices
                    .iter()
                    .map(|(global_device_id, entry)| build_remote_device_info(global_device_id, entry))
                    .collect();

                tracing::debug!(remote_count = remote_devices.len(), "ListAllDevices");
                let _ = reply.send(remote_devices);
            }
        }
        Self::finish_default_replacement_requests(state, &myself).await;
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        myself: ActorRef<Self::Msg>,
        message: ractor::SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match &message {
            ractor::SupervisionEvent::ActorStarted(actor) => {
                tracing::trace!("DeviceManager: child actor started - {:?}", actor.get_name());
            }
            ractor::SupervisionEvent::ActorTerminated(actor, _, reason) => {
                tracing::info!(actor = ?actor.get_name(), ?reason, "Child actor terminated");
                // 清理 state 中对已终止 actor 的引用
                let terminated_id = actor.get_id();
                // A timed-out default rebuild still owns the join and identity.
                // Its retry must deliver termination proof before discarding them.
                if !matches!(
                    state.default_route_admission,
                    DefaultRouteAdmission::BlockedTermination | DefaultRouteAdmission::Rebuilding
                ) {
                    Self::clear_default_local_device_if_matches(state, terminated_id);
                }
                // 检查物理设备的 LocalDevice
                for runtime in state.devices.values_mut() {
                    if let Some(ref actor) = runtime.local_device {
                        if actor.get_id() == terminated_id {
                            if runtime
                                .local_device_handle
                                .as_ref()
                                .is_some_and(|join| join.stop_started.is_some())
                            {
                                break;
                            }
                            runtime.local_device = None;
                            runtime.local_device_handle = None;
                            break;
                        }
                    }
                }
                // 检查远程设备代理
                Self::forget_terminated_remote_proxy(state, terminated_id);
                if state
                    .default_local_device_handle
                    .as_ref()
                    .is_some_and(|join| join.stop_started.is_some())
                    || state.devices.values().any(|runtime| {
                        runtime
                            .local_device_handle
                            .as_ref()
                            .is_some_and(|join| join.stop_started.is_some())
                    })
                    || !state.pending_physical_terminations.is_empty()
                {
                    let _ = myself.cast(DeviceManagerMessage::PollDevices);
                }
            }
            ractor::SupervisionEvent::ActorFailed(actor, err) => {
                tracing::error!(actor = ?actor.get_name(), error = %err, "Child actor failed");
                // 同样清理引用
                let failed_id = actor.get_id();
                let default_actor_failed = state
                    .default_local_device
                    .as_ref()
                    .is_some_and(|default_actor| default_actor.get_id() == failed_id);
                #[cfg(feature = "sync-kernel")]
                if default_actor_failed {
                    DeviceManager::capture_failed_default_actor_generation(state);
                }
                let stopping = state
                    .default_local_device
                    .as_ref()
                    .is_some_and(|actor| actor.get_id() == failed_id)
                    && state
                        .default_local_device_handle
                        .as_ref()
                        .is_some_and(|join| join.stop_started.is_some())
                    || state.devices.values().any(|runtime| {
                        runtime
                            .local_device
                            .as_ref()
                            .is_some_and(|actor| actor.get_id() == failed_id)
                            && runtime
                                .local_device_handle
                                .as_ref()
                                .is_some_and(|join| join.stop_started.is_some())
                    });
                if stopping {
                    let _ = myself.cast(DeviceManagerMessage::PollDevices);
                    return Ok(());
                }
                Self::clear_default_local_device_if_matches(state, failed_id);
                let mut failed_device_id = None;
                if default_actor_failed {
                    DeviceManager::invalidate_default_projection_after_error(state);
                    failed_device_id = Some(DEFAULT_DEVICE_ID.to_string());
                } else {
                    for (device_id, runtime) in state.devices.iter_mut() {
                        if let Some(ref actor) = runtime.local_device {
                            if actor.get_id() == failed_id {
                                if Self::invalidate_local_runtime_binding(runtime) {
                                    failed_device_id = Some(device_id.clone());
                                }
                                break;
                            }
                        }
                    }
                }
                if let Some(device_id) = failed_device_id {
                    state.device_users.remove(&device_id);
                    if let Some(zone_manager) = &state.zone_manager {
                        let _ = zone_manager.cast(ZoneManagerMessage::DevicesUpdated {
                            removed: vec![(device_id.clone(), DeviceLostReason::LocalRuntimeError(err.to_string()))],
                            added: vec![],
                            fenced_zone_lifetimes: HashMap::new(),
                        });
                    }
                    if let Some(emit_sender) = &state.emit_sender {
                        emit_sender.devices_changed(()).await;
                    }
                    Self::commit_local_snapshot_if_ready(state, true);
                }
                Self::forget_terminated_remote_proxy(state, failed_id);
            }
            ractor::SupervisionEvent::ProcessGroupChanged(_) => {}
        }
        Ok(())
    }

    async fn post_stop(&self, _myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        tracing::info!("DeviceManager 停止");
        // 停止所有 LocalDevice
        for runtime in state.devices.values() {
            if let Some(ref actor) = runtime.local_device {
                actor.stop(Some("DeviceManager stopping".to_string()));
            }
        }
        // 停止默认设备的 LocalDevice
        if let Some(ref actor) = state.default_local_device {
            actor.stop(Some("DeviceManager stopping".to_string()));
        }
        // ractor closes the mailbox and marks this actor Stopping before
        // post_stop. Child RPCs now fail instead of waiting on this mailbox;
        // keep ownership until each original local task has actually exited.
        let mut local_joins = Vec::new();
        if let Some(join) = state.default_local_device_handle.take() {
            local_joins.push(join);
        }
        for runtime in state.devices.values_mut() {
            if let Some(join) = runtime.local_device_handle.take() {
                local_joins.push(join);
            }
        }
        for pending in state.pending_physical_terminations.values_mut() {
            if let Some(join) = pending.local_device_handle.take() {
                local_joins.push(join);
            }
        }
        for join in local_joins {
            if let Err(error) = join.await {
                tracing::warn!(%error, "local output task failed during DeviceManager shutdown");
            }
        }
        // 停止所有远程设备代理
        for (_, proxy) in state.remote_proxies.drain() {
            proxy.actor.stop(Some("DeviceManager stopping".to_string()));
        }
        for (_, session) in state.remote_established_sessions.drain() {
            Self::compensate_detached_remote_session(move || {
                let release_capability = session.release_capability.clone();
                let session_id = session.session_id.clone();
                async move { release_capability.release(&session_id).await }
            })
            .await;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) struct HermeticDeviceManager;

#[cfg(test)]
#[ractor::async_trait]
impl Actor for HermeticDeviceManager {
    type Msg = DeviceManagerMessage;
    type State = DeviceManagerState;
    type Arguments = ActorRef<ZoneManagerMessage>;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        zone_manager: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        // `cpal::Host` is retained because it is part of DeviceManagerState, but this
        // hermetic path never calls output_devices/default_output_device and never
        // opens a stream. The real DeviceManager mailbox handler remains the SUT.
        Ok(DeviceManagerState {
            file_feeds: Default::default(),
            local_audio_session: None,
            default_activation: None,
            #[cfg(test)]
            test_default_activation: None,
            output_route_policies: Default::default(),
            enumeration_ready: true,
            share_intent_ready: false,
            committed_local_snapshot: None,
            ready_notification_pending: false,
            devices: HashMap::new(),
            pending_physical_terminations: HashMap::new(),
            default_device_id: None,
            default_cpal_device: None,
            #[cfg(feature = "sync-kernel")]
            default_output_route: None,
            #[cfg(feature = "sync-kernel")]
            default_rebuild_generation: None,
            #[cfg(feature = "sync-kernel")]
            output_route_failure_delivery_outbox: Default::default(),
            default_replacement_replies: Vec::new(),
            default_route_admission: DefaultRouteAdmission::Unavailable,
            host: cpal::default_host(),
            emit_sender: None,
            default_local_device: None,
            default_local_device_handle: None,
            #[cfg(feature = "sync-kernel")]
            default_local_device_route_generation: None,
            default_projection_instance_id: None,
            default_occupancy: DeviceOccupancy::OccupiedSelf,
            default_route_holder_zone_id: None,
            device_users: HashMap::new(),
            precise_output_reservations: HashMap::new(),
            pending_precise_attaches: HashMap::new(),
            zone_manager: Some(zone_manager),
            remote_devices: HashMap::new(),
            remote_snapshot_cursors: HashMap::new(),
            prepared_default_output_cursors: HashMap::new(),
            remote_recovery_generations: HashMap::new(),
            remote_enumerate_eligibility: HashMap::new(),
            remote_control_eligibility: HashMap::new(),
            remote_runtime_admission: HashMap::new(),
            remote_permission_authority_stamps: HashMap::new(),
            remote_proxies: HashMap::new(),
            remote_established_sessions: HashMap::new(),
            remote_relation_convergence: HashMap::new(),
            remote_relation_quarantine: HashSet::new(),
            remote_relation_wake_revisions: HashMap::new(),
            remote_relation_request_generation_watermarks: HashMap::new(),
            remote_relation_mutation_leases: HashMap::new(),
            remote_proxy_incarnation_watermarks: HashMap::new(),
            remote_release_failures: HashMap::new(),
            endpoint_server: None,
            relay_store: None,
            device_access_coordinator: None,
            device_runtime_cleanup_retry_sender: None,
            actor_instance_counter: 0,
            default_local_device_instance_id: None,
        })
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        <DeviceManager as Actor>::handle(&DeviceManager, myself, message, state).await
    }

    async fn handle_supervisor_evt(
        &self,
        myself: ActorRef<Self::Msg>,
        message: ractor::SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        <DeviceManager as Actor>::handle_supervisor_evt(&DeviceManager, myself, message, state).await
    }

    async fn post_stop(&self, myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        <DeviceManager as Actor>::post_stop(&DeviceManager, myself, state).await
    }
}

#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) mod tests;
