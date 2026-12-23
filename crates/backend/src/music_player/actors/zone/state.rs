use super::*;
use crate::music_player::types::{
    LoadSource, OutputRouteFailureNotification, RendererOutputScope, ZoneDeliveryEpoch, ZoneLifetimeId,
};
use crate::music_player::zone_audio_hub::{PreciseRetirementLiveness, PreciseTeardownTransaction};
use std::collections::HashSet;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// Zone owns the actual progress task, including cancellation on replacement/drop.
#[derive(Default)]
pub(super) struct PlaybackLoopTask(Option<JoinHandle<()>>);

impl PlaybackLoopTask {
    pub(super) fn is_active(&self) -> bool {
        self.0.as_ref().is_some_and(|task| !task.is_finished())
    }

    pub(super) fn replace(&mut self, task: JoinHandle<()>) {
        self.stop();
        self.0 = Some(task);
    }

    pub(super) fn stop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }

    #[cfg(test)]
    pub(super) fn test_active() -> Self {
        // Legacy state fixtures need an owned active task, without a real tick loop.
        Self(Some(tokio::spawn(std::future::pending())))
    }
}

impl Drop for PlaybackLoopTask {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum OutputRouteDeliveryStage {
    Prepared,
    /// The playback owner consumed or retained the topology fact; publication
    /// may retry, but must not replay admission or resource retirement.
    Reconciled,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ObservedOutputRouteDelivery {
    pub(super) epoch: ZoneDeliveryEpoch,
    pub(super) stage: OutputRouteDeliveryStage,
}

pub(super) struct PendingPreciseSourceCandidate {
    pub music_id: MusicId,
    pub queue_candidate: Option<super::queue_deletion::QueueCandidateIdentity>,
    pub resume_position_ms: Option<u64>,
    pub prepared: super::precise_source::PreparedPreciseSource,
}

impl PendingPreciseSourceCandidate {
    pub(super) fn matches(
        &self,
        music_id: &MusicId,
        position_ms: u64,
        occurrence: Option<&super::queue_deletion::QueueCandidateIdentity>,
    ) -> bool {
        self.music_id == *music_id
            && self.resume_position_ms == Some(position_ms)
            && self.queue_candidate.as_ref() == occurrence
    }
}

#[derive(Clone)]
pub(super) struct AcceptedOrderProjection {
    pub(super) queue_id: String,
    pub(super) revision: u64,
    pub(super) active_working_order: Option<QueueWorkingOrderSummary>,
    pub(super) active_queue_playback_state: Option<QueuePlaybackState>,
}

/// Zone 启动参数
pub struct ZoneArguments {
    /// Zone 唯一标识
    pub zone_id: ZoneId,
    /// Stable across actor replacement, fresh across logical delete/recreate.
    pub zone_lifetime_id: ZoneLifetimeId,
    /// Zone 名称（用于日志和前端显示）
    pub name: String,
    /// 初始设备列表
    pub device_ids: Vec<DeviceId>,
    /// DeviceManager 引用（用于获取 LocalDevice）
    pub device_manager: Option<ActorRef<DeviceManagerMessage>>,
    /// EmitSender 用于发送状态变更通知（自动切歌时使用）
    pub emit_sender: Option<Arc<dyn EmitSenderTrait>>,
    /// EndpointServer 用于远程音乐流式播放
    pub endpoint_server: Option<Arc<crate::endpoint_server::EndpointServer>>,
    /// 配置的同步模式
    pub transport_preference: ZoneTransportPreference,
    pub source_preference: lianyin_share::structs::player_state::ZoneSourcePreference,
    /// EndpointClockRegistry 引用（远端时钟校准）
    pub endpoint_clock_registry: Option<ActorRef<EndpointClockRegistryMessage>>,
    pub lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    /// Per-attempt startup persistence abort fence, owned before actor spawn.
    pub startup_abort_fence: ZoneStartupAbortFence,
    /// Defers checkpoint restore and device refresh to typed `ReconcileStartup`.
    pub startup_reconcile_deferred: bool,
}

/// Zone 暂停原因
///
/// 区分用户暂停、没有可用输出和音源失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// 用户主动暂停
    User,
    /// 因无活动输出设备自动暂停（保留了 Playing 意图）
    NoActiveOutputDevice,
    /// The current source ended unsuccessfully; only a new user intent may prepare it again.
    SourceFailure,
}

/// 远端设备恢复状态机
///
/// 追踪 Zone 内远端设备从离线到恢复的生命周期。
/// 状态转移：Online → Offline → Recovering → Online（或 Failed）
///
/// `generation` 在每次进入 Recovering 时递增，用于后续 P1-2 fence 校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteDeviceRecoveryState {
    /// 设备在线且同步正常
    #[cfg(test)]
    Online,
    /// 设备离线（收到 DevicesUpdated removed）
    Offline { generation: u64 },
    /// 设备正在恢复中（收到 DevicesUpdated added 且属于本 Zone）
    #[cfg(test)]
    Recovering { generation: u64 },
    /// 恢复失败（达到最大重试次数或不可恢复错误）
    #[cfg(test)]
    Failed { generation: u64, reason: String },
}

/// Zone 状态
///
/// 维护播放区域的所有运行时状态。
#[derive(Clone)]
pub(super) struct ConsumedOutputRouteFailure {
    pub(super) delivery_epoch: ZoneDeliveryEpoch,
    pub(super) notification: OutputRouteFailureNotification,
    /// Zone-local projection only. The route owner remains the fatal authority.
    pub(super) active: bool,
}

/// One acquired Precise output. Topology can replace its Actor while this
/// record continues to own the old execution's commands and release evidence.
#[derive(Clone, Debug)]
pub(super) struct PreciseOutputBinding {
    pub(super) device_format: Option<lianyin_share::structs::request::OutputDeviceFormat>,
    pub(super) observation: Option<Arc<crate::music_player::quality::LiveFact>>,
    pub(super) facts: Option<Arc<crate::music_player::types::PreciseOutputFacts>>,
    pub(super) defers_start: bool,
    pub(super) actor: ActorRef<LocalDeviceMessage>,
    pub(super) scope: RendererOutputScope,
    pub(super) execution: StreamExecutionTuple,
}

impl PartialEq for PreciseOutputBinding {
    fn eq(&self, other: &Self) -> bool {
        self.actor.get_id() == other.actor.get_id() && self.scope == other.scope && self.execution == other.execution
    }
}

impl Eq for PreciseOutputBinding {}

/// Original resource owner after isolation, without an operation or producer.
pub(super) struct PreciseRetiredExecution {
    pub(super) transaction: PreciseTeardownTransaction,
    pub(super) outputs: HashMap<DeviceId, PreciseOutputBinding>,
    pub(super) liveness: PreciseRetirementLiveness,
    pub(super) seek_handoffs: HashSet<DeviceId>,
}

pub struct ZoneState {
    pub(super) lyrics_revision: u64,
    pub(super) shared_snapshot: std::sync::Mutex<super::shared_snapshot::SharedObservers>,
    pub(super) control_requests: super::control_requests::ControlRequests,
    pub(super) source_failures: lianyin_share::structs::player_state::SourceFailureProjection,
    /// Zone 唯一标识
    pub(super) zone_id: ZoneId,
    pub(super) zone_lifetime_id: ZoneLifetimeId,
    /// Zone 名称
    pub(super) name: String,
    /// 自身 ActorRef（用于传递给 LocalDevice 和辅助方法）
    pub(super) myself: ActorRef<ZoneMessage>,
    /// DeviceManager 引用
    pub(super) device_manager: Option<ActorRef<DeviceManagerMessage>>,
    /// EmitSender 用于发送状态变更通知
    pub(super) emit_sender: Option<Arc<dyn EmitSenderTrait>>,
    pub(super) startup_abort_fence: ZoneStartupAbortFence,
    /// 设备 ID 列表
    pub(super) device_ids: Vec<DeviceId>,
    /// 已激活的设备映射：device_id -> LocalDevice ActorRef
    pub(super) active_devices: HashMap<DeviceId, ActorRef<LocalDeviceMessage>>,
    /// Exact remote proxies frozen by `PrepareDelete`. This one-shot handoff
    /// survives topology churn until a committed delete reaches `post_stop`.
    pub(super) delete_remote_proxy_handoff: Option<Vec<ActorRef<LocalDeviceMessage>>>,

    /// Acquired outputs retain their original Actor, renderer scope even
    /// after topology changes. The Hub retains execution and cleanup identity.
    // Committed current execution only; candidate and retired owners hold their own outputs.
    pub(super) precise_outputs: HashMap<DeviceId, PreciseOutputBinding>,
    pub(super) retiring_executions: HashMap<Uuid, PreciseRetiredExecution>,
    /// Membership/eligibility facts blocked by old output cleanup, never a playback grant.
    pub(super) precise_cleanup_reassessment: HashSet<DeviceId>,
    /// Renderer readiness held only while the original candidate or cleanup owns this member.
    pub(super) ready_renderer_reassessment: HashMap<DeviceId, ractor::ActorId>,
    pub(super) precise_remove_waiters: HashMap<DeviceId, super::member_removal::PreciseRemoveWaiter>,
    /// Actual failed admission batches awaiting proven cleanup at this Zone.
    pub(super) precise_playback_admission: Option<Box<super::precise_admission::PrecisePlaybackAdmission>>,
    pub(super) precise_admission_cleanup: Vec<super::precise_admission::cleanup::PreciseAdmissionCleanup>,
    /// Uncommitted single-output candidates; actual resources return to the existing cleanup owner.
    pub(super) precise_member_admissions: HashMap<DeviceId, super::member_admission::PreciseMemberAdmission>,
    /// Current exact route-wide fatal projection. This is derived from the
    /// route owner and is never a second output-lifecycle authority.
    /// Highest exact fatal notification consumed by this Zone. Retained after
    /// recovery solely as an idempotence/late-generation fence.
    pub(super) consumed_output_route_failures: Vec<ConsumedOutputRouteFailure>,
    /// Only the current explicit Play may consume its asynchronous output-policy replies.
    pub(super) pending_output_route_play: Option<super::output_route::PendingOutputRoutePlay>,
    pub(super) pending_output_route_add: HashMap<DeviceId, Uuid>,
    /// Bounded end-to-end delivery idempotence only; never currentness.
    pub(super) consumed_output_route_delivery_epochs: std::collections::VecDeque<ObservedOutputRouteDelivery>,
    /// 当前 MusicList
    pub(super) music_list: Option<MusicList>,
    /// 解析后的曲目 ID 列表（从 MusicList 解析）
    pub(super) music_ids: Vec<MusicId>,
    /// 与 `music_ids` 对齐的播放游标列表；Queue/explicit 列表使用 `entry_id` 语义。
    pub(super) play_cursors: Option<Vec<PlayCursor>>,
    /// 当前播放索引（None 表示未选中曲目）
    pub(super) current_index: Option<usize>,
    /// 当前音轨信息
    pub(super) current_track: Option<TrackInfo>,
    /// 播放状态（播放中/暂停/停止）
    pub(super) playback_state: PlaybackState,
    /// 用户最后明确表达的目标播放状态
    pub(super) playback_intent: PlaybackState,
    /// `playback_state=Paused` 时的暂停原因
    pub(super) pause_reason: Option<PauseReason>,
    /// 播放位置信息
    pub(super) position: PlaybackPosition,
    /// 播放位置时钟的锚点位置（毫秒）
    pub(super) position_anchor_ms: u64,
    /// 播放位置时钟开始时间；仅在 Playing 状态下存在
    pub(super) position_anchor_started_at: Option<std::time::Instant>,

    pub(super) ready_precise_operation: Option<super::lifecycle::ReadyPreciseOperation>,

    /// 循环模式
    pub(super) loop_mode: PlaybackLoopMode,
    /// 播放顺序模式
    pub(super) playback_order_mode: PlaybackOrderMode,
    /// Zone 音量 (0.0 - 1.0)
    pub(super) volume: f32,
    pub(super) output_levels: HashMap<DeviceId, u8>,
    /// Zone 所有的进度推送任务；运行状态以实际任务为准。
    pub(super) playback_loop: PlaybackLoopTask,
    /// 是否正在切换曲目（防止重复触发 Next）
    pub(super) is_transitioning: bool,
    /// 上次保存播放状态的时间（用于定期保存，避免频繁写数据库）
    pub(super) last_save_time: std::time::Instant,
    /// PlaybackTick 累计计数，用于高频日志节流
    pub(super) playback_tick_count: u64,
    /// EndpointServer 用于远程音乐流式播放
    pub(super) endpoint_server: Option<Arc<crate::endpoint_server::EndpointServer>>,
    /// 正在删除的 Zone 不应在 stop 收尾时把配置写回数据库
    pub(super) suppress_persist_on_stop: bool,
    /// 删除 finalize / rollback 等窗口期临时禁止 committed 同步快照写回
    pub(super) suppress_committed_sync_persistence: bool,
    /// 配置的同步模式
    pub(super) transport_preference: ZoneTransportPreference,
    pub(super) source_preference: lianyin_share::structs::player_state::ZoneSourcePreference,
    /// 当前同步状态
    pub(super) sync_state: ZoneSyncState,
    /// 当前参与设备集合
    pub(super) participants: Vec<DeviceId>,
    /// 当前排除设备集合
    pub(super) excluded_devices: Vec<ExcludedDeviceInfo>,
    /// 当前 committed 快照版本
    pub(super) snapshot_version: u64,
    /// 当前参与者 epoch
    pub(super) participant_epochs: HashMap<DeviceId, ParticipantEpoch>,
    /// 当前参与者运行时绑定指纹；用于在同 device_id 换 actor/session/projection 时 bump epoch。
    pub(super) participant_binding_fingerprints: HashMap<DeviceId, u64>,
    /// 当前参与者运行时绑定身份；用于把 attach/resume gate 下沉到 LocalDevice。
    pub(super) participant_runtime_binding_identities: HashMap<DeviceId, RuntimeBindingIdentity>,
    /// 最近一次已分配版本的完整快照内容；版本字段归零，仅用于变化比较。
    pub(super) last_versioned_sync_snapshot: Option<crate::music_player::types::CommittedZoneSyncSnapshot>,
    /// Phase 2 同步 timeline 管理器；当前只负责 stream/generation/profile 生命周期。
    pub(super) zone_audio_hub: ZoneAudioHub,
    /// EndpointClockRegistry 引用（远端时钟校准）
    pub(super) endpoint_clock_registry: Option<ActorRef<EndpointClockRegistryMessage>>,
    /// Phase B: Zone 级 broadcast sender（per-device consumer subscribe 获取 SyncPcmChunk）
    pub(super) audio_broadcaster: Option<tokio::sync::broadcast::Sender<SyncPcmChunk>>,
    /// Precise source descriptor；每个新 execution 从该描述符重建唯一 decoder/producer。
    pub(super) precise_source: Option<LoadSource>,
    pub(super) audio_inputs: super::audio_inputs::AudioInputs,
    pub(super) precise_source_candidate: Option<super::queue_deletion::QueueCandidateIdentity>,
    /// Only this raw-file execution can qualify an independent local hash read.
    pub(super) full_playback_eligible: bool,
    pub(super) pending_precise_source_candidate: Option<PendingPreciseSourceCandidate>,

    pub(super) pending_device_activations: HashMap<DeviceId, super::device::PendingDeviceActivation>,
    pub(super) source_preparation: super::precise_source::SourcePreparationOwner,
    pub(super) accepted_order_projection: Option<AcceptedOrderProjection>,
    /// RemoteStream reader cancellation; `None` for LocalFile.
    /// Phase B: producer stop flag
    pub(super) producer_stop_flag: Arc<AtomicBool>,
    /// Phase B: producer push gate（ScheduleStart 激活）
    pub(super) producer_push_gate: Arc<AtomicBool>,
    /// Phase B: producer task handle（abort on stop/rebuild）
    pub(super) producer_handle: Option<tokio::task::JoinHandle<()>>,
    /// 远端设备恢复状态（P1-1 per-device 恢复状态机）
    pub(super) device_recovery_state: HashMap<DeviceId, RemoteDeviceRecoveryState>,
    /// P2: Flapping 去抖 — 等待离线确认的远端设备（收到 removed 后暂不标 Offline，
    /// 若在窗口内收到 added 则取消）
    pub(super) pending_offline_devices: HashSet<DeviceId>,
}
