use super::*;
use crate::music_player::types::SessionId;
use lianyin_share::structs::player_state::CleanupGeneration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAdmissionGate {
    Open,
    AutoFenceRequired,
    Revoking {
        cleanup_generation: CleanupGeneration,
        attempt: u32,
        quarantine_fence_required: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAdmissionSnapshot {
    pub stable_device_id: String,
    pub gate: DeviceAdmissionGate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceAdmissionMutationError {
    Blocked(DeviceAdmissionSnapshot),
    PendingClaimRevoked { request_id: Uuid },
    PermissionRevoked { requester_endpoint_id: EndpointId },
    Conflict { current_share_revision: u64 },
    LocalDeviceInstanceChanged { stable_device_id: String },
    RuntimeUnavailable { message: String },
    Retryable { message: String },
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceSessionInsertResult {
    Inserted,
    AlreadyActiveForEndpoint,
    LimitExceeded,
    AdmissionBlocked(DeviceAdmissionSnapshot),
    PersistedStateUnavailable,
}

/// PCM Stream Registry key: (DeviceId, SessionId)
pub type PcmStreamRegistryKey = (DeviceId, SessionId);

/// 全局 PCM stream runtime 注册表：`(device_id, session_id)` → runtime truth。
/// Attach 时交接原 runtime，并供 DeviceManager 在销毁原路由前发布生命周期事实；
/// `/pcm_stream` ingress 必须使用 `DeviceSession.pcm_stream`，不能直接回退查 registry。
pub static PCM_STREAM_REGISTRY: LazyLock<DashMap<PcmStreamRegistryKey, Arc<AttachedPcmStreamRuntime>>> =
    LazyLock::new(DashMap::new);

/// 设备会话生命周期状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceSessionState {
    /// 会话活跃，可接受控制请求和 PCM 数据。
    Active,
    /// 正在释放中。控制请求和 PCM 入口返回 409。
    /// 只有赢得 Active -> Releasing CAS 的路径负责执行 Evict 和 unregister。
    Releasing {
        reason: crate::music_player::types::SessionLifecycleReason,
    },
}

/// 远程设备使用会话。
#[derive(Clone)]
pub struct DeviceSession {
    /// 发起会话的远端节点 ID。
    pub endpoint_id: EndpointId,
    /// 建立 session 时的发起端运行身份；仅内存事实，不序列化或输出日志。
    #[cfg(not(feature = "local-preview"))]
    pub(crate) initiator_run_nonce: [u8; 32],
    /// 创建设备会话时绑定的授权 epoch。
    pub session_auth_epoch: u64,
    /// 会话生命周期状态。
    pub state: DeviceSessionState,
    /// 本地设备 Actor 引用。
    pub(crate) device: ActorRef<LocalDeviceMessage>,
    /// 设备 ID。
    pub device_id: String,
    /// 创建设备会话时命中的实例 ID。
    pub device_instance_id: Option<String>,
    /// 创建时间。
    pub created_at: Instant,
    /// 最后活跃时间（用于过期判断）。
    pub last_active: Instant,
    /// Distinguishes successive sessions even when the peer reuses the same session ID.
    pub(crate) instance: Arc<()>,
    /// 当前精确同步流 ID。
    pub stream_id: Option<StreamId>,
    /// 当前精确同步 generation。
    pub generation: Option<Generation>,
    /// 当前参与者 epoch。
    pub participant_epoch: Option<ParticipantEpoch>,
    /// 当前会话协商并验证通过的传输 metadata 真相。
    pub transport_metadata: Option<TransportProfileMetadata>,
    pub file: Option<lianyin_share::structs::request::FileSupplyDescriptor>,
    /// 当前会话的 canonical fixed-point device delay。
    pub device_delay: Option<crate::music_player::types::PreciseDeviceDelayUs>,
    /// 当前会话携带的目标队列深度（毫秒），由 attach 请求折叠后传入。
    pub target_queue_depth_ms: Option<i64>,
    #[cfg(not(feature = "local-preview"))]
    pub(crate) retired_streams: RetiredStreamBindings,
    /// 同步绑定 CAS 版本；每次 attach/clear 成功递增。
    pub binding_revision: u64,
    /// PCM 流 buffer，由远端 PreciseSync POST `/device/{session}/pcm_stream` 写入。
    pub pcm_stream: Option<Arc<AttachedPcmStreamRuntime>>,
    /// LocalDevice actor 实例标识。每次 actor 重建时递增。
    pub actor_instance_id: u64,
}

impl DeviceSession {
    pub fn execution_tuple(&self) -> Option<StreamExecutionTuple> {
        Some(StreamExecutionTuple::new(
            self.stream_id?,
            self.generation?,
            self.participant_epoch?,
        ))
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn allows_stream_attach(&self, execution: StreamExecutionTuple) -> bool {
        if self.execution_tuple() == Some(execution) {
            return true;
        }
        self.retired_streams.allows(execution)
            && attach_execution_tuple_allowed(
                self.stream_id,
                self.generation,
                self.participant_epoch,
                self.retired_streams.generation,
                execution.stream_id,
                execution.generation,
                execution.participant_epoch,
            )
    }

    pub fn matches_attached_pcm_runtime(&self, runtime: &AttachedPcmStreamRuntime) -> bool {
        let Some(execution) = self.execution_tuple() else {
            return false;
        };
        let Some(transport_metadata) = self.transport_metadata.as_ref() else {
            return false;
        };
        let Some(target_queue_depth_ms) = self.target_queue_depth_ms else {
            return false;
        };
        let Some(device_delay) = self.device_delay else {
            return false;
        };
        runtime.matches_session_truth(execution, transport_metadata, device_delay, target_queue_depth_ms)
    }
}

/// 设备会话存储。
pub type DeviceSessions = Arc<tokio::sync::Mutex<HashMap<String, DeviceSession>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSessionReference {
    pub endpoint_id: EndpointId,
    pub device_id: String,
    pub device_instance_id: Option<String>,
}

#[derive(Clone)]
pub struct PendingDeviceClaim {
    pub request_id: Uuid,
    pub requester_endpoint_id: EndpointId,
    pub requester_name: String,
    pub device_id: String,
    pub device_name: String,
    pub device_instance_id: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutgoingDeviceClaimRequest {
    pub request_id: Uuid,
    pub endpoint_id: EndpointId,
    pub device_id: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Default)]
pub(super) struct PendingClaimState {
    pub(super) claims: HashMap<Uuid, PendingDeviceClaim>,
    pub(super) resolving: HashMap<Uuid, PendingDeviceClaim>,
    pub(super) terminal_resolutions: HashMap<Uuid, CleanupGeneration>,
}

pub(super) type PendingDeviceClaims = Arc<tokio::sync::Mutex<PendingClaimState>>;

pub(super) type OutgoingDeviceClaimRequests = Arc<tokio::sync::Mutex<HashMap<Uuid, OutgoingDeviceClaimRequest>>>;

#[cfg(not(feature = "local-preview"))]
pub enum PendingClaimCollision {
    Existing(PendingDeviceClaim),
    ReplacedExpiredInstance {
        stale_claim: PendingDeviceClaim,
        replacement: PendingDeviceClaim,
    },
}

#[cfg(not(feature = "local-preview"))]
pub enum EnqueuePendingClaimResult {
    Created(PendingDeviceClaim),
    Existing(PendingClaimCollision),
    LimitExceeded { limit: usize },
}

pub enum AcquirePendingClaimResult {
    Acquired(PendingDeviceClaim),
    Expired(PendingDeviceClaim),
    AlreadyResolving,
    NotFound,
}

pub enum CancelPendingClaimResult {
    Cancelled(PendingDeviceClaim),
    Expired(PendingDeviceClaim),
    AlreadyResolving,
    NotFound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(not(feature = "local-preview"))]
pub enum SessionBindingValidation {
    Valid,
    NotFound,
    StaleGeneration,
    InvalidParticipant,
}

pub(crate) fn execution_tuple_matches(
    current_stream_id: Option<StreamId>,
    current_generation: Option<Generation>,
    current_participant_epoch: Option<ParticipantEpoch>,
    next_stream_id: StreamId,
    next_generation: Generation,
    next_participant_epoch: ParticipantEpoch,
) -> bool {
    current_stream_id == Some(next_stream_id)
        && current_generation == Some(next_generation)
        && current_participant_epoch == Some(next_participant_epoch)
}

/// An ordinary Stop closes its whole generation. Isolating an output only
/// closes that binding and any older attempt on the same execution.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RetiredStreamBindings {
    pub(crate) generation: Generation,
    member: Option<StreamExecutionTuple>,
}

#[cfg(test)]
impl From<Generation> for RetiredStreamBindings {
    fn from(generation: Generation) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }
}

impl RetiredStreamBindings {
    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn already_retired_member(self, execution: StreamExecutionTuple) -> bool {
        self.member == Some(execution)
    }

    pub(crate) fn allows(self, execution: StreamExecutionTuple) -> bool {
        execution.generation > self.generation && self.member.is_none_or(|member| Self::advances(execution, member))
    }

    pub(crate) fn retire(&mut self, execution: StreamExecutionTuple, member_only: bool) -> bool {
        if member_only {
            if !self.allows(execution) {
                return false;
            }
            self.member = Some(execution);
        } else {
            if execution.generation <= self.generation {
                return false;
            }
            self.generation = execution.generation;
            if self.member.is_some_and(|member| member.generation <= self.generation) {
                self.member = None;
            }
        }
        true
    }

    pub(crate) fn advances(execution: StreamExecutionTuple, original: StreamExecutionTuple) -> bool {
        execution.generation > original.generation
            || (execution.generation == original.generation
                && execution.stream_id == original.stream_id
                && execution.participant_epoch > original.participant_epoch)
    }
}

#[cfg(any(not(feature = "local-preview"), test))]
pub(crate) fn attach_execution_tuple_allowed(
    current_stream_id: Option<StreamId>,
    current_generation: Option<Generation>,
    current_participant_epoch: Option<ParticipantEpoch>,
    cleared_generation: Generation,
    next_stream_id: StreamId,
    next_generation: Generation,
    next_participant_epoch: ParticipantEpoch,
) -> bool {
    let Some(current_stream_id) = current_stream_id else {
        return current_generation.is_none()
            && current_participant_epoch.is_none()
            && next_generation > cleared_generation;
    };
    let current_generation = current_generation.unwrap_or_default();
    let current_participant_epoch = current_participant_epoch.unwrap_or_default();

    execution_tuple_matches(
        Some(current_stream_id),
        Some(current_generation),
        Some(current_participant_epoch),
        next_stream_id,
        next_generation,
        next_participant_epoch,
    ) || next_generation > current_generation
        || (current_stream_id == next_stream_id
            && next_generation == current_generation
            && next_participant_epoch > current_participant_epoch)
}
