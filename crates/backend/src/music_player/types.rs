//! 音乐播放器类型定义
//!
//! 本模块包含音乐播放器 Actor 系统的所有消息类型和相关数据结构。
//!
//! # 架构概述
//!
//! 播放器使用 Actor 模型（基于 ractor）实现，主要组件：
//! - `MusicPlayerSupervisor`: 顶层监督者，管理所有子 Actor 生命周期
//! - `SourceManager`: 音源管理，负责音频元数据获取
//! - `DeviceManager`: 设备管理，枚举和管理本地音频设备
//! - `ZoneManager`: 区域管理，创建和管理播放区域
//! - `Zone`: 播放区域，管理播放控制和设备分配
//! - `LocalDevice`: 本地设备，实际执行音频输出
//! - `VolumeController`: 音量控制，管理主音量和响度归一化

#![allow(dead_code)]

pub use lianyin_share::structs::audio_format::*;
pub use lianyin_share::structs::player_state::*;
#[allow(unused_imports)]
pub use lianyin_share::structs::request::{GetOutputDevicesResponse, PreciseExecutionMapping};
// spatial 模块预留给空间音频处理功能
#[allow(unused)]
pub use lianyin_share::structs::spatial::*;
pub use lianyin_share::structs::sync_types::StreamExecutionTuple;

#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    collections::{HashMap, HashSet},
    fmt,
    hash::Hash,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context;
use lianyin_share::EndpointId;
use lianyin_share::structs::{
    emit::{ControlAuthorityChangedMsg, EmitSenderTrait, PlaybackBaselineProof},
    identity::RuntimeCleanupRemoteDeviceCursor,
    music::{MusicId, MusicListEntryId},
    music_list::MusicList,
    playlist_order::QueueWorkingOrderSummary,
    query::PlayCursor,
    request::OutputPlaybackBudget,
    sync_types::SyncSampleFormat,
    transport_profile::{TransportProfile, TransportProfileMetadata},
    zone_control::{ZoneAccessError, ZoneSharedSnapshot, ZoneSharedUpdate, ZoneTarget, ZoneViewInterests},
};
use ractor::{ActorId, ActorRef, RpcReplyPort};
use sendspin::audio::{CallbackObservation, SyncedPlayer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::sync::atomic::AtomicU64;

use crate::endpoint_server::EndpointServer;
use crate::music_player::actors::{EndpointClockRegistryMessage, EndpointClockSessionCapability};
use crate::music_player::sendspin_adapter::pcm::{
    Gate0AudioPath, Gate0PcmEnqueueOutcome, LocalStartWindowReader, set_player_output_budget,
};
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;

mod file_delivery;

pub type AudioDeviceType = cpal::DeviceType;
pub type StreamId = uuid::Uuid;
pub type Generation = u64;

/// Stable backend-only classification for one renderer/output route failure.
///
/// Platform/backend text remains in the tracing/source chain. Runtime owners
/// use this type for decisions so an OS wording change cannot alter behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OutputRouteFailureReason {
    #[error("output stream could not be opened")]
    OutputOpenFailed,
    #[error("output sharing is unsupported")]
    OutputSharingUnsupported,
    #[error("output capacity was reached")]
    OutputCapacityReached,
    #[error("output route generation is stale")]
    StaleRouteGeneration,
    #[error("output teardown could not be proven")]
    TeardownUnproven,
}

/// Exact backend-only projection of one frozen output binding.
///
/// DeviceManager may route this through ZoneManager, but it never crosses an
/// Invoke/Emit/P2P or persistence boundary. The route generation and lease id
/// are carried for idempotence and diagnostics; Zone currentness is fenced by
/// the complete renderer/output scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputRouteFailureNotification {
    pub output_scope: RendererOutputScope,
    pub route_generation: u64,
    pub lease_id: u64,
    pub reason: OutputRouteFailureReason,
}

/// Process-local lifetime of one logical Zone creation/load. Actor
/// replacements preserve it; permanent delete/recreate does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ZoneLifetimeId(uuid::Uuid);

impl ZoneLifetimeId {
    pub(crate) fn as_uuid(self) -> uuid::Uuid {
        self.0
    }

    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }

    /// Stable backend-only lifetime used by one established remote device
    /// session. The public P2P contract remains `DeviceSession`; this value is
    /// only used to derive an exact local renderer scope for that session.
    pub(crate) fn for_remote_session(session_id: &SessionId) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"remote-precise-zone-lifetime-v1");
        append_len_prefixed(&mut hasher, session_id.as_ref().as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        Self(uuid::Uuid::from_bytes(bytes))
    }
}

/// Idempotence identity for one end-to-end output-route delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ZoneDeliveryEpoch(uuid::Uuid);

impl ZoneDeliveryEpoch {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }
}

/// ZoneManager-issued identity of the current actor owner for one Zone
/// lifetime. A replacement actor gets a new incarnation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ZoneIncarnationId(uuid::Uuid);

impl ZoneIncarnationId {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::now_v7())
    }
}

/// Immutable proof that a specific route owner generation reached Ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputRouteRecoveryToken {
    pub route_incarnation_id: uuid::Uuid,
    pub canonical_host_backend: String,
    pub canonical_device_id: String,
    pub route_generation: u64,
    /// Mandatory for the logical default route and absent for physical routes.
    pub default_projection_instance_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZoneOutputRouteDeliveryPayload {
    Fatal(OutputRouteFailureNotification),
    Ready {
        device_id: DeviceId,
        recovery_token: OutputRouteRecoveryToken,
        covered_failure_epochs: Vec<ZoneDeliveryEpoch>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingZoneOutputRouteDelivery {
    pub epoch: ZoneDeliveryEpoch,
    pub zone_id: ZoneId,
    pub zone_lifetime_id: ZoneLifetimeId,
    pub payload: ZoneOutputRouteDeliveryPayload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneOutputRouteDeliveryEnvelope {
    pub delivery: PendingZoneOutputRouteDelivery,
    pub zone_incarnation_id: ZoneIncarnationId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZoneOutputRouteDeliveryTermination {
    pub zone_id: ZoneId,
    pub zone_lifetime_id: ZoneLifetimeId,
    pub zone_incarnation_id: ZoneIncarnationId,
}

#[derive(Debug, thiserror::Error)]
pub enum OutputExecutionTeardownError {
    #[error("{0}")]
    OutputRoute(OutputRouteFailureReason),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Backend-only identity for one renderer/output execution.
///
/// This scope never crosses Invoke/Emit/P2P or persistence boundaries. Local
/// Local synchronized sessions derive their opaque pipeline key from the full scope;
/// remote sessions retain their existing `DeviceSession` identity.
#[derive(Clone, PartialEq, Eq)]
pub struct RendererOutputScope {
    pub zone_id: ZoneId,
    pub zone_lifetime_id: ZoneLifetimeId,
    pub participant_id: DeviceId,
    pub output_id: DeviceId,
    pub attempt_id: uuid::Uuid,
    pub source: RendererOutputSource,
}

impl std::hash::Hash for RendererOutputScope {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.zone_id.hash(state);
        self.zone_lifetime_id.hash(state);
        self.participant_id.hash(state);
        self.output_id.hash(state);
        1_u8.hash(state);
        self.attempt_id.hash(state);
        self.source.hash(state);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum RendererOutputSource {
    Local,
    Remote { session_id: SessionId },
}

impl RendererOutputScope {
    #[cfg(test)]
    pub(crate) fn precise_for_test(
        zone_id: impl Into<ZoneId>,
        participant_id: impl Into<DeviceId>,
        execution: StreamExecutionTuple,
    ) -> Self {
        let zone_id = zone_id.into();
        let participant_id = participant_id.into();
        let lifetime_seed = SessionId::from(format!("::test_precise_zone::{zone_id}"));
        Self::local_precise(
            zone_id,
            ZoneLifetimeId::for_remote_session(&lifetime_seed),
            participant_id.clone(),
            participant_id,
            execution,
        )
    }

    pub fn local_precise(
        zone_id: ZoneId,
        zone_lifetime_id: ZoneLifetimeId,
        participant_id: DeviceId,
        output_id: DeviceId,
        execution: StreamExecutionTuple,
    ) -> Self {
        Self {
            zone_id,
            zone_lifetime_id,
            participant_id,
            output_id,
            attempt_id: Self::precise_attempt_id(execution),
            source: RendererOutputSource::Local,
        }
    }

    pub fn remote_precise(
        zone_id: ZoneId,
        zone_lifetime_id: ZoneLifetimeId,
        participant_id: DeviceId,
        output_id: DeviceId,
        execution: StreamExecutionTuple,
        session_id: SessionId,
    ) -> Self {
        Self {
            zone_id,
            zone_lifetime_id,
            participant_id,
            output_id,
            attempt_id: Self::precise_attempt_id(execution),
            source: RendererOutputSource::Remote { session_id },
        }
    }

    fn precise_attempt_id(execution: StreamExecutionTuple) -> uuid::Uuid {
        let mut hasher = Sha256::new();
        hasher.update(execution.stream_id.as_bytes());
        hasher.update(execution.generation.to_le_bytes());
        hasher.update(execution.participant_epoch.to_le_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        uuid::Uuid::from_bytes(bytes)
    }
    pub fn session_id(&self) -> SessionId {
        match &self.source {
            RendererOutputSource::Local => SessionId::local_precise_scope(self),
            RendererOutputSource::Remote { session_id } => session_id.clone(),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.source, RendererOutputSource::Local)
    }

    pub(crate) fn is_seek_successor_of(&self, previous: &Self) -> bool {
        self.zone_id == previous.zone_id
            && self.zone_lifetime_id == previous.zone_lifetime_id
            && self.participant_id == previous.participant_id
            && self.output_id == previous.output_id
            && self.source == previous.source
            && self.attempt_id != previous.attempt_id
    }

    /// Stable, redacted diagnostic identifier. Raw Zone/device/session values
    /// must not be emitted by scope-level diagnostics.
    pub fn redacted_hash(&self) -> String {
        let mut hasher = Sha256::new();
        append_len_prefixed(&mut hasher, self.zone_id.as_bytes());
        hasher.update(self.zone_lifetime_id.0.as_bytes());
        append_len_prefixed(&mut hasher, self.participant_id.as_bytes());
        append_len_prefixed(&mut hasher, self.output_id.as_bytes());
        hasher.update([1]);
        hasher.update(self.attempt_id.as_bytes());
        match &self.source {
            RendererOutputSource::Local => hasher.update([0]),
            RendererOutputSource::Remote { session_id } => {
                hasher.update([1]);
                append_len_prefixed(&mut hasher, session_id.as_ref().as_bytes());
            }
        }
        let digest = hasher.finalize();
        digest[..16].iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

fn append_len_prefixed(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

impl std::fmt::Debug for RendererOutputScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RendererOutputScope")
            .field("scope_hash", &self.redacted_hash())
            .field("source", &if self.is_local() { "local" } else { "remote" })
            .finish()
    }
}

impl std::fmt::Debug for RendererOutputSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Local => "Local",
            Self::Remote { .. } => "Remote",
        })
    }
}

pub enum RemoteRelationResumeOutcome {
    Established {
        session_id: String,
        share_revision: u64,
        prepared_output: Option<lianyin_share::structs::request::PreparedDefaultOutput>,
    },
    Rejected(lianyin_share::structs::request::DeviceSessionRejected),
    ProviderUpgradeRequired,
    Retryable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteRelationReadiness {
    /// Control can use the authorized session before output admission.
    SessionEstablished,
    Attached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalRemoteRelationCleanupStage {
    ZoneRemoved {
        succeeded: bool,
    },
    ClockMemberRemoved {
        target_absent: bool,
        remaining_member_count: usize,
    },
}

/// 音频设备信息（仅后端使用，包含 cpal 原始类型）
#[derive(Clone)]
pub struct AudioDeviceInfo {
    pub id: DeviceId,
    pub device_instance_id: String,
    pub name: String,
    pub device_type: AudioDeviceType,
    pub description: cpal::DeviceDescription,
    pub supported_output_configs: Option<Vec<cpal::SupportedStreamConfigRange>>,
    pub default_output_config: Option<cpal::SupportedStreamConfig>,
    pub direct_capable: bool,
    pub supports_exclusive: bool,
    /// 系统音量 (0.0 - 1.0)
    pub volume_settings: VolumeSettings,
}

impl fmt::Debug for AudioDeviceInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioDeviceInfo")
            .field("id", &self.id)
            .field("device_instance_id", &self.device_instance_id)
            .field("name", &self.name)
            .field("device_type", &self.device_type)
            .field("direct_capable", &self.direct_capable)
            .field("supports_exclusive", &self.supports_exclusive)
            .finish_non_exhaustive()
    }
}

/// 设备"丢失"原因（`DevicesUpdated.removed` 元组的第二元）
///
/// - `LocalRemoved`：cpal diff 检出物理设备消失
/// - `LocalRuntimeError(_)`：rodio 运行时错误（父 Sprint-1 Task 3 T-A09 启用）
/// - `RemoteOffline`：远端 endpoint ClientExpired / PeerDisconnected（整节点下线）
/// - `RemoteDeviceGone`：远端仍在线但设备列表 diff 检出设备消失（比如远端插拔了音频输出）
/// - `RemoteSessionInvalid`：远端 session 失效（TTL / 主动 release） —— Sprint-2 启用
/// - `PermissionRevoked`：权限撤销（远程 Sprint-1 Task 1 启用）
/// - `Preempted`：被其他 Zone 抢占（父 Sprint-1 Task 4 T-C05 启用）
/// - `Disabled`：用户主动禁用 —— Sprint-2 启用
/// - `DefaultSwitched`：系统默认输出切换（与 `added` 中的 `__default__` 成对出现，表达停旧建新）
/// - `RuntimeRouteChanged`：Android `__default__` 运行时承接方切换；仅用于内部 attach/detach，同步路径不对用户提示
#[allow(dead_code)]
// 部分变体由 Task 2/3 与远程 Sprint-1 启用；集中定义便于 reviewer 一次性审视语义空间
#[derive(Clone, Debug)]
pub enum DeviceLostReason {
    LocalRemoved,
    /// DeviceManager proved this exact local actor joined and its output finalized.
    LocalRemovedProven {
        actor_id: ActorId,
    },
    LocalRuntimeError(String),
    HeadphonesDisconnected,
    RemoteOffline,
    RemoteDeviceGone,
    RemoteDefaultOutputUnavailable,
    RemoteSessionInvalid,
    RemoteRuntimeUnavailable,
    PermissionRevoked,
    Preempted,
    Disabled,
    DefaultSwitched,
    /// Default route switched after the exact old actor joined and its route finalized.
    DefaultSwitchedProven {
        actor_id: ActorId,
    },
    RuntimeRouteChanged,
}

impl std::fmt::Display for DeviceLostReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LocalRemoved | Self::LocalRemovedProven { .. } => f.write_str("本地设备被移除"),
            Self::LocalRuntimeError(msg) => write!(f, "本地设备运行时错误: {msg}"),
            Self::HeadphonesDisconnected => f.write_str("耳机已断开"),
            Self::RemoteOffline => f.write_str("远端节点离线"),
            Self::RemoteDeviceGone => f.write_str("远端设备列表变化"),
            Self::RemoteDefaultOutputUnavailable => f.write_str("远端系统默认输出暂不可用"),
            Self::RemoteSessionInvalid => f.write_str("远端会话失效"),
            Self::RemoteRuntimeUnavailable => f.write_str("远端运行时暂不可用"),
            Self::PermissionRevoked => f.write_str("权限已撤销"),
            Self::Preempted => f.write_str("设备被抢占"),
            Self::Disabled => f.write_str("设备已禁用"),
            Self::DefaultSwitched | Self::DefaultSwitchedProven { .. } => f.write_str("系统默认输出切换"),
            Self::RuntimeRouteChanged => f.write_str("默认设备运行时承接切换"),
        }
    }
}

/// RemoteDeviceProxy 错误类型
///
/// 用于 RemoteDeviceProxy → DeviceManager 的错误上报，
/// DeviceManager 根据错误种类决定是通知 Zone 移除设备还是仅记录日志。
#[derive(Clone, Debug)]
pub enum RemoteDeviceProxyErrorKind {
    /// 远端 session 失效（404；bodyless 503 在 HTTP 边界分类后复用相同处置）
    SessionInvalid,
    /// 远端 owner epoch 已变化，需要进入现有恢复链
    EpochRecoveryRequired(u64),
    /// 非空 503 响应体无法解析，保守关闭运行时并同代次唤醒
    ResponseParseFailure,
    /// 持续传输失败（多次 transport error）
    TransportFailure,
    /// 权限不足（403 Forbidden）
    Forbidden,
    /// 其他非预期状态码
    Other { status: u16, message: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteReleaseFailureCategory {
    Forbidden,
    NotFound,
    Conflict,
    TerminalStatus,
    RetryableStatus,
    Transport,
}

impl std::fmt::Display for RemoteReleaseFailureCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forbidden => f.write_str("forbidden"),
            Self::NotFound => f.write_str("not_found"),
            Self::Conflict => f.write_str("conflict"),
            Self::TerminalStatus => f.write_str("terminal_status"),
            Self::RetryableStatus => f.write_str("retryable_status"),
            Self::Transport => f.write_str("transport"),
        }
    }
}

impl std::fmt::Display for RemoteDeviceProxyErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionInvalid => f.write_str("session invalid"),
            Self::EpochRecoveryRequired(owner_epoch) => {
                write!(f, "epoch recovery required: owner_epoch={owner_epoch}")
            }
            Self::ResponseParseFailure => f.write_str("response parse failure"),
            Self::TransportFailure => f.write_str("transport failure"),
            Self::Forbidden => f.write_str("forbidden"),
            Self::Other { status, message } => write!(f, "HTTP {status}: {message}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OccupancyCompareResult {
    Updated,
    Mismatch(DeviceOccupancy),
    NotFound,
}

#[derive(Clone, Debug)]
pub struct DefaultDeviceProjectionSnapshot {
    pub default_device: Option<AudioDeviceInfo>,
    pub display_device_is_inferred: bool,
    pub projection_instance_id: Option<String>,
    pub occupancy_device_id: Option<DeviceId>,
    pub current_holder_zone_id: Option<ZoneId>,
}

pub type ParticipantEpoch = u64;

/// 现有执行链兼容的运行时绑定身份。
///
/// 当前仍参与 renderer session / participant fingerprint 计算。
/// Phase 2 引入 `ExecutionBindingIdentity` 作为内部语义包装，
/// 用来避免把公开 binding stamp（`device_instance_id`）与执行绑定身份混成同一个名字。
///
/// Phase 2 不改变此结构的字段形状或 Hash 输入面。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeBindingIdentity {
    pub device_id: DeviceId,
    /// 公开逻辑设备 binding stamp，是全局唯一、跨重启可比较的公共设备身份。
    pub device_instance_id: Option<String>,
    /// Android 默认投影的 freshness fence；非默认设备始终为 None。
    pub projection_instance_id: Option<String>,
    /// 执行绑定层的物理设备 ID / 占用目标设备 ID。
    pub occupancy_device_id: Option<DeviceId>,
    /// 当前持有默认投影的 zone，仅非空默认设备有效。
    pub holder_zone_id: Option<ZoneId>,
}

/// 内部执行绑定语义包装（Phase 2 引入）。
///
/// 与 `RuntimeBindingIdentity` 一一对应，但字段命名区分公开语义与内部绑定语义：
/// - `public_binding_instance_id` ← `RuntimeBindingIdentity::device_instance_id`（公开 binding stamp）
/// - `default_projection_instance_id` ← `RuntimeBindingIdentity::projection_instance_id`（freshness fence）
/// - `occupancy_device_id` / `holder_zone_id` 保持同名（执行绑定层语义）
///
/// 不扩散到 share/P2P/API/emit 层，不是新协议字段。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ExecutionBindingIdentity {
    pub device_id: DeviceId,
    pub public_binding_instance_id: Option<String>,
    pub default_projection_instance_id: Option<String>,
    pub occupancy_device_id: Option<DeviceId>,
    pub holder_zone_id: Option<ZoneId>,
}

impl ExecutionBindingIdentity {
    pub fn from_runtime_binding_identity(value: &RuntimeBindingIdentity) -> Self {
        Self {
            device_id: value.device_id.clone(),
            public_binding_instance_id: value.device_instance_id.clone(),
            default_projection_instance_id: value.projection_instance_id.clone(),
            occupancy_device_id: value.occupancy_device_id.clone(),
            holder_zone_id: value.holder_zone_id.clone(),
        }
    }

    pub fn to_runtime_binding_identity(&self) -> RuntimeBindingIdentity {
        RuntimeBindingIdentity {
            device_id: self.device_id.clone(),
            device_instance_id: self.public_binding_instance_id.clone(),
            projection_instance_id: self.default_projection_instance_id.clone(),
            occupancy_device_id: self.occupancy_device_id.clone(),
            holder_zone_id: self.holder_zone_id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreciseDeviceDelayUs(u64);

impl PreciseDeviceDelayUs {
    pub const MAX: u64 = 5_000_000;

    pub fn from_config_ms(delay_ms: f32) -> Result<Self, PreciseAttachError> {
        if !delay_ms.is_finite() || !(0.0..=5_000.0).contains(&delay_ms) {
            return Err(PreciseAttachError::Rejected);
        }
        let rounded_us = (f64::from(delay_ms) * 1_000.0).round();
        let value = u64::try_from(rounded_us as i128).map_err(|_| PreciseAttachError::Rejected)?;
        Self::new(value)
    }

    pub fn new(value: u64) -> Result<Self, PreciseAttachError> {
        (value <= Self::MAX)
            .then_some(Self(value))
            .ok_or(PreciseAttachError::Rejected)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn as_millis_f64(self) -> f64 {
        self.0 as f64 / 1_000.0
    }
}

/// Result of the original output owner's completed cleanup. Absence of a
/// media sample does not weaken the resource-release fact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreciseOutputFinalization {
    pub rendered_media: Vec<lianyin_share::structs::request::RenderedMediaSpan>,
    pub scope: ExecutionLivenessScope,
    pub boundary_zone_us: Option<i64>,
    pub failure: Option<lianyin_share::structs::request::PlaybackOutputFailure>,
}

impl PreciseOutputFinalization {
    pub(crate) fn termination(&self) -> Option<lianyin_share::structs::request::PreciseOutputTermination> {
        self.failure.map(|failure| self.scope.output_termination(failure))
    }

    pub(crate) fn teardown_ack(self) -> lianyin_share::structs::request::PreciseTeardownAck {
        lianyin_share::structs::request::PreciseTeardownAck {
            rendered_media: self.rendered_media,
            stream_id: self.scope.stream_id,
            generation: self.scope.generation,
            participant_epoch: self.scope.participant_epoch,
            execution_id: self.scope.execution_id,
            authority_revision: self.scope.authority_revision,
            boundary_zone_us: self.boundary_zone_us,
            ingress_closed: true,
            feeder_stopped: true,
            callback_stopped: true,
            stream_released: true,
            output_slot_released: true,
        }
    }

    pub(crate) fn media_retired_ack(self) -> lianyin_share::structs::request::PreciseTeardownAck {
        lianyin_share::structs::request::PreciseTeardownAck {
            callback_stopped: false,
            stream_released: false,
            output_slot_released: false,
            ..self.teardown_ack()
        }
    }
}

/// Facts retained by the original output. A fault can be known before release
/// is complete; neither the watch nor the Actor mailbox owns their lifetime.
#[derive(Debug)]
pub(crate) struct PreciseOutputFacts {
    media_output: Option<Arc<super::sendspin_adapter::media_output::MediaOutputLog>>,
    local_start: Option<LocalStartWindowReader>,
    gain: sendspin::audio::GainControl,
    file_end: std::sync::OnceLock<FileOutputEnd>,
    start: OutputStart,
    installed_execution: parking_lot::Mutex<Option<(ExecutionLivenessScope, PreciseExecutionMapping)>>,
    failure: std::sync::OnceLock<lianyin_share::structs::request::PlaybackOutputFailure>,
    finalization: std::sync::OnceLock<PreciseOutputFinalization>,
}

#[derive(Debug)]
enum OutputStart {
    Legacy(tokio::sync::Notify),
    /// The renderer owns the gate. Record an acknowledged release so retries
    /// do not overwrite gain and budget changes made after that release.
    Deferred(parking_lot::Mutex<bool>),
}

#[derive(Debug)]
struct FileOutputEnd {
    source: lianyin_share::structs::request::FileSourceEnd,
    last_chunk_end_us: Option<i64>,
}

impl PreciseOutputFacts {
    fn new(gain: sendspin::audio::GainControl, local_start: Option<LocalStartWindowReader>) -> Self {
        Self {
            local_start,
            media_output: None,
            gain,
            file_end: Default::default(),
            start: OutputStart::Legacy(Default::default()),
            installed_execution: Default::default(),
            failure: Default::default(),
            finalization: Default::default(),
        }
    }

    pub(crate) fn set_gain(&self, gain: f32) {
        self.gain.set_linear_gain(gain);
    }

    fn release_legacy_file(&self) {
        if let OutputStart::Legacy(file_start) = &self.start {
            file_start.notify_one();
        }
    }

    pub(crate) fn finalization(&self, scope: ExecutionLivenessScope) -> Option<PreciseOutputFinalization> {
        self.finalization.get().cloned().filter(|result| result.scope == scope)
    }

    pub(crate) fn termination(
        &self,
        scope: ExecutionLivenessScope,
    ) -> Option<lianyin_share::structs::request::PreciseOutputTermination> {
        if let Some(result) = self.finalization(scope) {
            return result.termination();
        }
        let installed = self.installed_execution.lock();
        if installed.as_ref().is_none_or(|(current, _)| *current != scope) {
            return None;
        }
        self.failure
            .get()
            .copied()
            .map(|failure| scope.output_termination(failure))
    }

    fn classify_fault(fault: sendspin::audio::RendererFault) -> lianyin_share::structs::request::PlaybackOutputFailure {
        use lianyin_share::structs::request::PlaybackOutputFailure;
        match fault {
            sendspin::audio::RendererFault::OutputInvalidated => PlaybackOutputFailure::RouteInvalidated,
            _ => PlaybackOutputFailure::RendererTerminal,
        }
    }

    pub(crate) fn record_finalization(&self, result: PreciseOutputFinalization) -> anyhow::Result<()> {
        if let Err(result) = self.finalization.set(result) {
            anyhow::ensure!(
                self.finalization.get() == Some(&result),
                "output finalization changed after publication"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
impl Default for PreciseOutputFacts {
    fn default() -> Self {
        Self::new(sendspin::audio::GainControl::new(100, false), None)
    }
}

/// Attachment result. Local outputs also expose their renderer facts.
#[derive(Clone, Debug, Default)]
pub struct PreciseAttachReceipt {
    pub(crate) device_format: Option<lianyin_share::structs::request::OutputDeviceFormat>,
    pub(crate) facts: Option<Arc<PreciseOutputFacts>>,
    pub(crate) output: lianyin_share::structs::request::OutputAttachment,
    pub(crate) control_round_trip_us: Option<u32>,
    defers_start: bool,
}

impl PreciseAttachReceipt {
    pub(crate) fn remote(
        defers_start: bool,
        output: lianyin_share::structs::request::OutputAttachment,
        device_format: Option<lianyin_share::structs::request::OutputDeviceFormat>,
        control_round_trip_us: Option<u32>,
    ) -> Self {
        Self {
            facts: None,
            device_format,
            output,
            control_round_trip_us,
            defers_start,
        }
    }

    pub(crate) fn defers_start(&self) -> bool {
        self.defers_start
    }

    pub(crate) fn local_callback(&self) -> Option<CallbackObservation> {
        self.facts.as_ref()?.local_start.as_ref()?.callback_observation()
    }

    pub(crate) fn release_file(&self) {
        if let Some(facts) = &self.facts {
            facts.release_legacy_file();
        }
    }
}

impl PartialEq for PreciseAttachReceipt {
    fn eq(&self, other: &Self) -> bool {
        self.defers_start == other.defers_start
            && self.output == other.output
            && self.device_format == other.device_format
            && self.control_round_trip_us == other.control_round_trip_us
            && match (&self.facts, &other.facts) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}
impl Eq for PreciseAttachReceipt {}

pub struct AttachedPcmStreamRuntime {
    execution: StreamExecutionTuple,
    transport_metadata: TransportProfileMetadata,
    device_delay: PreciseDeviceDelayUs,
    /// 目标队列深度（毫秒），从 attach 请求携带而来的折叠值。
    target_queue_depth_ms: i64,
    stream_format: SyncSampleFormat,
    audio_path: Mutex<Option<Gate0AudioPath>>,
    endpoint_clock_capability: Option<EndpointClockSessionCapability>,
    output_attachment: lianyin_share::structs::request::OutputAttachment,
    active: Arc<AtomicBool>,
    pcm_ingress_active: AtomicBool,
    file_manual_budget: AtomicBool,
    pub(crate) file_overlays: std::sync::OnceLock<crate::music_player::sync::file_overlay::FileOverlayBus>,
    // Control-plane state follows the original output through Actor cleanup.
    // Audio enqueue/callback paths do not acquire this lock.
    facts: Arc<PreciseOutputFacts>,
    #[cfg(test)]
    test_enqueued_chunks: AtomicUsize,
    #[cfg(test)]
    test_audio_ingress: Mutex<Vec<(std::time::Instant, SyncPcmChunk)>>,
    #[cfg(test)]
    test_prepared_audio_ingress: Mutex<Vec<SyncPcmChunk>>,
    #[cfg(test)]
    pub(crate) test_received_body_bytes: AtomicU64,
    #[cfg(test)]
    test_pcm_consumer: Option<HermeticPcmConsumer>,
    #[cfg(test)]
    test_canonical_player: Option<(
        Arc<sendspin::audio::SyncedPlayer>,
        crate::music_player::sendspin_adapter::pcm::Gate0PcmPreparer,
    )>,
    #[cfg(test)]
    test_consumed_frames: AtomicU64,
    #[cfg(test)]
    test_media_boundary: Mutex<Option<i64>>,
    #[cfg(test)]
    test_teardown_failure: AtomicBool,
    #[cfg(test)]
    test_boundary_failure: AtomicBool,
}

// Software substitute for the device callback, enabled only by the real receiver fixture.
// It reads the actual ingress payload once and advances the canonical renderer queue.
#[cfg(test)]
struct HermeticPcmConsumer {
    route_lease: Mutex<
        Option<
            crate::music_player::sendspin_adapter::output::LeasedSyncedOutput<
                crate::music_player::sendspin_adapter::output::HardwarelessPlayer,
            >,
        >,
    >,
    renderer: sendspin::audio::RendererOwner,
    scope: sendspin::audio::PlayerScope,
    nonzero_chunks: AtomicUsize,
    marker_observer: std::sync::OnceLock<Box<dyn Fn(&[u8], SyncSampleFormat) + Send + Sync>>,
    consumed_notify: tokio::sync::Notify,
}

pub(crate) struct PcmIngressLease<'a> {
    pcm_ingress_active: &'a AtomicBool,
}

impl Drop for PcmIngressLease<'_> {
    fn drop(&mut self) {
        self.pcm_ingress_active.store(false, Ordering::Release);
    }
}

impl AttachedPcmStreamRuntime {
    pub(crate) async fn wait_file_start(&self) {
        if let OutputStart::Legacy(file_start) = &self.facts.start {
            file_start.notified().await;
        }
    }

    pub(crate) fn record_file_end(
        &self,
        source: lianyin_share::structs::request::FileSourceEnd,
        last_chunk_end_us: Option<i64>,
    ) {
        let _ = self.facts.file_end.set(FileOutputEnd {
            source,
            last_chunk_end_us,
        });
    }

    pub(crate) fn rendered_media(&self) -> Vec<lianyin_share::structs::request::RenderedMediaSpan> {
        self.facts
            .media_output
            .as_ref()
            .map_or_else(Vec::new, |log| log.snapshot())
    }

    pub(crate) fn file_end(&self) -> Option<lianyin_share::structs::request::FileSourceEnd> {
        self.facts.file_end.get().map(|end| end.source)
    }

    /// Chunk starts and lengths are rounded independently to whole microseconds.
    /// Once the renderer has consumed its exact last chunk, every reader can
    /// acknowledge the same file frame even if its chunk boundaries differed.
    pub(crate) fn execution_media_boundary(&self, mapping: &PreciseExecutionMapping) -> anyhow::Result<Option<i64>> {
        let rendered = self.media_boundary_us()?;
        if let Some(end) = self.facts.file_end.get()
            && let (Some(actual), Some(last)) = (rendered, end.last_chunk_end_us)
            && actual >= last
            && let Some(file_end) = mapping.file_frame_time_us(end.source.final_frame)
        {
            return Ok(Some(actual.max(file_end)));
        }
        Ok(rendered)
    }

    pub(crate) fn record_output_failure(&self, failure: lianyin_share::structs::request::PlaybackOutputFailure) {
        let _ = self.facts.failure.set(failure);
    }

    pub(crate) fn installed_execution(&self) -> Option<(ExecutionLivenessScope, PreciseExecutionMapping)> {
        self.facts.installed_execution.lock().clone()
    }

    pub(crate) fn install_execution(&self, scope: ExecutionLivenessScope, mapping: PreciseExecutionMapping) {
        *self.facts.installed_execution.lock() = Some((scope, mapping));
    }

    pub(crate) fn attach_receipt(&self) -> PreciseAttachReceipt {
        PreciseAttachReceipt {
            facts: Some(Arc::clone(&self.facts)),
            output: self.output_attachment,
            device_format: self
                .audio_path
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .map(Gate0AudioPath::device_format),
            control_round_trip_us: None,
            defers_start: self.defers_start(),
        }
    }

    pub(crate) fn defers_start(&self) -> bool {
        matches!(&self.facts.start, OutputStart::Deferred(_))
    }

    pub(crate) fn finalization(&self, scope: ExecutionLivenessScope) -> Option<PreciseOutputFinalization> {
        self.facts.finalization(scope)
    }

    pub(crate) fn output_termination(
        &self,
        scope: ExecutionLivenessScope,
    ) -> Option<lianyin_share::structs::request::PreciseOutputTermination> {
        let _ = self.output_failure();
        self.facts.termination(scope)
    }

    pub(crate) fn record_finalization(&self, result: PreciseOutputFinalization) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.installed_execution()
                .is_some_and(|(scope, _)| scope == result.scope),
            "output finalization does not match the original installed execution"
        );
        self.facts.record_finalization(result)
    }

    pub(crate) fn gain_control(&self) -> &sendspin::audio::GainControl {
        &self.facts.gain
    }

    pub(crate) fn output_failure(&self) -> Option<lianyin_share::structs::request::PlaybackOutputFailure> {
        if let Some(failure) = self.facts.failure.get() {
            return Some(*failure);
        }
        let mut fault = None;
        #[cfg(test)]
        if let Some(consumer) = &self.test_pcm_consumer {
            fault = consumer
                .renderer
                .health(consumer.scope)
                .ok()
                .and_then(|health| health.fault());
        }
        if fault.is_none() {
            fault = self
                .audio_path
                .lock()
                .ok()?
                .as_ref()
                .and_then(|path| path.renderer_fault());
        }
        if let Some(fault) = fault {
            let _ = self.facts.failure.set(PreciseOutputFacts::classify_fault(fault));
        }
        self.facts.failure.get().copied()
    }

    /// Called on the original runtime before its route gate is invalidated.
    /// This is a device-manager fact, not a fabricated renderer fault.
    pub(crate) fn record_route_invalidation(&self) {
        // Preserve a renderer fault already present even if its watch has not
        // run. The original output can fail between Attach and ScheduleStart;
        // retain that fact now and require an installed scope only on read.
        let _ = self.output_failure();
        let _ = self
            .facts
            .failure
            .set(lianyin_share::structs::request::PlaybackOutputFailure::RouteInvalidated);
    }

    pub(crate) fn install_renderer_terminal_watch(
        &self,
        decoded: Option<Arc<crate::music_player::quality::progress::ProgressWindow<u64>>>,
        on_terminal: Arc<
            dyn Fn(
                    crate::music_player::sendspin_adapter::output::RendererTerminalObservation,
                    Option<lianyin_share::structs::request::PlaybackOutputFailure>,
                ) + Send
                + Sync,
        >,
    ) -> anyhow::Result<()> {
        let mut audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        let facts = Arc::clone(&self.facts);
        let on_terminal = Arc::new(
            move |observation: crate::music_player::sendspin_adapter::output::RendererTerminalObservation| {
                if let Some(fault) = observation.fault {
                    let _ = facts.failure.set(PreciseOutputFacts::classify_fault(fault));
                }
                on_terminal(observation, facts.failure.get().copied());
            },
        );
        let source = crate::music_player::sendspin_adapter::diagnostics::SourceDiagnostics {
            transport: self.transport_metadata.profile,
            decoded,
        };
        if let Some(audio_path) = audio_path.as_mut() {
            audio_path.install_terminal_watch(source, on_terminal);
            return Ok(());
        }
        #[cfg(test)]
        if let Some((player, pcm)) = &self.test_canonical_player
            && let Some(consumer) = &self.test_pcm_consumer
            && let Some(lease) = consumer.route_lease.lock().unwrap().as_mut()
        {
            lease.watch_with_diagnostics(
                crate::music_player::sendspin_adapter::diagnostics::PlayerDiagnostics::new(player, None, Some(source)),
                pcm.input_signal(),
                on_terminal,
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn new(
        execution: StreamExecutionTuple,
        transport_metadata: TransportProfileMetadata,
        target_queue_depth_ms: i64,
        stream_format: SyncSampleFormat,
        endpoint_clock_capability: Option<EndpointClockSessionCapability>,
    ) -> Self {
        Self::new_with_device_delay(
            execution,
            transport_metadata,
            PreciseDeviceDelayUs::new(0).expect("zero device delay is valid"),
            target_queue_depth_ms,
            stream_format,
            endpoint_clock_capability,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_device_delay(
        execution: StreamExecutionTuple,
        transport_metadata: TransportProfileMetadata,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
        stream_format: SyncSampleFormat,
        endpoint_clock_capability: Option<EndpointClockSessionCapability>,
    ) -> Self {
        Self {
            execution,
            transport_metadata,
            device_delay,
            target_queue_depth_ms,
            stream_format,
            audio_path: Mutex::new(None),
            endpoint_clock_capability,
            output_attachment: lianyin_share::structs::request::OutputAttachment::Opened,
            active: Arc::new(AtomicBool::new(true)),
            pcm_ingress_active: AtomicBool::new(false),
            file_manual_budget: AtomicBool::new(false),
            file_overlays: Default::default(),
            facts: Arc::new(PreciseOutputFacts::default()),
            test_enqueued_chunks: AtomicUsize::new(0),
            #[cfg(test)]
            test_audio_ingress: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_prepared_audio_ingress: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_received_body_bytes: AtomicU64::new(0),
            #[cfg(test)]
            test_pcm_consumer: None,
            #[cfg(test)]
            test_canonical_player: None,
            test_consumed_frames: AtomicU64::new(0),
            #[cfg(test)]
            test_media_boundary: Mutex::new(None),
            test_teardown_failure: AtomicBool::new(false),
            test_boundary_failure: AtomicBool::new(false),
        }
    }

    pub fn execution(&self) -> StreamExecutionTuple {
        self.execution
    }

    pub fn transport_metadata(&self) -> &TransportProfileMetadata {
        &self.transport_metadata
    }

    pub(crate) fn stream_format(&self) -> SyncSampleFormat {
        self.stream_format
    }

    pub(crate) fn with_audio_path(
        execution: StreamExecutionTuple,
        transport_metadata: TransportProfileMetadata,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
        stream_format: SyncSampleFormat,
        audio_path: Gate0AudioPath,
        endpoint_clock_capability: Option<EndpointClockSessionCapability>,
        output_attachment: lianyin_share::structs::request::OutputAttachment,
    ) -> Self {
        let facts = Arc::new(PreciseOutputFacts {
            media_output: Some(audio_path.media_output.clone()),
            ..PreciseOutputFacts::new(
                audio_path.gain_control().clone(),
                Some(audio_path.local_start_window_reader(device_delay)),
            )
        });
        Self {
            execution,
            transport_metadata,
            device_delay,
            target_queue_depth_ms,
            stream_format,
            audio_path: Mutex::new(Some(audio_path)),
            endpoint_clock_capability,
            output_attachment,
            active: Arc::new(AtomicBool::new(true)),
            pcm_ingress_active: AtomicBool::new(false),
            file_manual_budget: AtomicBool::new(false),
            file_overlays: Default::default(),
            facts,
            #[cfg(test)]
            test_enqueued_chunks: AtomicUsize::new(0),
            #[cfg(test)]
            test_audio_ingress: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_prepared_audio_ingress: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_received_body_bytes: AtomicU64::new(0),
            #[cfg(test)]
            test_pcm_consumer: None,
            #[cfg(test)]
            test_canonical_player: None,
            #[cfg(test)]
            test_consumed_frames: AtomicU64::new(0),
            #[cfg(test)]
            test_media_boundary: Mutex::new(None),
            #[cfg(test)]
            test_teardown_failure: AtomicBool::new(false),
            #[cfg(test)]
            test_boundary_failure: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_canonical_test_player(mut self, player: Arc<sendspin::audio::SyncedPlayer>) -> Self {
        Arc::get_mut(&mut self.facts).expect("fresh test runtime").gain = player.gain_control().clone();
        self.test_canonical_player = Some((player, Default::default()));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_hermetic_pcm_consumer(mut self) -> Self {
        let renderer = sendspin::audio::RendererOwner::new(
            sendspin::audio::RendererQueueLimits::new(96_000, 256, 96_000).expect("receiver queue limits"),
        );
        let scope = renderer.mint_scope().expect("receiver renderer scope");
        self.test_pcm_consumer = Some(HermeticPcmConsumer {
            route_lease: Mutex::new(None),
            renderer,
            scope,
            nonzero_chunks: AtomicUsize::new(0),
            marker_observer: Default::default(),
            consumed_notify: tokio::sync::Notify::new(),
        });
        self
    }

    #[cfg(test)]
    pub(crate) fn with_hermetic_route(
        mut self,
        route: crate::music_player::actors::local_device::output_slot::SharedOutputRoute,
        output_scope: RendererOutputScope,
    ) -> anyhow::Result<Self> {
        use crate::music_player::sendspin_adapter::output::{HardwarelessPlayer, PreparedOutputLease};
        let prepared = PreparedOutputLease::prepare_hardwareless(
            route,
            sendspin::audio::RendererQueueLimits::new(96_000, 256, 96_000).expect("receiver queue limits"),
            Some(output_scope),
        )?;
        let renderer = prepared.renderer().clone();
        let scope = prepared.scope();
        let output = prepared.bind_synced_player(HardwarelessPlayer {
            renderer: renderer.clone(),
            scope,
        })?;
        self.test_pcm_consumer = Some(HermeticPcmConsumer {
            route_lease: Mutex::new(Some(output)),
            renderer,
            scope,
            nonzero_chunks: AtomicUsize::new(0),
            marker_observer: Default::default(),
            consumed_notify: tokio::sync::Notify::new(),
        });
        Ok(self)
    }

    #[cfg(test)]
    pub(crate) fn with_callback_driver(
        mut self,
        format: sendspin::audio::AudioFormat,
        source_layout: Option<lianyin_share::structs::audio_format::ChannelLayout>,
        device_format: Option<(u32, lianyin_share::structs::audio_format::ChannelLayout)>,
        clock: Arc<parking_lot::Mutex<sendspin::sync::ClockSync>>,
        warmup: Option<(usize, u64)>,
        outputs: &tokio::sync::mpsc::UnboundedSender<(
            sendspin::audio::synced_player::test_support::HeadlessPlayerHarness,
            std::time::Instant,
        )>,
    ) -> anyhow::Result<Self> {
        let consumer = self.test_pcm_consumer.as_ref().expect("route owns software output");
        let origin = std::time::Instant::now();
        use crate::music_player::sendspin_adapter::device_format::DevicePcmAdapter;
        use sendspin::audio::synced_player::test_support::HeadlessPlayerHarness;
        let mut driver = if let Some((rate, layout)) = device_format {
            let output = sendspin::audio::AudioFormat {
                sample_rate: rate,
                channels: layout.channel_count(),
                ..format.clone()
            };
            let adapter = DevicePcmAdapter::new(&format, output.clone(), source_layout, Some(layout))?;
            HeadlessPlayerHarness::with_format_adapter(
                format,
                output,
                clock.clone(),
                consumer.renderer.clone(),
                consumer.scope,
                origin,
                adapter,
            )?
        } else {
            HeadlessPlayerHarness::with_clock_and_renderer(
                format,
                clock.clone(),
                consumer.renderer.clone(),
                consumer.scope,
                origin,
            )?
        };
        let player = driver.player();
        player.clear();
        let facts = Arc::get_mut(&mut self.facts).expect("unpublished output owns its facts");
        let media_output = Arc::new(super::sendspin_adapter::media_output::MediaOutputLog::new());
        driver.set_media_output_callback(media_output.callback());
        facts.media_output = Some(media_output);
        facts.local_start = Some(LocalStartWindowReader::for_software_callback(
            consumer.renderer.clone(),
            consumer.scope,
            clock,
            self.device_delay,
        ));
        let (frames, latency_us) = warmup.unwrap_or((player.format().sample_rate as usize / 100, 3_000));
        let _ = driver.render_at(0, latency_us, frames);
        outputs
            .send((driver, origin))
            .map_err(|_| anyhow::anyhow!("test callback driver closed"))?;
        Ok(self.with_canonical_test_player(player))
    }
    #[cfg(test)]
    pub(crate) fn fault_test_renderer(&self, fault: sendspin::audio::RendererFault) {
        let consumer = self.test_pcm_consumer.as_ref().expect("hermetic renderer installed");
        assert_eq!(
            consumer.renderer.fault(consumer.scope, fault),
            sendspin::audio::RendererOperationOutcome::Applied
        );
    }

    #[cfg(test)]
    pub(crate) async fn wait_test_nonzero_pcm(&self, previous_chunks: usize) {
        let consumer = self.test_pcm_consumer.as_ref().expect("hermetic PCM consumer");
        loop {
            let notified = consumer.consumed_notify.notified();
            if consumer.nonzero_chunks.load(Ordering::Acquire) > previous_chunks {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn observe_test_output(&self, observe: impl Fn(&[u8], SyncSampleFormat) + Send + Sync + 'static) {
        let consumer = self.test_pcm_consumer.as_ref().expect("software output");
        assert!(consumer.marker_observer.set(Box::new(observe)).is_ok());
    }

    #[cfg(test)]
    pub(crate) fn record_test_audio_ingress(&self, chunk: &SyncPcmChunk) {
        if self.test_canonical_player.is_some() {
            let mut captured = self.test_audio_ingress.lock().unwrap();
            // Only shared Bytes/metadata handles, bounded to this software path.
            if captured.len() < 256 {
                captured.push((std::time::Instant::now(), chunk.clone()));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn test_audio_ingress(&self) -> Vec<SyncPcmChunk> {
        self.test_audio_ingress
            .lock()
            .unwrap()
            .iter()
            .map(|(_, chunk)| chunk.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn test_audio_ingress_times(&self) -> Vec<(std::time::Instant, i64)> {
        self.test_audio_ingress
            .lock()
            .unwrap()
            .iter()
            .map(|(accepted_at, chunk)| (*accepted_at, chunk.start_usec()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn test_consumed_nonzero_chunk_count(&self) -> usize {
        self.test_pcm_consumer
            .as_ref()
            .map_or(0, |consumer| consumer.nonzero_chunks.load(Ordering::Acquire))
    }

    fn requires_pcm_prefix(&self) -> bool {
        self.defers_start() && self.file_overlays.get().is_none()
    }

    pub(crate) fn prepare_pcm_prefix(&self, chunks: Vec<SyncPcmChunk>, eof: bool) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.requires_pcm_prefix()
                && self.is_active()
                && self.installed_execution().is_none()
                && self.output_failure().is_none(),
            "output does not accept an audio prefix"
        );
        let format = self.stream_format();
        let profile = self.transport_metadata.profile;
        #[cfg(test)]
        if let Some((player, pcm)) = &self.test_canonical_player {
            pcm.prepare_prefix(player, chunks.clone(), eof, format, profile)?;
            *self.test_prepared_audio_ingress.lock().unwrap() = chunks;
            return Ok(());
        }
        let path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        path.as_ref()
            .context("prepared audio has no canonical path")?
            .prepare_prefix(chunks, eof, format, profile)
    }

    pub(crate) fn schedule_pcm_prefix(&self, origin_us: i64) -> anyhow::Result<()> {
        if !self.requires_pcm_prefix() {
            return Ok(());
        }
        #[cfg(test)]
        if let Some((_, pcm)) = &self.test_canonical_player {
            self.with_active_player(|player| pcm.schedule_prefix(player, origin_us))??;
            for mut chunk in std::mem::take(&mut *self.test_prepared_audio_ingress.lock().unwrap()) {
                chunk.offset_presentation(origin_us);
                self.record_test_audio_ingress(&chunk);
            }
            return Ok(());
        }
        let path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        path.as_ref()
            .context("prepared audio has no canonical path")?
            .schedule_prefix(origin_us)
    }

    pub(crate) fn enqueue_pcm(&self, chunk: SyncPcmChunk) -> anyhow::Result<()> {
        self.enqueue_pcm_ref(&chunk)
    }

    pub(crate) fn enqueue_pcm_ref(&self, chunk: &SyncPcmChunk) -> anyhow::Result<()> {
        let prepared = self.requires_pcm_prefix();
        anyhow::ensure!(
            !prepared || self.installed_execution().is_some(),
            "stream audio arrived before the prepared output was scheduled"
        );
        chunk.validate_semantics()?;
        anyhow::ensure!(
            chunk.is_opus() == (self.transport_metadata.profile == TransportProfile::Opus)
                && (!prepared || chunk.format() == self.stream_format),
            "audio payload differs from the attached transport"
        );
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        let Some(audio_path) = audio_path.as_ref() else {
            #[cfg(test)]
            {
                if let Some((player, pcm)) = &self.test_canonical_player {
                    anyhow::ensure!(self.is_active(), "retired receiver cannot consume PCM");
                    let outcome = pcm.enqueue_chunk(player, chunk);
                    if matches!(
                        outcome,
                        Gate0PcmEnqueueOutcome::Enqueue(sendspin::audio::EnqueueOutcome::Accepted { .. })
                    ) {
                        self.record_test_audio_ingress(chunk);
                    }
                    return outcome.into_result();
                }
                if let Some(consumer) = &self.test_pcm_consumer {
                    anyhow::ensure!(self.is_active(), "retired receiver cannot consume PCM");
                    let frames = chunk.validate_semantics()?.frame_count;
                    let source_end = chunk.start_usec()
                        + (u64::from(frames) * 1_000_000 / u64::from(chunk.format().rate_hz())) as i64;
                    anyhow::ensure!(
                        matches!(
                            consumer.renderer.enqueue(consumer.scope, frames as usize),
                            sendspin::audio::EnqueueOutcome::Accepted { .. }
                        ),
                        "receiver renderer rejected ingress"
                    );
                    let mut payload = vec![0; chunk.data.len()];
                    let mut chunk = chunk.clone();
                    let read = chunk.read_frames(&mut payload, frames);
                    anyhow::ensure!(
                        read == frames && chunk.is_end(),
                        "receiver did not read complete PCM frames"
                    );
                    anyhow::ensure!(
                        matches!(
                            consumer.renderer.consume(consumer.scope, read as usize),
                            sendspin::audio::RendererOperationOutcome::Applied
                        ),
                        "receiver renderer consumption rejected"
                    );
                    let consumed = consumer
                        .renderer
                        .consumed_frames(consumer.scope)
                        .map_err(|error| anyhow::anyhow!("receiver consumed boundary: {error:?}"))?;
                    self.test_consumed_frames.store(consumed, Ordering::Release);
                    self.set_test_media_boundary(source_end);
                    if let Some(observe) = consumer.marker_observer.get() {
                        observe(&payload, chunk.format());
                    }
                    if payload.chunks_exact(4).any(|sample| {
                        let value = f32::from_le_bytes(sample.try_into().expect("four-byte PCM sample"));
                        value.is_finite() && value != 0.0
                    }) {
                        consumer.nonzero_chunks.fetch_add(1, Ordering::Release);
                        consumer.consumed_notify.notify_one();
                    }
                }
                self.test_enqueued_chunks.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            #[cfg(not(test))]
            anyhow::bail!("canonical PCM runtime has no audio path");
        };
        audio_path.enqueue_chunk(chunk).into_result()
    }

    pub(crate) fn finish_pcm_input(&self) -> anyhow::Result<()> {
        self.try_finish_pcm_input()?.into_result()
    }

    fn try_finish_pcm_input(&self) -> anyhow::Result<Gate0PcmEnqueueOutcome> {
        anyhow::ensure!(
            !self.requires_pcm_prefix() || self.installed_execution().is_some(),
            "stream EOF arrived before the prepared output was scheduled"
        );
        #[cfg(test)]
        if let Some((player, pcm)) = &self.test_canonical_player {
            return Ok(pcm.finish_input(player));
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned"))?;
        let Some(audio_path) = audio_path.as_ref() else {
            #[cfg(test)]
            return Ok(Gate0PcmEnqueueOutcome::AlreadyPrepared);
            #[cfg(not(test))]
            anyhow::bail!("canonical PCM runtime has no audio path");
        };
        Ok(audio_path.finish_input())
    }

    pub(crate) fn arm_scheduled_start(&self, start_at_zone_us: i64) -> anyhow::Result<()> {
        #[cfg(test)]
        if let Some((player, _)) = &self.test_canonical_player {
            anyhow::ensure!(
                matches!(
                    player.arm_scheduled_start(start_at_zone_us),
                    sendspin::audio::ScheduledArmOutcome::Armed
                        | sendspin::audio::ScheduledArmOutcome::AlreadyArmed { .. }
                ),
                "software start rejected"
            );
            return Ok(());
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned while arming scheduled start"))?;
        let Some(audio_path) = audio_path.as_ref() else {
            #[cfg(test)]
            {
                // The device-free test runtime models an open player until
                // teardown; a closed player must still reject scheduling.
                anyhow::ensure!(self.is_active(), "canonical scheduled start rejected: Closed");
                return Ok(());
            }
            #[cfg(not(test))]
            anyhow::bail!("canonical scheduled start has no audio path");
        };
        match audio_path.arm_scheduled_start(start_at_zone_us) {
            sendspin::audio::ScheduledArmOutcome::Armed => Ok(()),
            sendspin::audio::ScheduledArmOutcome::AlreadyArmed {
                start_at_zone_us: existing,
            }
            | sendspin::audio::ScheduledArmOutcome::BoundaryAlreadyWon {
                start_at_zone_us: existing,
            } if existing == start_at_zone_us => Ok(()),
            outcome => anyhow::bail!("canonical scheduled start rejected: {outcome:?}"),
        }
    }

    pub(crate) fn with_deferred_start(mut self, enabled: bool) -> anyhow::Result<Self> {
        if !enabled {
            return Ok(self);
        }
        anyhow::ensure!(
            self.with_active_player(SyncedPlayer::defer_scheduled_start)?,
            "canonical renderer rejected deferred start"
        );
        let facts = Arc::get_mut(&mut self.facts).context("output runtime was published before deferred start")?;
        facts.start = OutputStart::Deferred(Default::default());
        Ok(self)
    }

    pub(crate) fn release_prepared_output(
        &self,
        start_at_zone_us: i64,
        gain: f32,
        budget: OutputPlaybackBudget,
    ) -> anyhow::Result<()> {
        let OutputStart::Deferred(released) = &self.facts.start else {
            anyhow::bail!("output does not use deferred start");
        };
        let mut released = released.lock();
        self.with_active_player(|player| {
            if *released {
                return Ok(());
            }
            self.facts.set_gain(gain);
            set_player_output_budget(player, budget);
            self.record_file_budget(budget);
            anyhow::ensure!(
                player.release_scheduled_start(start_at_zone_us),
                "canonical renderer rejected the prepared start boundary"
            );
            *released = true;
            Ok(())
        })?
    }

    pub(crate) fn is_unscheduled_preparation(&self) -> bool {
        // An incremental join can attach without an explicit release gate.
        // It remains under the initial Hold until its scheduled execution is installed.
        self.installed_execution().is_none()
            && self
                .with_active_player(|player| {
                    matches!(player.start_state(), Ok(sendspin::audio::StartState::Idle))
                        && (self.defers_start() || player.source_age_muted())
                })
                .unwrap_or(false)
    }

    fn with_active_player<T>(&self, action: impl FnOnce(&SyncedPlayer) -> T) -> anyhow::Result<T> {
        #[cfg(test)]
        if let Some((player, _)) = &self.test_canonical_player {
            if let Some(consumer) = &self.test_pcm_consumer {
                let lease = consumer
                    .route_lease
                    .lock()
                    .map_err(|_| anyhow::anyhow!("software output lease poisoned"))?;
                if let Some(lease) = lease.as_ref() {
                    return lease
                        .with_active_binding(|| action(player))
                        .context("software output binding is inactive");
                }
            }
            return Ok(action(player));
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned during scheduled start"))?;
        audio_path
            .as_ref()
            .context("scheduled start has no canonical audio path")?
            .with_active_player(action)
            .context("scheduled start output binding is inactive")
    }

    pub(crate) fn media_boundary_us(&self) -> anyhow::Result<Option<i64>> {
        #[cfg(test)]
        if self.test_boundary_failure.load(Ordering::Acquire) {
            anyhow::bail!("injected renderer boundary failure");
        }
        #[cfg(test)]
        if let Some((player, _)) = &self.test_canonical_player {
            return player
                .media_boundary_us()
                .map_err(|e| anyhow::anyhow!("software output: {e:?}"));
        }
        let audio_path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned while reading renderer consumption"))?;
        if let Some(audio_path) = audio_path.as_ref() {
            return audio_path
                .media_boundary_us()
                .map_err(|error| anyhow::anyhow!("renderer consumption unavailable: {error:?}"));
        }
        #[cfg(test)]
        return Ok(*self.test_media_boundary.lock().unwrap());
        #[cfg(not(test))]
        anyhow::bail!("canonical PCM runtime has no audio path")
    }

    pub(crate) fn apply_output_budget(
        &self,
        budget: OutputPlaybackBudget,
    ) -> lianyin_share::structs::request::OutputLatencyFeedback {
        self.output_latency_feedback(Some(budget))
    }

    fn record_file_budget(&self, budget: OutputPlaybackBudget) {
        if self.file_overlays.get().is_some() {
            self.file_manual_budget.store(
                matches!(budget, OutputPlaybackBudget::Milliseconds(_)),
                Ordering::Relaxed,
            );
        }
    }

    pub(crate) fn output_latency_feedback(
        &self,
        budget: Option<OutputPlaybackBudget>,
    ) -> lianyin_share::structs::request::OutputLatencyFeedback {
        if let Some(budget) = budget {
            self.record_file_budget(budget);
        }
        if budget.is_some_and(|budget| budget != OutputPlaybackBudget::Hold) && self.endpoint_clock_capability.is_some()
        {
            self.facts.release_legacy_file();
        }
        let file_mix_lead_us = self.file_mix_lead_us();
        #[cfg(test)]
        if let Some((player, _)) = &self.test_canonical_player {
            if let Some(budget) = budget {
                set_player_output_budget(player, budget);
            }
            return lianyin_share::structs::request::OutputLatencyFeedback {
                muted: player.source_age_muted(),
                frame: None,
                file_mix_lead_us,
            };
        }
        let path = self.audio_path.lock().unwrap_or_else(|error| error.into_inner());
        let budget_muted = path.as_ref().map_or(
            budget.is_some_and(|budget| budget != OutputPlaybackBudget::Automatic),
            |path| {
                if let Some(budget) = budget {
                    path.apply_output_budget(budget)
                } else {
                    path.player().source_age_muted()
                }
            },
        );
        let frame = if self
            .endpoint_clock_capability
            .as_ref()
            .is_none_or(|clock| clock.is_ready_for_precise_sync())
        {
            path.as_ref()
                .and_then(|path| path.frame_presentation(self.device_delay))
        } else {
            None
        };
        lianyin_share::structs::request::OutputLatencyFeedback {
            muted: budget_muted,
            frame,
            file_mix_lead_us,
        }
    }

    #[cfg(test)]
    pub(crate) fn consumed_frames(&self) -> anyhow::Result<u64> {
        Ok(self.test_consumed_frames.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(crate) fn set_test_media_boundary(&self, boundary: i64) {
        let mut current = self.test_media_boundary.lock().unwrap();
        *current = Some(current.map_or(boundary, |old| old.max(boundary)));
    }

    #[cfg(test)]
    pub(crate) fn set_test_consumed_frames(&self, consumed_frames: u64) {
        self.test_consumed_frames.store(consumed_frames, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_test_teardown_failure(&self, fail: bool) {
        self.test_teardown_failure.store(fail, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_test_boundary_failure(&self, fail: bool) {
        self.test_boundary_failure.store(fail, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn test_enqueued_chunk_count(&self) -> usize {
        self.test_enqueued_chunks.load(Ordering::Relaxed)
    }

    pub(crate) fn endpoint_clock_capability(&self) -> Option<&EndpointClockSessionCapability> {
        self.endpoint_clock_capability.as_ref()
    }

    pub(crate) fn output_zone_now_us(&self) -> Option<i64> {
        match self.endpoint_clock_capability() {
            Some(clock) => clock.clock_capability().zone_now_us().ok().flatten(),
            None => Some(crate::music_player::sync::monotonic_clock::monotonic_usec()),
        }
    }

    pub fn target_queue_depth_ms(&self) -> i64 {
        self.target_queue_depth_ms
    }

    pub fn device_delay(&self) -> PreciseDeviceDelayUs {
        self.device_delay
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn try_acquire_pcm_ingress(&self) -> Option<PcmIngressLease<'_>> {
        if !self.is_active() {
            return None;
        }
        self.pcm_ingress_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        if !self.is_active() {
            self.pcm_ingress_active.store(false, Ordering::Release);
            return None;
        }
        Some(PcmIngressLease {
            pcm_ingress_active: &self.pcm_ingress_active,
        })
    }

    pub(crate) fn try_deactivate(&self) -> anyhow::Result<()> {
        let _ = self.output_failure();
        self.active.store(false, Ordering::Release);
        #[cfg(test)]
        if self.test_teardown_failure.load(Ordering::Acquire) {
            anyhow::bail!("injected canonical synced output teardown failure");
        }
        #[cfg(test)]
        if let Some(consumer) = &self.test_pcm_consumer {
            consumer.renderer.close(consumer.scope);
            if let Some(lease) = consumer.route_lease.lock().unwrap().as_mut() {
                lease.teardown()?;
            }
        }
        let mut path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned during teardown"))?;
        if let Some(path) = path.as_mut() {
            let _ = path.abort_before_start();
            path.teardown()
                .map_err(|error| anyhow::anyhow!("canonical synced output teardown failed: {error}"))?;
        }
        Ok(())
    }

    #[cfg(feature = "sync-kernel")]
    pub(crate) fn retire_for_seek(
        &self,
        deadline: std::time::Instant,
    ) -> anyhow::Result<(
        Option<i64>,
        Option<crate::music_player::sendspin_adapter::pcm::RetainedDeviceAudio>,
    )> {
        let mut path = self
            .audio_path
            .lock()
            .map_err(|_| anyhow::anyhow!("audio path poisoned during retirement"))?;
        let Some(path) = path.as_mut() else {
            return Ok((None, None));
        };
        self.active.store(false, Ordering::Release);
        path.retire_for_seek(deadline).map_err(Into::into)
    }

    pub fn deactivate(&self) {
        if let Err(error) = self.try_deactivate() {
            tracing::error!(%error, "canonical synced output teardown failed");
        }
    }

    pub fn matches_session_truth(
        &self,
        execution: StreamExecutionTuple,
        transport_metadata: &TransportProfileMetadata,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
    ) -> bool {
        self.is_active()
            && self.execution == execution
            && &self.transport_metadata == transport_metadata
            && self.device_delay == device_delay
            && self.target_queue_depth_ms == target_queue_depth_ms
    }

    pub fn pcm_transport_format(&self) -> Option<(u32, u8)> {
        admitted_transport_format(&self.transport_metadata, false)
    }
}

/// The renderer always receives decoded samples. Only a remote PCM stream is limited by the wire frame size.
pub(crate) fn admitted_transport_format(metadata: &TransportProfileMetadata, remote: bool) -> Option<(u32, u8)> {
    use lianyin_share::structs::{sync_types::SyncWireChunk, transport_profile::OPUS_SAMPLE_RATE};
    let rate = metadata.sample_rate_hz?;
    let channels = u8::try_from(metadata.channels?).ok()?;
    if metadata
        .channel_layout
        .is_some_and(|layout| layout.channel_count() != channels)
    {
        return None;
    }
    let frames = crate::music_player::sync::queue_depth::precise_producer_chunk_frames(rate)?;
    let supported = match (metadata.profile, metadata.codec.as_deref()) {
        (TransportProfile::Pcm, Some("pcm_f32le")) => {
            channels > 0
                && (!remote
                    || SyncWireChunk::pcm_payload_fits(SyncSampleFormat::new(rate, 32, u16::from(channels)), frames))
        }
        (TransportProfile::Opus, Some("opus")) => {
            rate == OPUS_SAMPLE_RATE
                && TransportProfile::supports_opus_layout(u16::from(channels), metadata.channel_layout)
        }
        _ => false,
    };
    supported.then_some((rate, channels))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceEligibilityInput {
    pub device_id: DeviceId,
    pub occupancy: DeviceOccupancy,
    pub direct_capable: bool,
    pub endpoint_reachable: bool,
    pub permission_granted: bool,
    pub lease_valid: bool,
    pub claim_allowed: bool,
    pub runtime_binding_identity: RuntimeBindingIdentity,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceEligibilityResult {
    pub device_id: DeviceId,
    pub eligible: bool,
    pub exclusion_reason: Option<ExclusionReason>,
    pub runtime_binding_identity: Option<RuntimeBindingIdentity>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CommittedPreciseExecution {
    pub execution_id: uuid::Uuid,
    pub stream_id: uuid::Uuid,
    pub generation: u64,
    pub authority_revision: u64,
    pub participants: Vec<DeviceId>,
    pub mapping: PreciseExecutionMapping,
    pub(crate) continuation_proof: Option<PreciseContinuationProof>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreciseCommittedExecutionReceipt {
    pub execution_id: uuid::Uuid,
    pub stream_id: uuid::Uuid,
    pub generation: u64,
    pub authority_revision: u64,
    pub participants: Vec<DeviceId>,
    pub mapping: PreciseExecutionMapping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExecutionLivenessScope {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: ParticipantEpoch,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
}

impl ExecutionLivenessScope {
    pub(crate) fn matches_teardown_ack(self, ack: &lianyin_share::structs::request::PreciseTeardownAck) -> bool {
        self.stream_id == ack.stream_id
            && self.generation == ack.generation
            && self.participant_epoch == ack.participant_epoch
            && self.execution_id == ack.execution_id
            && self.authority_revision == ack.authority_revision
    }

    pub(crate) fn output_termination(
        self,
        failure: lianyin_share::structs::request::PlaybackOutputFailure,
    ) -> lianyin_share::structs::request::PreciseOutputTermination {
        lianyin_share::structs::request::PreciseOutputTermination {
            stream_id: self.stream_id,
            generation: self.generation,
            participant_epoch: self.participant_epoch,
            execution_id: self.execution_id,
            authority_revision: self.authority_revision,
            failure,
        }
    }
}

impl From<&lianyin_share::structs::request::PreciseOutputTermination> for ExecutionLivenessScope {
    fn from(fact: &lianyin_share::structs::request::PreciseOutputTermination) -> Self {
        Self {
            stream_id: fact.stream_id,
            generation: fact.generation,
            participant_epoch: fact.participant_epoch,
            execution_id: fact.execution_id,
            authority_revision: fact.authority_revision,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExecutionLivenessGrant {
    scope: ExecutionLivenessScope,
    deadline: crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant,
    audio_resources_active: bool,
}

impl ExecutionLivenessGrant {
    pub const TTL_MS: u64 = 5_000;

    pub fn new<T: Into<crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant>>(
        scope: ExecutionLivenessScope,
        now: T,
    ) -> Self {
        let now = now.into();
        Self {
            scope,
            deadline: now.saturating_add(std::time::Duration::from_millis(Self::TTL_MS)),
            audio_resources_active: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(now_monotonic_ms: u64) -> Self {
        Self::new(
            ExecutionLivenessScope {
                stream_id: uuid::Uuid::new_v4(),
                generation: 1,
                participant_epoch: 1,
                execution_id: uuid::Uuid::new_v4(),
                authority_revision: 1,
            },
            crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant::from_millis(now_monotonic_ms),
        )
    }

    pub fn scope(&self) -> ExecutionLivenessScope {
        self.scope
    }

    pub fn renew<T: Into<crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant>>(
        &mut self,
        scope: ExecutionLivenessScope,
        now: T,
    ) -> bool {
        let now = now.into();
        if !self.audio_resources_active || self.scope != scope || !self.is_alive(now) {
            return false;
        }
        self.deadline = now.saturating_add(std::time::Duration::from_millis(Self::TTL_MS));
        true
    }

    pub fn deadline(&self) -> crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant {
        self.deadline
    }

    pub fn is_alive<T: Into<crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant>>(
        &self,
        now: T,
    ) -> bool {
        let now = now.into();
        self.audio_resources_active && now < self.deadline
    }

    pub fn expire<T: Into<crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant>>(
        &mut self,
        now: T,
    ) -> bool {
        let now = now.into();
        if now < self.deadline {
            return false;
        }
        self.audio_resources_active = false;
        true
    }

    pub fn invalidate(&mut self) {
        self.audio_resources_active = false;
    }

    pub fn has_audio_resources(&self) -> bool {
        self.audio_resources_active
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenPreciseCursor {
    pub position_ms: u64,
    pub presentation_boundary_zone_us: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreciseExecutionEvent {
    SourceFailed {
        execution_id: uuid::Uuid,
        track_id: uuid::Uuid,
        authority_revision: u64,
        final_boundary_zone_us: i64,
        failure: lianyin_share::structs::request::PlaybackSourceFailure,
    },
    SourceFinished {
        execution_id: uuid::Uuid,
        track_id: uuid::Uuid,
        authority_revision: u64,
        final_boundary_zone_us: i64,
    },
    ParticipantFailed {
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
        participant_epoch: u64,
        failure: PreciseParticipantFailure,
    },
    PresentationBoundary {
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
        participant_epoch: u64,
        boundary_zone_us: i64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreciseParticipantFailure {
    Source(lianyin_share::structs::request::PlaybackSourceFailure),
    TransportDisconnected,
    /// The PCM request failed; this does not establish connection closure.
    PcmStreamFailed,
    TransportMalformed,
    RendererTerminal,
    RouteInvalidated,
    LeaseLost,
    LivenessExpired,
}

impl PreciseParticipantFailure {
    pub(crate) fn recoverable(self) -> bool {
        use lianyin_share::structs::request::{PlaybackSourceCause as Cause, PlaybackSourceIo as Io};
        match self {
            Self::TransportDisconnected | Self::PcmStreamFailed | Self::RouteInvalidated | Self::LivenessExpired => {
                true
            }
            Self::Source(failure) => matches!(
                failure.cause,
                Cause::TransportTimeout
                    | Cause::TransportConnection
                    | Cause::Transport
                    | Cause::HttpStatus(500..=599)
                    | Cause::Io(
                        Io::TimedOut
                            | Io::Interrupted
                            | Io::BrokenPipe
                            | Io::ConnectionRefused
                            | Io::ConnectionReset
                            | Io::ConnectionAborted
                            | Io::NotConnected
                    )
            ),
            _ => false,
        }
    }
}

impl From<lianyin_share::structs::request::PlaybackOutputFailure> for PreciseParticipantFailure {
    fn from(failure: lianyin_share::structs::request::PlaybackOutputFailure) -> Self {
        match failure {
            lianyin_share::structs::request::PlaybackOutputFailure::Source(failure) => Self::Source(failure),
            lianyin_share::structs::request::PlaybackOutputFailure::RouteInvalidated => Self::RouteInvalidated,
            lianyin_share::structs::request::PlaybackOutputFailure::RendererTerminal => Self::RendererTerminal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreciseRecoveryDeadline {
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    pub frozen_boundary_zone_us: i64,
    pub expires_at: crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreciseTeardownReason {
    Pause,
    Stop,
    Replacement,
    Revoked,
    RouteInvalidated,
    ParticipantFailure,
    MemberRemoval,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreciseTeardownError {
    #[error("participant cleanup could not be proven")]
    ParticipantCleanupUnproven(Vec<DeviceId>),
    #[error("precise presentation boundary could not be proven")]
    PresentationBoundaryUnproven(Vec<DeviceId>),
    #[error("precise teardown scope is stale")]
    StaleExecution,
}

/// Opaque derived handle for one exact Precise output attempt.
///
/// This index does not arbitrate canonical-output exclusivity or renderer
/// currentness. `OutputRouteOwner` remains the sole binding lifecycle owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSlotReservation {
    canonical_output_identity: DeviceId,
    output_scope: RendererOutputScope,
    execution: StreamExecutionTuple,
    nonce: uuid::Uuid,
}

impl OutputSlotReservation {
    pub(crate) fn issue(
        _issuer: &crate::music_player::actors::OutputSlotReservationIssuer,
        canonical_output_identity: DeviceId,
        output_scope: RendererOutputScope,
        execution: StreamExecutionTuple,
    ) -> Self {
        Self {
            canonical_output_identity,
            output_scope,
            execution,
            nonce: uuid::Uuid::new_v4(),
        }
    }

    #[cfg(test)]
    pub(crate) fn issue_for_test(
        canonical_output_identity: DeviceId,
        output_scope: RendererOutputScope,
        execution: StreamExecutionTuple,
    ) -> Self {
        Self {
            canonical_output_identity,
            output_scope,
            execution,
            nonce: uuid::Uuid::new_v4(),
        }
    }

    pub(crate) fn canonical_output_identity(&self) -> &str {
        &self.canonical_output_identity
    }

    pub(crate) fn output_scope(&self) -> &RendererOutputScope {
        &self.output_scope
    }

    pub(crate) fn execution(&self) -> StreamExecutionTuple {
        self.execution
    }

    pub(crate) fn matches_attempt(&self, output_scope: &RendererOutputScope, execution: StreamExecutionTuple) -> bool {
        &self.output_scope == output_scope && self.execution == execution
    }

    pub(crate) fn precise_zone_id(&self) -> Option<&ZoneId> {
        Some(&self.output_scope.zone_id)
    }

    pub(crate) fn is_precise(&self) -> bool {
        true
    }

    pub(crate) fn is_precise_for_zone(&self, zone_id: &ZoneId) -> bool {
        self.is_precise() && &self.output_scope.zone_id == zone_id
    }
}

pub type PreciseOutputReservation = OutputSlotReservation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingPreciseAttachAttempt {
    pub(crate) session_id: SessionId,
    pub(crate) execution: StreamExecutionTuple,
    pub(crate) zone_id: ZoneId,
    pub(crate) output_scope: RendererOutputScope,
    pub(crate) device_actor_id: String,
    pub(crate) device_actor_instance_id: u64,
    pub(crate) runtime_binding_identity: RuntimeBindingIdentity,
    pub(crate) transport_metadata: TransportProfileMetadata,
    pub(crate) device_delay: PreciseDeviceDelayUs,
    pub(crate) target_queue_depth_ms: i64,
    pub(crate) file: Option<lianyin_share::structs::request::FileSupplyDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingPreciseReservationAcquire {
    NewlyCreated(PreciseOutputReservation),
    ExistingAmbiguous(PreciseOutputReservation),
}

impl PendingPreciseReservationAcquire {
    pub(crate) fn reservation(&self) -> &PreciseOutputReservation {
        match self {
            Self::NewlyCreated(reservation) | Self::ExistingAmbiguous(reservation) => reservation,
        }
    }

    pub(crate) fn is_newly_created(&self) -> bool {
        matches!(self, Self::NewlyCreated(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OutputSlotTeardownProof {
    LocalDevice {
        device_id: DeviceId,
        actor_instance_id: u64,
        session_id: SessionId,
    },
    RemoteProxy {
        device_id: DeviceId,
        proxy_incarnation: u64,
        session_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutputSlotCleanupHandoff {
    pub(crate) reservation: OutputSlotReservation,
    pub(crate) teardown_proof: OutputSlotTeardownProof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputSlotCleanupHandoffOutcome {
    Released,
    AlreadyReleased,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreciseAttachError {
    #[error("file source preparation failed: {0}")]
    Source(lianyin_share::structs::request::PlaybackSourceFailure),
    #[error("renderer capability mismatch")]
    CapabilityMismatch,
    #[error("renderer permission revoked")]
    PermissionRevoked,
    #[error("renderer execution lease expired")]
    LeaseExpired,
    #[error("the remote preparation result was not received")]
    UnconfirmedRemotePreparation,
    #[error("renderer clock did not settle during Attach")]
    ClockNotReady,
    /// The proxy has already cleared this generation. A legitimate successor
    /// needs the relation owner's session handoff, not a weaker tuple check.
    #[error("remote session has retired the requested execution generation")]
    SessionRetired,
    #[error("canonical output is occupied by another execution")]
    OccupiedOther,
    #[error("renderer rejected precise attach")]
    Rejected,
    #[error("precise output route failed: {0}")]
    OutputRoute(OutputRouteFailureReason),
}

impl PreciseAttachError {
    pub(crate) fn exclusion_reason(&self) -> ExclusionReason {
        match self {
            Self::CapabilityMismatch => ExclusionReason::CapabilityMismatch,
            Self::PermissionRevoked => ExclusionReason::PermissionRevoked,
            Self::LeaseExpired | Self::UnconfirmedRemotePreparation | Self::SessionRetired | Self::ClockNotReady => {
                ExclusionReason::LeaseExpired
            }
            Self::OccupiedOther => ExclusionReason::OccupiedOther,
            Self::Rejected | Self::Source(_) => ExclusionReason::Unavailable,
            Self::OutputRoute(OutputRouteFailureReason::OutputSharingUnsupported) => {
                ExclusionReason::CapabilityMismatch
            }
            Self::OutputRoute(OutputRouteFailureReason::OutputCapacityReached) => ExclusionReason::OccupiedOther,
            Self::OutputRoute(OutputRouteFailureReason::StaleRouteGeneration) => ExclusionReason::LeaseExpired,
            Self::OutputRoute(
                OutputRouteFailureReason::OutputOpenFailed | OutputRouteFailureReason::TeardownUnproven,
            ) => ExclusionReason::Unavailable,
        }
    }

    pub(crate) fn output_route_reason(&self) -> Option<OutputRouteFailureReason> {
        match self {
            Self::OutputRoute(reason) => Some(*reason),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreciseCommitStage {
    Attach,
    ScheduleCommit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrecisePrepareFailure {
    pub device_id: DeviceId,
    pub stage: PreciseCommitStage,
    pub admission_reason: Option<ExclusionReason>,
    pub output_route_reason: Option<OutputRouteFailureReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreciseOperationKind {
    Play,
    Resume,
    Seek,
    TrackReplacement,
    Restore,
    ModeReplacement,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreciseLifecyclePendingKind {
    Play,
    Pause,
    Stop,
    Seek,
    Roster,
    Route,
    Mode,
    Other,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreciseLifecycleTestSnapshot {
    pub playback_state: PlaybackState,
    pub playback_loop_active: bool,
    pub playback_intent: PlaybackState,
    pub position_ms: u64,
    pub total_ms: u64,
    pub committed_scope: Option<(uuid::Uuid, StreamId, Generation, u64)>,
    pub committed_mapping: Option<PreciseExecutionMapping>,
    pub source_end_zone_us: Option<i64>,
    pub continuation_proof_present: bool,
    pub teardown_id: Option<uuid::Uuid>,
    pub pending_successor: Option<PreciseLifecyclePendingKind>,
    pub pending_candidate_present: bool,
    pub precise_source_present: bool,
    pub timeline_present: bool,
    pub audio_broadcaster_present: bool,
    pub producer_present: bool,
    pub participants: Vec<DeviceId>,
    pub execution_active: bool,
    pub liveness_facts: Vec<(DeviceId, ExecutionLivenessScope, i64)>,
    pub renew_request_ids: Vec<(DeviceId, uuid::Uuid)>,
    pub renew_in_flight: Vec<DeviceId>,
    pub renew_unproven: Vec<DeviceId>,
    pub fenced_participants: Vec<DeviceId>,
    pub producer_gate_open: bool,
    pub admission_cleanup_count: usize,
    pub retiring_execution_count: usize,

    pub retiring_teardown_ids: Vec<uuid::Uuid>,
    pub retiring_output_scopes: Vec<(DeviceId, ExecutionLivenessScope)>,
    pub precise_output_count: usize,
}

pub use super::operation_grant::PreciseOperationGrant;
pub(crate) use super::operation_grant::{PreciseContinuationPermit, PreciseContinuationProof};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreciseCommitError {
    #[error("selection preparation failed: {0}")]
    SelectionPreparation(String),
    #[error("{0}")]
    SourceFailureReported(#[source] lianyin_share::structs::invoke::PlaybackSourceFailureReported),
    #[error("{0}")]
    SourceFailure(#[source] lianyin_share::structs::request::PlaybackSourceFailure),
    #[error("toggle pause is unavailable while control authority is frozen")]
    ControlPhaseBlocked,
    #[error("{0}")]
    PlaybackSource(#[source] lianyin_share::structs::invoke::PlaybackActionFailure),
    #[error("{0}")]
    PlaybackCancelled(#[source] lianyin_share::structs::invoke::PlaybackActionCancelled),
    #[error("precise operation grant is missing")]
    MissingOperationGrant,
    #[error("committed control authority is unavailable")]
    AuthorityUnavailable,
    #[error("precise producer is missing")]
    MissingProducer,
    #[error("source preparation infrastructure is unavailable")]
    SourcePreparationUnavailable,
    #[error("no ready precise participants")]
    NoReadyParticipants,
    #[error("precise commit incomplete")]
    CommitIncomplete(Vec<PrecisePrepareFailure>),
    #[error("the short start window elapsed before all outputs were ready")]
    ShortStartWindowElapsed,
    #[error("precise cleanup could not be proven")]
    CleanupUnproven(Vec<DeviceId>),
    #[error("precise presentation boundary could not be proven")]
    PresentationBoundaryUnproven(Vec<DeviceId>),
    #[error("precise operation grant is stale")]
    StaleExecution,
    #[error("precise execution liveness expired")]
    LivenessExpired(Vec<DeviceId>),
    #[error("The default region uses the original file when available")]
    FixedDefaultTransport,
    #[error("Zone owner projection commit failed")]
    OwnerCommitFailed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedZoneSyncSnapshot {
    pub snapshot: ZoneSyncSnapshot,
    pub participant_epochs: HashMap<DeviceId, ParticipantEpoch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedZoneTransportReplacement {
    pub committed_snapshot: CommittedZoneSyncSnapshot,
    pub playback_state: PlaybackState,
    pub execution_error: Option<PreciseCommitError>,
    pub publication_error: Option<String>,
}

impl CommittedZoneTransportReplacement {
    pub fn accepted(committed_snapshot: CommittedZoneSyncSnapshot, playback_state: PlaybackState) -> Self {
        Self {
            committed_snapshot,
            playback_state,
            execution_error: None,
            publication_error: None,
        }
    }

    pub fn execution_failed(
        committed_snapshot: CommittedZoneSyncSnapshot,
        execution_error: PreciseCommitError,
        playback_state: PlaybackState,
    ) -> Self {
        Self {
            committed_snapshot,
            playback_state,
            execution_error: Some(execution_error),
            publication_error: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedAuthorityBundle {
    #[serde(default)]
    pub publication_revision: u64,
    pub snapshot: ZoneControlAuthoritySnapshot,
    pub committed_zone_versions: HashMap<ZoneId, u64>,
}

impl CommittedAuthorityBundle {
    pub fn publication(&self) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision: self.publication_revision,
            snapshot: self.snapshot.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityCommitResult {
    pub publication: ControlAuthorityChangedMsg,
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZoneAuthorityCommitResult {
    Committed(AuthorityCommitResult),
    ZoneMissing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ZoneOwnerCommit {
    pub(crate) authority: AuthorityCommitResult,
    pub(crate) sync_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ZoneOwnerCommitResult {
    Committed(ZoneOwnerCommit),
    ZoneMissing,
}

/// 设备占用主体（`device_users` 表的值类型）
///
/// 本地 Zone 与远端会话共用同一张占用表，以便 Exclusive / 踢占 / 禁用等
/// 路径能统一地列出"谁在用"并分别派发降级。
///
/// - `Zone(zone_id)`：本地 Zone 激活设备时注册
/// - `RemoteSession { endpoint_id, session_id }`：远端主机对本机本地设备的远程 session
///   （远程 Sprint-1 Task 1 启用；本地 Sprint-1 仅定义占位）
#[allow(dead_code)] // RemoteSession 分支在远程 Sprint-1 启用
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum DeviceUser {
    Zone(ZoneId),
    RemoteSession {
        endpoint_id: EndpointId,
        session_id: String,
    },
}

/// `TryAcquireForUser` 失败时返回的冲突信息
///
/// `busy_users` 仅用于日志与 toast 展示，不参与路由决策。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceBusyOwner {
    Local,
    Remote(EndpointId),
}

#[derive(Clone, Debug)]
pub struct DeviceBusy {
    pub owner: DeviceBusyOwner,
    pub busy_users: Vec<DeviceUser>,
}

// ============================================================================
// Supervisor 消息
// ============================================================================

/// 监督者消息
///
/// MusicPlayerSupervisor 处理的消息类型，用于管理子 Actor 生命周期。
pub enum SupervisorMessage {
    /// 初始化系统
    Initialize,
    /// 关闭系统（等待所有子 Actor 停止后回复）
    Shutdown { reply: RpcReplyPort<()> },
    /// 获取 ZoneManager 引用
    GetZoneManager(RpcReplyPort<ractor::ActorRef<ZoneManagerMessage>>),
    /// 获取 SourceManager 引用
    GetSourceManager(RpcReplyPort<ractor::ActorRef<SourceManagerMessage>>),
    /// 获取 DeviceManager 引用
    GetDeviceManager(RpcReplyPort<ractor::ActorRef<DeviceManagerMessage>>),
    /// 子 Actor 失败通知
    ChildFailed { actor_id: ractor::ActorId, error: String },
    #[cfg(test)]
    SetTestShutdownBehavior {
        force_device_manager_graceful_timeout: bool,
        force_device_manager_kill_failure: bool,
        force_device_manager_proof_failure: bool,
        probe: tokio::sync::mpsc::UnboundedSender<&'static str>,
    },
}

// ============================================================================
// SourceManager 消息
// ============================================================================

/// 音源管理器消息
///
/// Owns the native source across all subscribing Zones and peers.
pub enum SourceManagerMessage {
    #[cfg(not(feature = "local-preview"))]
    SubscribeRemoteSource {
        source: super::audio_input::shared::RemoteSource,
        client: std::sync::Arc<crate::endpoint_server::CommittedPeerProductClient>,
        clock: Option<super::actors::AudioSourceClock>,
        reply: RpcReplyPort<anyhow::Result<ZoneInputSource>>,
    },
    OpenSavedNetwork {
        id: uuid::Uuid,
        url: String,
        reply: RpcReplyPort<anyhow::Result<std::sync::Arc<super::audio_input::live::LiveInput>>>,
    },
    #[cfg(not(feature = "local-preview"))]
    OpenSharedFile {
        id: uuid::Uuid,
        name: String,
        path: String,
        position_ms: u64,
        reply: RpcReplyPort<anyhow::Result<super::audio_input::shared::OpenedFile>>,
    },
    LocalCapture {
        action: super::audio_input::capture::CaptureAction,
        reply: RpcReplyPort<anyhow::Result<Option<std::sync::Arc<super::audio_input::live::LiveInput>>>>,
    },
    /// 获取音轨信息（不加载到播放器）
    GetTrackInfo {
        file_path: String,
        reply: RpcReplyPort<anyhow::Result<TrackInfo>>,
    },
    /// 获取音轨的音频格式信息
    GetAudioFormat {
        file_path: String,
        reply: RpcReplyPort<anyhow::Result<AudioFormatInfo>>,
    },
}

/// 音频格式信息
///
/// 描述音频文件的技术参数，用于设备配置和重采样决策。
#[derive(Debug, Clone)]
pub struct AudioFormatInfo {
    /// 采样率 (Hz)
    pub sample_rate: u32,
    /// 声道数
    pub channels: u8,
    /// 位深度
    pub bit_depth: BitDepth,
    /// 时长 (毫秒)
    pub duration_ms: u64,
}

// ============================================================================
// DeviceManager 消息
// ============================================================================

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct EndpointRecoveryGeneration(pub(crate) u64);

#[derive(Default)]
pub(crate) struct RemoteClockProbeTargets {
    pub(crate) generation: Option<EndpointRecoveryGeneration>,
    pub(crate) bindings: Vec<(DeviceId, ractor::ActorId)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct ControlEligibilityRevision(pub(crate) u64);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub(crate) struct ProxyIncarnation(pub(crate) u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RemotePermissionAuthorityStamp {
    pub(crate) identity_present: bool,
    pub(crate) relationship_epoch: u64,
    pub(crate) remote_permission_epoch: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemoteIdentityResetReason {
    FullUnbind,
    Rebind,
    IdentityRebuild,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EndpointRecoveryApply {
    Applied,
    /// A current snapshot cannot reopen a session invalidated by its device owner.
    SessionRevalidationRequired,
    StaleGeneration,
    StaleAuthority,
    StaleCursor,
    ZoneUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RuntimeAdmissionBlock {
    /// Network recovery gates new bindings without invalidating registered playback.
    ConnectionRecovery,
    SessionInvalid,
    RuntimeUnavailable,
    OwnerEpochRecovery {
        /// Network generation in which the owner recovery obligation began.
        begin_generation: EndpointRecoveryGeneration,
        observed_owner_epoch: Option<u64>,
        reported_owner_epoch: u64,
        cleanup_completed: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RuntimeAdmissionState {
    Ready,
    AwaitingSnapshot(RuntimeAdmissionBlock),
}

#[derive(Clone)]
pub(crate) struct DeviceRuntimeHandle {
    pub(crate) actor: ActorRef<LocalDeviceMessage>,
    pub(crate) proxy_incarnation: Option<ProxyIncarnation>,
}

#[derive(Clone, Debug)]
pub(crate) struct CommittedLocalDeviceSnapshot {
    #[cfg(test)]
    pub(crate) test_ios_logical_default: bool,
    pub(crate) output_route_policies: HashMap<DeviceId, OutputRoutePolicySnapshot>,
    pub(crate) devices: Vec<AudioDeviceInfo>,
    pub(crate) occupancies: HashMap<DeviceId, DeviceOccupancy>,
    /// Visibility retains this fact while the default runtime is unavailable.
    pub(crate) default_occupancy: DeviceOccupancy,
    pub(crate) default_projection: DefaultDeviceProjectionSnapshot,
}

#[derive(Clone)]
pub(crate) struct LocalDeviceRuntimeResolution {
    pub(crate) actor: Option<ActorRef<LocalDeviceMessage>>,
    pub(crate) occupancy: Option<DeviceOccupancy>,
    pub(crate) remote_users: Vec<DeviceUser>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceRuntimeCleanupReport {
    Complete {
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    },
    Retryable {
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
        attempt: u32,
        pending_claims: usize,
        sessions: usize,
        occupancy_users: usize,
        pipeline_sessions: usize,
        reason: String,
    },
}

pub(crate) type DeviceRuntimeCleanupRetryRequest = (DeviceId, CleanupGeneration);

#[derive(Clone)]
pub(crate) struct DeviceRuntimeCleanupRetrySender {
    sender: tokio::sync::mpsc::Sender<DeviceRuntimeCleanupRetryRequest>,
    in_flight: Arc<Mutex<HashSet<(DeviceId, u64)>>>,
}

#[derive(Clone)]
pub(crate) struct DeviceRuntimeCleanupRetryInFlight {
    in_flight: Arc<Mutex<HashSet<(DeviceId, u64)>>>,
}

impl DeviceRuntimeCleanupRetrySender {
    pub(crate) fn channel(
        capacity: usize,
    ) -> (
        Self,
        tokio::sync::mpsc::Receiver<DeviceRuntimeCleanupRetryRequest>,
        DeviceRuntimeCleanupRetryInFlight,
    ) {
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
        let in_flight = Arc::new(Mutex::new(HashSet::new()));
        (
            Self {
                sender,
                in_flight: in_flight.clone(),
            },
            receiver,
            DeviceRuntimeCleanupRetryInFlight { in_flight },
        )
    }

    pub(crate) fn try_enqueue(&self, request: DeviceRuntimeCleanupRetryRequest) -> bool {
        let key = (request.0.clone(), request.1.get());
        {
            let mut in_flight = self.in_flight.lock().expect("cleanup retry in-flight lock poisoned");
            if !in_flight.insert(key.clone()) {
                return false;
            }
        }
        if self.sender.try_send(request).is_err() {
            self.in_flight
                .lock()
                .expect("cleanup retry in-flight lock poisoned")
                .remove(&key);
            return false;
        }
        true
    }
}

impl DeviceRuntimeCleanupRetryInFlight {
    pub(crate) fn clear(&self, device_id: &str, cleanup_generation: CleanupGeneration) {
        self.in_flight
            .lock()
            .expect("cleanup retry in-flight lock poisoned")
            .remove(&(device_id.to_string(), cleanup_generation.get()));
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, device_id: &str, cleanup_generation: CleanupGeneration) -> bool {
        self.in_flight
            .lock()
            .expect("cleanup retry in-flight lock poisoned")
            .contains(&(device_id.to_string(), cleanup_generation.get()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LocalSnapshotUnavailable {
    Initializing,
    RuntimeUnavailable,
}

impl fmt::Display for LocalSnapshotUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initializing => f.write_str("local device snapshot is initializing"),
            Self::RuntimeUnavailable => f.write_str("local device runtime is unavailable"),
        }
    }
}

impl std::error::Error for LocalSnapshotUnavailable {}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RemoteRelationCommitError {
    #[error("remote device binding is waiting for current runtime admission")]
    RuntimeNotReady,
    #[error("remote relation operation is no longer current")]
    StaleOperation,
    #[error("remote relation changed before commit")]
    RelationChanged,
    #[error("remote relation persistence failed: {0}")]
    Persistence(#[source] anyhow::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExplicitRemoteRelationPreparation {
    Reused,
    Reserved(uuid::Uuid),
    Busy,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteRelationResumeAttempt {
    pub(crate) zone_id: ZoneId,
    pub(crate) relation: RemoteZoneDeviceRelation,
    pub(crate) device_instance_id: String,
    pub(crate) recovery_generation: EndpointRecoveryGeneration,
    pub(crate) control_revision: ControlEligibilityRevision,
    pub(crate) request_generation: u64,
    pub(crate) wake_revision: u64,
}

/// 设备管理器消息
///
/// DeviceManager 负责枚举和管理本地音频输出设备，并管理 LocalDevice Actor 的生命周期。
#[allow(private_interfaces)] // public Actor associated type; pooled-client fencing payloads remain crate-internal
pub enum DeviceManagerMessage {
    PrepareSharedDefaultOutput {
        reply: RpcReplyPort<Option<String>>,
    },
    SharedDefaultActivationFinished {
        expected_revision: u64,
        observation: Option<lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke>,
    },
    GetOutputRouteResumeTargets {
        zone_id: ZoneId,
        device_ids: Vec<DeviceId>,
        may_prepare_default: bool,
        reply: RpcReplyPort<Vec<OutputRouteResumeTarget>>,
    },
    /// Retire one verified failed proxy before the original relation resumes.
    RecoverFailedRemoteBinding {
        device_id: DeviceId,
        actor_id: ractor::ActorId,
    },
    /// Revalidate communication without retiring a retained proxy/session.
    RevalidateRemoteBinding {
        device_id: DeviceId,
        actor_id: ractor::ActorId,
    },
    /// An authenticated clock reply can wake the endpoint independently of its output proxies.
    WakeEndpointRecoveryAfterClockProbe {
        endpoint_id: EndpointId,
        generation: EndpointRecoveryGeneration,
    },

    /// 设置 EmitSender 引用（初始化时调用，用于通知前端设备变化）
    SetEmitSender {
        emit_sender: Arc<dyn EmitSenderTrait>,
    },
    /// 设置 DeviceAccessCoordinator 引用（用于 LocalDevice actor 重建后的旧 session 清理）
    SetDeviceAccessCoordinator {
        device_access_coordinator: Arc<crate::device_access::DeviceAccessCoordinator>,
    },
    SetDeviceRuntimeCleanupRetrySender {
        cleanup_retry_sender: DeviceRuntimeCleanupRetrySender,
    },
    CommitLocalShareIntentBaseline {
        reply: RpcReplyPort<()>,
    },
    FlushCommittedSnapshotReadyNotification {
        reply: RpcReplyPort<()>,
    },
    GetCommittedLocalDeviceSnapshot(RpcReplyPort<Result<CommittedLocalDeviceSnapshot, LocalSnapshotUnavailable>>),
    /// Read the current outbound session owner without calling its proxy mailbox.
    RemoteRendererClockReady {
        endpoint_id: EndpointId,
        ready_sessions: std::sync::Arc<[String]>,
    },
    HasCurrentRemoteDeviceSession {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<bool>,
    },
    /// 列出所有输出设备
    ListDevices(RpcReplyPort<Vec<AudioDeviceInfo>>),
    /// 刷新设备列表（响应热插拔事件）
    RefreshDevices,
    /// Retire the failed default actor through its existing route owner and
    /// return the current successor only after the old join is proven.
    ReplaceDefaultOutput {
        zone_id: ZoneId,
        expected_actor_id: ractor::ActorId,
        reply: RpcReplyPort<Option<ActorRef<LocalDeviceMessage>>>,
    },
    AudioOutputBecameNoisy,
    ReportLocalAudioSession {
        observation: lianyin_share::structs::invoke::ReportLocalAudioSessionInvoke,
        reply: RpcReplyPort<()>,
    },
    OutputRoutePolicyChanged {
        device_id: DeviceId,
        snapshot: OutputRoutePolicySnapshot,
    },
    ResumeOutputRoute {
        device_id: DeviceId,
        observed_version: u64,
        expected_actor_id: Option<ractor::ActorId>,
        expected_session_id: Option<String>,
        reply: RpcReplyPort<Option<OutputRoutePolicySnapshot>>,
    },
    /// 获取默认设备
    GetDefaultDevice(RpcReplyPort<Option<AudioDeviceInfo>>),
    /// 获取默认设备投影快照
    GetDefaultDeviceProjectionSnapshot(RpcReplyPort<DefaultDeviceProjectionSnapshot>),
    /// 获取本地物理设备的占用快照
    GetLocalDeviceOccupancies(RpcReplyPort<HashMap<DeviceId, DeviceOccupancy>>),
    /// Confirm exact remote-session absence across locally owned output runtimes.
    ConfirmSessionRuntimeAbsent {
        session_id: String,
        reply: RpcReplyPort<bool>,
    },
    ResolveLocalDeviceRuntime {
        device_id: DeviceId,
        reply: RpcReplyPort<LocalDeviceRuntimeResolution>,
    },
    /// 获取指定 Zone 在给定同步模式下的设备 eligibility 结果
    GetDeviceEligibility {
        zone_id: ZoneId,
        device_ids: Vec<DeviceId>,

        reply: RpcReplyPort<Vec<DeviceEligibilityResult>>,
    },
    AcquirePreciseOutputReservation {
        output_scope: RendererOutputScope,
        runtime_binding_identity: RuntimeBindingIdentity,
        execution: StreamExecutionTuple,
        reply: RpcReplyPort<Result<PreciseOutputReservation, ExclusionReason>>,
    },
    ReconcilePreciseOutputReservationAttempt {
        output_scope: RendererOutputScope,
        runtime_binding_identity: RuntimeBindingIdentity,
        execution: StreamExecutionTuple,
        reply: Option<RpcReplyPort<OutputSlotCleanupHandoffOutcome>>,
    },
    AcquirePendingPreciseOutputReservation {
        device: ractor::ActorRef<LocalDeviceMessage>,
        attempt: PendingPreciseAttachAttempt,
        reply: RpcReplyPort<Result<PendingPreciseReservationAcquire, ExclusionReason>>,
    },
    CompletePendingPreciseAttach {
        attempt: PendingPreciseAttachAttempt,
        reservation: PreciseOutputReservation,
        reply: RpcReplyPort<bool>,
    },
    ReleasePendingPreciseAttach {
        attempt: PendingPreciseAttachAttempt,
        reservation: PreciseOutputReservation,
        reply: RpcReplyPort<bool>,
    },
    InspectPendingPreciseAttach {
        session_id: SessionId,
        execution: StreamExecutionTuple,
        device_actor_id: String,
        device_actor_instance_id: u64,
        reply: RpcReplyPort<Option<(PendingPreciseAttachAttempt, PreciseOutputReservation)>>,
    },

    ValidatePreciseOutputReservation {
        reservation: PreciseOutputReservation,
        reply: RpcReplyPort<Result<(), ExclusionReason>>,
    },
    ReleasePreciseOutputReservation {
        reservation: PreciseOutputReservation,
        reply: Option<RpcReplyPort<bool>>,
    },
    HandoffOutputSlotCleanup {
        handoff: OutputSlotCleanupHandoff,
        reply: Option<RpcReplyPort<OutputSlotCleanupHandoffOutcome>>,
    },
    /// 获取指定设备信息
    GetDevice {
        device_id: DeviceId,
        reply: RpcReplyPort<Option<AudioDeviceInfo>>,
    },
    /// 更新本地物理设备的占用状态
    SetDeviceOccupancy {
        device_id: DeviceId,
        occupancy: DeviceOccupancy,
    },
    CompareAndSetDeviceOccupancy {
        device_id: DeviceId,
        expected: Vec<DeviceOccupancy>,
        occupancy: DeviceOccupancy,
        reply: RpcReplyPort<OccupancyCompareResult>,
    },
    /// 获取或创建 LocalDevice Actor（懒加载）
    GetLocalDevice {
        device_id: DeviceId,
        reply: RpcReplyPort<Option<ractor::ActorRef<LocalDeviceMessage>>>,
    },
    /// Reuse the exact persisted output relation while committing its client membership.
    CommitExistingRemoteZoneMembership {
        zone_id: ZoneId,
        relation: RemoteZoneDeviceRelation,
        join_request_id: Option<uuid::Uuid>,
        recovery_attempt: Option<RemoteRelationResumeAttempt>,
        reply: RpcReplyPort<anyhow::Result<Option<RemoteZoneDeviceRelation>>>,
    },
    RegisterCommittedRemoteDeviceSession {
        zone_id: ZoneId,
        expected_relation: Option<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        device_instance_id: String,
        prepared_default: Option<lianyin_share::structs::request::PreparedDefaultOutput>,
        session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        mutation_token: uuid::Uuid,
        join_request_id: Option<uuid::Uuid>,
        reply: RpcReplyPort<Result<bool, RemoteRelationCommitError>>,
    },
    RemoveZoneClient {
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: uuid::Uuid,
        reply: RpcReplyPort<anyhow::Result<Vec<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>>>,
    },
    ReserveRemoteRelationMutation {
        device_id: DeviceId,
        reply: RpcReplyPort<Option<uuid::Uuid>>,
    },
    CancelRemoteRelationMutation {
        device_id: DeviceId,
        mutation_token: uuid::Uuid,
    },
    EnsureCommittedRemoteRelation {
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        reply: RpcReplyPort<bool>,
    },
    PrepareRemoteDefaultForPlay {
        zone_id: ZoneId,
        device_id: DeviceId,
        cancellation: tokio_util::sync::CancellationToken,
        reply: RpcReplyPort<bool>,
    },
    /// Explicit Play follows the session chosen by the existing relation owner.
    ResumeRemoteRelationOutputRoute {
        zone_id: ZoneId,
        device_id: DeviceId,
        operation_id: uuid::Uuid,
        observed_version: u64,
        reply: RpcReplyPort<bool>,
    },
    RemoteRelationOutputRouteResumed {
        device_id: DeviceId,
        operation_id: uuid::Uuid,
        actor_id: ractor::ActorId,
        incarnation: ProxyIncarnation,
        released: bool,
    },
    EnsureRemoteRelationReady {
        zone_id: ZoneId,
        device_id: DeviceId,
        readiness: RemoteRelationReadiness,
        wait_for_recovery: bool,
        reply: RpcReplyPort<bool>,
    },
    PrepareExistingExplicitRemoteRelation {
        zone_id: ZoneId,
        relation: lianyin_share::structs::player_state::RemoteZoneDeviceRelation,
        reply: RpcReplyPort<ExplicitRemoteRelationPreparation>,
    },
    /// 设备变更通知（内部使用，响应系统设备变更事件）
    DeviceChanged {
        added: Vec<DeviceId>,
        removed: Vec<DeviceId>,
    },
    /// 注册设备使用（Zone 激活设备时调用）
    RegisterDeviceUsage {
        device_id: DeviceId,
        user: DeviceUser,
    },
    /// 注销设备使用（Zone 移除设备时调用）
    UnregisterDeviceUsage {
        device_id: DeviceId,
        user: DeviceUser,
    },
    /// 检查设备是否可用（只读查询，保留用于诊断；正式 acquire 请用 `TryAcquireForUser`）
    CheckDeviceAvailable {
        device_id: DeviceId,
        requesting_zone_id: ZoneId,
        reply: RpcReplyPort<bool>,
    },
    /// 原子 acquire：成功时把 `user` 写入 `device_users`，失败返回当前占用集
    ///
    /// - Shared 模式（本地 mode=Shared 且非 remote:）：直接 insert + Ok
    /// - Exclusive 模式（含全部 remote: 设备）：空集或幂等命中 → Ok；否则 Err(DeviceBusy)
    TryAcquireForUser {
        device_id: DeviceId,
        user: DeviceUser,
        reply: RpcReplyPort<Result<(), DeviceBusy>>,
    },
    /// 禁用设备（Sprint-2 启用；本 Sprint 仅定义 + 空实现占位）
    #[allow(dead_code)]
    DeviceDisabled {
        device_id: DeviceId,
    },
    /// 标记设备进入运行时错误态（由 LocalDevice `RuntimeError` 转发）
    ///
    /// 不走 cpal diff（驱动错 ≠ 拔出）：直接构造单条
    /// `DevicesUpdated(removed=[(id, LocalRuntimeError(error))], added=[])`
    /// 并 cast 到 ZoneManager；同时清空 `device_users[id]`。
    MarkDeviceError {
        device_id: DeviceId,
        error: String,
    },
    /// 远端 proxy 错误通知（由 RemoteDeviceProxy 上报）
    ///
    /// 与 `MarkDeviceError`（本地设备运行时错误）不同，此消息处理远端
    /// session 失效和持续传输失败，触发对应的设备移除/重建流程。
    NotifyRemoteProxyError {
        device_id: DeviceId,
        recovery_generation: EndpointRecoveryGeneration,
        proxy_incarnation: ProxyIncarnation,
        control_revision: ControlEligibilityRevision,
        kind: RemoteDeviceProxyErrorKind,
    },
    /// Local proxy stopped producing: feeder joined and local reservation released.
    /// Remote release can still be pending; this is not an audible remote ACK.
    RemoteProxyDetached {
        actor_id: ractor::ActorId,
    },
    /// 代理停止时释放远端 session 失败，移交最小权限 capability 供 DeviceManager 有界重试。
    NotifyRemoteProxyReleaseFailed {
        actor_id: ractor::ActorId,
        device_id: DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        output_reservation: Option<PreciseOutputReservation>,
        status: Option<u16>,
        category: RemoteReleaseFailureCategory,
        retryable: bool,
        message: String,
    },
    /// 一次异步 session release 重试完成；只允许命中原 incarnation 与 session。
    CompleteRemoteSessionReleaseRetry {
        device_id: DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: String,
        result: Result<(), crate::endpoint_client::DeviceSessionReleaseError>,
    },
    /// 远端 proxy 停止时已成功 release session，可清理此前遗留的 release failure。
    NotifyRemoteProxyReleaseSucceeded {
        actor_id: ractor::ActorId,
        device_id: DeviceId,
        proxy_incarnation: ProxyIncarnation,
        session_id: String,
    },
    /// Zone 主动移除远端设备时停止对应代理，使 `RemoteDeviceProxy::post_stop`
    /// 释放远端 device session。保留远端设备缓存，设备仍可再次加入 Zone。
    StopRemoteDeviceProxy {
        device_id: DeviceId,
        reason: String,
    },
    CommitRemoteRelationRemoval {
        zone_id: ZoneId,
        device_id: DeviceId,
        expected_relation: Option<lianyin_share::structs::player_state::RemoteZoneDeviceRelation>,
        reply: RpcReplyPort<Result<(), RemoteRelationCommitError>>,
    },
    /// 启动设备监控轮询（定期检测设备变化）
    StartMonitoring,
    /// 内部消息：轮询触发的设备检查
    PollDevices,
    /// 设置 ZoneManager 引用（初始化时调用，用于设备变更时通知 Zone）
    SetZoneManager {
        zone_manager: ractor::ActorRef<ZoneManagerMessage>,
    },
    /// Retry the derived delivery queue for committed route-owner failures.
    /// The route owner remains the sole fatal/currentness authority.
    RetryOutputRouteFailureDeliveries,
    /// ZoneManager-validated end-to-end acknowledgement from the current
    /// Zone lifetime/incarnation.
    OutputRouteDeliveryAcknowledged(ZoneOutputRouteDeliveryEnvelope),
    /// Current Zone prepared a Ready delivery without releasing its fence.
    OutputRouteReadyPrepared(ZoneOutputRouteDeliveryEnvelope),
    /// Permanent delete/create-rollback terminal for one exact Zone lifetime.
    OutputRouteDeliveriesTerminated(ZoneOutputRouteDeliveryTermination),
    /// ZoneManager observed that the exact retired lifetime is quiescent.
    OutputRouteLifetimeRetirementCompleted(ZoneOutputRouteDeliveryTermination),

    // ==================== 远程设备管理 ====================
    AdvanceEndpointRecovery {
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        reply: RpcReplyPort<bool>,
    },
    ApplyEndpointRecovery {
        endpoint_id: EndpointId,
        client_name: String,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        snapshot: GetOutputDevicesResponse,
        reply: RpcReplyPort<EndpointRecoveryApply>,
    },
    BeginRemoteOwnerEpochRecovery {
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        reported_owner_epoch: u64,
        reply: RpcReplyPort<bool>,
    },
    CompleteRemoteOwnerEpochRecovery {
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        observed_owner_epoch: Option<u64>,
        reported_owner_epoch: u64,
        cleanup_completed: bool,
    },
    RejectEndpointRecoveryPermission {
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        authority_stamp: RemotePermissionAuthorityStamp,
        reply: RpcReplyPort<bool>,
    },
    ProjectRemoteHardwarePermission {
        endpoint_id: EndpointId,
        enumerate_allowed: bool,
        control_allowed: bool,
        revision: ControlEligibilityRevision,
        authority_stamp: RemotePermissionAuthorityStamp,
        reply: RpcReplyPort<()>,
    },
    MarkRemoteRuntimeUnavailable {
        endpoint_id: EndpointId,
        recovery_generation: EndpointRecoveryGeneration,
        reply: RpcReplyPort<bool>,
    },
    GetDeviceRuntime {
        device_id: DeviceId,
        reply: RpcReplyPort<Option<DeviceRuntimeHandle>>,
    },
    /// Capture the authorized endpoint generation and any existing proxies before the probe.
    GetRemoteClockProbeTargets {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<RemoteClockProbeTargets>,
    },
    ResetRemoteSnapshotCursor {
        endpoint_id: EndpointId,
        authority_stamp: RemotePermissionAuthorityStamp,
        reason: RemoteIdentityResetReason,
        reply: RpcReplyPort<bool>,
    },
    /// 设置 EndpointServer 引用（用于获取远端 EndpointClient 创建 RemoteDeviceProxy）
    SetEndpointServer {
        endpoint_server: Arc<EndpointServer>,
        relay_store: crate::handler::relay::RemoteStreamRelayStore,
    },
    CompleteRemoteRelationResume {
        zone_id: ZoneId,
        relation: RemoteZoneDeviceRelation,
        device_instance_id: String,
        recovery_generation: EndpointRecoveryGeneration,
        control_revision: ControlEligibilityRevision,
        request_generation: u64,
        wake_revision: u64,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        outcome: RemoteRelationResumeOutcome,
    },
    CompleteTerminalRemoteRelationCleanup {
        zone_id: ZoneId,
        relation: RemoteZoneDeviceRelation,
        device_instance_id: String,
        recovery_generation: EndpointRecoveryGeneration,
        control_revision: ControlEligibilityRevision,
        request_generation: u64,
        wake_revision: u64,
        stage: TerminalRemoteRelationCleanupStage,
    },
    CompleteRemoteRelationAttach {
        device_id: DeviceId,
        attach_token: uuid::Uuid,
        succeeded: bool,
    },
    RemoveRemoteDevicesWithRuntimeCleanupFence {
        endpoint_id: EndpointId,
        observed_cursor: Option<RuntimeCleanupRemoteDeviceCursor>,
        reason: DeviceLostReason,
    },
    GetRemoteDeviceSnapshotCursor {
        endpoint_id: EndpointId,
        reply: RpcReplyPort<Option<RuntimeCleanupRemoteDeviceCursor>>,
    },
    GetRemoteRelationDeletePending {
        owner_endpoint_id: EndpointId,
        stable_device_id: DeviceId,
        reply: RpcReplyPort<bool>,
    },
    /// 列出所有设备（本地+远程）用于前端展示
    ListAllDevices(RpcReplyPort<Vec<lianyin_share::structs::player_state::AudioDeviceInfoSerializable>>),
}

// ============================================================================
// LocalDevice 消息
// ============================================================================

/// 音频源类型
///
/// 区分本地文件和远端流式源，LocalDevice 据此选择不同的加载策略。
#[derive(Clone, PartialEq, Eq)]
pub enum RemoteAudioTarget {
    Library { music_id: MusicId },
    Relay { relay_id: String, relay_token: String },
}

impl std::fmt::Debug for RemoteAudioTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Library { music_id } => f.debug_struct("Library").field("music_id", music_id).finish(),
            Self::Relay { relay_id, .. } => f.debug_struct("Relay").field("relay_id", relay_id).finish(),
        }
    }
}

pub use crate::resource_reader::LocalResourceReadIdentity;

#[derive(Clone)]
pub enum LoadSource {
    QueueAudio {
        music_id: MusicId,
        source: lianyin_share::structs::audio_input::QueueAudioSource,
        endpoint: Option<Arc<crate::endpoint_server::EndpointServer>>,
    },
    External {
        target: crate::external_source::http::ExternalReadTarget,
        acquisition: Option<Arc<super::file_range::PlaybackFileDownload>>,
    },
    /// 本地文件路径（LocalDevice 直接 File::open）
    LocalFile {
        path: String,
        /// 音乐 ID（RemoteDeviceProxy v2 需要）
        music_id: Option<MusicId>,
        /// A cache entry may move to the library while the same playback is
        /// still granting reads, including to outputs that join later.
        acquisition: Option<Arc<super::file_range::PlaybackFileDownload>>,
        /// None is reserved for an explicit path without a catalog observation.
        resource: Option<LocalResourceReadIdentity>,
    },
    /// 远端流式源（通过 HttpRangeReader + Range 请求按需读取）
    RemoteStream {
        /// 当前 app run 已完成双向商业证明的 client capability（用于 Range 请求）
        client: Arc<crate::endpoint_server::CommittedPeerProductClient>,
        /// 当前本地记录 ID（仅 controller / 本机本地化链路使用）
        current_music_id: Option<MusicId>,
        /// 真实音源端节点 ID
        source_endpoint: String,
        /// 远端音频目标（库曲目或 relay）
        target: RemoteAudioTarget,
        /// Optional exact facts chosen by the resource owner.
        resource: lianyin_share::structs::resource::ResourceReadConstraint,
        /// Present after first read confirmation; consumers reuse it without a second HEAD.
        file_size: Option<u64>,
        /// 远端 detail.format hint（只用于本地 probe 结果差异诊断，不是 finalize 真源）
        format_hint: Option<String>,
        /// Optional facts from the selected owner's existing range probe.
        derivation: lianyin_share::structs::resource::FileDerivation,
        /// Shared by the host renderer and its raw-file relay grants.
        acquisition: Option<Arc<super::file_range::PlaybackFileDownload>>,
    },
}

impl LoadSource {
    pub(super) fn catalog_id(&self) -> Option<&MusicId> {
        match self {
            Self::QueueAudio { music_id, .. } => Some(music_id),
            Self::External { target, .. } => Some(&target.music_id),
            Self::LocalFile { music_id, .. } => music_id.as_ref(),
            Self::RemoteStream { current_music_id, .. } => current_music_id.as_ref(),
        }
    }

    pub(super) fn host_file(&self) -> Option<lianyin_share::structs::player_state::HostPlaybackFile> {
        use lianyin_share::structs::{
            player_state::{HostFileLocation as Location, HostPlaybackFile as File},
            resource::ResourceRetention,
        };
        Some(match self {
            Self::LocalFile {
                resource: Some(selected),
                ..
            } => File::Local {
                instance: selected.instance_id,
                location: if selected.origin.retention == Some(ResourceRetention::Cache) {
                    Location::Cache
                } else if selected.origin.network_mount {
                    Location::NetworkMount
                } else {
                    Location::Folder
                },
            },
            Self::External { target, .. } => File::External(target.music_id.clone()),
            Self::RemoteStream {
                current_music_id: Some(id),
                ..
            } => File::Peer(id.clone()),
            _ => return None,
        })
    }

    /// A receiver can open these bytes through the existing catalog or relay grant.
    pub(crate) fn can_offer_file_to_peer(&self) -> bool {
        match self {
            Self::QueueAudio { .. } => false,
            Self::LocalFile { music_id, resource, .. } => {
                music_id.is_some()
                    && resource
                        .as_ref()
                        .is_some_and(|r| r.transfer_constraint().version.is_some() || r.content_key.is_some())
            }
            Self::External { target, .. } => target.resource.version.is_some() || target.resource.content_key.is_some(),
            Self::RemoteStream {
                target: RemoteAudioTarget::Relay { .. },
                ..
            } => false,
            Self::RemoteStream {
                resource, file_size, ..
            } => resource.version.is_some() || resource.content_key.is_some() || file_size.is_none(),
        }
    }
}

impl std::fmt::Debug for LoadSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueueAudio { music_id, .. } => f.debug_tuple("QueueAudio").field(music_id).finish(),
            Self::External { target, .. } => f.debug_struct("External").field("target", target).finish(),
            Self::LocalFile { path, .. } => f.debug_struct("LocalFile").field("path", path).finish(),
            Self::RemoteStream {
                source_endpoint,
                target,
                ..
            } => f
                .debug_struct("RemoteStream")
                .field("source_endpoint", source_endpoint)
                .field("target", target)
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {

    use super::{
        CleanupGeneration, DeviceRuntimeCleanupRetrySender, ExecutionBindingIdentity, RemoteAudioTarget,
        RuntimeBindingIdentity, SessionLifecycleReason,
    };

    #[test]
    fn remote_audio_target_debug_does_not_print_relay_token() {
        let target = RemoteAudioTarget::Relay {
            relay_id: "relay-1".to_string(),
            relay_token: "super-secret-token".to_string(),
        };

        let debug = format!("{target:?}");
        assert!(debug.contains("relay-1"));
        assert!(!debug.contains("super-secret-token"));
    }

    #[cfg(feature = "sync-gate0-probe")]
    fn attached_pcm_runtime() -> super::AttachedPcmStreamRuntime {
        use super::{AttachedPcmStreamRuntime, StreamExecutionTuple};
        use lianyin_share::structs::{sync_types::SyncSampleFormat, transport_profile::TransportProfileMetadata};
        AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(uuid::Uuid::nil(), 1, 1),
            TransportProfileMetadata::pcm_f32le(48_000, 2),
            100,
            SyncSampleFormat::new(48_000, 32, 2),
            None,
        )
    }

    #[cfg(feature = "sync-gate0-probe")]
    #[test]
    fn pcm_ingress_lease_rejects_second_holder_for_same_runtime() {
        let runtime = attached_pcm_runtime();
        let _first = runtime
            .try_acquire_pcm_ingress()
            .expect("active runtime should grant its first ingress lease");

        assert!(
            runtime.try_acquire_pcm_ingress().is_none(),
            "one runtime must not accept two concurrent PCM ingress bodies"
        );
    }

    #[cfg(feature = "sync-gate0-probe")]
    #[test]
    fn pcm_ingress_lease_drop_allows_same_runtime_to_reenter() {
        let runtime = attached_pcm_runtime();
        let first = runtime
            .try_acquire_pcm_ingress()
            .expect("active runtime should grant its first ingress lease");
        drop(first);

        assert!(runtime.try_acquire_pcm_ingress().is_some());
    }

    #[cfg(feature = "sync-gate0-probe")]
    #[test]
    fn pcm_ingress_lease_rejects_inactive_runtime() {
        let runtime = attached_pcm_runtime();
        runtime.deactivate();

        assert!(runtime.try_acquire_pcm_ingress().is_none());
    }

    #[cfg(feature = "sync-gate0-probe")]
    #[test]
    fn pcm_ingress_leases_are_scoped_per_runtime() {
        let first_runtime = attached_pcm_runtime();
        let second_runtime = attached_pcm_runtime();
        let _first = first_runtime
            .try_acquire_pcm_ingress()
            .expect("first runtime should grant its ingress lease");

        assert!(second_runtime.try_acquire_pcm_ingress().is_some());
    }

    #[test]
    fn execution_binding_identity_round_trips_to_runtime_binding_identity() {
        let legacy = RuntimeBindingIdentity {
            device_id: "device-a".to_string(),
            device_instance_id: Some("instance-a".to_string()),
            projection_instance_id: Some("projection-a".to_string()),
            occupancy_device_id: Some("occ-a".to_string()),
            holder_zone_id: Some("zone-a".to_string()),
        };

        let execution = ExecutionBindingIdentity::from_runtime_binding_identity(&legacy);

        assert_eq!(execution.to_runtime_binding_identity(), legacy);
    }

    #[test]
    fn cleanup_retry_full_queue_rolls_back_in_flight_key() {
        let (sender, _receiver, in_flight) = DeviceRuntimeCleanupRetrySender::channel(1);
        let generation = CleanupGeneration::initial();
        assert!(sender.try_enqueue(("queued".to_string(), generation)));
        assert!(!sender.try_enqueue(("full".to_string(), generation)));
        assert!(!in_flight.contains("full", generation));
    }

    #[test]
    fn cleanup_retry_generation_change_queues_independently() {
        let (sender, _receiver, in_flight) = DeviceRuntimeCleanupRetrySender::channel(2);
        let first = CleanupGeneration::initial();
        let second = first.checked_next().expect("next cleanup generation");
        assert!(sender.try_enqueue(("device".to_string(), first)));
        assert!(sender.try_enqueue(("device".to_string(), second)));
        assert!(in_flight.contains("device", first));
        assert!(in_flight.contains("device", second));
    }

    #[test]
    fn cleanup_retry_closed_receiver_rolls_back_in_flight_key() {
        let (sender, receiver, in_flight) = DeviceRuntimeCleanupRetrySender::channel(1);
        drop(receiver);
        let generation = CleanupGeneration::initial();
        assert!(!sender.try_enqueue(("closed".to_string(), generation)));
        assert!(!in_flight.contains("closed", generation));
    }

    #[test]
    fn session_lifecycle_reason_variants_count() {
        let reasons = [
            SessionLifecycleReason::UserRelease,
            SessionLifecycleReason::Disconnected,
            SessionLifecycleReason::DeviceRemoved,
            SessionLifecycleReason::DeviceInstanceChanged,
            SessionLifecycleReason::PermissionRevoked,
            SessionLifecycleReason::IdleTimeout,
            SessionLifecycleReason::SameEndpointReplaced,
            SessionLifecycleReason::RuntimeError,
            SessionLifecycleReason::Shutdown,
        ];
        assert_eq!(reasons.len(), 9);
    }
}

/// 本地设备消息
///
/// LocalDevice 是实际执行音频输出的 Actor，使用 rodio 进行解码和播放。
/// 每个 LocalDevice 实例对应一个物理音频输出设备。
pub(crate) enum LocalDeviceMessage {
    #[cfg(test)]
    InspectTestOutputs {
        reply: RpcReplyPort<Vec<(SessionId, Option<Arc<AttachedPcmStreamRuntime>>, bool)>>,
    },
    ResumeOutputRoute {
        observed_version: u64,
        reply: RpcReplyPort<
            Result<
                lianyin_share::structs::request::ResumeOutputRouteResponse,
                crate::endpoint_client::DeviceControlError,
            >,
        >,
    },

    #[cfg(test)]
    ObserveTestCallbacks {
        outputs: tokio::sync::mpsc::UnboundedSender<(
            sendspin::audio::synced_player::test_support::HeadlessPlayerHarness,
            std::time::Instant,
        )>,
        format: Option<(u32, lianyin_share::structs::audio_format::ChannelLayout)>,
        /// Initial callback frame count and device presentation offset in microseconds.
        warmup: Option<(usize, u64)>,
        reply: RpcReplyPort<()>,
    },

    SetVolume {
        session_id: SessionId,
        volume: f32,
        execution: Option<StreamExecutionTuple>,
    },

    /// 获取当前 LocalDevice actor 实例标识。
    GetActorInstanceId(RpcReplyPort<u64>),

    BeginFileOutputPreparation {
        binding: RendererOutputScope,
        execution: StreamExecutionTuple,
        reuse_output_from: Option<uuid::Uuid>,
        reply: RpcReplyPort<
            Result<Option<crate::music_player::actors::local_device::FileOutputPreparation>, PreciseAttachError>,
        >,
    },
    /// 绑定当前精确同步流。
    AttachZoneStream {
        session_id: SessionId,
        output_scope: RendererOutputScope,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        runtime_binding_identity: RuntimeBindingIdentity,
        reservation_manager: ractor::ActorRef<DeviceManagerMessage>,
        output_reservation: PreciseOutputReservation,
        transport_role: PreciseTransportRole,
        reuse_output_from: Option<uuid::Uuid>,
        transport_metadata: TransportProfileMetadata,
        device_delay: PreciseDeviceDelayUs,
        /// 目标队列深度（毫秒），从 attach 请求携带的折叠值。
        target_queue_depth_ms: i64,
        /// Phase B: Zone 级 broadcast sender（per-device consumer 通过 subscribe 获取 chunk）
        reply: RpcReplyPort<Result<PreciseAttachReceipt, PreciseAttachError>>,
    },
    /// Outbound attach progress for the proxy that owns this reservation.
    RemoteRendererClockReady {
        ready_sessions: std::sync::Arc<[String]>,
    },
    RetireUnscheduledZoneStream {
        session_id: SessionId,
        execution: StreamExecutionTuple,
        zone_id: ZoneId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    RemoteZoneStreamAttachProgress {
        reservation: PreciseOutputReservation,
        update: RemoteZoneStreamAttachUpdate,
    },
    /// Validate and retain the initial relative PCM or Opus on this attachment.
    PrepareOutputAudio {
        session_id: SessionId,
        execution: StreamExecutionTuple,
        chunks: Vec<SyncPcmChunk>,
        eof: bool,
        cancelled: tokio_util::sync::CancellationToken,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 计划起播当前同步流。
    ScheduleStart {
        session_id: SessionId,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        mapping: PreciseExecutionMapping,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// Release the scheduled output after its initial scoped liveness grant.
    ReleasePreparedOutput {
        session_id: SessionId,
        scope: ExecutionLivenessScope,
        mapping: PreciseExecutionMapping,
        gain: f32,
        output_budget: OutputPlaybackBudget,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 清除当前同步流绑定。
    ClearZoneStream {
        session_id: SessionId,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        member_only: bool,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    RenewExecutionLiveness {
        session_id: SessionId,
        scope: ExecutionLivenessScope,
        output_budget: Option<lianyin_share::structs::request::OutputPlaybackBudget>,
        reply: RpcReplyPort<lianyin_share::structs::request::RenewZoneExecutionLivenessResponse>,
    },
    TeardownZoneExecution {
        session_id: SessionId,
        scope: ExecutionLivenessScope,
        member_only: bool,
        reply: RpcReplyPort<lianyin_share::structs::request::TeardownZoneExecutionResponse>,
    },
    RetireSeekOutput {
        session_id: SessionId,
        scope: ExecutionLivenessScope,
        reply: RpcReplyPort<lianyin_share::structs::request::TeardownZoneExecutionResponse>,
    },
    RemoteSeekRetirementResolved {
        scope: ExecutionLivenessScope,
        result: lianyin_share::structs::request::TeardownZoneExecutionResponse,
        reply: RpcReplyPort<lianyin_share::structs::request::TeardownZoneExecutionResponse>,
    },
    RetainedSeekOutputExpired {
        session_id: SessionId,
        execution: StreamExecutionTuple,
    },
    ExecutionLivenessExpired {
        session_id: SessionId,
        scope: ExecutionLivenessScope,
    },
    /// Retire one session pipeline on the local output.
    EvictPipeline {
        session_id: SessionId,
        reason: SessionLifecycleReason,
        reply: Option<RpcReplyPort<Result<(), OutputExecutionTeardownError>>>,
    },
    ListRemotePipelineSessions {
        reply: RpcReplyPort<Vec<SessionId>>,
    },
    /// 设置 Zone 引用，用于资源错误及执行结果交接。
    SetZoneRef {
        session_id: SessionId,
        zone_ref: ractor::ActorRef<ZoneMessage>,
    },

    /// 运行时错误（rodio 回调 / cpal stream 错误时 LocalDevice 自身 cast）
    ///
    /// handle 中转发 `DeviceManagerMessage::MarkDeviceError`，由 DeviceManager
    /// 构造 `DevicesUpdated(removed=[(id, LocalRuntimeError(msg))], added=[])`
    /// 并 cast 到 ZoneManager。`RemoteDeviceProxy` 亦复用本消息类型，
    /// 在其 handler 中按 no-op 处理（INF-5 前置）。
    RuntimeError {
        session_id: Option<SessionId>,
        msg: String,
    },
    /// 重置 generation tombstone（新 session 建立时由 RequestHandler 发送）
    ///
    /// 当远端 Desktop 通过 `device_request` 新建 session 时，该新的控制者
    /// 不应被上一个 session 遗留的 `cleared_generation` 阻拦。
    ResetGenerationTombstone,
}

#[derive(Clone, Debug)]
pub struct FileSupplyInput {
    pub source: LoadSource,
    pub track_id: uuid::Uuid,
    pub position_ms: u64,
}

impl FileSupplyInput {
    pub(crate) fn same_reader(&self, other: &Self) -> bool {
        self.track_id == other.track_id
            && self.position_ms == other.position_ms
            && match (&self.source, &other.source) {
                (
                    LoadSource::LocalFile {
                        path: a, resource: av, ..
                    },
                    LoadSource::LocalFile {
                        path: b, resource: bv, ..
                    },
                ) => a == b && av == bv,
                (LoadSource::External { target: a, .. }, LoadSource::External { target: b, .. }) => {
                    a.instance_id == b.instance_id && a.resource == b.resource
                }
                (
                    LoadSource::RemoteStream {
                        source_endpoint: a,
                        target: at,
                        resource: av,
                        ..
                    },
                    LoadSource::RemoteStream {
                        source_endpoint: b,
                        target: bt,
                        resource: bv,
                        ..
                    },
                ) => a == b && at == bt && av == bv,
                _ => false,
            }
    }
}

#[derive(Clone, Debug)]
pub enum FileSupplyClock {
    Zone,
    Peer(Option<EndpointClockSessionCapability>),
}

pub enum RemoteZoneStreamAttachUpdate {
    Accepted,
    Complete(Result<PreciseAttachReceipt, PreciseAttachError>),
}

pub enum PreciseTransportRole {
    File {
        input: FileSupplyInput,
        clock: FileSupplyClock,
        overlays: Option<crate::music_player::sync::file_overlay::FileOverlayBus>,
        prepared: Option<Box<crate::music_player::actors::local_device::OutputFile>>,
        admission_cancel: Option<tokio_util::sync::CancellationToken>,
        defer_start: bool,
    },
    ZoneBroadcastConsumer {
        broadcast_sender: tokio::sync::broadcast::Sender<SyncPcmChunk>,
        defer_start: bool,
    },
    RemoteStreamReceiver {
        endpoint_clock_capability: Option<EndpointClockSessionCapability>,
        defer_start: bool,
    },
}

// ============================================================================
// ZoneManager 消息
// ============================================================================

/// 区域管理器消息
///
/// ZoneManager 管理所有播放区域的生命周期，负责创建、删除 Zone，
/// 以及持久化 Zone 配置到数据库。
pub(crate) enum ZoneManagerMessage {
    /// Committed display changes; preserve every Zone's current execution.
    MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg),
    /// Current verified proxy bindings; no topology or playback intent change.
    RemoteBindingsRecovered {
        bindings: Vec<(DeviceId, ractor::ActorId)>,
    },

    /// Original proxy's local execution ended; remote cleanup remains independent.
    RemoteProxyDetached {
        actor_id: ractor::ActorId,
    },

    /// Original proxy feeder joined and its remote session release succeeded.
    /// This fact retires only resources held by this Actor, never a replacement.
    RemoteSessionReleased {
        actor_id: ractor::ActorId,
    },
    /// 设置 DeviceManager 引用（初始化时调用）
    SetDeviceManager {
        device_manager: ractor::ActorRef<DeviceManagerMessage>,
    },
    /// 设置 EmitSender 引用（初始化时调用，用于 Zone 自动切歌时发送通知）
    SetEmitSender {
        emit_sender: Arc<dyn EmitSenderTrait>,
    },
    /// 设置 EndpointServer 引用（用于 Zone 远程流式播放）
    SetEndpointServer {
        endpoint_server: Arc<EndpointServer>,
    },
    /// 设置 EndpointClockRegistry 引用（初始化时调用）
    SetEndpointClockRegistry {
        endpoint_clock_registry: ractor::ActorRef<EndpointClockRegistryMessage>,
    },
    /// 创建区域
    ///
    /// 创建新的播放区域，可指定 ID（用于持久化恢复）或自动生成。
    CreateZone {
        id: Option<ZoneId>,
        name: String,
        device_ids: Vec<DeviceId>,
        reply: RpcReplyPort<anyhow::Result<ZoneId>>,
    },
    /// 删除区域
    DeleteZone {
        zone_id: ZoneId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    #[cfg(test)]
    SetTestTopologyFinalizeDelay {
        delay: std::time::Duration,
    },
    #[cfg(test)]
    SetTestForceAuthorityPersistFailure {
        enabled: bool,
    },
    #[cfg(test)]
    SetTestForceStartupFinalizeFailure {
        enabled: bool,
    },
    #[cfg(test)]
    SetTestForceStartupFailureAfterZoneRegistration {
        enabled: bool,
    },
    #[cfg(test)]
    SetTestStartupZoneProbe {
        sender: tokio::sync::mpsc::UnboundedSender<ractor::ActorRef<ZoneMessage>>,
    },
    /// 重命名区域
    RenameZone {
        zone_id: ZoneId,
        name: String,
    },
    SetZoneViewInterests {
        interests: ZoneViewInterests,
        reply: RpcReplyPort<()>,
    },
    RefreshSelectedSharedBaseline {
        target: ZoneTarget,
        expected_control_authority_revision: u64,
        reply: RpcReplyPort<Result<PlaybackBaselineProof, ZoneAccessError>>,
    },
    CompleteSelectedSharedBaseline {
        context: SharedPlaybackBaselineReadContext,
        result: Result<Box<ZoneSharedSnapshot>, ZoneAccessError>,
        reply: RpcReplyPort<Result<PlaybackBaselineProof, ZoneAccessError>>,
    },
    RefreshSelectedSharedObservation {
        reply: RpcReplyPort<()>,
    },
    RetainInputCover {
        target: ZoneTarget,
        hash: String,
        reply: RpcReplyPort<Option<std::sync::Arc<tempfile::TempPath>>>,
    },
    GetSharedSnapshot {
        target: ZoneTarget,
        reply: RpcReplyPort<Option<ZoneSharedSnapshot>>,
    },
    AdoptSharedSnapshot {
        target: ZoneTarget,
        generation: u64,
        snapshot: Box<ZoneSharedSnapshot>,
        reply: RpcReplyPort<Result<(), ZoneAccessError>>,
    },
    SharedObservationUnavailable {
        target: ZoneTarget,
        generation: u64,
        error: ZoneAccessError,
    },
    ResumeSharedObservation {
        target: ZoneTarget,
        generation: u64,
    },
    /// A committed membership/output change, independent of runtime attachment.
    PublishSharedState {
        zone_id: ZoneId,
    },
    BeginClientJoin {
        input: super::client_members::BeginZoneJoin,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::zone_control::ZoneJoinRequest>>,
    },
    DecideClientJoin {
        zone_id: ZoneId,
        request_id: uuid::Uuid,
        caller: iroh::EndpointId,
        initial_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
        accept: bool,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::zone_control::ZoneJoinRequest>>,
    },
    CancelClientJoin {
        zone_id: ZoneId,
        request_id: uuid::Uuid,
        caller: iroh::EndpointId,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::zone_control::ZoneJoinRequest>>,
    },
    SetClientCapabilities {
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: uuid::Uuid,
        capabilities: lianyin_share::structs::zone_control::ZoneCapabilities,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    RemoveClientMember {
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: uuid::Uuid,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    RetireClientRelationship {
        client: iroh::EndpointId,
        before_epoch: u64,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 列出所有区域
    ListZones(RpcReplyPort<Vec<ZoneInfo>>),
    /// 获取区域 Actor 引用
    GetZone {
        zone_id: ZoneId,
        reply: RpcReplyPort<Option<ractor::ActorRef<ZoneMessage>>>,
    },
    /// 获取区域信息
    GetZoneInfo {
        zone_id: ZoneId,
        reply: RpcReplyPort<Option<ZoneInfo>>,
    },
    /// 获取区域运行态快照（backend-only，包含 freshness）
    GetZoneInfoSnapshot {
        zone_id: ZoneId,
        reply: RpcReplyPort<Option<LiveZoneInfoResult>>,
    },
    /// 设置当前活动区域
    SelectControlTarget {
        target: lianyin_share::structs::zone_control::ZoneTarget,
        reply: RpcReplyPort<anyhow::Result<AuthorityCommitResult>>,
    },
    /// Compatibility read for local-only callers; a remote selection has no local ZoneId.
    GetCurrentZone(RpcReplyPort<anyhow::Result<ZoneId>>),
    /// 获取当前活动区域运行态快照（backend-only，包含 freshness）
    GetCurrentZoneSnapshot(RpcReplyPort<Option<LiveZoneInfoResult>>),
    /// 添加设备到区域
    AddDeviceToZone {
        zone_id: ZoneId,
        device_id: DeviceId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// Attach 完成后的窄运行态收敛；不写入 Zone 成员关系。
    ReconcileAttachedDevice {
        zone_id: ZoneId,
        device_id: DeviceId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 从区域移除设备；普通用户删除必须由 Zone 取得 exact execution cleanup。
    RemoveDeviceFromZone {
        zone_id: ZoneId,
        device_id: DeviceId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// Owner 已确认远端 session/runtime 终止后，从 Zone 退休对应关系成员。
    /// 该窄路径不得重新依赖已死亡的 RemoteDeviceProxy 取得第二份 Evict 证明。
    RetireTerminalRemoteRelationFromZone {
        zone_id: ZoneId,
        device_id: DeviceId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 设置设备延迟补偿
    SetDeviceDelay {
        zone_id: ZoneId,
        device_id: DeviceId,
        delay_ms: f32,
    },
    /// 从数据库加载区域配置并初始化
    LoadZones {
        device_manager: ractor::ActorRef<DeviceManagerMessage>,
        reply: RpcReplyPort<std::result::Result<(), ZoneStartupLoadFailure>>,
    },
    /// Read the process-local fatal cleanup latch owned by this manager graph.
    GetStartupFatalCleanupLatch(RpcReplyPort<ZoneStartupFatalCleanupLatch>),
    #[cfg(test)]
    SetTestStartupCleanupBehavior {
        force_graceful_timeout: bool,
        force_kill_timeout: bool,
    },
    #[cfg(test)]
    SetTestStartupForcedKillGate {
        entered: std::sync::Arc<tokio::sync::Notify>,
        release: std::sync::Arc<tokio::sync::Notify>,
    },
    #[cfg(test)]
    SetTestStartupSpawnTimeoutRaceGate {
        entered: std::sync::Arc<tokio::sync::Notify>,
        release: std::sync::Arc<tokio::sync::Notify>,
    },
    #[cfg(test)]
    SetTestStartupPendingSpawnCleanup {
        force_cleanup_budget_timeout: bool,
        owner_entered: std::sync::Arc<tokio::sync::Notify>,
        owner_release: std::sync::Arc<tokio::sync::Notify>,
    },
    /// 保存当前配置到数据库
    SaveConfig,
    /// 设备变更通知（来自 DeviceManager，转发到受影响的 Zone）
    /// 设备变更通知（来自 DeviceManager，转发到受影响的 Zone）
    ///
    /// - `removed`：丢失的设备和丢失原因
    /// - `added`：新增 / 重新上线的设备 id
    /// - 默认设备切换：`removed` 中出现 `(__default__, DefaultSwitched)` 且 `added` 中出现 `__default__`
    DevicesUpdated {
        removed: Vec<(DeviceId, DeviceLostReason)>,
        added: Vec<DeviceId>,
        /// Current Zone lifetimes that must recover only through targeted
        /// output-route Ready delivery.
        fenced_zone_lifetimes: HashMap<DeviceId, HashSet<ZoneLifetimeId>>,
    },
    DeliverOutputRoute {
        delivery: PendingZoneOutputRouteDelivery,
        acknowledge_to: ractor::ActorRef<DeviceManagerMessage>,
    },
    OutputRouteDeliveryConsumed(ZoneOutputRouteDeliveryEnvelope),
    OutputRouteReadyPrepared(ZoneOutputRouteDeliveryEnvelope),
    OutputRouteReadyCommitGranted(ZoneOutputRouteDeliveryEnvelope),
    ZoneOutputRouteLifetimeQuiesced(ZoneOutputRouteDeliveryTermination),
    EndpointRevoked {
        endpoint_id: String,
    },
}

pub type LiveZoneInfoResult = lianyin_share::structs::player_state::LiveZoneInfoResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneStartupLoadFailureKind {
    Retryable,
    CleanupBlocked,
}

#[derive(Debug, thiserror::Error)]
#[error("zone startup failed at {stage}: {source}")]
pub struct ZoneStartupLoadFailure {
    pub kind: ZoneStartupLoadFailureKind,
    pub stage: &'static str,
    #[source]
    pub source: anyhow::Error,
}

impl ZoneStartupLoadFailure {
    pub fn retryable(stage: &'static str, source: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: ZoneStartupLoadFailureKind::Retryable,
            stage,
            source: source.into(),
        }
    }

    pub fn cleanup_blocked(stage: &'static str, source: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: ZoneStartupLoadFailureKind::CleanupBlocked,
            stage,
            source: source.into(),
        }
    }
}

#[derive(Debug, Default)]
struct ZoneStartupFatalCleanupState {
    marked: std::sync::atomic::AtomicBool,
    children: std::sync::Mutex<ZoneStartupChildRegistry>,
    next_cleanup_owner_id: std::sync::atomic::AtomicU64,
    pending_cleanup_owners: std::sync::Mutex<ZoneStartupPendingCleanupOwners>,
}

#[derive(Debug, Default)]
struct ZoneStartupChildRegistry {
    sealed: bool,
    live: std::collections::HashMap<ractor::ActorId, ractor::ActorCell>,
}

#[derive(Debug, Default)]
struct ZoneStartupPendingCleanupOwners {
    handles: std::collections::HashMap<u64, tokio::task::JoinHandle<()>>,
    proof_failed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ZoneStartupFatalCleanupLatch(std::sync::Arc<ZoneStartupFatalCleanupState>);

impl ZoneStartupFatalCleanupLatch {
    pub fn mark(&self) {
        self.0.marked.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn is_marked(&self) -> bool {
        self.0.marked.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn register_zone_child(&self, child: ractor::ActorCell) -> bool {
        let mut children = self.0.children.lock().expect("Zone startup child graph lock");
        children
            .live
            .retain(|_, child| child.get_status() != ractor::ActorStatus::Stopped);
        if children.sealed {
            return false;
        }
        children.live.insert(child.get_id(), child);
        true
    }

    pub(crate) fn unregister_zone_child(&self, actor_id: ractor::ActorId) {
        self.0
            .children
            .lock()
            .expect("Zone startup child graph lock")
            .live
            .remove(&actor_id);
    }

    #[cfg(test)]
    pub(crate) fn contains_live_zone_child(&self, actor_id: ractor::ActorId) -> bool {
        self.0
            .children
            .lock()
            .expect("Zone startup child graph lock")
            .live
            .contains_key(&actor_id)
    }

    pub(crate) fn retain_fatal_zone_child(&self, child: ractor::ActorCell) {
        self.0
            .children
            .lock()
            .expect("Zone startup child graph lock")
            .live
            .insert(child.get_id(), child);
    }

    pub(crate) fn track_pending_spawn_cleanup(&self, handle: tokio::task::JoinHandle<()>) -> u64 {
        let owner_id = self
            .0
            .next_cleanup_owner_id
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.0
            .pending_cleanup_owners
            .lock()
            .expect("Zone startup pending cleanup owner lock")
            .handles
            .insert(owner_id, handle);
        owner_id
    }

    pub(crate) async fn prove_pending_spawn_cleanup_owners(&self, timeout: std::time::Duration) -> bool {
        let owners = {
            let mut pending = self
                .0
                .pending_cleanup_owners
                .lock()
                .expect("Zone startup pending cleanup owner lock");
            std::mem::take(&mut pending.handles)
        };
        let mut still_pending = std::collections::HashMap::new();
        let mut proof_failed = false;
        for (owner_id, mut handle) in owners {
            match tokio::time::timeout(timeout, &mut handle).await {
                Ok(Ok(())) => {}
                Ok(Err(_join_error)) => proof_failed = true,
                Err(_) => {
                    still_pending.insert(owner_id, handle);
                }
            }
        }
        let mut pending = self
            .0
            .pending_cleanup_owners
            .lock()
            .expect("Zone startup pending cleanup owner lock");
        pending.proof_failed |= proof_failed;
        pending.handles.extend(still_pending);
        if pending.proof_failed || !pending.handles.is_empty() {
            self.mark();
        }
        !pending.proof_failed && pending.handles.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn pending_spawn_cleanup_owner_count(&self) -> usize {
        self.0
            .pending_cleanup_owners
            .lock()
            .expect("Zone startup pending cleanup owner lock")
            .handles
            .len()
    }

    pub(crate) fn seal_and_snapshot_zone_children(&self) -> Vec<ractor::ActorCell> {
        let mut children = self.0.children.lock().expect("Zone startup child graph lock");
        children.sealed = true;
        children
            .live
            .retain(|_, child| child.get_status() != ractor::ActorStatus::Stopped);
        children.live.values().cloned().collect()
    }
}

#[derive(Debug, Default)]
struct ZoneStartupAbortFenceState {
    requested: std::sync::atomic::AtomicBool,
    admission: tokio::sync::Mutex<()>,
    requested_notify: tokio::sync::Notify,
}

/// Per-startup-attempt linearization boundary for owner persistence.
///
/// An abort request closes admission before waiting for an already admitted
/// commit/publication to finish. Callers holding a permit must bound every
/// asynchronous publication so abort cannot wait indefinitely.
#[derive(Clone, Debug, Default)]
pub struct ZoneStartupAbortFence(std::sync::Arc<ZoneStartupAbortFenceState>);

impl ZoneStartupAbortFence {
    pub fn is_abort_requested(&self) -> bool {
        self.0.requested.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn request_abort(&self) {
        self.0.requested.store(true, std::sync::atomic::Ordering::Release);
        self.0.requested_notify.notify_waiters();
    }

    pub(crate) async fn wait_abort_requested(&self) {
        loop {
            let notified = self.0.requested_notify.notified();
            if self.is_abort_requested() {
                return;
            }
            notified.await;
        }
    }

    pub(crate) async fn wait_drained(&self) {
        let _permit = self.0.admission.lock().await;
    }

    pub(crate) async fn acquire_owner_commit_permit(&self) -> anyhow::Result<tokio::sync::MutexGuard<'_, ()>> {
        let permit = self.0.admission.lock().await;
        if self.is_abort_requested() {
            anyhow::bail!("startup owner commit aborted")
        }
        Ok(permit)
    }

    #[cfg(test)]
    pub(crate) fn owner_commit_permit_is_held(&self) -> bool {
        self.0.admission.try_lock().is_err()
    }
}

/// 已由启动编排层解析、交给单个 Zone owner 收敛的持久恢复输入。
#[derive(Clone, Debug)]
pub struct ZoneStartupRestoreInput {
    pub music_list: Option<MusicList>,
    pub play_cursor: Option<PlayCursor>,
    pub loop_mode: PlaybackLoopMode,
    pub playback_order_mode: PlaybackOrderMode,
    pub playback_hint: PlaybackState,
    pub volume: f32,
    pub position: Option<PlaybackPosition>,
}

/// Zone owner 已提交的启动终态；Closed reason 只保留稳定内部分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneStartupDisposition {
    Open,
    Closed { reason: ZoneStartupClosedReason },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneStartupClosedReason {
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct ZoneStartupReconcileOutcome {
    pub disposition: ZoneStartupDisposition,
    pub committed_sync: CommittedZoneSyncSnapshot,
    pub authority_summary: ZoneAuthoritySummary,
    pub owner_publication: ControlAuthorityChangedMsg,
    pub player_state: PlayerState,
}

#[derive(Clone, Debug)]
pub struct ZoneStartupPlaybackSeed {
    pub player_state: PlayerState,
    pub committed_sync: CommittedZoneSyncSnapshot,
}

/// A complete playback projection must be reread after these currentness races.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PlaybackProjectionChanged {
    #[error("subscribe_control_bar_seed_generation_mismatch")]
    Seed,
    #[error("player_state_publication_generation_mismatch")]
    Generation,
    #[error("player_state_order_projection_stale")]
    Order,
}

/// Handler preview 交回 Zone owner 的 backend-only exact seed 发布输入。
#[derive(Clone, Debug)]
pub struct ZoneExactPlaybackSeedPublication {
    pub expected_control_authority_revision: u64,
    pub control_authority_publication_revision: u64,
    pub expected_snapshot_version: u64,
    pub expected_music_list_id: Option<String>,
    pub order_projection_revision: Option<u64>,
    pub active_working_order: Option<QueueWorkingOrderSummary>,
    pub active_queue_playback_state: Option<QueuePlaybackState>,
}

/// Guard for rebuilding the current core player projection inside the Zone owner.
#[derive(Clone, Debug)]
pub struct ZoneCurrentPlayerStatePublication {
    pub expected_control_authority_revision: u64,
    pub expected_snapshot_version: u64,
    pub expected_music_list_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ZoneOrderProjectionPublication {
    pub expected_control_authority_revision: u64,
    pub expected_snapshot_version: u64,
    pub expected_music_list_id: Option<String>,
    pub order_projection_revision: u64,
    pub active_working_order: Option<QueueWorkingOrderSummary>,
    pub active_queue_playback_state: Option<QueuePlaybackState>,
}

// ============================================================================
// Zone 消息
// ============================================================================

/// Execution settlement is independent from the committed database mutation.
#[derive(Debug, Default)]
pub struct QueueExecutionResult {
    pub superseded: bool,
    pub failure: Option<QueueExecutionError>,
}

#[derive(Debug, thiserror::Error)]
pub enum QueueExecutionError {
    #[error("queue playback handoff failed: {0}")]
    Handoff(PreciseCommitError),
}

/// The deletion carries only its original resource identities, never a Zone snapshot.
pub struct QueueDeletionReply {
    pub(crate) reply: RpcReplyPort<QueueExecutionResult>,
    pub(crate) execution_id: Option<uuid::Uuid>,
    pub(crate) output_scopes: Vec<RendererOutputScope>,
    /// Outputs acquired by this deletion's successor. Healthy committed outputs
    /// are retained on success; cancellation/failure must account for cleanup.
    pub(crate) successor_output_scopes: Vec<RendererOutputScope>,

    pub(crate) superseded: bool,
}

/// Entry-specific Frozen behavior; the owner applies it after choosing the action.
#[derive(Clone, Copy)]
pub enum TogglePausePolicy {
    Allow,
    Ignore,
    Reject,
}

pub(crate) type TogglePlayGrants = Result<(PreciseOperationGrant, PreciseOperationGrant), PreciseCommitError>;

/// A replaceable complete projection; errors retain their typed terminal semantics.
pub type ZoneSharedObservation = tokio::sync::watch::Receiver<ZoneSharedUpdate>;

/// Identities captured by the original run for one bounded baseline read.
#[derive(Clone, Debug)]
pub struct SharedPlaybackBaselineReadContext {
    pub(crate) target: ZoneTarget,
    pub(crate) control_authority_revision: u64,
    pub(crate) generation: u64,
    pub(crate) membership_id: uuid::Uuid,
    pub(crate) host_runtime_epoch: Option<uuid::Uuid>,
    pub(crate) browse_queue_id: Option<String>,
    pub(crate) browse_entry_ids: Vec<MusicListEntryId>,
}

/// Local requests obtain their identity in the same Zone turn that commits;
/// remote requests retain the authenticated caller and original wire identity.
pub(crate) enum ZoneQueueEditInput {
    Local {
        queue: lianyin_share::structs::zone_control::ZoneQueueRef,
        edit: lianyin_share::structs::zone_control::ZoneQueueEdit,
    },
    Remote {
        caller: EndpointId,
        request: lianyin_share::structs::zone_control::ZoneQueueEditRequest,
    },
}

impl ZoneQueueEditInput {
    pub(crate) fn queue(&self) -> &lianyin_share::structs::zone_control::ZoneQueueRef {
        match self {
            Self::Local { queue, .. } => queue,
            Self::Remote { request, .. } => &request.queue,
        }
    }
}

pub(crate) enum ZoneWorkspaceEditInput {
    Local {
        target: ZoneTarget,
        expected_revision: u64,
        edit: lianyin_share::structs::zone_control::ZoneWorkspaceEdit,
    },
    Remote {
        caller: EndpointId,
        request: lianyin_share::structs::zone_control::ZoneWorkspaceEditRequest,
    },
}

impl ZoneWorkspaceEditInput {
    pub(crate) fn target(&self) -> &ZoneTarget {
        match self {
            Self::Local { target, .. } => target,
            Self::Remote { request, .. } => &request.target,
        }
    }

    pub(crate) fn edit(&self) -> &lianyin_share::structs::zone_control::ZoneWorkspaceEdit {
        match self {
            Self::Local { edit, .. } => edit,
            Self::Remote { request, .. } => &request.edit,
        }
    }
}

pub struct SavedInputLabel {
    pub id: uuid::Uuid,
    pub name: String,
    pub endpoint_id: Option<iroh::EndpointId>,
}

pub(crate) enum ZoneInputSource {
    #[cfg(not(feature = "local-preview"))]
    SharedFile {
        file: super::audio_input::shared::SharedFile,
        reader: super::audio_input::buffered::BufferedInput,
    },
    File {
        path: String,
    },
    Url {
        url: String,
    },
    Live(std::sync::Arc<super::audio_input::live::LiveInput>),
}

/// Zone owns playback, output and short-lived shared observation messages.
pub(crate) enum ZoneMessage {
    Play,
    Pause,
    Seek {
        position_ms: u64,
    },

    SubmitAudioSource {
        location: ZoneInputSource,
        purpose: lianyin_share::structs::audio_input::AudioInputPurpose,
        /// Saved identity and display name are projection metadata only.
        saved_source: Option<SavedInputLabel>,
        grant: PreciseOperationGrant,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::audio_input::AudioInputRequest>>,
    },
    MemberOverlay {
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
        operation: MemberOverlay,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::audio_input::AudioInputRequest>>,
    },
    RevokeOverlay {
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
    },
    GetZoneAudioInputs(RpcReplyPort<lianyin_share::structs::audio_input::ZoneAudioInputs>),
    UpdateInputTrack {
        id: uuid::Uuid,
        change: InputTrackChange,
        reply: RpcReplyPort<Option<lianyin_share::structs::audio_input::AudioInputRequest>>,
    },
    GetAudioInput {
        id: uuid::Uuid,
        reply: RpcReplyPort<Option<lianyin_share::structs::audio_input::AudioInputRequest>>,
    },
    StopAudioInput {
        id: uuid::Uuid,
        reply: RpcReplyPort<Option<lianyin_share::structs::audio_input::AudioInputRequest>>,
    },
    SetZoneMixing {
        settings: lianyin_share::structs::audio_input::ZoneMixingSettings,
        grant: PreciseOperationGrant,
        reply: RpcReplyPort<anyhow::Result<lianyin_share::structs::audio_input::ZoneAudioInputs>>,
    },

    AudioInputPrepared {
        id: uuid::Uuid,
    },

    AudioInputEvent(Arc<AtomicBool>, crate::music_player::zone_audio::InputEvent),
    CommitWorkspaceEdit {
        input: ZoneWorkspaceEditInput,
        reply: RpcReplyPort<anyhow::Result<crate::db::WorkspaceEditSubmission>>,
    },
    CommitQueueEdit {
        input: ZoneQueueEditInput,
        admission_error: Option<lianyin_share::structs::zone_control::ZoneEditError>,
        reply: RpcReplyPort<anyhow::Result<crate::db::QueueEditSubmission>>,
    },
    ObserveSharedState {
        target: ZoneTarget,
        client: Option<EndpointId>,
        browse_queue_id: Option<String>,
        browse_entry_ids: Vec<MusicListEntryId>,
        reply: RpcReplyPort<Result<ZoneSharedObservation, ZoneAccessError>>,
    },
    PublishSharedState,
    InvalidateSharedQueue {
        queue_id: String,
    },
    OpenInputSession {
        client: EndpointId,
        resume: Option<lianyin_share::structs::zone_control::ZoneInputSession>,
        reply: RpcReplyPort<
            Result<
                lianyin_share::structs::zone_control::ZoneInputSession,
                lianyin_share::structs::zone_control::ZoneCommandError,
            >,
        >,
    },
    RemoteControl {
        client: EndpointId,
        request: lianyin_share::structs::zone_control::ZoneCommandRequest,
        selection: Option<
            Result<super::selection::PreparedEntrySelection, lianyin_share::structs::zone_control::ZoneCommandError>,
        >,
        reply: RpcReplyPort<
            Result<
                lianyin_share::structs::zone_control::ZoneCommandReceipt,
                lianyin_share::structs::zone_control::ZoneCommandError,
            >,
        >,
    },
    CompleteSelectionContent {
        id: super::selection::SelectionContentId,
        selection:
            Result<super::selection::PreparedEntrySelection, lianyin_share::structs::zone_control::ZoneCommandError>,
        reply: RpcReplyPort<Result<(), lianyin_share::structs::zone_control::ZoneCommandError>>,
    },
    RemoteControlResult {
        client: EndpointId,
        operation_id: lianyin_share::structs::zone_control::ZoneOperationId,
        reply: RpcReplyPort<
            Result<
                lianyin_share::structs::zone_control::ZoneCommandReceipt,
                lianyin_share::structs::zone_control::ZoneCommandError,
            >,
        >,
    },
    RevokeClientPreparation {
        lifetime: ZoneLifetimeId,
        client: EndpointId,
        membership_id: uuid::Uuid,
        reply: RpcReplyPort<()>,
    },
    ControlRequest {
        entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
        id: u64,
        command: Box<ZoneMessage>,
    },
    /// Accept the target before the Handler starts metadata/queue preparation.
    SelectTrack {
        request: super::selection::SelectionRequest,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// Mutations produced by one accepted request, checked in the owner turn.
    SelectionCommand {
        guard: super::selection::SelectionGuard,
        queue_publication: Option<crate::queue_working_order::QueueOrderPublicationPermit>,
        command: Box<ZoneMessage>,
    },
    SelectionFinished {
        guard: super::selection::SelectionGuard,
        result: anyhow::Result<()>,
    },
    /// Retirement completes the old execution without introducing a new Pause.
    CompleteSelectionRetirement {
        guard: super::selection::SelectionGuard,
    },
    /// A source hint invalidates current lyrics without republishing catalog data.
    SourceLyricsInvalidated {
        source: lianyin_share::EndpointId,
    },
    /// Resolve the current raw entry again, without changing playback intent.
    MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg),
    /// Original proxy's local execution ended; remote cleanup remains independent.
    RemoteProxyDetached {
        actor_id: ractor::ActorId,
    },

    /// Original proxy feeder joined and its remote session release succeeded.
    /// This fact retires only resources held by this Actor, never a replacement.
    RemoteSessionReleased {
        actor_id: ractor::ActorId,
    },

    /// 经 backend playback facade 签发 operation grant 后开始/恢复 Precise execution。
    PlayAuthorized {
        grant: Option<PreciseOperationGrant>,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// Resolve the action from the latest owner intent before entering Play/Pause.
    ToggleAuthorized {
        grants: TogglePlayGrants,
        pause_policy: TogglePausePolicy,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },

    /// 停止播放
    Stop,
    /// 标记该 Zone 正在被删除，停止时不要再持久化回数据库
    PrepareDelete {
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// 临时抑制或恢复 committed ZoneSyncSnapshot 持久化
    SetCommittedSyncPersistenceSuppressed {
        suppressed: bool,
        reply: RpcReplyPort<()>,
    },

    /// 经 backend playback facade 签发 operation grant 后执行 Precise seek replacement。
    SeekAuthorized {
        position_ms: u64,
        grant: Option<PreciseOperationGrant>,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },

    // ==================== 播放列表管理 ====================
    /// 加载 MusicList 并开始播放（新接口）
    ///
    /// Zone 根据 music_list.source_type 从 DB 解析曲目列表，
    /// 优先按 start_play_cursor，其次按 start_music_id 定位并开始播放。
    LoadMusicList {
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        ordered_music_ids: Option<Vec<MusicId>>,
        ordered_play_cursors: Option<Vec<PlayCursor>>,
    },
    LoadMusicListAuthorized {
        music_list: MusicList,
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        ordered_music_ids: Option<Vec<MusicId>>,
        ordered_play_cursors: Option<Vec<PlayCursor>>,
        grant: Option<PreciseOperationGrant>,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// Update an existing queue without replacing its current playback execution.
    RefreshQueue {
        music_list: MusicList,
        ordered_music_ids: Vec<MusicId>,
        ordered_play_cursors: Vec<PlayCursor>,
        order_mode: PlaybackOrderMode,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// An accepted manual navigation keeps entry identity across source waits.
    NavigateTo {
        queue_id: String,
        music_id: MusicId,
        cursor: Option<PlayCursor>,
        grant: Option<PreciseOperationGrant>,
        activate: bool,
        reply: RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>,
    },
    /// 播放下一曲（手动切换，单曲循环时也会切换到下一首）
    /// 返回切换后的音乐 ID（如果有）
    Next(RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>),
    /// Zone popup backend-only direct control for the card-bound Zone.
    NextDirectControl(RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>),
    NextAuthorized {
        grant: Option<PreciseOperationGrant>,
        reply: RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>,
    },
    /// 播放上一曲（手动切换，单曲循环时也会切换到上一首）
    /// 返回切换后的音乐 ID（如果有）
    Previous(RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>),
    /// Zone popup backend-only direct control for the card-bound Zone.
    PreviousDirectControl(RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>),
    PreviousAuthorized {
        grant: Option<PreciseOperationGrant>,
        reply: RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>,
    },
    /// 自动切换下一曲（歌曲播放完成时调用，单曲循环时会重复当前歌曲）
    /// Zone 内部会通过 emit_sender 发送状态变更通知
    AutoNext {
        control_authority_revision: u64,
    },

    /// Backend-only wake; actual failed admission values return to their owner.
    DrivePreciseAdmissionCleanup,
    /// Wake for the current foreground Precise preparation; effects return to Zone.
    DrivePrecisePlaybackAdmission {
        id: uuid::Uuid,
    },
    RemoteZoneStreamAttachAccepted {
        reservation: PreciseOutputReservation,
    },
    /// Internal wake only; the original member candidate owns the returned resources.
    DrivePreciseMemberAdmission {
        id: uuid::Uuid,
    },
    /// A completion/deadline signal; the pending owner supplies the latest request.
    DriveSupplyReplacement {
        id: uuid::Uuid,
        zone_lifetime_id: ZoneLifetimeId,
        expired: bool,
    },

    DeviceActivationReady {
        device_id: DeviceId,
        id: uuid::Uuid,
        zone_lifetime_id: ZoneLifetimeId,
    },

    /// 从已加载的 Queue runtime 中移除单个条目实例。
    RemoveQueueEntry {
        playlist_id: String,
        entry_id: MusicListEntryId,
        reply: RpcReplyPort<QueueExecutionResult>,
    },
    DeleteLoadedMusicList {
        music_list_id: String,
        reply: RpcReplyPort<QueueExecutionResult>,
    },
    /// Original queue deletion reply travels with the mode-owned retirement successor.
    CompleteQueueDeletion {
        reload: bool,
        reply: QueueDeletionReply,
    },
    /// 设置循环模式
    SetPlaybackLoopMode(PlaybackLoopMode),
    /// 设置播放顺序模式
    SetPlaybackOrderMode(PlaybackOrderMode),

    // ==================== 设备管理 ====================
    /// 添加设备到区域
    AddDevice {
        device_id: DeviceId,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// 为仍属于本 Zone 的设备补齐运行态 binding，并重新发布 eligibility/authority。
    /// 此消息不新增成员，也不下发 Load、Seek 或播放命令。
    ReconcileAttachedDevice {
        device_id: DeviceId,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// 从区域移除设备
    RemoveDevice {
        device_id: DeviceId,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// Owner 的 terminal session 响应已经证明远端 session/runtime 不存在；
    RetireTerminalRemoteRelation {
        device_id: DeviceId,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    /// 列出区域内的设备
    ListDevices(RpcReplyPort<Vec<DeviceId>>),
    /// 设置设备延迟补偿 (毫秒)
    ///
    /// TODO: 在多设备同步阶段实现
    SetDeviceDelay {
        device_id: DeviceId,
        delay_ms: f32,
    },
    /// 设备变更通知（来自 DeviceManager 通过 ZoneManager 转发）
    ///
    /// payload 说明见 `ZoneManagerMessage::DevicesUpdated`。
    /// Zone 收到后按 `removed` 中的 id 清理 `active_devices`（`_reason` 由父 Sprint-1 Task 3/4/5 分别消费）；
    /// 对 `added` 中的 id，若属于本 Zone 的 `device_ids` 且尚未 active，将执行 attach（T-C08-local / 远程 INF-6 启用）。
    DevicesUpdated {
        removed: Vec<(DeviceId, DeviceLostReason)>,
        added: Vec<DeviceId>,
        control_authority_revision: u64,
    },
    /// A verified business recovery for one exact retained proxy binding.
    RemoteBindingRecovered {
        device_id: DeviceId,
        actor_id: ractor::ActorId,
    },
    /// Explicit device addition may release only this output while the Zone is playing.
    ResumeAddedOutput {
        device_id: DeviceId,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    },
    OutputRoutePlayResumed {
        had_restricted_outputs: bool,
        operation_id: uuid::Uuid,
        original: Box<ZoneMessage>,
        resumed: Vec<DeviceId>,
        failed: bool,
    },
    /// Recheck deferred availability after Precise resource retirement. This
    /// carries no old playback intent, topology authority or release proof.
    RemoteRendererClockReady {
        device_id: DeviceId,
        actor_id: ractor::ActorId,
    },
    RefreshPreciseTopologyAfterTeardown {
        device_ids: Vec<DeviceId>,
    },
    /// ZoneManager-issued end-to-end delivery to this exact Zone owner.
    OutputRouteDelivery {
        envelope: ZoneOutputRouteDeliveryEnvelope,
        acknowledge_to: ractor::ActorRef<ZoneManagerMessage>,
        control_authority_revision: u64,
    },
    /// DeviceManager validated the exact Ready token after this Zone prepared it.
    OutputRouteReadyCommitGranted {
        envelope: ZoneOutputRouteDeliveryEnvelope,
        acknowledge_to: ractor::ActorRef<ZoneManagerMessage>,
        control_authority_revision: u64,
    },
    /// 获取当前 committed 同步快照（backend-only）
    GetSyncSnapshot(RpcReplyPort<CommittedZoneSyncSnapshot>),

    /// Backend-local Zone setting. Requires a current local ModeReplacement
    /// grant for this Zone, including when it is not the selected control target.
    /// Success commits the preference; execution_error describes rebuild failure.
    SetPreference {
        preference: lianyin_share::structs::player_state::ZonePreference,
        grant: PreciseOperationGrant,
        reply: RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>,
    },
    /// Persistence failure after configuring Precise: retain intent but revoke execution.
    FreezeConfiguredPrecise {
        reply: RpcReplyPort<CommittedZoneSyncSnapshot>,
    },
    // ==================== 音量控制 ====================
    /// 设置区域音量 (0.0 - 1.0)
    SetVolume {
        volume: f32,
        reply: RpcReplyPort<()>,
    },
    SetOutputVolume {
        output: DeviceId,
        volume: f32,
        reply: RpcReplyPort<Result<(), ZoneAccessError>>,
    },
    /// 获取区域音量
    GetVolume(RpcReplyPort<f32>),

    // ==================== 状态查询 ====================
    /// 获取播放状态
    GetPlaybackState(RpcReplyPort<PlaybackState>),
    /// 获取播放位置
    GetPlaybackPosition(RpcReplyPort<PlaybackPosition>),
    /// 获取当前音轨信息
    GetCurrentTrack(RpcReplyPort<Option<TrackInfo>>),
    /// 获取当前循环模式
    GetPlaybackLoopMode(RpcReplyPort<PlaybackLoopMode>),
    /// 获取当前播放顺序模式
    GetPlaybackOrderMode(RpcReplyPort<PlaybackOrderMode>),
    /// 获取当前音乐 ID
    GetCurrentMusicId(RpcReplyPort<Option<MusicId>>),
    /// 获取当前完整 PlayerState 快照
    GetPlayerStateSnapshot(RpcReplyPort<PlayerState>),
    #[cfg(test)]
    /// 仅测试用：读取 Zone 实际消费的 Queue 顺序，避免用 publication 投影代替运行时证据。
    GetQueueRuntimeOrder(RpcReplyPort<(Vec<MusicId>, Option<Vec<PlayCursor>>)>),
    /// 在同一 Zone mailbox turn 返回启动 player/sync seed，不发布或修改 authority。
    GetStartupPlaybackSeed(RpcReplyPort<ZoneStartupPlaybackSeed>),
    /// 在 Zone owner mailbox 内复验并线性发布 generation-bound exact seed。
    PublishExactPlaybackSeed {
        input: ZoneExactPlaybackSeedPublication,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    /// Rebuild and publish the current unbound player projection inside the Zone mailbox.
    PublishCurrentPlayerState {
        input: ZoneCurrentPlayerStatePublication,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    PublishOrderProjection {
        input: ZoneOrderProjectionPublication,
        reply: RpcReplyPort<anyhow::Result<()>>,
    },
    #[cfg(test)]
    /// 仅测试用：在独立 mailbox turn 更新并发布普通 realtime player state。
    TestPublishRealtimeVolume {
        volume: f32,
    },
    #[cfg(test)]
    /// 仅测试用：恢复 Zone publication sink，验证 mutation 后无重放恢复。
    TestSetEmitSender {
        emit_sender: Arc<dyn EmitSenderTrait>,
    },
    #[cfg(test)]
    /// 仅测试用：读取注入的 EndpointClockRegistry actor id。
    GetEndpointClockRegistryActorId(RpcReplyPort<Option<ractor::ActorId>>),
    #[cfg(test)]
    /// Hermetic read-only probe for the production Zone lifecycle state.
    GetPreciseLifecycleTestSnapshot(RpcReplyPort<PreciseLifecycleTestSnapshot>),
    // ==================== 内部消息 ====================
    /// 播放循环检查（内部定时器触发，1s 间隔，仅用于位置同步和状态保存）
    PlaybackTick {
        control_authority_revision: u64,
    },
    PrecisePresentationStarted {
        execution_id: uuid::Uuid,
    },
    RenewPreciseExecutionLiveness {
        execution_id: uuid::Uuid,
        authority_revision: u64,
    },
    PreciseExecutionLivenessRenewed {
        request_id: uuid::Uuid,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
        response: Option<lianyin_share::structs::request::RenewZoneExecutionLivenessResponse>,
    },
    PreciseExecutionLivenessRenewTimedOut {
        request_id: uuid::Uuid,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: DeviceId,
    },
    /// A successor accepted the exact formerly retained output.
    SeekOutputClaimed {
        device_id: DeviceId,
        previous: ExecutionLivenessScope,
    },
    /// Re-evaluate the current barrier without inventing a participant result.
    DrivePreciseTeardown {
        teardown_id: uuid::Uuid,
    },
    /// Claim the still-current operation after its original teardown completed.
    SourcePreparationResolved {
        id: uuid::Uuid,
    },
    DriveReadyPreciseOperation {
        teardown_id: uuid::Uuid,
    },
    PreciseTeardownParticipantResolved {
        teardown_id: uuid::Uuid,
        device_id: DeviceId,
        ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
        conservative_boundary_zone_us: Option<i64>,
    },
    /// The member teardown RPC returned; this settles only its in-flight fact.
    /// The original teardown consumer still validates resource-release proof.
    PreciseMemberTeardownReturned {
        cleanup_id: uuid::Uuid,
        device_id: DeviceId,
        ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
    },
    PreciseExecutionEvent(PreciseExecutionEvent),
    PreciseRecoveryDeadlineExpired(PreciseRecoveryDeadline),
    /// One scoped wake while file readers wait in the original recovery window.
    CompletePreciseMemberRemoval,
    CompletePreciseFailureCleanup {
        execution_id: uuid::Uuid,
        authority_revision: u64,
        recoverable: bool,
    },

    /// 基于当前进程 runtime facts 收敛并提交 Zone 启动 owner 终态。
    ReconcileStartup {
        input: ZoneStartupRestoreInput,
        reply: RpcReplyPort<anyhow::Result<ZoneStartupReconcileOutcome>>,
    },

    /// 设置 EndpointServer 引用（用于远程音乐流式播放）
    SetEndpointServer {
        endpoint_server: Arc<EndpointServer>,
    },

    /// 端点权限被撤销，检查当前歌曲是否依赖该端点
    ///
    /// 如果当前播放歌曲的唯一远端来源就是被撤销的端点，自动跳下一首。
    EndpointRevoked {
        endpoint_id: String,
    },

    // P2: Flapping 去抖 — 远端设备离线确认延迟到期
    /// 远端设备 flapping 去抖窗口到期，确认标记为 Offline
    FlappingDebounceExpired {
        device_id: DeviceId,
    },
}

// ============================================================================
// VolumeController 消息
// ============================================================================

/// 音量控制器消息
///
/// VolumeController 管理全局音量设置和响度归一化。
pub enum VolumeMessage {
    // ==================== 音量设置 ====================
    /// 设置主音量 (0.0 - 1.0)
    SetMasterVolume(f32),
    /// 设置区域音量
    SetZoneVolume { zone_id: ZoneId, volume: f32 },
    /// 设置设备音量
    SetDeviceVolume { device_id: DeviceId, volume: f32 },

    // ==================== 响度归一化 ====================
    /// 启用/禁用响度归一化
    ///
    /// 响度归一化会根据预分析的响度信息自动调整增益，
    /// 使不同音轨的感知响度一致。
    EnableLoudnessNormalization(bool),
    /// 设置目标响度 (LUFS)
    ///
    /// 默认值 -14 LUFS，符合流媒体平台标准。
    SetTargetLoudness(f32),

    // ==================== 查询 ====================
    /// 获取主音量
    GetMasterVolume(RpcReplyPort<f32>),
    /// 获取区域音量
    GetZoneVolume { zone_id: ZoneId, reply: RpcReplyPort<f32> },
}

// ============================================================================
// 预留消息类型（未来扩展）
// ============================================================================

/// 采样率转换器消息（预留）
///
/// TODO: 阶段2 - 本地多设备同步时实现
/// 用于将音频重采样到不同设备支持的采样率。
#[allow(dead_code)]
pub enum SampleRateConverterMessage {
    /// 设置源采样率
    SetSourceRate(u32),
    /// 设置目标采样率列表
    SetTargetRates(Vec<u32>),
    /// 设置重采样质量
    SetQuality(ResamplingQuality),
    /// 执行重采样转换
    Convert {
        input: AudioBuffer,
        target_rate: u32,
        reply: RpcReplyPort<AudioBuffer>,
    },
}

/// 音频路由器消息（预留）
///
/// TODO: 阶段2 - 多声道路由时实现
/// 用于将音频声道映射到不同输出设备。
#[allow(dead_code)]
pub enum AudioRouterMessage {
    /// 设置声道路由配置
    SetChannelRouting { zone_id: ZoneId, routing: ChannelRouting },
    /// 执行声道映射
    MapChannels {
        input: AudioBuffer,
        mapping: ChannelMapping,
        reply: RpcReplyPort<AudioBuffer>,
    },
}

/// 空间音频处理器消息（预留）
///
/// TODO: 未来扩展 - 空间音频功能
/// 用于 HRTF 处理和 3D 音频定位。
#[allow(dead_code)]
pub enum SpatialAudioMessage {
    /// 初始化空间音频处理器
    Initialize { config: SpatialAudioConfig },
    /// 关闭空间音频处理器
    Shutdown,
}

// ============================================================================
// Precise Sync pipeline 会话路由
// ============================================================================

/// Precise Sync pipeline 路由键。
///
/// 远端 session 使用 DeviceSession ID；本机 Precise execution 从完整 output scope 派生。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(String);

impl SessionId {
    pub fn local() -> Self {
        Self("::local::".into())
    }

    pub fn local_precise_scope(scope: &RendererOutputScope) -> Self {
        debug_assert!(scope.is_local());
        Self(format!("::local_precise:{}::", scope.redacted_hash()))
    }

    /// 远端输入不得使用本机保留 key。
    pub fn is_local_reserved(&self) -> bool {
        self.0 == "::local::"
            || self.0 == "::local_directread::"
            || self.0.starts_with("::local_directread:")
            || self.0.starts_with("::local_precise:")
    }

    pub fn is_scoped_local_precise(&self) -> bool {
        self.0.starts_with("::local_precise:")
    }

    /// Placeholder carried only to `RemoteDeviceProxy`, whose handler replaces
    /// it with the established DeviceSession before crossing P2P.
    pub(crate) fn remote_proxy_ignored() -> Self {
        Self("::remote_proxy_ignored::".into())
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for SessionId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Runtime resources of one synchronized output session.
pub struct PipelineData {
    pub output_scope: Option<RendererOutputScope>,
    pub runtime_binding_identity: Option<RuntimeBindingIdentity>,
    pub output_reservation: Option<(ractor::ActorRef<DeviceManagerMessage>, PreciseOutputReservation)>,
    pub cleanup_pending_execution: Option<StreamExecutionTuple>,
    pub backend_session_revision: u64,
    pub transport_metadata: Option<TransportProfileMetadata>,
    pub device_delay: Option<PreciseDeviceDelayUs>,
    pub target_queue_depth_ms: Option<i64>,
    pub attached_pcm_runtime: Option<Arc<AttachedPcmStreamRuntime>>,
    pub precise_output_open: bool,
    pub broadcast_sender: Option<tokio::sync::broadcast::Sender<SyncPcmChunk>>,
    pub broadcast_consumer_handle: Option<tokio::task::JoinHandle<()>>,
    pub push_stop_flag: Arc<AtomicBool>,
}

/// Session 生命周期与 pipeline evict 的统一原因枚举。
///
/// 前 7 个变体用于 session release 路径，全部 9 个变体用于 pipeline evict 路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLifecycleReason {
    /// 远端显式调用 device_release
    UserRelease,
    /// Iroh/QUIC 端点断连
    Disconnected,
    /// 设备热插拔或枚举消失
    DeviceRemoved,
    /// DeviceManager 刷新写入新 device_instance_id
    DeviceInstanceChanged,
    /// 权限被撤销
    PermissionRevoked,
    /// 空闲超时兜底 (1h)
    IdleTimeout,
    /// 同一端点已有 Active session，新 device_request 触发旧 session 替换
    SameEndpointReplaced,

    /// 运行时错误（仅 pipeline evict 路径）
    RuntimeError,
    /// Actor 关闭（仅 pipeline evict 路径）
    Shutdown,
}

impl std::fmt::Display for SessionLifecycleReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UserRelease => f.write_str("用户释放"),
            Self::Disconnected => f.write_str("端点断连"),
            Self::DeviceRemoved => f.write_str("设备移除"),
            Self::DeviceInstanceChanged => f.write_str("设备实例变更"),
            Self::PermissionRevoked => f.write_str("权限撤销"),
            Self::IdleTimeout => f.write_str("空闲超时"),
            Self::SameEndpointReplaced => f.write_str("同端点替换"),

            Self::RuntimeError => f.write_str("运行时错误"),
            Self::Shutdown => f.write_str("关闭"),
        }
    }
}

pub(crate) enum OutputRouteResumeTarget {
    Policy {
        device_id: DeviceId,
        policy: OutputRoutePolicySnapshot,
        remote: bool,
    },
    UnavailableRemoteDefault(DeviceId),
}

#[derive(Clone, PartialEq, Eq)]
pub struct RemoteSourceRelayGrant {
    pub(crate) relay_id: String,
    pub(crate) relay_token: String,
}

#[cfg(test)]
mod synchronized_scope_identity_tests {
    use super::*;

    #[test]
    fn removing_mode_keeps_the_synchronized_local_session_identity() {
        let scope = RendererOutputScope::local_precise(
            "stable-zone".into(),
            ZoneLifetimeId(uuid::Uuid::from_u128(1)),
            "output-a".into(),
            "physical-a".into(),
            StreamExecutionTuple::new(uuid::Uuid::from_u128(2), 3, 4),
        );
        // Frozen value from the original synchronized scope's domain byte 1.
        assert_eq!(
            scope.session_id().as_ref(),
            "::local_precise:80121a96da00a8e2e2cb703999b2c20c::"
        );
    }

    #[test]
    fn synchronized_remote_scope_preserves_the_authorized_session() {
        let session = SessionId::from("authorized-device-session".to_owned());
        let scope = RendererOutputScope::remote_precise(
            "stable-zone".into(),
            ZoneLifetimeId::new(),
            "remote-output".into(),
            "physical-a".into(),
            StreamExecutionTuple::new(uuid::Uuid::from_u128(2), 3, 4),
            session.clone(),
        );
        assert_eq!(scope.session_id(), session);
    }
}

/// Edits the display of a continuous background. Never seeks or advances a queue.
pub(crate) enum InputTrackChange {
    Start {
        title: String,
        artist: Option<String>,
        album: Option<String>,
        duration_ms: Option<u64>,
        position_ms: Option<u64>,
    },
    Clear,
    Position {
        track_id: uuid::Uuid,
        position_ms: u64,
    },
    Cover {
        track_id: uuid::Uuid,
        hash: String,
        file: tempfile::TempPath,
    },
}

pub(crate) enum MemberOverlay {
    Create {
        sequence: u64,
        input: std::sync::Arc<super::audio_input::live::LiveInput>,
        writer: crate::local_audio_stream::Writer,
    },
    Upload {
        id: uuid::Uuid,
        writer_reply: tokio::sync::oneshot::Sender<crate::local_audio_stream::Writer>,
    },
    Read {
        id: uuid::Uuid,
        stop: bool,
    },
}
