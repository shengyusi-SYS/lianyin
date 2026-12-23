//! Zone 辅助方法
//!
//! 包含音轨加载、播放列表管理、状态持久化等辅助功能。

use lianyin_share::structs::player_state::{DEFAULT_DEVICE_ID, ExclusionReason};
use lianyin_share::structs::zone_control::ZoneAccessError;
use lianyin_share::volume::{gain_to_percent, percent_to_gain};
use ractor::{ActorRef, call};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::state::RemoteDeviceRecoveryState;
use super::{Zone, ZoneState};
use crate::music_player::actors::device_manager::REMOTE_DEVICE_PREFIX;
use crate::music_player::types::{
    DeviceBusy, DeviceId, DeviceLostReason, DeviceManagerMessage, DeviceUser, LocalDeviceMessage, PlaybackState,
    SessionId, ZoneId, ZoneLifetimeId, ZoneMessage,
};

/// Resource ownership survives cancellation of the track that requested it.
pub(super) struct PendingDeviceActivation {
    id: Uuid,
    zone_lifetime_id: ZoneLifetimeId,
    manager: ActorRef<DeviceManagerMessage>,
    stage: DeviceActivationStage,
    worker: Option<JoinHandle<()>>,
    completed: Option<oneshot::Sender<()>>,
}

pub(super) struct DefaultDeviceActivation {
    pub(super) id: Uuid,
    pub(super) completion: oneshot::Receiver<()>,
}

enum DeviceActivationStage {
    Acquire(oneshot::Receiver<Result<Result<(), DeviceBusy>, String>>),
    Get(oneshot::Receiver<Result<Option<ActorRef<LocalDeviceMessage>>, String>>),
    Ready(ActorRef<LocalDeviceMessage>),
}

impl Zone {
    pub(super) fn start_default_device_activation(state: &mut ZoneState) -> Option<DefaultDeviceActivation> {
        if state.active_devices.contains_key(DEFAULT_DEVICE_ID)
            || state.pending_device_activations.contains_key(DEFAULT_DEVICE_ID)
            || Self::excluded_from_activation(state, DEFAULT_DEVICE_ID)
            || !Self::should_attempt_default_route_activation(state)
        {
            return None;
        }
        let manager = state.device_manager.clone()?;
        let id = Uuid::now_v7();
        let zone_lifetime_id = state.zone_lifetime_id;
        let (reply, response) = oneshot::channel();
        manager
            .cast(DeviceManagerMessage::TryAcquireForUser {
                device_id: DEFAULT_DEVICE_ID.to_owned(),
                user: DeviceUser::Zone(state.zone_id.clone()),
                reply: reply.into(),
            })
            .ok()?;
        let (sender, result) = oneshot::channel();
        let owner = state.myself.clone();
        let worker = tokio::spawn(async move {
            let _ = sender.send(response.await.map_err(|error| error.to_string()));
            let _ = owner.cast(ZoneMessage::DeviceActivationReady {
                device_id: DEFAULT_DEVICE_ID.to_owned(),
                id,
                zone_lifetime_id,
            });
        });
        let (completed, completion) = oneshot::channel();
        state.pending_device_activations.insert(
            DEFAULT_DEVICE_ID.to_owned(),
            PendingDeviceActivation {
                id,
                zone_lifetime_id,
                manager,
                stage: DeviceActivationStage::Acquire(result),
                worker: Some(worker),
                completed: Some(completed),
            },
        );
        Some(DefaultDeviceActivation { id, completion })
    }

    pub(super) fn settle_default_device_activation(state: &mut ZoneState, id: Uuid, adopt: bool) {
        if state
            .pending_device_activations
            .get(DEFAULT_DEVICE_ID)
            .is_some_and(|activation| activation.id == id)
        {
            let device_id = DEFAULT_DEVICE_ID.to_owned();
            if adopt {
                Self::take_ready_device_activation(state, &device_id);
            } else {
                Self::cancel_pending_device_activation(state, &device_id);
            }
        }
    }

    pub(super) fn cancel_pending_device_activation(state: &mut ZoneState, device_id: &DeviceId) {
        let Some(pending) = state.pending_device_activations.get(device_id) else {
            return;
        };
        // FIFO with the original acquire/Get. Never let a late worker unregister
        // a later acquisition by this same Zone.
        let _ = pending.manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
            device_id: device_id.clone(),
            user: DeviceUser::Zone(state.zone_id.clone()),
        });
        if let Some(mut pending) = state.pending_device_activations.remove(device_id) {
            if let Some(worker) = pending.worker.take() {
                worker.abort();
                state.source_preparation.tasks.register(worker);
            }
        }
    }

    pub(super) async fn complete_device_activation(
        state: &mut ZoneState,
        device_id: DeviceId,
        id: Uuid,
        zone_lifetime_id: ZoneLifetimeId,
    ) {
        let Some(pending) = state.pending_device_activations.get(&device_id) else {
            return;
        };
        if pending.id != id || pending.zone_lifetime_id != zone_lifetime_id {
            return;
        }
        if state.zone_lifetime_id != zone_lifetime_id
            || !state.device_ids.contains(&device_id)
            || state
                .device_manager
                .as_ref()
                .is_none_or(|manager| manager.get_id() != pending.manager.get_id())
        {
            Self::cancel_pending_device_activation(state, &device_id);

            return;
        }
        let Some(mut pending) = state.pending_device_activations.remove(&device_id) else {
            return;
        };
        if let Some(worker) = pending.worker.take() {
            state.source_preparation.tasks.register(worker);
        }
        match &mut pending.stage {
            DeviceActivationStage::Acquire(result) => {
                match result.try_recv() {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(busy))) => {
                        tracing::warn!(zone = %state.name, device_id, owner = ?busy.owner, busy_users = ?busy.busy_users, "设备未取得使用权，跳过激活");

                        return;
                    }
                    other => {
                        tracing::warn!(zone = %state.name, device_id, result = ?other, "TryAcquireForUser 调用失败");

                        return;
                    }
                }
                let (reply, response) = oneshot::channel();
                let sent = pending
                    .manager
                    .cast(DeviceManagerMessage::GetLocalDevice {
                        device_id: device_id.clone(),
                        reply: reply.into(),
                    })
                    .is_ok();
                let (sender, result) = oneshot::channel();
                let owner = state.myself.clone();
                let target = device_id.clone();
                pending.worker = Some(tokio::spawn(async move {
                    let result = if sent {
                        response.await.map_err(|error| error.to_string())
                    } else {
                        Err("DeviceManager GetLocalDevice request was not delivered".to_owned())
                    };
                    let _ = sender.send(result);
                    let _ = owner.cast(ZoneMessage::DeviceActivationReady {
                        device_id: target,
                        id,
                        zone_lifetime_id,
                    });
                }));
                pending.stage = DeviceActivationStage::Get(result);
                state.pending_device_activations.insert(device_id, pending);
            }
            DeviceActivationStage::Get(result) => match result.try_recv() {
                Ok(Ok(Some(actor))) => {
                    pending.stage = DeviceActivationStage::Ready(actor);
                    if let Some(completed) = pending.completed.take() {
                        let _ = completed.send(());
                    }
                    state.pending_device_activations.insert(device_id.clone(), pending);
                    let _ = state.myself.cast(ZoneMessage::DevicesUpdated {
                        removed: Vec::new(),
                        added: vec![device_id],
                        control_authority_revision: Self::current_control_authority_revision(),
                    });
                }
                other => {
                    tracing::debug!(zone = %state.name, device_id, result = ?other, "取得的设备尚未就绪，回滚占用");
                    let _ = pending.manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                        device_id,
                        user: DeviceUser::Zone(state.zone_id.clone()),
                    });
                }
            },
            DeviceActivationStage::Ready(_) => {
                state.pending_device_activations.insert(device_id, pending);
            }
        }
    }

    pub(super) fn take_ready_device_activations(state: &mut ZoneState) -> Vec<DeviceId> {
        let ids: Vec<_> = state.pending_device_activations.keys().cloned().collect();
        ids.into_iter()
            .filter(|id| Self::take_ready_device_activation(state, id))
            .collect()
    }

    fn take_ready_device_activation(state: &mut ZoneState, device_id: &DeviceId) -> bool {
        let Some(pending) = state.pending_device_activations.get(device_id) else {
            return false;
        };
        let DeviceActivationStage::Ready(actor) = &pending.stage else {
            return false;
        };
        if state.zone_lifetime_id != pending.zone_lifetime_id
            || !state.device_ids.contains(device_id)
            || state
                .device_manager
                .as_ref()
                .is_none_or(|manager| manager.get_id() != pending.manager.get_id())
        {
            Self::cancel_pending_device_activation(state, device_id);
            return false;
        }
        let actor = actor.clone();
        let existing = state.active_devices.get(device_id).cloned();
        let changed = existing
            .as_ref()
            .is_none_or(|existing| existing.get_id() != actor.get_id());
        if !is_local_device(device_id) {
            let _ = actor.cast(LocalDeviceMessage::SetZoneRef {
                session_id: SessionId::remote_proxy_ignored(),
                zone_ref: state.myself.clone(),
            });
        }
        // Transfer the acquire responsibility to active_devices, without unregistering.
        state.pending_device_activations.remove(device_id);
        state.active_devices.insert(device_id.clone(), actor);
        changed
    }

    async fn current_default_route_holder_zone_id(state: &ZoneState) -> Option<ZoneId> {
        let device_manager = state.device_manager.as_ref()?;

        match call!(device_manager, |reply| {
            DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot(reply)
        }) {
            Ok(snapshot) => snapshot.current_holder_zone_id,
            Err(error) => {
                tracing::warn!(zone = %state.name, error = %error, "查询默认路由当前承接方失败");
                None
            }
        }
    }

    pub(super) async fn default_runtime_route_holder_for_removed(
        state: &ZoneState,
        removed: &[(DeviceId, DeviceLostReason)],
    ) -> Option<ZoneId> {
        let has_runtime_route_changed = removed.iter().any(|(device_id, reason)| {
            device_id == DEFAULT_DEVICE_ID && matches!(reason, DeviceLostReason::RuntimeRouteChanged)
        });

        if !has_runtime_route_changed {
            return None;
        }

        Self::current_default_route_holder_zone_id(state).await
    }

    pub(super) fn should_ignore_default_runtime_route_removal_for_current_holder(
        state: &ZoneState,
        device_id: &str,
        reason: &DeviceLostReason,
        current_holder_zone_id: Option<&str>,
    ) -> bool {
        device_id == DEFAULT_DEVICE_ID
            && matches!(reason, DeviceLostReason::RuntimeRouteChanged)
            && current_holder_zone_id == Some(state.zone_id.as_str())
    }

    pub(super) fn should_attempt_default_route_activation(state: &ZoneState) -> bool {
        state.zone_id == lianyin_share::structs::player_state::DEFAULT_ZONE_ID
            || state.playback_state != PlaybackState::Stopped
            || state.current_track.is_some()
            || state
                .current_index
                .and_then(|index| Self::active_music_id_at(state, index))
                .is_some()
    }

    /// 只有设备本身不可用的 reason 才跳过激活。
    /// OccupiedOther 不应在此阻止——TryAcquireForUser 会处理真正的占用冲突。
    fn should_skip_activation_for_exclusion(reason: ExclusionReason) -> bool {
        matches!(
            reason,
            ExclusionReason::PermissionRevoked | ExclusionReason::LeaseExpired | ExclusionReason::Disabled
        )
    }

    fn excluded_from_activation(state: &ZoneState, device_id: &str) -> bool {
        state.excluded_devices.iter().any(|excluded| {
            excluded.device_id == device_id && Self::should_skip_activation_for_exclusion(excluded.reason)
        })
    }

    fn unactivated_device_ids(state: &ZoneState) -> Vec<DeviceId> {
        state
            .device_ids
            .iter()
            .filter(|device_id| !state.active_devices.contains_key(*device_id))
            .cloned()
            .collect()
    }

    pub(super) fn persist_output_level(
        zone: &ZoneId,
        members: &[DeviceId],
        output: &DeviceId,
        gain: f32,
    ) -> Result<u8, ZoneAccessError> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err(ZoneAccessError::InvalidRequest);
        }
        if !members.contains(output) {
            return Err(ZoneAccessError::StaleRevision);
        }
        let percent = gain_to_percent(gain).round() as u8;
        crate::db::AppDb::get()
            .set_zone_output_level(zone, output, percent)
            .map_err(|error| {
                if let Some(reason) = error.downcast_ref::<ZoneAccessError>() {
                    *reason
                } else {
                    tracing::warn!(%zone, %output, %error, "could not save Zone output level");
                    ZoneAccessError::HostUnavailable
                }
            })?;
        Ok(percent)
    }

    pub(super) fn apply_output_level(state: &mut ZoneState, output: &str, percent: u8) {
        if percent == 100 {
            state.output_levels.remove(output);
        } else {
            state.output_levels.insert(output.to_owned(), percent);
        }
        if let Some(binding) = state.precise_outputs.get(output) {
            Self::send_output_gain(state, output, binding);
        }
        Self::publish_shared_state(state);
    }

    pub(super) fn broadcast_volume_to_devices(state: &ZoneState) {
        for (device_id, output) in &state.precise_outputs {
            Self::send_output_gain(state, device_id, output);
        }
    }

    pub(super) fn send_output_gain(state: &ZoneState, device_id: &str, output: &super::state::PreciseOutputBinding) {
        let volume = state.output_gain(device_id);
        if let Some(facts) = &output.facts {
            facts.set_gain(volume);
            return;
        }
        if let Err(error) = output.actor.cast(LocalDeviceMessage::SetVolume {
            session_id: output.scope.session_id(),
            volume,
            execution: Some(output.execution),
        }) {
            tracing::warn!(%device_id, %error, "Precise volume delivery failed");
        }
    }

    pub(super) async fn refresh_added_active_devices(state: &mut ZoneState, added: &[DeviceId]) -> Vec<DeviceId> {
        let Some(device_manager) = state.device_manager.clone() else {
            return Vec::new();
        };

        let mut refreshed_device_ids = Vec::new();
        for device_id in added {
            if Self::take_ready_device_activation(state, device_id) {
                refreshed_device_ids.push(device_id.clone());
                continue;
            }
            if state.pending_device_activations.contains_key(device_id) {
                continue;
            }
            let Some(existing_device) = state.active_devices.get(device_id).cloned() else {
                continue;
            };

            match call!(device_manager, |reply| {
                DeviceManagerMessage::GetLocalDevice {
                    device_id: device_id.clone(),
                    reply,
                }
            }) {
                Ok(Some(current_device)) if current_device.get_id() != existing_device.get_id() => {
                    // LocalDevice receives its exact scoped Zone reference during attachment.
                    // RemoteDeviceProxy still owns one established DeviceSession and ignores this
                    // backend-only placeholder while retaining the Zone terminal callback owner.
                    if !is_local_device(device_id) {
                        let _ = current_device.cast(LocalDeviceMessage::SetZoneRef {
                            session_id: SessionId::remote_proxy_ignored(),
                            zone_ref: state.myself.clone(),
                        });
                    }
                    state.active_devices.insert(device_id.clone(), current_device);
                    refreshed_device_ids.push(device_id.clone());
                    tracing::info!(zone = %state.name, device_id, "刷新 added 设备的活动 actor 引用");
                }

                Ok(Some(_)) | Ok(None) => {}
                Err(error) => {
                    tracing::warn!(zone = %state.name, device_id, error = %error, "刷新 added 设备的活动 actor 失败");
                }
            }
        }

        refreshed_device_ids
    }

    /// 确保所有设备列表中的设备都已激活（含重试）
    pub(super) async fn ensure_active_devices(state: &mut ZoneState) -> Vec<DeviceId> {
        let previously_active: std::collections::HashSet<_> = state.active_devices.keys().cloned().collect();
        Self::activate_devices_once(state).await;

        let missing_device_ids: Vec<_> = Self::unactivated_device_ids(state)
            .into_iter()
            .filter(|id| !state.pending_device_activations.contains_key(id))
            .collect();
        if !missing_device_ids.is_empty() {
            let active_device_ids: Vec<_> = state.active_devices.keys().cloned().collect();
            tracing::info!(
                zone = %state.name,
                ?missing_device_ids,
                ?active_device_ids,
                "部分设备激活失败，500ms 后重试"
            );
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            Self::activate_devices_once(state).await;

            let remaining_device_ids = Self::unactivated_device_ids(state);
            if !remaining_device_ids.is_empty() {
                let active_device_ids: Vec<_> = state.active_devices.keys().cloned().collect();
                tracing::warn!(
                    zone = %state.name,
                    ?remaining_device_ids,
                    ?active_device_ids,
                    "重试后仍有设备未激活"
                );
            }
        }

        state
            .active_devices
            .keys()
            .filter(|device_id| !previously_active.contains(*device_id))
            .cloned()
            .collect()
    }

    /// 尝试激活所有未激活的设备（单次）
    async fn activate_devices_once(state: &mut ZoneState) {
        Self::take_ready_device_activations(state);
        if let Some(device_manager) = &state.device_manager {
            for device_id in state.device_ids.clone() {
                if state.active_devices.contains_key(&device_id)
                    || state.pending_device_activations.contains_key(&device_id)
                {
                    continue;
                }
                if Self::excluded_from_activation(state, &device_id) {
                    tracing::info!(zone = %state.name, device_id, "设备处于 exclusion，本轮跳过激活");
                    continue;
                }
                if device_id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID
                    && !Self::should_attempt_default_route_activation(state)
                {
                    tracing::info!(
                        zone = %state.name,
                        device_id,
                        playback_state = ?state.playback_state,
                        has_current_track = state.current_track.is_some(),
                        has_current_index = state.current_index.is_some(),
                        "默认路由激活被门控跳过"
                    );
                    continue;
                }
                // 原子 acquire：成功时设备表已写入；失败也可能是设备尚未就绪。
                let acquire = call!(device_manager, |reply| {
                    DeviceManagerMessage::TryAcquireForUser {
                        device_id: device_id.clone(),
                        user: DeviceUser::Zone(state.zone_id.clone()),
                        reply,
                    }
                });
                match acquire {
                    Ok(Ok(())) => {}
                    Ok(Err(busy)) => {
                        tracing::warn!(
                            zone = %state.name,
                            device_id,
                            owner = ?busy.owner,
                            busy_users = ?busy.busy_users,
                            "设备未取得使用权，跳过激活"
                        );
                        continue;
                    }
                    Err(e) => {
                        tracing::error!(zone = %state.name, error = %e, "TryAcquireForUser 调用失败");
                        continue;
                    }
                }
                match call!(device_manager, |reply| {
                    DeviceManagerMessage::GetLocalDevice {
                        device_id: device_id.clone(),
                        reply,
                    }
                }) {
                    Ok(Some(device)) => {
                        // A LocalDevice has no scoped pipeline yet. Its Zone reference is installed
                        // atomically with the subsequent load; the remote proxy keeps its existing
                        // DeviceSession and only records the Zone callback owner here.
                        if !is_local_device(&device_id) {
                            let _ = device.cast(LocalDeviceMessage::SetZoneRef {
                                session_id: SessionId::remote_proxy_ignored(),
                                zone_ref: state.myself.clone(),
                            });
                        }
                        state.active_devices.insert(device_id.clone(), device);
                        tracing::info!(zone = %state.name, device_id, "已激活设备");
                    }
                    Ok(None) => {
                        // 远端设备在 Zone 启动时可能尚未被 endpoint recovery Apply 注册
                        // （mDNS/iroh 发现链路存在短暂延迟），此时 rollback 即可，属于预期路径
                        if device_id.starts_with("remote:") {
                            tracing::debug!(zone = %state.name, device_id, "远端设备尚未就绪，稍后由 DevicesUpdated 触发 attach");
                        } else {
                            tracing::warn!(zone = %state.name, device_id, "无法获取设备");
                        }
                        // GetLocalDevice 失败时回滚 acquire
                        let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                            device_id: device_id.clone(),
                            user: DeviceUser::Zone(state.zone_id.clone()),
                        });
                    }
                    Err(e) => {
                        tracing::error!(zone = %state.name, error = %e, "获取设备失败");
                        let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                            device_id: device_id.clone(),
                            user: DeviceUser::Zone(state.zone_id.clone()),
                        });
                    }
                }
            }
        }
    }

    // ==================== 远端设备恢复状态机（P1-1） ====================

    /// 标记远端设备为离线
    pub(crate) fn mark_remote_offline(state: &mut ZoneState, device_id: &DeviceId, generation: u64) {
        let prev = state
            .device_recovery_state
            .insert(device_id.clone(), RemoteDeviceRecoveryState::Offline { generation });
        tracing::info!(
            zone = %state.name,
            device_id,
            generation,
            prev = ?prev,
            "远端设备标记为离线"
        );
    }

    #[cfg(test)]
    /// 标记远端设备正在恢复（递增 generation）
    pub(crate) fn mark_remote_recovering(state: &mut ZoneState, device_id: &DeviceId) -> u64 {
        let next_gen = state
            .device_recovery_state
            .get(device_id)
            .map(|s| match s {
                RemoteDeviceRecoveryState::Recovering { generation }
                | RemoteDeviceRecoveryState::Offline { generation }
                | RemoteDeviceRecoveryState::Failed { generation, .. } => generation + 1,
                RemoteDeviceRecoveryState::Online => 1,
            })
            .unwrap_or(1);
        let prev = state.device_recovery_state.insert(
            device_id.clone(),
            RemoteDeviceRecoveryState::Recovering { generation: next_gen },
        );
        tracing::info!(
            zone = %state.name,
            device_id,
            generation = next_gen,
            prev = ?prev,
            "远端设备标记为恢复中"
        );
        next_gen
    }

    #[cfg(test)]
    /// 标记远端设备恢复成功（在线）
    pub(crate) fn mark_remote_online(state: &mut ZoneState, device_id: &DeviceId) {
        let prev = state
            .device_recovery_state
            .insert(device_id.clone(), RemoteDeviceRecoveryState::Online);
        tracing::info!(
            zone = %state.name,
            device_id,
            prev = ?prev,
            "远端设备标记为在线"
        );
    }

    #[cfg(test)]
    /// 标记远端设备恢复失败
    pub(crate) fn mark_remote_failed(state: &mut ZoneState, device_id: &DeviceId, reason: String) {
        let current_gen = state
            .device_recovery_state
            .get(device_id)
            .map(|s| match s {
                RemoteDeviceRecoveryState::Recovering { generation }
                | RemoteDeviceRecoveryState::Offline { generation }
                | RemoteDeviceRecoveryState::Failed { generation, .. } => *generation,
                RemoteDeviceRecoveryState::Online => 0,
            })
            .unwrap_or(0);
        let prev = state.device_recovery_state.insert(
            device_id.clone(),
            RemoteDeviceRecoveryState::Failed {
                generation: current_gen,
                reason: reason.clone(),
            },
        );
        tracing::warn!(
            zone = %state.name,
            device_id,
            generation = current_gen,
            reason,
            prev = ?prev,
            "远端设备标记为恢复失败"
        );
    }
}

impl ZoneState {
    pub(super) fn output_gain(&self, output: &str) -> f32 {
        let percent = self.output_levels.get(output).copied().unwrap_or(100);
        self.volume * percent_to_gain(f32::from(percent))
    }
}

#[cfg(test)]
/// 校验恢复结果 fence：旧恢复结果不能覆盖新用户操作。
///
/// 返回 `true` 表示恢复结果仍然有效，可以应用；`false` 表示结果已过期，应丢弃。
///
/// 校验条件：
/// 1. 设备仍在 `active_devices` 中
/// 2. 设备恢复状态仍为 `Recovering` 且 generation 未变（未发起新恢复）
/// 3. `control_authority_revision` 未变（无用户操作介入）
pub(super) fn validate_recovery_fence(
    state: &ZoneState,
    device_id: &DeviceId,
    captured_recovery_generation: u64,
    captured_control_authority_revision: u64,
) -> bool {
    // 条件 1：设备仍在活动设备中
    if !state.active_devices.contains_key(device_id) {
        tracing::info!(
            zone = %state.name,
            device_id,
            captured_generation = captured_recovery_generation,
            "恢复结果 fence 失败：设备已不在 active_devices 中"
        );
        return false;
    }

    // 条件 2：设备恢复状态仍为 Recovering 且 generation 未变
    match state.device_recovery_state.get(device_id) {
        Some(RemoteDeviceRecoveryState::Recovering { generation }) if *generation == captured_recovery_generation => {}
        other => {
            tracing::info!(
                zone = %state.name,
                device_id,
                captured_generation = captured_recovery_generation,
                current_state = ?other,
                "恢复结果 fence 失败：设备恢复状态已变更"
            );
            return false;
        }
    }

    // 条件 3：control_authority_revision 未变
    let current_revision = Zone::current_control_authority_revision();
    if current_revision != captured_control_authority_revision {
        tracing::info!(
            zone = %state.name,
            device_id,
            captured_revision = captured_control_authority_revision,
            current_revision,
            "恢复结果 fence 失败：control_authority_revision 已变更（用户操作介入）"
        );
        return false;
    }

    true
}

/// 判断设备 ID 是否为本地设备（非远程代理）。
pub(super) fn is_local_device(device_id: &DeviceId) -> bool {
    !device_id.starts_with(REMOTE_DEVICE_PREFIX)
}
