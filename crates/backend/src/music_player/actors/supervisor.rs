//! MusicPlayerSupervisor - 顶层监督 Actor
//!
//! # 功能职责
//!
//! MusicPlayerSupervisor 是播放器 Actor 系统的顶层监督者，负责管理所有子 Actor 的生命周期。
//!
//! 主要功能：
//! - 启动子 Actor（SourceManager、DeviceManager、ZoneManager）
//! - 提供子 Actor 引用的查询接口
//! - 处理子 Actor 故障和重启
//! - 协调系统关闭
//!
//! # 架构说明
//!
//! Supervisor 在启动时创建以下子 Actor：
//! - SourceManager: 音源管理（音频元数据查询）
//! - DeviceManager: 设备管理（枚举本地设备）
//! - ZoneManager: 区域管理（创建和管理 Zone）
//!
//! 所有子 Actor 都链接到 Supervisor，如果 Supervisor 停止，子 Actor 也会停止。

#![allow(dead_code)]

use anyhow::Result;
use ractor::{Actor, ActorCell, ActorProcessingErr, ActorRef, ActorStatus, call};

use crate::music_player::types::{
    DeviceManagerMessage, SourceManagerMessage, SupervisorMessage, ZoneManagerMessage, ZoneStartupFatalCleanupLatch,
};

use super::{DeviceManager, SourceManager, ZoneManager};

/// MusicPlayerSupervisor 的状态
pub struct SupervisorState {
    /// ZoneManager 引用
    zone_manager: Option<ActorRef<ZoneManagerMessage>>,
    /// SourceManager 引用
    source_manager: Option<ActorRef<SourceManagerMessage>>,
    /// DeviceManager 引用
    device_manager: Option<ActorRef<DeviceManagerMessage>>,
    /// 是否已初始化
    initialized: bool,
    zone_child_graph: ZoneStartupFatalCleanupLatch,
    pending_shutdown_replies: Vec<ractor::RpcReplyPort<()>>,
    shutdown_retry_scheduled: bool,
    #[cfg(test)]
    force_device_manager_graceful_timeout: bool,
    #[cfg(test)]
    force_device_manager_kill_failure: bool,
    #[cfg(test)]
    force_device_manager_proof_failure: bool,
    #[cfg(test)]
    shutdown_probe: Option<tokio::sync::mpsc::UnboundedSender<&'static str>>,
}

impl Default for SupervisorState {
    fn default() -> Self {
        Self {
            zone_manager: None,
            source_manager: None,
            device_manager: None,
            initialized: false,
            zone_child_graph: ZoneStartupFatalCleanupLatch::default(),
            pending_shutdown_replies: Vec::new(),
            shutdown_retry_scheduled: false,
            #[cfg(test)]
            force_device_manager_graceful_timeout: false,
            #[cfg(test)]
            force_device_manager_kill_failure: false,
            #[cfg(test)]
            force_device_manager_proof_failure: false,
            #[cfg(test)]
            shutdown_probe: None,
        }
    }
}

/// MusicPlayerSupervisor Actor
///
/// 顶层监督者，管理所有子 Actor 的生命周期。
pub struct MusicPlayerSupervisor;

/// Supervisor 初始化参数
#[derive(Default)]
pub struct SupervisorArguments {
    /// 数据库路径（预留）
    pub db_path: Option<String>,
}

async fn stop_actor_best_effort(
    actor: &ActorCell,
    label: &'static str,
    timeout: Option<std::time::Duration>,
    force_graceful_timeout: bool,
    force_kill_failure: bool,
) -> Option<String> {
    if actor.get_status() == ActorStatus::Stopped {
        return None;
    }
    let graceful = if force_graceful_timeout {
        false
    } else {
        actor.stop_and_wait(Some("shutdown".to_string()), timeout).await.is_ok()
    };
    if graceful || actor.get_status() == ActorStatus::Stopped {
        return None;
    }
    if force_kill_failure {
        actor.kill();
        return Some(format!("{label} forced kill failure"));
    }
    match actor.kill_and_wait(timeout).await {
        Ok(()) => None,
        Err(_error) if actor.get_status() == ActorStatus::Stopped => None,
        Err(error) => Some(format!("{label} shutdown blocked: {error}")),
    }
}

async fn prove_actor_stopped(
    actor: &ActorCell,
    label: &'static str,
    timeout: Option<std::time::Duration>,
    force_unproven: bool,
) -> Option<String> {
    if force_unproven {
        return Some(format!("{label} termination remains unproven"));
    }
    if actor.get_status() == ActorStatus::Stopped {
        return None;
    }
    if actor
        .stop_and_wait(Some("shutdown_proof".to_string()), timeout)
        .await
        .is_ok()
        || actor.get_status() == ActorStatus::Stopped
    {
        return None;
    }
    match actor.kill_and_wait(timeout).await {
        Ok(()) => None,
        Err(_error) if actor.get_status() == ActorStatus::Stopped => None,
        Err(error) => Some(format!("{label} termination remains unproven: {error}")),
    }
}

#[ractor::async_trait]
impl Actor for MusicPlayerSupervisor {
    type Msg = SupervisorMessage;
    type State = SupervisorState;
    type Arguments = SupervisorArguments;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("MusicPlayerSupervisor pre_start: initializing");

        let mut state = SupervisorState::default();

        // 启动 SourceManager（使用唯一名称避免测试冲突）
        let src_name = format!("source_manager_{}", uuid::Uuid::now_v7());
        let (source_manager, _) = Actor::spawn_linked(Some(src_name), SourceManager, (), myself.get_cell())
            .await
            .map_err(|e| ActorProcessingErr::from(format!("Failed to spawn SourceManager: {}", e)))?;
        state.source_manager = Some(source_manager);

        // 启动 DeviceManager（使用唯一名称避免测试冲突）
        let dev_name = format!("device_manager_{}", uuid::Uuid::now_v7());
        let (device_manager, _) = Actor::spawn_linked(Some(dev_name), DeviceManager, (), myself.get_cell())
            .await
            .map_err(|e| ActorProcessingErr::from(format!("Failed to spawn DeviceManager: {}", e)))?;
        state.device_manager = Some(device_manager);

        // 启动 ZoneManager（使用唯一名称避免测试冲突）
        let zone_name = format!("zone_manager_{}", uuid::Uuid::now_v7());
        let (zone_manager, _) = Actor::spawn_linked(Some(zone_name), ZoneManager, (), myself.get_cell())
            .await
            .map_err(|e| ActorProcessingErr::from(format!("Failed to spawn ZoneManager: {}", e)))?;
        state.zone_child_graph = call!(zone_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch)
            .map_err(|error| ActorProcessingErr::from(format!("Failed to read Zone child graph: {error}")))?;
        state.zone_manager = Some(zone_manager);

        state.initialized = true;
        tracing::info!("MusicPlayerSupervisor: all child actors spawned successfully");

        Ok(state)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SupervisorMessage::Initialize => {
                tracing::info!("MusicPlayerSupervisor: Initialize message received");
            }

            SupervisorMessage::Shutdown { reply } => {
                tracing::info!("MusicPlayerSupervisor: Shutdown requested");
                state.shutdown_retry_scheduled = false;
                if !reply.is_closed() {
                    state.pending_shutdown_replies.push(reply);
                }
                let timeout = Some(std::time::Duration::from_secs(5));
                let zone_manager = state.zone_manager.as_ref().map(|actor| actor.get_cell());
                let device_manager = state.device_manager.as_ref().map(|actor| actor.get_cell());
                let source_manager = state.source_manager.as_ref().map(|actor| actor.get_cell());
                let mut cleanup_errors = Vec::new();
                let mut proof_errors = Vec::new();

                if let Some(zone_manager) = &zone_manager
                    && let Some(error) =
                        stop_actor_best_effort(zone_manager, "ZoneManager", timeout, false, false).await
                {
                    cleanup_errors.push(error);
                }
                let zone_manager_stopped = if let Some(zone_manager) = &zone_manager {
                    match prove_actor_stopped(zone_manager, "ZoneManager", timeout, false).await {
                        Some(error) => {
                            proof_errors.push(error);
                            false
                        }
                        None => true,
                    }
                } else {
                    true
                };
                #[cfg(test)]
                if zone_manager_stopped && let Some(probe) = &state.shutdown_probe {
                    let _ = probe.send("zone_manager_stopped_before_child_snapshot");
                }
                let pending_cleanup_owners_proven = if zone_manager_stopped {
                    state
                        .zone_child_graph
                        .prove_pending_spawn_cleanup_owners(timeout.expect("Supervisor shutdown timeout"))
                        .await
                } else {
                    false
                };
                if !pending_cleanup_owners_proven {
                    proof_errors.push("Zone startup pending cleanup owner remains unproven".to_string());
                }
                let zone_children = if zone_manager_stopped && pending_cleanup_owners_proven {
                    state.zone_child_graph.seal_and_snapshot_zone_children()
                } else {
                    Vec::new()
                };
                #[cfg(test)]
                if zone_manager_stopped
                    && pending_cleanup_owners_proven
                    && let Some(probe) = &state.shutdown_probe
                {
                    let _ = probe.send("zone_child_snapshot_sealed");
                }
                for child in &zone_children {
                    child.stop(Some("supervisor_shutdown".to_string()));
                }
                if let Some(device_manager) = &device_manager {
                    #[cfg(test)]
                    if let Some(probe) = &state.shutdown_probe {
                        let _ = probe.send("device_manager_cleanup_started");
                    }
                    #[cfg(test)]
                    let force_graceful_timeout = state.force_device_manager_graceful_timeout;
                    #[cfg(not(test))]
                    let force_graceful_timeout = false;
                    #[cfg(test)]
                    let force_kill_failure = state.force_device_manager_kill_failure;
                    #[cfg(not(test))]
                    let force_kill_failure = false;
                    if let Some(error) = stop_actor_best_effort(
                        device_manager,
                        "DeviceManager",
                        timeout,
                        force_graceful_timeout,
                        force_kill_failure,
                    )
                    .await
                    {
                        #[cfg(test)]
                        if force_kill_failure && let Some(probe) = &state.shutdown_probe {
                            let _ = probe.send("device_manager_kill_failed");
                        }
                        cleanup_errors.push(error);
                    }
                }
                if let Some(source_manager) = &source_manager {
                    #[cfg(test)]
                    if let Some(probe) = &state.shutdown_probe {
                        let _ = probe.send("source_manager_cleanup_started");
                    }
                    if let Some(error) =
                        stop_actor_best_effort(source_manager, "SourceManager", timeout, false, false).await
                    {
                        cleanup_errors.push(error);
                    }
                }

                #[cfg(test)]
                let force_device_manager_proof_failure = state.force_device_manager_proof_failure;
                #[cfg(not(test))]
                let force_device_manager_proof_failure = false;
                for (actor, label, force_unproven) in [
                    (
                        device_manager.as_ref(),
                        "DeviceManager",
                        force_device_manager_proof_failure,
                    ),
                    (source_manager.as_ref(), "SourceManager", false),
                ] {
                    if let Some(actor) = actor
                        && let Some(error) = prove_actor_stopped(actor, label, timeout, force_unproven).await
                    {
                        proof_errors.push(error);
                    }
                }
                for child in &zone_children {
                    if let Some(error) = prove_actor_stopped(child, "Zone child", timeout, false).await {
                        proof_errors.push(error);
                    }
                }
                cleanup_errors.extend(proof_errors.iter().cloned());
                if !cleanup_errors.is_empty() {
                    tracing::error!(
                        error_count = cleanup_errors.len(),
                        errors = ?cleanup_errors,
                        "MusicPlayerSupervisor shutdown required best-effort recovery"
                    );
                }
                if !proof_errors.is_empty() {
                    tracing::error!(
                        proof_error_count = proof_errors.len(),
                        "MusicPlayerSupervisor shutdown remains fatal because actor termination is unproven"
                    );
                    #[cfg(test)]
                    if let Some(probe) = &state.shutdown_probe {
                        let _ = probe.send("shutdown_proof_blocked");
                    }
                    if !state.shutdown_retry_scheduled {
                        state.shutdown_retry_scheduled = true;
                        myself.send_after(std::time::Duration::from_millis(50), || {
                            let (reply, receiver) = ractor::concurrency::oneshot();
                            drop(receiver);
                            SupervisorMessage::Shutdown { reply: reply.into() }
                        });
                    }
                    return Ok(());
                }
                tracing::info!("MusicPlayerSupervisor: all children stopped");
                state.zone_manager.take();
                state.device_manager.take();
                state.source_manager.take();
                for reply in state.pending_shutdown_replies.drain(..) {
                    let _ = reply.send(());
                }
                myself.stop(Some("shutdown".to_string()));
            }

            SupervisorMessage::GetZoneManager(reply) => {
                if let Some(zone_manager) = &state.zone_manager {
                    let _ = reply.send(zone_manager.clone());
                }
            }

            SupervisorMessage::GetSourceManager(reply) => {
                if let Some(source_manager) = &state.source_manager {
                    let _ = reply.send(source_manager.clone());
                }
            }

            SupervisorMessage::GetDeviceManager(reply) => {
                if let Some(device_manager) = &state.device_manager {
                    let _ = reply.send(device_manager.clone());
                }
            }

            SupervisorMessage::ChildFailed { actor_id, error } => {
                tracing::error!(actor_id = %actor_id, error, "Child actor failed");
                // TODO: 实现子 Actor 重启逻辑
            }

            #[cfg(test)]
            SupervisorMessage::SetTestShutdownBehavior {
                force_device_manager_graceful_timeout,
                force_device_manager_kill_failure,
                force_device_manager_proof_failure,
                probe,
            } => {
                state.force_device_manager_graceful_timeout = force_device_manager_graceful_timeout;
                state.force_device_manager_kill_failure = force_device_manager_kill_failure;
                state.force_device_manager_proof_failure = force_device_manager_proof_failure;
                state.shutdown_probe = Some(probe);
            }
        }
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: ractor::SupervisionEvent,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match &message {
            ractor::SupervisionEvent::ActorStarted(actor) => {
                tracing::trace!("MusicPlayerSupervisor: child actor started - {:?}", actor.get_name());
            }
            ractor::SupervisionEvent::ActorTerminated(actor, _, reason) => {
                tracing::warn!(actor = ?actor.get_name(), ?reason, "Child actor terminated");
            }
            ractor::SupervisionEvent::ActorFailed(actor, err) => {
                tracing::error!(actor = ?actor.get_name(), error = %err, "Child actor failed");
            }
            ractor::SupervisionEvent::ProcessGroupChanged(_) => {}
        }
        Ok(())
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        tracing::info!("MusicPlayerSupervisor stopped");
        Ok(())
    }
}

impl MusicPlayerSupervisor {
    /// 启动 MusicPlayerSupervisor Actor（使用唯一名称避免测试冲突）
    pub async fn start() -> Result<ActorRef<SupervisorMessage>> {
        let name = format!("music_player_supervisor_{}", uuid::Uuid::now_v7());
        let (actor_ref, _) = Actor::spawn(Some(name), MusicPlayerSupervisor, SupervisorArguments::default())
            .await
            .map_err(|e| anyhow::anyhow!("Failed to spawn MusicPlayerSupervisor: {}", e))?;

        Ok(actor_ref)
    }
}
