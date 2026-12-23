//! MusicPlayerController - 音乐播放器统一控制接口
//!
//! # 功能职责
//!
//! MusicPlayerController 是音乐播放器系统的对外统一接口，封装了内部 Actor 系统的复杂性。
//!
//! 主要功能：
//! - 提供简单的异步 API 给外部调用
//! - 管理播放器生命周期（初始化、关闭）
//! - 路由请求到对应的 Actor
//!
//! # 使用方式
//!
//! ```rust,ignore
//! // 创建播放器
//! let controller = MusicPlayerController::new().await?;
//!
//! // 加载 MusicList 并播放
//! controller.set_current_zone(zone_id.clone()).await?;
//! controller.load_music_list(zone_id, music_list, None).await?;
//! controller.play(zone_id).await?;
//!
//! // 关闭播放器
//! controller.shutdown().await?;
//! ```
//!
//! # 架构说明
//!
//! Controller 持有以下 Actor 的引用：
//! - Supervisor: 顶层监督者
//! - ZoneManager: 区域管理
//! - SourceManager: 音源管理
//! - DeviceManager: 设备管理
//! - VolumeController: 音量控制

use anyhow::{Context, Result, anyhow};
use iroh::PublicKey;
use lianyin_share::structs::{
    emit::PlaybackBaselineProof,
    invoke::{QueueDeletionOutcome, QueueMutationIssue, QueueMutationIssueKind},
    music::{MusicId, MusicListEntryId},
    music_list::MusicList,
    player_state::{AudioDeviceInfoSerializable, OutputRoutePolicySnapshot, RemoteZoneDeviceRelation},
    query::PlayCursor,
    request::GetOutputDevicesResponse,
    zone_control::{ZoneAccessError, ZoneTarget, ZoneViewInterests},
};
use ractor::{Actor, ActorRef, call};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::RwLock;

#[cfg(test)]
use ractor::{ActorProcessingErr, concurrency::JoinHandle};
use std::time::Duration;

use crate::music_player::{
    VolumeController,
    types::{
        AudioDeviceInfo, AuthorityCommitResult, CommittedLocalDeviceSnapshot, CommittedZoneSyncSnapshot,
        CommittedZoneTransportReplacement, ControlEligibilityRevision, DefaultDeviceProjectionSnapshot, DeviceBusy,
        DeviceConfigPersist, DeviceId, DeviceLostReason, DeviceManagerMessage, DeviceOccupancy,
        DeviceRuntimeCleanupReport, DeviceRuntimeCleanupRetrySender, DeviceUser, EndpointRecoveryApply,
        EndpointRecoveryGeneration, LocalDeviceMessage, LocalDeviceRuntimeResolution, LocalShareIntent,
        LocalSnapshotUnavailable, OccupancyCompareResult, PlaybackLoopMode, PlaybackOrderMode, PlaybackPosition,
        PlaybackState, PlayerState, PreciseOperationGrant, RemoteIdentityResetReason, RemotePermissionAuthorityStamp,
        RemoteRelationResumeAttempt, SourceManagerMessage, SupervisorMessage, TrackInfo, VolumeMessage,
        ZoneCurrentPlayerStatePublication, ZoneExactPlaybackSeedPublication, ZoneId, ZoneInfo, ZoneManagerMessage,
        ZoneMessage, ZoneOrderProjectionPublication, ZoneSharedObservation, ZoneStartupFatalCleanupLatch,
        ZoneStartupLoadFailure, ZoneStartupPlaybackSeed,
    },
};

use super::actors::{EndpointClockRegistryMessage, MusicPlayerSupervisor};

#[derive(Debug)]
pub(crate) struct RemoteRelationMutationGuard {
    device_manager: ActorRef<DeviceManagerMessage>,
    device_id: DeviceId,
    mutation_token: uuid::Uuid,
    armed: bool,
}

impl RemoteRelationMutationGuard {
    pub(crate) fn token(&self) -> uuid::Uuid {
        self.mutation_token
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoteRelationMutationGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .device_manager
                .cast(DeviceManagerMessage::CancelRemoteRelationMutation {
                    device_id: self.device_id.clone(),
                    mutation_token: self.mutation_token,
                });
        }
    }
}

#[cfg(test)]
use super::actors::HermeticDeviceManager;

#[cfg(test)]
struct HermeticZoneManager;

#[cfg(test)]
#[ractor::async_trait]
impl Actor for HermeticZoneManager {
    type Msg = ZoneManagerMessage;
    type State = ();
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        if let ZoneManagerMessage::ListZones(reply) = message {
            let _ = reply.send(Vec::new());
        }
        Ok(())
    }
}

#[cfg(test)]
struct HermeticSupervisor;

#[cfg(test)]
#[ractor::async_trait]
impl Actor for HermeticSupervisor {
    type Msg = SupervisorMessage;
    type State = ();
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(())
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        if let SupervisorMessage::Shutdown { reply } = message {
            let _ = reply.send(());
            myself.stop(None);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) type RelationAttachReleaseProbe =
    std::sync::Arc<std::sync::Mutex<Option<(DeviceId, tokio::sync::oneshot::Sender<()>, Box<dyn FnOnce() + Send>)>>>;

#[cfg(test)]
pub(crate) struct HermeticPlaybackFixture {
    release_on_attached: RelationAttachReleaseProbe,
    controller: MusicPlayerController,
    supervisor: ActorRef<SupervisorMessage>,
    device_manager: ActorRef<DeviceManagerMessage>,
    zone_manager: ActorRef<ZoneManagerMessage>,
    supervisor_handle: JoinHandle<()>,
    device_manager_handle: JoinHandle<()>,
    zone_manager_handle: JoinHandle<()>,
}

#[cfg(test)]
impl HermeticPlaybackFixture {
    const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

    pub(crate) async fn spawn() -> Result<Self> {
        Self::spawn_inner(false, None).await
    }

    /// Real Zone/ZoneManager routing with no physical device enumeration or output.
    pub(crate) async fn spawn_with_live_zones() -> Result<Self> {
        Self::spawn_inner(true, None).await
    }

    #[cfg(not(feature = "local-preview"))]
    /// Real relation owner and Zone routing, with synthetic remote discovery only.
    pub(crate) async fn spawn_with_relation_owner(
        roster: Vec<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>,
    ) -> Result<Self> {
        Self::spawn_inner(true, Some(roster)).await
    }

    async fn spawn_inner(
        live_zones: bool,
        remote_roster: Option<Vec<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>>,
    ) -> Result<Self> {
        let (zone_manager, zone_manager_handle) = if live_zones {
            Actor::spawn(None, super::actors::ZoneManager, ()).await
        } else {
            Actor::spawn(None, HermeticZoneManager, ()).await
        }
        .map_err(|error| anyhow!("spawn hermetic ZoneManager: {error}"))?;
        let release_on_attached = RelationAttachReleaseProbe::default();
        let (device_manager, device_manager_handle) = match remote_roster {
            #[cfg(feature = "local-preview")]
            Some(_) => unreachable!("remote fixture constructor is excluded"),
            #[cfg(not(feature = "local-preview"))]
            Some(roster) => {
                super::actors::spawn_relation_owner_for_test(zone_manager.clone(), roster, release_on_attached.clone())
                    .await
            }
            None => Actor::spawn(None, HermeticDeviceManager, zone_manager.clone())
                .await
                .map_err(|error| anyhow!("spawn hermetic DeviceManager: {error}"))?,
        };
        let (supervisor, supervisor_handle) = Actor::spawn(None, HermeticSupervisor, ())
            .await
            .map_err(|error| anyhow!("spawn hermetic Supervisor: {error}"))?;
        let controller = MusicPlayerController::with_actor_refs_for_test(
            supervisor.clone(),
            device_manager.clone(),
            zone_manager.clone(),
        );
        if live_zones {
            zone_manager.cast(ZoneManagerMessage::SetDeviceManager {
                device_manager: device_manager.clone(),
            })?;
            *controller.zone_startup_fatal_cleanup_latch.write().await =
                call!(zone_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch)?;
        }

        Ok(Self {
            release_on_attached,
            controller,
            supervisor,
            device_manager,
            zone_manager,
            supervisor_handle,
            device_manager_handle,
            zone_manager_handle,
        })
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn spawn_with_local_outputs(
        infos: Vec<super::types::AudioDeviceInfo>,
    ) -> Result<(Self, std::collections::HashMap<String, super::TestOutputRoute>)> {
        Self::spawn_with_output_devices(infos.into_iter().map(|info| (info, None))).await
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn spawn_with_output_devices(
        outputs: impl IntoIterator<Item = (super::types::AudioDeviceInfo, Option<cpal::Device>)>,
    ) -> Result<(Self, std::collections::HashMap<String, super::TestOutputRoute>)> {
        let mut fixture = Self::spawn_inner(true, None).await?;
        fixture.device_manager.stop(None);
        fixture.device_manager_handle.await?;
        let (manager, handle, routes) = super::actors::spawn_pcm_receiver_manager_with_devices_for_test(outputs).await;
        manager.cast(DeviceManagerMessage::SetZoneManager {
            zone_manager: fixture.zone_manager.clone(),
        })?;
        fixture.zone_manager.cast(ZoneManagerMessage::SetDeviceManager {
            device_manager: manager.clone(),
        })?;
        fixture.device_manager = manager;
        fixture.device_manager_handle = handle;
        *fixture.controller.device_manager.write().await = Some(fixture.device_manager.clone());
        Ok((fixture, routes))
    }

    #[cfg(not(feature = "local-preview"))]
    /// Supply the enumeration boundary omitted by the hardwareless fixture.
    pub(crate) fn reconnect_test_output(&self, route: &super::TestOutputRoute, info: &super::types::AudioDeviceInfo) {
        let mut route = route.lock().unwrap();
        let policy = route.configure_policy(Default::default(), info.id.clone(), self.device_manager.clone());
        let mut policy = policy.lock().unwrap();
        policy.update_output_devices([]);
        policy.update_output_devices([(info.id.as_str(), &info.description)]);
        route.set_test_opened_device(info.id.parse().unwrap());
    }

    /// Deliver a real failed-binding event between successful Resume and Attached.
    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn release_before_next_attached(
        &self,
        device_id: DeviceId,
        fail_delivery: impl FnOnce() + Send + 'static,
    ) -> tokio::sync::oneshot::Receiver<()> {
        let (entered, observed) = tokio::sync::oneshot::channel();
        assert!(
            self.release_on_attached
                .lock()
                .unwrap()
                .replace((device_id, entered, Box::new(fail_delivery)))
                .is_none()
        );
        observed
    }

    pub(crate) fn controller(&self) -> MusicPlayerController {
        self.controller.clone()
    }

    pub(crate) async fn start_source_manager(&self) -> Result<(ActorRef<SourceManagerMessage>, JoinHandle<()>)> {
        let (actor, handle) = Actor::spawn(None, super::actors::SourceManager, ()).await?;
        *self.controller.source_manager.write().await = Some(actor.clone());
        Ok((actor, handle))
    }

    pub(crate) async fn shutdown(self) -> Result<()> {
        let zones = self.zone_manager.get_cell().get_children();
        let mut failures = Vec::new();
        // A parent's exit kills linked children without their post_stop cleanup.
        // Keep DeviceManager and AppDb alive until each Zone has stopped normally.
        for zone in &zones {
            if let Err(error) = zone.stop_and_wait(None, Some(Self::CLEANUP_TIMEOUT)).await {
                failures.push(format!("stop hermetic Zone {}: {error}", zone.get_id()));
            }
        }
        self.zone_manager.stop(None);
        if let Err(error) = Self::join_actor(self.zone_manager_handle, "ZoneManager").await {
            failures.push(error.to_string());
        }
        self.device_manager.stop(None);
        self.supervisor.stop(None);
        for (handle, actor) in [
            (self.device_manager_handle, "DeviceManager"),
            (self.supervisor_handle, "Supervisor"),
        ] {
            if let Err(error) = Self::join_actor(handle, actor).await {
                failures.push(error.to_string());
            }
        }
        if zones
            .iter()
            .any(|zone| zone.get_status() != ractor::ActorStatus::Stopped)
        {
            failures.push("hermetic Zone remained active after shutdown".to_string());
        }
        anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    async fn join_actor(handle: JoinHandle<()>, actor: &str) -> Result<()> {
        tokio::time::timeout(Self::CLEANUP_TIMEOUT, handle)
            .await
            .map_err(|_| anyhow!("timed out joining hermetic {actor}"))?
            .map_err(|error| anyhow!("failed joining hermetic {actor}: {error}"))
    }
}

fn restored_local_share_intent_occupancy(config: &DeviceConfigPersist) -> DeviceOccupancy {
    if config.enabled && matches!(config.share_intent, LocalShareIntent::Private) {
        DeviceOccupancy::OccupiedSelf
    } else {
        DeviceOccupancy::Free
    }
}

/// MusicPlayerController - 音乐播放器控制器
///
/// 提供对音乐播放器系统的高级访问接口。
/// 内部使用 Actor 模型实现，对外提供简单的异步 API。
///
/// # 线程安全
///
/// MusicPlayerController 实现了 Clone，可以安全地在多个任务间共享。
/// 使用 Arc 管理 Supervisor 引用，确保只有最后一个副本被 drop 时才发送 Shutdown。
#[derive(Clone)]
pub struct MusicPlayerController {
    /// A short-lived facade clone used only by an accepted selection effect.
    selection_guard: Option<super::selection::SelectionGuard>,
    /// Captured UI selection, used only until synchronous enqueue.
    playback_guard: Option<(crate::db::AppDb, lianyin_share::structs::invoke::PlaybackAuthorityGuard)>,
    playback_entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
    request_sequence: Option<u64>,
    dispatch_admission: Option<Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>>,
    /// 顶层监督者引用（使用 Arc 管理生命周期）
    supervisor: Arc<ActorRef<SupervisorMessage>>,
    /// ZoneManager 引用（懒加载）
    zone_manager: Arc<RwLock<Option<ActorRef<ZoneManagerMessage>>>>,
    /// SourceManager 引用（懒加载）
    source_manager: Arc<RwLock<Option<ActorRef<SourceManagerMessage>>>>,
    /// DeviceManager 引用（懒加载）
    device_manager: Arc<RwLock<Option<ActorRef<DeviceManagerMessage>>>>,
    /// VolumeController 引用（懒加载）
    volume_controller: Arc<RwLock<Option<ActorRef<VolumeMessage>>>>,
    device_access_coordinator: Arc<RwLock<Option<Arc<crate::device_access::DeviceAccessCoordinator>>>>,
    device_access_db: Arc<RwLock<Option<crate::db::AppDb>>>,
    cleanup_retry_worker_configured: Arc<AtomicBool>,
    zone_startup_fatal_cleanup_latch: Arc<RwLock<ZoneStartupFatalCleanupLatch>>,
}

impl MusicPlayerController {
    pub(crate) fn with_dispatch_admission(&self, sender: tokio::sync::oneshot::Sender<()>) -> Self {
        let mut scoped = self.clone();
        scoped.dispatch_admission = Some(Arc::new(std::sync::Mutex::new(Some(sender))));
        scoped
    }

    pub(crate) fn finish_dispatch_admission(&self) {
        if let Some(admission) = &self.dispatch_admission {
            admission.lock().unwrap_or_else(|error| error.into_inner()).take();
        }
    }

    /// Release the intake turn only after delivery; keep waiting for the original result.
    async fn dispatch_zone<R: Send + 'static>(
        &self,
        zone: &ActorRef<ZoneMessage>,
        build: impl FnOnce(ractor::RpcReplyPort<R>) -> ZoneMessage,
    ) -> Result<R> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.cast_zone(zone, build(sender.into()))?;
        self.finish_dispatch_admission();
        Ok(receiver.await?)
    }

    pub(crate) fn with_playback_guard(
        &self,
        db: crate::db::AppDb,
        guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
        entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
    ) -> Self {
        let mut scoped = self.clone();
        scoped.playback_guard = Some((db, guard));
        scoped.playback_entry = entry;
        scoped
    }

    pub(crate) fn with_entry_intent(&self, entry: lianyin_share::structs::zone_control::ZoneEntryIntent) -> Self {
        let mut scoped = self.clone();
        scoped.playback_entry = Some(entry);
        scoped
    }

    fn cast_zone(&self, zone: &ActorRef<ZoneMessage>, command: ZoneMessage) -> Result<()> {
        let send = || {
            zone.cast(command)?;
            Ok(())
        };
        match &self.playback_guard {
            Some((db, guard)) => db.with_current_playback_selection(guard, send),
            None => send(),
        }
    }

    pub(crate) fn with_request_sequence(&self, sequence: u64) -> Self {
        let mut scoped = self.clone();
        scoped.request_sequence = Some(sequence);
        scoped
    }

    pub(crate) fn request_sequence(&self) -> u64 {
        self.request_sequence
            .unwrap_or_else(super::selection::next_selection_id)
    }

    pub(crate) fn for_selection(&self, guard: super::selection::SelectionGuard) -> Self {
        let mut scoped = self.clone();
        scoped.selection_guard = Some(guard);
        scoped.playback_guard = None;
        scoped.playback_entry = None;
        scoped
    }

    pub(crate) fn selection_guard(&self) -> Option<&super::selection::SelectionGuard> {
        self.selection_guard.as_ref()
    }

    pub(crate) fn commit_selection<T>(&self, apply: impl FnOnce() -> Result<T>) -> Result<T> {
        match &self.selection_guard {
            Some(guard) => guard.commit(apply),
            None => apply(),
        }
    }

    fn selection_command(&self, command: ZoneMessage) -> ZoneMessage {
        match &self.selection_guard {
            Some(guard) => ZoneMessage::SelectionCommand {
                guard: guard.clone(),
                queue_publication: None,
                command: Box::new(command),
            },
            None => self.sequence_playback_input(command),
        }
    }

    fn sequence_playback_input(&self, command: ZoneMessage) -> ZoneMessage {
        use lianyin_share::structs::audio_input::AudioInputPurpose::Background;

        match &command {
            ZoneMessage::PlayAuthorized { .. }
            | ZoneMessage::ToggleAuthorized { .. }
            | ZoneMessage::Pause
            | ZoneMessage::Stop
            | ZoneMessage::Next(_)
            | ZoneMessage::Previous(_)
            | ZoneMessage::NextDirectControl(_)
            | ZoneMessage::PreviousDirectControl(_)
            | ZoneMessage::NextAuthorized { .. }
            | ZoneMessage::PreviousAuthorized { .. }
            | ZoneMessage::SeekAuthorized { .. }
            | ZoneMessage::SubmitAudioSource {
                purpose: Background, ..
            } => ZoneMessage::ControlRequest {
                entry: matches!(&command, ZoneMessage::SeekAuthorized { .. } | ZoneMessage::Pause)
                    .then(|| self.playback_entry.clone())
                    .flatten(),
                id: self.request_sequence(),
                command: Box::new(command),
            },
            _ => command,
        }
    }

    pub(crate) async fn select_track(
        &self,
        zone_id: ZoneId,
        request: super::selection::SelectionRequest,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        self.dispatch_zone(&zone, |reply| ZoneMessage::SelectTrack { request, reply })
            .await?
    }

    #[cfg(test)]
    pub(crate) fn install_volume_publication_test_gate() -> VolumePublicationTestGateGuard {
        let gate = Arc::new(VolumePublicationTestGate::default());
        let mut slot = VOLUME_PUBLICATION_TEST_GATE
            .lock()
            .expect("volume publication test gate lock");
        assert!(slot.is_none(), "volume publication test gate already installed");
        *slot = Some(gate.clone());
        VolumePublicationTestGateGuard(gate)
    }

    #[cfg(test)]
    pub(crate) async fn wait_on_volume_publication_test_gate() {
        let gate = VOLUME_PUBLICATION_TEST_GATE
            .lock()
            .expect("volume publication test gate lock")
            .clone();
        let Some(gate) = gate else { return };
        gate.entered.notify_one();
        gate.release.notified().await;
    }

    #[cfg(test)]
    pub(crate) async fn configure_cleanup_blocked_startup_test(
        &self,
        zone_probe: tokio::sync::mpsc::UnboundedSender<ActorRef<ZoneMessage>>,
        shutdown_probe: tokio::sync::mpsc::UnboundedSender<&'static str>,
        pending_spawn_cleanup_gate: Option<(std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>)>,
    ) -> Result<(
        ActorRef<SupervisorMessage>,
        ActorRef<ZoneManagerMessage>,
        ActorRef<DeviceManagerMessage>,
        ActorRef<SourceManagerMessage>,
        ZoneStartupFatalCleanupLatch,
    )> {
        let zone_manager = self
            .zone_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("ZoneManager not initialized"))?;
        let device_manager = self
            .device_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("DeviceManager not initialized"))?;
        let source_manager = self
            .source_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("SourceManager not initialized"))?;
        let pending_spawn_cleanup = pending_spawn_cleanup_gate.is_some();
        if let Some((owner_entered, owner_release)) = pending_spawn_cleanup_gate {
            zone_manager.cast(ZoneManagerMessage::SetTestStartupPendingSpawnCleanup {
                force_cleanup_budget_timeout: true,
                owner_entered,
                owner_release,
            })?;
        } else {
            zone_manager.cast(ZoneManagerMessage::SetTestStartupCleanupBehavior {
                force_graceful_timeout: true,
                force_kill_timeout: true,
            })?;
            zone_manager.cast(ZoneManagerMessage::SetTestForceStartupFinalizeFailure { enabled: true })?;
        }
        zone_manager.cast(ZoneManagerMessage::SetTestStartupZoneProbe { sender: zone_probe })?;
        self.supervisor.cast(SupervisorMessage::SetTestShutdownBehavior {
            force_device_manager_graceful_timeout: !pending_spawn_cleanup,
            force_device_manager_kill_failure: !pending_spawn_cleanup,
            force_device_manager_proof_failure: !pending_spawn_cleanup,
            probe: shutdown_probe,
        })?;
        let startup_child_graph = self.zone_startup_fatal_cleanup_latch.read().await.clone();
        Ok((
            (*self.supervisor).clone(),
            zone_manager,
            device_manager,
            source_manager,
            startup_child_graph,
        ))
    }

    pub(crate) async fn device_manager_ref(&self) -> Result<ActorRef<DeviceManagerMessage>> {
        self.device_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("DeviceManager not initialized"))
    }

    pub(crate) async fn has_current_remote_device_session(
        &self,
        endpoint_id: lianyin_share::EndpointId,
    ) -> Result<bool> {
        let manager = self.device_manager_ref().await?;
        ractor::call!(manager, |reply| DeviceManagerMessage::HasCurrentRemoteDeviceSession {
            endpoint_id,
            reply
        })
        .map_err(|error| anyhow!("could not query the current remote device session: {error}"))
    }

    /// 创建新的 MusicPlayerController
    pub async fn new() -> Result<Self> {
        let supervisor = MusicPlayerSupervisor::start().await?;

        let controller = Self {
            supervisor: Arc::new(supervisor),
            zone_manager: Arc::new(RwLock::new(None)),
            source_manager: Arc::new(RwLock::new(None)),
            device_manager: Arc::new(RwLock::new(None)),
            volume_controller: Arc::new(RwLock::new(None)),
            device_access_coordinator: Arc::new(RwLock::new(None)),
            device_access_db: Arc::new(RwLock::new(None)),
            selection_guard: None,
            playback_guard: None,
            playback_entry: None,
            request_sequence: None,
            dispatch_admission: None,
            cleanup_retry_worker_configured: Arc::new(AtomicBool::new(false)),
            zone_startup_fatal_cleanup_latch: Arc::new(RwLock::new(ZoneStartupFatalCleanupLatch::default())),
        };

        controller.initialize_refs().await?;

        Ok(controller)
    }

    #[cfg(test)]
    pub async fn with_device_manager_for_test(device_manager: ActorRef<DeviceManagerMessage>) -> Result<Self> {
        let controller = Self::new().await?;
        *controller.device_manager.write().await = Some(device_manager);
        Ok(controller)
    }

    #[cfg(test)]
    pub(crate) fn with_actor_refs_for_test(
        supervisor: ActorRef<SupervisorMessage>,
        device_manager: ActorRef<DeviceManagerMessage>,
        zone_manager: ActorRef<ZoneManagerMessage>,
    ) -> Self {
        Self {
            supervisor: Arc::new(supervisor),
            zone_manager: Arc::new(RwLock::new(Some(zone_manager))),
            source_manager: Arc::new(RwLock::new(None)),
            device_manager: Arc::new(RwLock::new(Some(device_manager))),
            volume_controller: Arc::new(RwLock::new(None)),
            device_access_coordinator: Arc::new(RwLock::new(None)),
            device_access_db: Arc::new(RwLock::new(None)),
            selection_guard: None,
            playback_guard: None,
            playback_entry: None,
            request_sequence: None,
            dispatch_admission: None,
            cleanup_retry_worker_configured: Arc::new(AtomicBool::new(false)),
            zone_startup_fatal_cleanup_latch: Arc::new(RwLock::new(ZoneStartupFatalCleanupLatch::default())),
        }
    }

    /// 初始化内部 Actor 引用
    async fn initialize_refs(&self) -> Result<()> {
        // 获取 ZoneManager
        let zone_manager = call!(*self.supervisor, SupervisorMessage::GetZoneManager)?;
        *self.zone_manager.write().await = Some(zone_manager.clone());
        let fatal_cleanup_latch = call!(zone_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch)?;
        *self.zone_startup_fatal_cleanup_latch.write().await = fatal_cleanup_latch;

        // 获取 SourceManager
        let source_manager = call!(*self.supervisor, SupervisorMessage::GetSourceManager)?;
        *self.source_manager.write().await = Some(source_manager);

        // 获取 DeviceManager
        let device_manager = call!(*self.supervisor, SupervisorMessage::GetDeviceManager)?;
        *self.device_manager.write().await = Some(device_manager.clone());

        // 设置 ZoneManager 的 DeviceManager 引用
        zone_manager.cast(ZoneManagerMessage::SetDeviceManager {
            device_manager: device_manager.clone(),
        })?;

        // 设置 DeviceManager 的 ZoneManager 引用（用于设备变更时通知 Zone）
        device_manager.cast(DeviceManagerMessage::SetZoneManager {
            zone_manager: zone_manager.clone(),
        })?;

        // 启动 VolumeController（使用唯一名称避免测试冲突）
        let (volume_controller, _) = Actor::spawn(
            Some(format!("volume_controller_{}", uuid::Uuid::now_v7())),
            VolumeController,
            (),
        )
        .await
        .expect("Failed to start VolumeController");
        *self.volume_controller.write().await = Some(volume_controller);

        // 注意：LoadZones 移到 load_zones() 方法中
        // 需要在 set_emit_sender() 之后调用 load_zones() 以确保 Zone 能够发送 emit

        Ok(())
    }

    /// 设置 EmitSender 给 ZoneManager 和 DeviceManager
    pub async fn set_emit_sender(
        &self,
        emit_sender: std::sync::Arc<dyn lianyin_share::structs::emit::EmitSenderTrait>,
    ) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        zone_manager.cast(ZoneManagerMessage::SetEmitSender {
            emit_sender: emit_sender.clone(),
        })?;

        // 同时设置给 DeviceManager
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::SetEmitSender { emit_sender })?;
        }

        Ok(())
    }

    pub async fn set_device_access_coordinator(
        &self,
        device_access_coordinator: Arc<crate::device_access::DeviceAccessCoordinator>,
    ) -> Result<()> {
        *self.device_access_coordinator.write().await = Some(device_access_coordinator.clone());
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::SetDeviceAccessCoordinator {
                device_access_coordinator,
            })?;
        }
        Ok(())
    }

    pub async fn configure_device_access_runtime(
        &self,
        device_access_coordinator: Arc<crate::device_access::DeviceAccessCoordinator>,
        db: crate::db::AppDb,
    ) -> Result<()> {
        *self.device_access_db.write().await = Some(db);
        self.set_device_access_coordinator(device_access_coordinator).await
    }

    pub(crate) async fn configure_device_runtime_cleanup_retry_handler(
        &self,
        handler: crate::handler::Handler,
    ) -> Result<()> {
        const CLEANUP_RETRY_QUEUE_CAPACITY: usize = 64;
        if self
            .cleanup_retry_worker_configured
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let (cleanup_retry_sender, mut cleanup_retry_receiver, cleanup_retry_in_flight) =
            DeviceRuntimeCleanupRetrySender::channel(CLEANUP_RETRY_QUEUE_CAPACITY);
        {
            let device_manager = self.device_manager.read().await;
            let Some(device_manager) = device_manager.as_ref() else {
                self.cleanup_retry_worker_configured.store(false, Ordering::Release);
                anyhow::bail!("DeviceManager not available");
            };
            if let Err(error) =
                device_manager.cast(DeviceManagerMessage::SetDeviceRuntimeCleanupRetrySender { cleanup_retry_sender })
            {
                self.cleanup_retry_worker_configured.store(false, Ordering::Release);
                return Err(error.into());
            }
        }
        let worker_configured = self.cleanup_retry_worker_configured.clone();
        tokio::spawn(async move {
            while let Some((device_id, cleanup_generation)) = cleanup_retry_receiver.recv().await {
                let report = handler
                    .continue_force_revoke_device_sharing(&device_id, cleanup_generation)
                    .await;
                cleanup_retry_in_flight.clear(&device_id, cleanup_generation);
                if !matches!(report, DeviceRuntimeCleanupReport::Complete { .. }) {
                    tracing::debug!(
                        device_id,
                        ?cleanup_generation,
                        ?report,
                        "periodic device runtime cleanup remains retryable"
                    );
                }
            }
            worker_configured.store(false, Ordering::Release);
        });
        Ok(())
    }

    pub(crate) async fn confirm_session_runtime_absent(&self, session_id: &str) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::ConfirmSessionRuntimeAbsent {
                session_id: session_id.to_string(),
                reply,
            }
        })?)
    }

    pub(crate) async fn resolve_local_device_runtime(&self, device_id: &str) -> Result<LocalDeviceRuntimeResolution> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::ResolveLocalDeviceRuntime {
                device_id: device_id.to_string(),
                reply,
            }
        })?)
    }

    pub async fn revoke_device_runtime(
        &self,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> DeviceRuntimeCleanupReport {
        let coordinator = self.device_access_coordinator.read().await.clone();
        let db = self.device_access_db.read().await.clone();
        let (Some(coordinator), Some(db)) = (coordinator, db) else {
            return DeviceRuntimeCleanupReport::Retryable {
                cleanup_generation,
                attempt: 0,
                pending_claims: 0,
                sessions: 0,
                occupancy_users: 0,
                pipeline_sessions: 0,
                reason: "device access runtime is not configured".to_string(),
            };
        };
        coordinator
            .revoke_device_runtime(self, &db, device_id, cleanup_generation)
            .await
    }

    /// 设置 EndpointClockRegistry 给 ZoneManager。
    ///
    /// 必须在 load_zones() 之前调用，确保 create/load/restore 路径不会回落为 None。
    pub async fn set_endpoint_clock_registry(
        &self,
        endpoint_clock_registry: ActorRef<EndpointClockRegistryMessage>,
    ) -> Result<()> {
        endpoint_clock_registry.cast(EndpointClockRegistryMessage::SetDeviceManager {
            device_manager: self.device_manager_ref().await?,
        })?;
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        zone_manager.cast(ZoneManagerMessage::SetEndpointClockRegistry {
            endpoint_clock_registry,
        })?;

        Ok(())
    }

    /// 加载所有 Zone（需要在 set_emit_sender 之后调用）
    pub async fn load_zones(&self) -> std::result::Result<(), ZoneStartupLoadFailure> {
        let zone_manager = self
            .zone_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| ZoneStartupLoadFailure::retryable("controller", anyhow!("ZoneManager not available")))?;

        let device_manager =
            self.device_manager.read().await.clone().ok_or_else(|| {
                ZoneStartupLoadFailure::retryable("controller", anyhow!("DeviceManager not available"))
            })?;

        match call!(zone_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager,
            reply,
        }) {
            Ok(result) => result,
            Err(error) => {
                let latch = self.zone_startup_fatal_cleanup_latch.read().await.clone();
                if latch.is_marked() {
                    Err(ZoneStartupLoadFailure::cleanup_blocked(
                        "manager_terminated",
                        anyhow!("ZoneManager terminated with unresolved startup cleanup"),
                    ))
                } else {
                    Err(ZoneStartupLoadFailure::retryable(
                        "manager_rpc",
                        anyhow::Error::from(error),
                    ))
                }
            }
        }
    }

    /// 关闭播放器（等待所有 Actor 完全停止）
    pub async fn shutdown(&self) -> Result<()> {
        call!(self.supervisor, |reply| SupervisorMessage::Shutdown { reply })?;
        self.supervisor
            .wait(Some(Duration::from_secs(5)))
            .await
            .map_err(|_| anyhow!("timed out waiting for MusicPlayerSupervisor termination"))?;
        Ok(())
    }

    // ============ Zone 管理 ============

    pub(crate) async fn begin_client_join(
        &self,
        input: super::client_members::BeginZoneJoin,
    ) -> Result<lianyin_share::structs::zone_control::ZoneJoinRequest> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::BeginClientJoin { input, reply })?
    }

    pub(crate) async fn decide_client_join(
        &self,
        zone_id: ZoneId,
        request_id: uuid::Uuid,
        caller: iroh::EndpointId,
        initial_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
        accept: bool,
    ) -> Result<lianyin_share::structs::zone_control::ZoneJoinRequest> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::DecideClientJoin {
            zone_id,
            request_id,
            caller,
            initial_capabilities,
            accept,
            reply
        })?
    }

    pub(crate) async fn cancel_client_join(
        &self,
        zone_id: ZoneId,
        request_id: uuid::Uuid,
        caller: iroh::EndpointId,
    ) -> Result<lianyin_share::structs::zone_control::ZoneJoinRequest> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::CancelClientJoin {
            zone_id,
            request_id,
            caller,
            reply
        })?
    }

    pub(crate) async fn set_client_capabilities(
        &self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: uuid::Uuid,
        capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
    ) -> Result<()> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::SetClientCapabilities {
            zone_id,
            client,
            membership_id,
            capabilities,
            reply
        })?
    }

    pub(crate) async fn remove_client_member(
        &self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: uuid::Uuid,
    ) -> Result<()> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::RemoveClientMember {
            zone_id,
            client,
            membership_id,
            reply
        })?
    }

    pub(crate) async fn retire_client_relationship(&self, client: iroh::EndpointId, before_epoch: u64) -> Result<()> {
        let guard = self.zone_manager.read().await;
        let manager = guard.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::RetireClientRelationship {
            client,
            before_epoch,
            reply
        })?
    }

    /// 创建新的播放区域
    pub async fn create_zone(&self, id: Option<&str>, name: &str, device_ids: Vec<DeviceId>) -> Result<ZoneId> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        let zone_id = call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
            id: id.map(|s| s.to_string()),
            name: name.to_string(),
            device_ids,
            reply
        })??;

        Ok(zone_id)
    }

    /// 删除播放区域
    pub async fn delete_zone(&self, zone_id: ZoneId) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        call!(zone_manager, |reply| ZoneManagerMessage::DeleteZone { zone_id, reply })??;
        Ok(())
    }

    /// 重命名播放区域
    pub async fn rename_zone(&self, zone_id: ZoneId, name: String) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        zone_manager.cast(ZoneManagerMessage::RenameZone { zone_id, name })?;
        Ok(())
    }

    /// 获取所有播放区域
    pub async fn get_all_zones(&self) -> Result<Vec<ZoneInfo>> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        let zones = call!(zone_manager, ZoneManagerMessage::ListZones)?;
        Ok(zones)
    }

    /// 获取区域引用（内部使用）
    pub(crate) async fn open_zone_input_session(
        &self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        resume: Option<lianyin_share::structs::zone_control::ZoneInputSession>,
    ) -> Result<lianyin_share::structs::zone_control::ZoneInputSession> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::OpenInputSession {
            client,
            resume,
            reply
        })??)
    }

    pub(crate) async fn submit_zone_command(
        &self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        request: lianyin_share::structs::zone_control::ZoneCommandRequest,
        selection: Option<
            Result<super::selection::PreparedEntrySelection, lianyin_share::structs::zone_control::ZoneCommandError>,
        >,
    ) -> Result<lianyin_share::structs::zone_control::ZoneCommandReceipt> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::RemoteControl {
            client,
            request,
            selection,
            reply
        })??)
    }

    pub(crate) async fn complete_zone_content(
        &self,
        zone_id: ZoneId,
        id: super::selection::SelectionContentId,
        selection: Result<
            super::selection::PreparedEntrySelection,
            lianyin_share::structs::zone_control::ZoneCommandError,
        >,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::CompleteSelectionContent {
            id,
            selection,
            reply
        })??)
    }

    pub(crate) async fn zone_command_result(
        &self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        operation_id: lianyin_share::structs::zone_control::ZoneOperationId,
    ) -> Result<lianyin_share::structs::zone_control::ZoneCommandReceipt> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::RemoteControlResult {
            client,
            operation_id,
            reply
        })??)
    }

    pub(crate) async fn commit_zone_queue_edit(
        &self,
        input: super::types::ZoneQueueEditInput,
        admission_error: Option<lianyin_share::structs::zone_control::ZoneEditError>,
    ) -> Result<crate::db::QueueEditSubmission> {
        let zone = self.get_zone(input.queue().target.zone_id.clone()).await?;
        self.dispatch_zone(&zone, |reply| ZoneMessage::CommitQueueEdit {
            input,
            admission_error,
            reply,
        })
        .await?
    }

    pub(crate) async fn commit_zone_workspace_edit(
        &self,
        input: super::types::ZoneWorkspaceEditInput,
    ) -> Result<crate::db::WorkspaceEditSubmission> {
        let zone = self.get_zone(input.target().zone_id.clone()).await?;
        call!(zone, |reply| ZoneMessage::CommitWorkspaceEdit { input, reply })?
    }

    pub(crate) async fn publish_zone_shared_state(&self, zone_id: ZoneId) -> Result<()> {
        self.get_zone(zone_id).await?.cast(ZoneMessage::PublishSharedState)?;
        Ok(())
    }

    async fn get_zone(&self, zone_id: ZoneId) -> Result<ActorRef<ZoneMessage>> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        let zone = call!(zone_manager, |reply| ZoneManagerMessage::GetZone {
            zone_id: zone_id.clone(),
            reply
        })?;

        zone.ok_or_else(|| {
            anyhow::Error::new(ZoneAccessError::ZoneGone).context(format!("Zone not found: {:?}", zone_id))
        })
    }

    pub async fn restore_local_share_intents(&self, configs: &[DeviceConfigPersist]) -> Result<()> {
        for config in configs {
            let occupancy = restored_local_share_intent_occupancy(config);
            self.set_device_occupancy(config.id.clone(), occupancy).await?;
        }
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        call!(device_manager, |reply| {
            DeviceManagerMessage::CommitLocalShareIntentBaseline { reply }
        })?;
        Ok(())
    }

    /// 设置当前播放区域
    pub async fn set_current_zone(&self, zone_id: ZoneId) -> Result<()> {
        let host_endpoint_id = crate::db::AppDb::get().get_auth_identity()?.public_key;
        self.select_control_target(ZoneTarget {
            zone_id,
            host_endpoint_id,
        })
        .await?;
        Ok(())
    }

    pub(crate) async fn select_control_target(&self, target: ZoneTarget) -> Result<AuthorityCommitResult> {
        let zone_manager = self
            .zone_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(zone_manager, |reply| ZoneManagerMessage::SelectControlTarget {
            target,
            reply
        })?
    }

    /// Local-only compatibility read. Never substitutes a local fallback for a remote target.
    pub async fn get_current_zone_id(&self) -> Result<ZoneId> {
        let zone_manager = self
            .zone_manager
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(zone_manager, ZoneManagerMessage::GetCurrentZone)?
    }

    /// 保存所有配置到数据库
    pub async fn save_config(&self) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        zone_manager.cast(ZoneManagerMessage::SaveConfig)?;
        Ok(())
    }

    /// 向区域添加设备
    pub async fn add_device_to_zone(&self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        call!(zone_manager, |reply| ZoneManagerMessage::AddDeviceToZone {
            zone_id,
            device_id,
            reply
        })??;
        Ok(())
    }

    /// 从区域移除设备
    pub async fn remove_device_from_zone(&self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        call!(zone_manager, |reply| ZoneManagerMessage::RemoveDeviceFromZone {
            zone_id,
            device_id,
            reply
        })??;
        Ok(())
    }

    /// 停止远端设备代理，触发代理 `post_stop` 释放远端 device session。
    pub async fn stop_remote_device_proxy(&self, device_id: DeviceId, reason: String) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        device_manager
            .cast(DeviceManagerMessage::StopRemoteDeviceProxy { device_id, reason })
            .map_err(|error| anyhow!("Failed to stop remote device proxy: {}", error))
    }

    pub(crate) async fn remote_relation_delete_pending(
        &self,
        owner_endpoint_id: lianyin_share::EndpointId,
        stable_device_id: DeviceId,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::GetRemoteRelationDeletePending {
                owner_endpoint_id,
                stable_device_id,
                reply,
            }
        })?)
    }

    /// Commit the existing relation CAS and enqueue its observation in the owner turn.
    pub(crate) async fn commit_existing_remote_zone_membership(
        &self,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        join_request_id: uuid::Uuid,
    ) -> Result<bool> {
        let manager = self.device_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("DeviceManager not available"))?;
        call!(manager, |reply| {
            DeviceManagerMessage::CommitExistingRemoteZoneMembership {
                zone_id,
                relation,
                join_request_id: Some(join_request_id),
                recovery_attempt: None,
                reply,
            }
        })?
        .map(|relation| relation.is_some())
    }

    pub(crate) async fn resolve_recovered_zone_output_membership(
        &self,
        attempt: RemoteRelationResumeAttempt,
        join_request_id: Option<uuid::Uuid>,
    ) -> Result<Option<RemoteZoneDeviceRelation>> {
        let manager = self.device_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("DeviceManager not available"))?;
        call!(manager, |reply| {
            DeviceManagerMessage::CommitExistingRemoteZoneMembership {
                zone_id: attempt.zone_id.clone(),
                relation: attempt.relation.clone(),
                recovery_attempt: Some(attempt),
                join_request_id,
                reply,
            }
        })?
    }

    pub(crate) async fn register_committed_remote_device_session(
        &self,
        zone_id: ZoneId,
        expected_relation: Option<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        device_instance_id: String,
        prepared_default: Option<lianyin_share::structs::request::PreparedDefaultOutput>,
        session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        mutation_token: uuid::Uuid,
        join_request_id: Option<uuid::Uuid>,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        let installed = call!(device_manager, |reply| {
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
            }
        })??;
        Ok(installed)
    }

    pub(crate) async fn reserve_remote_relation_mutation(
        &self,
        device_id: DeviceId,
    ) -> Result<Option<RemoteRelationMutationGuard>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        let mutation_token = call!(device_manager, |reply| {
            DeviceManagerMessage::ReserveRemoteRelationMutation {
                device_id: device_id.clone(),
                reply,
            }
        })?;
        Ok(mutation_token.map(|mutation_token| RemoteRelationMutationGuard {
            device_manager: device_manager.clone(),
            device_id,
            mutation_token,
            armed: true,
        }))
    }

    pub(crate) async fn prepare_existing_explicit_remote_relation(
        &self,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
    ) -> Result<Option<RemoteRelationMutationGuard>> {
        use crate::music_player::types::ExplicitRemoteRelationPreparation;
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        let device_id = relation.stable_device_id.clone();
        match call!(device_manager, |reply| {
            DeviceManagerMessage::PrepareExistingExplicitRemoteRelation {
                zone_id,
                relation,
                reply,
            }
        })? {
            ExplicitRemoteRelationPreparation::Reused => Ok(None),
            ExplicitRemoteRelationPreparation::Reserved(mutation_token) => Ok(Some(RemoteRelationMutationGuard {
                device_manager: device_manager.clone(),
                device_id,
                mutation_token,
                armed: true,
            })),
            ExplicitRemoteRelationPreparation::Busy => {
                Err(lianyin_share::structs::zone_control::ZoneAccessError::Conflict.into())
            }
            ExplicitRemoteRelationPreparation::Blocked => {
                anyhow::bail!("existing remote relation is quarantined, changed or busy")
            }
        }
    }

    pub(crate) async fn ensure_committed_remote_relation(
        &self,
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        let ensured = call!(device_manager, |reply| {
            DeviceManagerMessage::EnsureCommittedRemoteRelation {
                zone_id,
                relation,
                reply,
            }
        })?;
        Ok(ensured)
    }

    /// 等待当前远端关系的唯一挂接调度；成功不代表已开始媒体播放。
    pub(crate) async fn ensure_remote_relation_attached(&self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        let attached = call!(device_manager, |reply| {
            DeviceManagerMessage::EnsureRemoteRelationReady {
                zone_id,
                device_id,
                readiness: crate::music_player::types::RemoteRelationReadiness::Attached,
                wait_for_recovery: false,
                reply,
            }
        })?;
        if !attached {
            anyhow::bail!("remote relation attachment remains unavailable");
        }
        Ok(())
    }

    /// 设置设备延迟
    pub async fn set_device_delay(&self, zone_id: ZoneId, device_id: DeviceId, delay_ms: f32) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        let zone_manager = zone_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ZoneManager not available"))?;

        zone_manager.cast(ZoneManagerMessage::SetDeviceDelay {
            zone_id,
            device_id,
            delay_ms,
        })?;
        Ok(())
    }

    // ============ 播放控制 ============

    pub(crate) async fn resume_added_output(&self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::ResumeAddedOutput {
            device_id,
            reply
        })??)
    }

    /// 播放
    pub async fn play(&self, zone_id: ZoneId) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::PlayAuthorized { grant: None, reply })
            })
            .await??)
    }

    pub(crate) async fn play_with_precise_grant(&self, zone_id: ZoneId, grant: PreciseOperationGrant) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::PlayAuthorized {
                    grant: Some(grant),
                    reply,
                })
            })
            .await??)
    }

    pub(crate) async fn toggle_with_operation_grants(
        &self,
        zone_id: ZoneId,
        grants: super::types::TogglePlayGrants,
        pause_policy: super::types::TogglePausePolicy,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::ToggleAuthorized {
                    grants,
                    pause_policy,
                    reply,
                })
            })
            .await??)
    }

    /// 暂停
    pub async fn pause(&self, zone_id: ZoneId) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        self.cast_zone(&zone, self.selection_command(ZoneMessage::Pause))?;
        self.finish_dispatch_admission();
        Ok(())
    }

    /// 停止
    pub async fn stop(&self, zone_id: ZoneId) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        self.cast_zone(&zone, self.selection_command(ZoneMessage::Stop))?;
        self.finish_dispatch_admission();
        Ok(())
    }

    /// 下一曲，返回切换后的音乐 ID（如果有）
    pub async fn next(&self, zone_id: ZoneId) -> Result<Option<MusicId>> {
        let zone = self.get_zone(zone_id).await?;
        let music_id = self
            .dispatch_zone(&zone, |reply| self.selection_command(ZoneMessage::Next(reply)))
            .await??;
        Ok(music_id)
    }

    pub(crate) async fn next_with_precise_grant(
        &self,
        zone_id: ZoneId,
        grant: PreciseOperationGrant,
    ) -> Result<Option<MusicId>> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::NextAuthorized {
                    grant: Some(grant),
                    reply,
                })
            })
            .await??)
    }

    /// 上一曲，返回切换后的音乐 ID（如果有）
    pub async fn previous(&self, zone_id: ZoneId) -> Result<Option<MusicId>> {
        let zone = self.get_zone(zone_id).await?;
        let music_id = self
            .dispatch_zone(&zone, |reply| self.selection_command(ZoneMessage::Previous(reply)))
            .await??;
        Ok(music_id)
    }

    pub(crate) async fn previous_with_precise_grant(
        &self,
        zone_id: ZoneId,
        grant: PreciseOperationGrant,
    ) -> Result<Option<MusicId>> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::PreviousAuthorized {
                    grant: Some(grant),
                    reply,
                })
            })
            .await??)
    }

    /// 跳转到指定位置（毫秒）
    pub async fn seek(&self, zone_id: ZoneId, position_ms: u64) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::SeekAuthorized {
                    position_ms,
                    grant: None,
                    reply,
                })
            })
            .await??)
    }

    pub async fn set_playback_loop_mode(&self, zone_id: ZoneId, mode: PlaybackLoopMode) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        self.cast_zone(&zone, self.selection_command(ZoneMessage::SetPlaybackLoopMode(mode)))?;
        Ok(())
    }

    pub async fn set_playback_order_mode(&self, zone_id: ZoneId, mode: PlaybackOrderMode) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        zone.cast(self.selection_command(ZoneMessage::SetPlaybackOrderMode(mode)))?;
        Ok(())
    }

    /// 加载 MusicList 并开始播放
    pub async fn load_music_list(
        &self,
        zone_id: ZoneId,
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
    ) -> Result<()> {
        self.load_music_list_with_override(zone_id, music_list, start_music_id, start_play_cursor, None, None)
            .await
    }

    pub async fn load_music_list_with_override(
        &self,
        zone_id: ZoneId,
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        ordered_music_ids: Option<Vec<MusicId>>,
        ordered_play_cursors: Option<Vec<PlayCursor>>,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::LoadMusicListAuthorized {
                    music_list,
                    start_music_id,
                    start_play_cursor,
                    ordered_music_ids,
                    ordered_play_cursors,
                    grant: None,
                    reply,
                })
            })
            .await??)
    }

    /// Keep the queue snapshot protected until the accepting Zone stages it;
    /// source preparation must not retain the publication permit.
    pub(crate) async fn load_queue_with_publication_permit(
        &self,
        zone_id: ZoneId,
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        ordered_music_ids: Vec<MusicId>,
        ordered_play_cursors: Vec<PlayCursor>,
        grant: Option<PreciseOperationGrant>,
        publication_permit: crate::queue_working_order::QueueOrderPublicationPermit,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                let mut command = self.selection_command(ZoneMessage::LoadMusicListAuthorized {
                    music_list,
                    start_music_id,
                    start_play_cursor,
                    ordered_music_ids: Some(ordered_music_ids),
                    ordered_play_cursors: Some(ordered_play_cursors),
                    grant,
                    reply,
                });
                if let ZoneMessage::SelectionCommand { queue_publication, .. } = &mut command {
                    *queue_publication = Some(publication_permit);
                }
                command
            })
            .await??)
    }

    async fn audio_source_manager(&self) -> Result<ActorRef<SourceManagerMessage>> {
        self.source_manager
            .read()
            .await
            .clone()
            .context("Audio source manager is unavailable.")
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn subscribe_remote_source(
        &self,
        source: super::audio_input::shared::RemoteSource,
        clock: Option<super::actors::AudioSourceClock>,
        client: Arc<crate::endpoint_server::CommittedPeerProductClient>,
    ) -> Result<super::types::ZoneInputSource> {
        let manager = self.audio_source_manager().await?;
        call!(manager, |reply| SourceManagerMessage::SubscribeRemoteSource {
            source,
            clock,
            client,
            reply
        })?
    }

    pub(crate) async fn open_saved_network(
        &self,
        id: uuid::Uuid,
        url: String,
    ) -> Result<Arc<super::audio_input::live::LiveInput>> {
        let manager = self.audio_source_manager().await?;
        call!(manager, |reply| SourceManagerMessage::OpenSavedNetwork {
            id,
            url,
            reply
        })?
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) async fn open_shared_file(
        &self,
        id: uuid::Uuid,
        name: String,
        path: String,
        position_ms: u64,
    ) -> Result<super::audio_input::shared::OpenedFile> {
        let manager = self.audio_source_manager().await?;
        call!(manager, |reply| SourceManagerMessage::OpenSharedFile {
            id,
            name,
            path,
            position_ms,
            reply
        })?
    }

    pub(crate) async fn local_capture(
        &self,
        action: super::audio_input::capture::CaptureAction,
    ) -> Result<Option<Arc<super::audio_input::live::LiveInput>>> {
        let manager = self.audio_source_manager().await?;
        let capture = call!(manager, |reply| SourceManagerMessage::LocalCapture { action, reply })??;
        #[cfg(target_os = "windows")]
        if !matches!(action, super::audio_input::capture::CaptureAction::Read) {
            self.refresh_devices().await?;
        }
        Ok(capture)
    }

    pub(crate) async fn member_overlay(
        &self,
        zone_id: ZoneId,
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
        operation: super::types::MemberOverlay,
    ) -> Result<lianyin_share::structs::audio_input::AudioInputRequest> {
        let zone = self.get_zone(zone_id).await?;
        call!(zone, |reply| ZoneMessage::MemberOverlay {
            client,
            membership_id,
            operation,
            reply
        })?
    }
    pub(crate) async fn submit_audio_location(
        &self,
        zone_id: ZoneId,
        location: super::types::ZoneInputSource,
        purpose: lianyin_share::structs::audio_input::AudioInputPurpose,
        saved_source: Option<super::types::SavedInputLabel>,
        grant: PreciseOperationGrant,
    ) -> Result<lianyin_share::structs::audio_input::AudioInputRequest> {
        let zone = self.get_zone(zone_id).await?;
        call!(zone, |reply| self.sequence_playback_input(
            ZoneMessage::SubmitAudioSource {
                location,
                purpose,
                saved_source,
                grant,
                reply
            }
        ))?
    }

    pub(crate) async fn get_zone_audio_inputs(
        &self,
        zone_id: ZoneId,
    ) -> Result<lianyin_share::structs::audio_input::ZoneAudioInputs> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, ZoneMessage::GetZoneAudioInputs)?)
    }

    pub(crate) async fn update_input_track(
        &self,
        zone_id: ZoneId,
        id: uuid::Uuid,
        change: crate::music_player::types::InputTrackChange,
    ) -> Result<Option<lianyin_share::structs::audio_input::AudioInputRequest>> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::UpdateInputTrack {
            id,
            change,
            reply
        })?)
    }

    pub(crate) async fn get_audio_input(
        &self,
        zone_id: ZoneId,
        id: uuid::Uuid,
    ) -> Result<Option<lianyin_share::structs::audio_input::AudioInputRequest>> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::GetAudioInput { id, reply })?)
    }

    pub(crate) async fn stop_audio_input(
        &self,
        zone_id: ZoneId,
        id: uuid::Uuid,
    ) -> Result<Option<lianyin_share::structs::audio_input::AudioInputRequest>> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::StopAudioInput { id, reply })?)
    }

    pub(crate) async fn set_zone_mixing(
        &self,
        zone_id: ZoneId,
        settings: lianyin_share::structs::audio_input::ZoneMixingSettings,
        grant: PreciseOperationGrant,
    ) -> Result<lianyin_share::structs::audio_input::ZoneAudioInputs> {
        let zone = self.get_zone(zone_id).await?;
        call!(zone, |reply| ZoneMessage::SetZoneMixing { settings, grant, reply })?
    }

    pub async fn get_playback_state(&self, zone_id: ZoneId) -> Result<PlaybackState> {
        let zone = self.get_zone(zone_id).await?;
        let state = call!(zone, ZoneMessage::GetPlaybackState)?;
        Ok(state)
    }

    /// 获取当前播放位置
    pub async fn get_position(&self, zone_id: ZoneId) -> Result<PlaybackPosition> {
        let zone = self.get_zone(zone_id).await?;
        let position = call!(zone, ZoneMessage::GetPlaybackPosition)?;
        Ok(position)
    }

    /// 获取当前播放音轨信息
    pub async fn get_current_track(&self, zone_id: ZoneId) -> Result<Option<TrackInfo>> {
        let zone = self.get_zone(zone_id).await?;
        let track = call!(zone, ZoneMessage::GetCurrentTrack)?;
        Ok(track)
    }

    pub async fn get_playback_loop_mode(&self, zone_id: ZoneId) -> Result<PlaybackLoopMode> {
        let zone = self.get_zone(zone_id).await?;
        let mode = call!(zone, ZoneMessage::GetPlaybackLoopMode)?;
        Ok(mode)
    }

    pub async fn get_playback_order_mode(&self, zone_id: ZoneId) -> Result<PlaybackOrderMode> {
        let zone = self.get_zone(zone_id).await?;
        let mode = call!(zone, ZoneMessage::GetPlaybackOrderMode)?;
        Ok(mode)
    }

    /// 获取当前音乐 ID
    pub async fn get_current_music_id(&self, zone_id: ZoneId) -> Result<Option<MusicId>> {
        let zone = self.get_zone(zone_id).await?;
        let music_id = call!(zone, ZoneMessage::GetCurrentMusicId)?;
        Ok(music_id)
    }

    pub async fn set_zone_view_interests(&self, interests: ZoneViewInterests) -> Result<()> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::SetZoneViewInterests {
            interests,
            reply
        })?;
        Ok(())
    }

    /// Reconcile the derived remote observation with the committed selection.
    pub async fn refresh_selected_zone_observation(&self) -> Result<()> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::RefreshSelectedSharedObservation {
            reply
        })?;
        Ok(())
    }

    /// Read a fresh current remote baseline without restarting its healthy observer.
    pub(crate) async fn refresh_selected_shared_baseline(
        &self,
        target: ZoneTarget,
        expected_control_authority_revision: u64,
    ) -> Result<PlaybackBaselineProof> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or(ZoneAccessError::HostUnavailable)?;
        Ok(call!(manager, |reply| {
            ZoneManagerMessage::RefreshSelectedSharedBaseline {
                target,
                expected_control_authority_revision,
                reply,
            }
        })??)
    }

    pub(crate) async fn retain_input_cover(
        &self,
        target: ZoneTarget,
        hash: String,
    ) -> Result<std::sync::Arc<tempfile::TempPath>> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        call!(manager, |reply| ZoneManagerMessage::RetainInputCover {
            target,
            hash,
            reply
        })?
        .ok_or_else(|| ZoneAccessError::StaleRevision.into())
    }

    /// Read an existing target observation without starting another stream.
    pub(crate) async fn selected_shared_snapshot(
        &self,
        target: ZoneTarget,
    ) -> Result<Option<lianyin_share::structs::zone_control::ZoneSharedSnapshot>> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or_else(|| anyhow!("ZoneManager not available"))?;
        Ok(call!(manager, |reply| ZoneManagerMessage::GetSharedSnapshot {
            target,
            reply
        })?)
    }

    /// Register before taking the initial complete projection. Remote callers
    /// must supply their authenticated endpoint; None is host-local only.
    pub async fn observe_zone_shared_state(
        &self,
        target: ZoneTarget,
        client: Option<PublicKey>,
        browse_queue_id: Option<String>,
        browse_entry_ids: Vec<lianyin_share::structs::music::MusicListEntryId>,
    ) -> Result<ZoneSharedObservation, ZoneAccessError> {
        let manager = self.zone_manager.read().await;
        let manager = manager.as_ref().ok_or(ZoneAccessError::HostUnavailable)?;
        let zone = call!(manager, |reply| ZoneManagerMessage::GetZone {
            zone_id: target.zone_id.clone(),
            reply
        })
        .map_err(|_| ZoneAccessError::HostUnavailable)?
        .ok_or(ZoneAccessError::ZoneGone)?;
        call!(zone, |reply| ZoneMessage::ObserveSharedState {
            target,
            client,
            browse_queue_id,
            browse_entry_ids,
            reply
        })
        .map_err(|_| ZoneAccessError::HostUnavailable)?
    }

    /// Called only after the original Queue owner commits its change.
    pub async fn invalidate_zone_shared_queue(&self, zone_id: ZoneId, queue_id: String) -> Result<()> {
        self.get_zone(zone_id)
            .await?
            .cast(ZoneMessage::InvalidateSharedQueue { queue_id })?;
        Ok(())
    }

    /// 获取当前完整播放状态快照
    pub async fn get_player_state_snapshot(&self, zone_id: ZoneId) -> Result<PlayerState> {
        let zone = self.get_zone(zone_id).await?;
        let player_state = call!(zone, ZoneMessage::GetPlayerStateSnapshot)?;
        Ok(player_state)
    }

    #[cfg(test)]
    pub(crate) async fn get_queue_runtime_order_for_test(
        &self,
        zone_id: ZoneId,
    ) -> Result<(Vec<MusicId>, Option<Vec<PlayCursor>>)> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, ZoneMessage::GetQueueRuntimeOrder)?)
    }

    pub async fn get_zone_sync_snapshot(&self, zone_id: ZoneId) -> Result<CommittedZoneSyncSnapshot> {
        let zone = self.get_zone(zone_id).await?;
        let snapshot = call!(zone, ZoneMessage::GetSyncSnapshot)?;
        Ok(snapshot)
    }

    pub(crate) async fn refresh_queue(
        &self,
        zone_id: ZoneId,
        music_list: MusicList,
        ordered_music_ids: Vec<MusicId>,
        ordered_play_cursors: Vec<PlayCursor>,
        order_mode: PlaybackOrderMode,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        call!(zone, |reply| ZoneMessage::RefreshQueue {
            music_list,
            ordered_music_ids,
            ordered_play_cursors,
            order_mode,
            reply
        })??;
        Ok(())
    }

    pub(crate) async fn get_zone_startup_playback_seed(&self, zone_id: ZoneId) -> Result<ZoneStartupPlaybackSeed> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, ZoneMessage::GetStartupPlaybackSeed)?)
    }

    pub(crate) async fn publish_exact_playback_seed(
        &self,
        zone_id: ZoneId,
        input: ZoneExactPlaybackSeedPublication,
    ) -> Result<()> {
        let zone = self
            .get_zone(zone_id)
            .await
            .map_err(|_| anyhow!("subscribe_control_bar_seed_publication_rpc_failed"))?;
        call!(zone, |reply| ZoneMessage::PublishExactPlaybackSeed { input, reply })
            .map_err(|_| anyhow!("subscribe_control_bar_seed_publication_rpc_failed"))??;
        Ok(())
    }

    pub(crate) async fn publish_current_player_state(
        &self,
        zone_id: ZoneId,
        input: ZoneCurrentPlayerStatePublication,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await.map_err(|_| {
            tracing::warn!(
                reason = "player_state_publication_rpc_failed",
                "current player publication failed"
            );
            anyhow!("player_state_publication_rpc_failed")
        })?;
        call!(zone, |reply| ZoneMessage::PublishCurrentPlayerState { input, reply }).map_err(|_| {
            tracing::warn!(
                reason = "player_state_publication_rpc_failed",
                "current player publication failed"
            );
            anyhow!("player_state_publication_rpc_failed")
        })??;
        Ok(())
    }

    pub(crate) async fn publish_order_projection(
        &self,
        zone_id: ZoneId,
        input: ZoneOrderProjectionPublication,
    ) -> Result<()> {
        let zone = self
            .get_zone(zone_id)
            .await
            .map_err(|_| anyhow!("player_state_publication_rpc_failed"))?;
        call!(zone, |reply| self
            .selection_command(ZoneMessage::PublishOrderProjection { input, reply }))
        .map_err(|_| anyhow!("player_state_publication_rpc_failed"))??;
        Ok(())
    }

    pub(crate) async fn seek_with_precise_grant(
        &self,
        zone_id: ZoneId,
        position_ms: u64,
        grant: PreciseOperationGrant,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::SeekAuthorized {
                    position_ms,
                    grant: Some(grant),
                    reply,
                })
            })
            .await??)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn load_music_list_with_override_and_precise_grant(
        &self,
        zone_id: ZoneId,
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        ordered_music_ids: Option<Vec<MusicId>>,
        ordered_play_cursors: Option<Vec<PlayCursor>>,
        grant: PreciseOperationGrant,
    ) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        Ok(self
            .dispatch_zone(&zone, |reply| {
                self.selection_command(ZoneMessage::LoadMusicListAuthorized {
                    music_list,
                    start_music_id,
                    start_play_cursor,
                    ordered_music_ids,
                    ordered_play_cursors,
                    grant: Some(grant),
                    reply,
                })
            })
            .await??)
    }

    pub(crate) async fn set_zone_preference_with_grant(
        &self,
        zone_id: ZoneId,
        preference: lianyin_share::structs::player_state::ZonePreference,
        grant: PreciseOperationGrant,
    ) -> Result<CommittedZoneTransportReplacement> {
        let zone = self.get_zone(zone_id).await?;
        let replacement = call!(zone, |reply| ZoneMessage::SetPreference {
            preference,
            grant,
            reply
        })?;
        Ok(replacement?)
    }

    #[cfg(test)]
    pub(crate) async fn freeze_configured_precise(&self, zone_id: ZoneId) -> Result<CommittedZoneSyncSnapshot> {
        let zone = self.get_zone(zone_id).await?;
        Ok(call!(zone, |reply| ZoneMessage::FreezeConfiguredPrecise { reply })?)
    }

    pub async fn remove_playlist_entry_from_zones(
        &self,
        playlist_id: String,
        entry_id: MusicListEntryId,
    ) -> Result<QueueDeletionOutcome> {
        self.deliver_queue_deletion(playlist_id, Some(entry_id)).await
    }

    pub async fn clear_deleted_music_list_from_zones(&self, music_list_id: String) -> Result<QueueDeletionOutcome> {
        self.deliver_queue_deletion(music_list_id, None).await
    }

    async fn deliver_queue_deletion(
        &self,
        playlist_id: String,
        entry_id: Option<MusicListEntryId>,
    ) -> Result<QueueDeletionOutcome> {
        let mut outcome = QueueDeletionOutcome::default();
        // Stable player/workspace snapshots omit first and cross-queue preparations.
        // Each existing Zone owns the relevance decision.
        for zone in self.get_all_zones().await? {
            let result = match self.get_zone(zone.id.clone()).await {
                Ok(zone_ref) => call!(zone_ref, |reply| match &entry_id {
                    Some(entry_id) => ZoneMessage::RemoveQueueEntry {
                        playlist_id: playlist_id.clone(),
                        entry_id: entry_id.clone(),
                        reply,
                    },
                    None => ZoneMessage::DeleteLoadedMusicList {
                        music_list_id: playlist_id.clone(),
                        reply,
                    },
                })
                .map_err(anyhow::Error::from),
                Err(error) => Err(error),
            };
            let failure = match result {
                Ok(result) => {
                    if result.superseded {
                        outcome.superseded_zones.push(zone.id.clone());
                    }
                    result.failure.map(|error| error.to_string())
                }
                Err(error) => Some(error.to_string()),
            };
            if let Some(reason) = failure {
                outcome.issues.push(QueueMutationIssue {
                    kind: QueueMutationIssueKind::PlaybackHandoff,
                    zone_id: Some(zone.id),
                    reason,
                });
            }
        }
        Ok(outcome)
    }

    /// 获取区域设备列表
    pub async fn get_zone_devices(&self, zone_id: ZoneId) -> Result<Vec<DeviceId>> {
        let zone = self.get_zone(zone_id).await?;
        let devices = call!(zone, ZoneMessage::ListDevices)?;
        Ok(devices)
    }

    // ============ 音量控制 ============

    /// 设置区域音量
    pub async fn set_volume(&self, zone_id: ZoneId, volume: f32) -> Result<()> {
        self.set_volume_for(zone_id, volume, None).await
    }

    pub(crate) async fn set_volume_for(&self, zone_id: ZoneId, volume: f32, output: Option<DeviceId>) -> Result<()> {
        let zone = self.get_zone(zone_id).await?;
        if let Some(output) = output {
            self.dispatch_zone(&zone, |reply| ZoneMessage::SetOutputVolume { output, volume, reply })
                .await??;
        } else {
            self.dispatch_zone(&zone, |reply| ZoneMessage::SetVolume {
                volume: volume.clamp(0.0, 1.0),
                reply,
            })
            .await?;
        }
        Ok(())
    }

    /// 获取区域音量
    pub async fn get_volume(&self, zone_id: ZoneId) -> Result<f32> {
        let zone = self.get_zone(zone_id).await?;
        let volume = call!(zone, ZoneMessage::GetVolume)?;
        Ok(volume)
    }

    /// 设置主音量
    pub async fn set_master_volume(&self, volume: f32) -> Result<()> {
        let volume_ctrl = self.volume_controller.read().await;
        if let Some(volume_ctrl) = volume_ctrl.as_ref() {
            volume_ctrl.cast(VolumeMessage::SetMasterVolume(volume.clamp(0.0, 1.0)))?;
        }
        Ok(())
    }

    /// 获取主音量
    pub async fn get_master_volume(&self) -> Result<f32> {
        let volume_ctrl = self.volume_controller.read().await;
        let volume_ctrl = volume_ctrl
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("VolumeController not available"))?;

        let volume = call!(volume_ctrl, VolumeMessage::GetMasterVolume)?;
        Ok(volume)
    }

    /// 启用/禁用响度归一化
    pub async fn set_loudness_normalization(&self, enabled: bool) -> Result<()> {
        let volume_ctrl = self.volume_controller.read().await;
        if let Some(volume_ctrl) = volume_ctrl.as_ref() {
            volume_ctrl.cast(VolumeMessage::EnableLoudnessNormalization(enabled))?;
        }
        Ok(())
    }

    /// 设置目标响度
    pub async fn set_target_loudness(&self, lufs: f32) -> Result<()> {
        let volume_ctrl = self.volume_controller.read().await;
        if let Some(volume_ctrl) = volume_ctrl.as_ref() {
            volume_ctrl.cast(VolumeMessage::SetTargetLoudness(lufs))?;
        }
        Ok(())
    }

    // ============ 设备管理 ============

    /// 获取所有输出设备
    pub async fn get_output_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let devices = call!(device_manager, DeviceManagerMessage::ListDevices)?;
        Ok(devices)
    }

    /// 获取默认输出设备
    pub async fn get_default_output_device(&self) -> Result<Option<AudioDeviceInfo>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let device = call!(device_manager, DeviceManagerMessage::GetDefaultDevice)?;
        Ok(device)
    }

    pub async fn get_default_device_projection_snapshot(&self) -> Result<DefaultDeviceProjectionSnapshot> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let snapshot = call!(device_manager, DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot)?;
        Ok(snapshot)
    }

    /// 获取本地物理设备占用快照。
    pub async fn get_local_device_occupancies(&self) -> Result<HashMap<DeviceId, DeviceOccupancy>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let occupancies = call!(device_manager, DeviceManagerMessage::GetLocalDeviceOccupancies)?;
        Ok(occupancies)
    }

    pub(crate) async fn get_committed_local_device_snapshot(&self) -> Result<CommittedLocalDeviceSnapshot> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let snapshot = call!(device_manager, DeviceManagerMessage::GetCommittedLocalDeviceSnapshot)?;
        snapshot.map_err(|error: LocalSnapshotUnavailable| anyhow::Error::new(error))
    }

    pub(crate) async fn flush_committed_snapshot_ready_notification(&self) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        call!(device_manager, |reply| {
            DeviceManagerMessage::FlushCommittedSnapshotReadyNotification { reply }
        })?;
        Ok(())
    }

    /// 设置本地物理设备占用状态。
    pub async fn set_device_occupancy(&self, device_id: DeviceId, occupancy: DeviceOccupancy) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::SetDeviceOccupancy { device_id, occupancy })?;
        }
        Ok(())
    }

    pub async fn compare_and_set_device_occupancy(
        &self,
        device_id: DeviceId,
        expected: Vec<DeviceOccupancy>,
        occupancy: DeviceOccupancy,
    ) -> Result<OccupancyCompareResult> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::CompareAndSetDeviceOccupancy {
                device_id,
                expected,
                occupancy,
                reply,
            }
        })?)
    }

    /// 刷新设备列表
    pub async fn audio_output_became_noisy(&self) -> Result<()> {
        if let Some(manager) = self.device_manager.read().await.as_ref() {
            manager.cast(DeviceManagerMessage::AudioOutputBecameNoisy)?;
        }
        Ok(())
    }

    pub(crate) async fn prepare_shared_default_output(&self) -> Option<String> {
        let manager = self.device_manager.read().await.clone()?;
        tokio::time::timeout(Duration::from_secs(4), async {
            call!(manager, |reply| DeviceManagerMessage::PrepareSharedDefaultOutput {
                reply
            })
        })
        .await
        .ok()?
        .ok()?
    }

    pub async fn report_local_audio_session(
        &self,
        observation: lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke,
    ) -> Result<()> {
        let manager = self.device_manager.read().await;
        let manager = manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager unavailable"))?;
        call!(manager, |reply| DeviceManagerMessage::ReportLocalAudioSession {
            observation,
            reply
        })?;
        Ok(())
    }

    pub async fn resume_output_route(
        &self,
        device_id: DeviceId,
        observed_version: u64,
        expected_actor_id: Option<ractor::ActorId>,
        expected_session_id: Option<String>,
    ) -> Result<Option<OutputRoutePolicySnapshot>> {
        let manager = self.device_manager.read().await;
        let manager = manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager unavailable"))?;
        Ok(call!(manager, |reply| DeviceManagerMessage::ResumeOutputRoute {
            device_id,
            observed_version,
            expected_actor_id,
            expected_session_id,
            reply,
        })?)
    }

    /// 刷新设备列表
    pub async fn refresh_devices(&self) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::RefreshDevices)?;
        }
        Ok(())
    }

    /// 注册设备使用（Zone 激活设备时调用）
    pub async fn register_device_usage(&self, device_id: DeviceId, zone_id: ZoneId) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::RegisterDeviceUsage {
                device_id,
                user: DeviceUser::Zone(zone_id),
            })?;
        }
        Ok(())
    }

    /// 注销设备使用（Zone 移除设备时调用）
    pub async fn unregister_device_usage(&self, device_id: DeviceId, zone_id: ZoneId) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                device_id,
                user: DeviceUser::Zone(zone_id),
            })?;
        }
        Ok(())
    }

    /// 尝试以任意 [`DeviceUser`] 主体原子占用设备
    ///
    /// 远端借用（`DeviceUser::RemoteSession`）走同一张 `device_users` 表，
    /// 与本地 Zone 的 Exclusive / 抢占规则共享一致语义。
    pub async fn try_acquire_device(&self, device_id: DeviceId, user: DeviceUser) -> Result<Result<(), DeviceBusy>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::TryAcquireForUser { device_id, user, reply }
        })?)
    }

    /// 释放任意 [`DeviceUser`] 主体对设备的占用
    pub async fn unregister_device(&self, device_id: DeviceId, user: DeviceUser) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage { device_id, user })?;
        }
        Ok(())
    }

    /// 检查设备是否可用（独占模式下检查冲突）
    pub async fn check_device_available(&self, device_id: DeviceId, requesting_zone_id: ZoneId) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;

        let available = call!(device_manager, |reply| DeviceManagerMessage::CheckDeviceAvailable {
            device_id,
            requesting_zone_id,
            reply,
        })?;
        Ok(available)
    }

    /// 启动设备监控轮询
    ///
    /// 启动后 DeviceManager 会每 2 秒检测设备变化，并通过 Emit 通知前端。
    /// 应在 set_emit_sender 之后调用。
    pub async fn start_device_monitoring(&self) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        if let Some(device_manager) = device_manager.as_ref() {
            device_manager.cast(DeviceManagerMessage::StartMonitoring)?;
        }
        Ok(())
    }

    /// 设置 EndpointServer 引用和 relay store（用于 DeviceManager 创建 RemoteDeviceProxy）
    pub async fn set_endpoint_server(
        &self,
        endpoint_server: std::sync::Arc<crate::endpoint_server::EndpointServer>,
        relay_store: crate::handler::relay::RemoteStreamRelayStore,
    ) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        device_manager
            .cast(DeviceManagerMessage::SetEndpointServer {
                endpoint_server: endpoint_server.clone(),
                relay_store,
            })
            .map_err(|e| anyhow::anyhow!("Failed to set endpoint server on DeviceManager: {}", e))?;

        // 同时传递给 ZoneManager（Zone 远程流式播放需要）
        let zone_manager = self.zone_manager.read().await;
        if let Some(zone_manager) = zone_manager.as_ref() {
            let _ = zone_manager.cast(ZoneManagerMessage::SetEndpointServer { endpoint_server });
        }
        Ok(())
    }

    /// Refresh committed display metadata without a playback operation.
    pub(crate) async fn notify_music_metadata_updated(
        &self,
        update: lianyin_share::structs::emit::MusicMetadataUpdatedMsg,
    ) -> Result<()> {
        if let Some(manager) = self.zone_manager.read().await.as_ref() {
            manager
                .cast(ZoneManagerMessage::MusicMetadataUpdated(update))
                .map_err(|error| anyhow!("Failed to notify catalog metadata: {error}"))?;
        }
        Ok(())
    }

    /// 通知所有 Zone 某端点权限已被撤销
    pub async fn notify_endpoint_revoked(&self, endpoint_id: String) -> Result<()> {
        let zone_manager = self.zone_manager.read().await;
        if let Some(zone_manager) = zone_manager.as_ref() {
            zone_manager
                .cast(ZoneManagerMessage::EndpointRevoked { endpoint_id })
                .map_err(|e| anyhow::anyhow!("Failed to send EndpointRevoked: {}", e))?;
        }
        Ok(())
    }

    /// 获取本地设备 Actor 引用
    pub(crate) async fn get_local_device(&self, device_id: &str) -> Result<Option<ActorRef<LocalDeviceMessage>>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| DeviceManagerMessage::GetLocalDevice {
            device_id: device_id.to_string(),
            reply,
        })?)
    }

    pub(crate) async fn advance_endpoint_recovery(
        &self,
        endpoint_id: PublicKey,
        recovery_generation: EndpointRecoveryGeneration,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::AdvanceEndpointRecovery {
                endpoint_id,
                recovery_generation,
                reply,
            }
        })?)
    }

    #[allow(dead_code)] // Task 3 wires the coordinator consumer after this message contract lands.
    pub(crate) async fn apply_endpoint_recovery(
        &self,
        endpoint_id: PublicKey,
        client_name: String,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        snapshot: GetOutputDevicesResponse,
    ) -> Result<EndpointRecoveryApply> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::ApplyEndpointRecovery {
                endpoint_id,
                client_name,
                recovery_generation,
                authority_stamp,
                snapshot,
                reply,
            }
        })?)
    }

    pub(crate) async fn begin_remote_owner_epoch_recovery(
        &self,
        endpoint_id: PublicKey,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        reported_owner_epoch: u64,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::BeginRemoteOwnerEpochRecovery {
                endpoint_id,
                recovery_generation,
                authority_stamp,
                reported_owner_epoch,
                reply,
            }
        })?)
    }

    #[allow(dead_code)] // Task 3 wires the coordinator consumer after this message contract lands.
    pub(crate) async fn reject_endpoint_recovery_permission(
        &self,
        endpoint_id: PublicKey,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::RejectEndpointRecoveryPermission {
                endpoint_id,
                recovery_generation,
                authority_stamp,
                reply,
            }
        })?)
    }

    pub(crate) async fn project_remote_hardware_permission(
        &self,
        endpoint_id: PublicKey,
        enumerate_allowed: bool,
        control_allowed: bool,
        revision: ControlEligibilityRevision,
        authority_stamp: RemotePermissionAuthorityStamp,
    ) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        call!(device_manager, |reply| {
            DeviceManagerMessage::ProjectRemoteHardwarePermission {
                endpoint_id,
                enumerate_allowed,
                control_allowed,
                revision,
                authority_stamp,
                reply,
            }
        })?;
        Ok(())
    }

    pub(crate) async fn reset_remote_snapshot_cursor(
        &self,
        endpoint_id: PublicKey,
        authority_stamp: RemotePermissionAuthorityStamp,
        reason: RemoteIdentityResetReason,
    ) -> Result<bool> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::ResetRemoteSnapshotCursor {
                endpoint_id,
                authority_stamp,
                reason,
                reply,
            }
        })?)
    }

    /// 通过已捕获的远端 snapshot cursor fence 尝试移除指定端点的远端 runtime
    pub async fn remove_remote_devices_with_runtime_cleanup_fence(
        &self,
        endpoint_id: PublicKey,
        observed_cursor: Option<lianyin_share::structs::identity::RuntimeCleanupRemoteDeviceCursor>,
        reason: DeviceLostReason,
    ) -> Result<()> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        device_manager
            .cast(DeviceManagerMessage::RemoveRemoteDevicesWithRuntimeCleanupFence {
                endpoint_id,
                observed_cursor,
                reason,
            })
            .map_err(|e| anyhow::anyhow!("Failed to remove remote devices with runtime cleanup fence: {}", e))
    }

    pub async fn remote_device_snapshot_cursor(
        &self,
        endpoint_id: PublicKey,
    ) -> Result<Option<lianyin_share::structs::identity::RuntimeCleanupRemoteDeviceCursor>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, |reply| {
            DeviceManagerMessage::GetRemoteDeviceSnapshotCursor { endpoint_id, reply }
        })?)
    }

    pub async fn list_remote_devices(&self) -> Result<Vec<AudioDeviceInfoSerializable>> {
        let device_manager = self.device_manager.read().await;
        let device_manager = device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager not available"))?;
        Ok(call!(device_manager, DeviceManagerMessage::ListAllDevices)?)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct VolumePublicationTestGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[cfg(test)]
impl VolumePublicationTestGate {
    pub(crate) async fn wait_until_entered(&self) {
        self.entered.notified().await;
    }

    pub(crate) fn release(&self) {
        self.release.notify_one();
    }
}

#[cfg(test)]
static VOLUME_PUBLICATION_TEST_GATE: std::sync::LazyLock<std::sync::Mutex<Option<Arc<VolumePublicationTestGate>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(test)]
pub(crate) struct VolumePublicationTestGateGuard(Arc<VolumePublicationTestGate>);

#[cfg(test)]
impl VolumePublicationTestGateGuard {
    pub(crate) fn gate(&self) -> Arc<VolumePublicationTestGate> {
        self.0.clone()
    }
}

#[cfg(test)]
impl Drop for VolumePublicationTestGateGuard {
    fn drop(&mut self) {
        self.0.release();
        let mut slot = VOLUME_PUBLICATION_TEST_GATE
            .lock()
            .expect("volume publication test gate lock");
        if slot.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &self.0)) {
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {

    use super::restored_local_share_intent_occupancy;
    use crate::music_player::types::{DeviceConfigPersist, DeviceOccupancy, LocalShareIntent};

    #[test]
    fn private_enabled_device_restores_as_occupied_self() {
        let mut config = DeviceConfigPersist::default_for_device("device-a".to_string());
        config.share_intent = LocalShareIntent::Private;

        assert_eq!(
            restored_local_share_intent_occupancy(&config),
            DeviceOccupancy::OccupiedSelf
        );
    }

    #[test]
    fn shared_or_disabled_device_restores_as_free() {
        let mut shared = DeviceConfigPersist::default_for_device("device-a".to_string());
        shared.share_intent = LocalShareIntent::Shared;
        assert_eq!(restored_local_share_intent_occupancy(&shared), DeviceOccupancy::Free);

        let mut disabled = DeviceConfigPersist::default_for_device("device-b".to_string());
        disabled.enabled = false;
        disabled.share_intent = LocalShareIntent::Private;
        assert_eq!(restored_local_share_intent_occupancy(&disabled), DeviceOccupancy::Free);
    }
}

impl Drop for MusicPlayerController {
    fn drop(&mut self) {
        // 只有当这是最后一个引用时才发送 Shutdown（fire-and-forget，Drop 不能 async）
        if Arc::strong_count(&self.supervisor) == 1 {
            tracing::info!("MusicPlayerController: Last reference dropped, shutting down supervisor");
            let (reply, _) = ractor::concurrency::oneshot();
            let _ = self
                .supervisor
                .cast(SupervisorMessage::Shutdown { reply: reply.into() });
        }
    }
}
