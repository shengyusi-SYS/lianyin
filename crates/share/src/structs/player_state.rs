use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::EndpointId;
use crate::structs::{
    audio_format::{OutputChannelMap, VolumeSettings},
    music::{MusicListEntryId, MusicMeta},
    music_list::MusicListId,
};

use super::audio_format::BitDepth;
use super::music::MusicId;
use super::playlist_order::{PersistedZoneWorkspaceState, QueueWorkingOrderSummary, WorkingBaseKind};
use super::query::PlayCursor;
use super::zone_control::{JoinedZoneTarget, ZoneCollaborationConfig, ZoneProviderConsent, ZoneQueueRef, ZoneTarget};

pub type ZoneId = String;
pub const DEFAULT_ZONE_ID: &str = "default";
pub const DEFAULT_ZONE_NAME: &str = "Default";
/// 特殊设备 ID，表示"系统默认输出设备"。
/// 绑定此 ID 的 Zone 将始终跟随系统默认音频输出设备。
pub const DEFAULT_DEVICE_ID: &str = "__default__";
pub type DeviceGroupId = Uuid;
pub type DeviceId = String;
pub type HrtfId = Uuid;
pub type SourceId = Uuid;
pub type TrackId = Uuid;

/// Preferred background supply for every output in this Zone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneTransportPreference {
    #[default]
    Raw,
    Pcm,
    Opus,
}

/// File selection at the Zone host, independent of the output transport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneSourcePreference {
    #[default]
    HostLocalFirst,
    QualityFirst,
}

/// A missing output uses automatic conversion. An empty custom map is silent.
pub type ZoneOutputChannels = HashMap<DeviceId, OutputChannelMap>;
/// An edit replaces the wiring of the named outputs only. None restores automatic output.
pub type ZoneChannelChanges = HashMap<DeviceId, Option<OutputChannelMap>>;

pub fn apply_channel_changes(outputs: &mut ZoneOutputChannels, changes: &ZoneChannelChanges) -> bool {
    let mut changed = false;
    for (id, wiring) in changes {
        if outputs.get(id) == wiring.as_ref() {
            continue;
        }
        changed = true;
        match wiring {
            Some(map) => {
                outputs.insert(id.clone(), map.clone());
            }
            None => {
                outputs.remove(id);
            }
        }
    }
    changed
}

/// One setting change leaves all other settings intact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZonePreference {
    Transport(ZoneTransportPreference),
    Source(ZoneSourcePreference),
    Channels(ZoneChannelChanges),
}

#[derive(Deserialize)]
enum LegacySyncMode {
    DirectRead,
    Precise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ZoneSyncState {
    #[default]
    Disabled,
    Degraded,
    Frozen,
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreciseSyncFailure {
    NoReadyParticipants,
    AllParticipantsFailed,
    TeardownUnproven,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExclusionReason {
    #[default]
    OccupiedOther,
    CapabilityMismatch,
    PermissionRevoked,
    LeaseExpired,
    Disabled,
    RuntimeRouteChanged,
    Unavailable,
    /// An explicit Play can prepare this bound output. It cannot yet participate.
    RemoteDefaultOutputUnavailable,
}

/// Current observations for the device row. These never grant or block admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputFeedback {
    HeadphonesDisconnected,
    Preparing,
    Recovering,
}

/// Read-only interpretation of a sync snapshot for human-facing output.
/// Idle snapshots may still list eligible devices as participants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneOutputStatus {
    Inactive,
    Active,
    Stabilizing,
    Failed(PreciseSyncFailure),
}

impl ZoneOutputStatus {
    pub fn from_execution(
        execution_active: bool,
        failure: Option<PreciseSyncFailure>,
        sync: ZoneSyncState,
        excluded_count: usize,
    ) -> Self {
        match failure {
            Some(reason) => Self::Failed(reason),
            None if !execution_active => Self::Inactive,
            None if sync == ZoneSyncState::Degraded && excluded_count == 0 => Self::Stabilizing,
            None => Self::Active,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Active | Self::Stabilizing)
    }

    pub fn feedback(self, feedback: Option<OutputFeedback>) -> Option<OutputFeedback> {
        feedback.filter(|value| *value == OutputFeedback::HeadphonesDisconnected || self.is_active())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExcludedDeviceInfo {
    pub device_id: DeviceId,
    pub reason: ExclusionReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<OutputFeedback>,
    /// Route policy seen with this restriction, independently of Zone revisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_version: Option<u64>,
}

impl ExcludedDeviceInfo {
    pub fn new(device_id: DeviceId, reason: ExclusionReason) -> Self {
        Self {
            device_id,
            reason,
            feedback: None,
            resume_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ZoneCapabilitySnapshot {
    #[serde(default)]
    pub eligible_device_ids: Vec<DeviceId>,
    #[serde(default)]
    pub supports_precise_sync: bool,
    #[serde(default)]
    pub has_remote_participants: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPathSource {
    pub rate_hz: u32,
    pub channels: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits_per_sample: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPath {
    pub execution_id: Uuid,
    pub source_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<AudioPathSource>,
    /// Endpoint providing the selected file. External URLs have no known device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_endpoint_id: Option<EndpointId>,
    /// PCM clock directly after decoding, before transport conversion (e.g. Opus).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoded_rate_hz: Option<u32>,
    pub mixing: bool,
    pub supply: ZoneTransportPreference,
    pub rate_hz: Option<u32>,
    pub channels: Option<u16>,
    pub outputs: Vec<AudioPathOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPathOutput {
    pub device_id: DeviceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_format: Option<super::request::OutputDeviceFormat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneSyncSnapshot {
    /// Populated on live queries only. Saved control-plane baselines omit the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_path: Option<Box<AudioPath>>,
    pub zone_id: ZoneId,
    pub snapshot_version: u64,
    #[serde(default)]
    pub transport_preference: ZoneTransportPreference,
    #[serde(default)]
    pub source_preference: ZoneSourcePreference,
    /// A committed or retiring execution still owns output. Independent of the saved preference.
    #[serde(default)]
    pub execution_active: bool,
    #[serde(default)]
    pub sync_failure: Option<PreciseSyncFailure>,
    pub sync_state: ZoneSyncState,
    #[serde(default)]
    pub participants: Vec<DeviceId>,
    #[serde(default)]
    pub excluded_devices: Vec<ExcludedDeviceInfo>,
    #[serde(default)]
    pub capability: ZoneCapabilitySnapshot,
    #[serde(default)]
    pub out_of_sync_devices: Vec<DeviceId>,
    #[serde(default)]
    pub max_deviation_ms: Option<u64>,
}

impl Default for ZoneSyncSnapshot {
    fn default() -> Self {
        Self {
            audio_path: None,
            zone_id: DEFAULT_ZONE_ID.to_string(),
            snapshot_version: 0,
            transport_preference: ZoneTransportPreference::Raw,
            source_preference: Default::default(),
            execution_active: false,
            sync_failure: None,
            sync_state: ZoneSyncState::Disabled,
            participants: Vec::new(),
            excluded_devices: Vec::new(),
            capability: ZoneCapabilitySnapshot::default(),
            out_of_sync_devices: Vec::new(),
            max_deviation_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneAuthoritySummary {
    pub zone_id: ZoneId,
    pub sync_state: ZoneSyncState,
    #[serde(default)]
    pub snapshot_version: Option<u64>,
    #[serde(default)]
    pub can_accept_controls: bool,
    #[serde(default)]
    pub is_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ZoneControlAuthorityState {
    Active { target: ZoneTarget },
    Frozen { last_target: Option<ZoneTarget> },
}

impl ZoneControlAuthorityState {
    pub fn target(&self) -> Option<&ZoneTarget> {
        match self {
            Self::Active { target } => Some(target),
            Self::Frozen { last_target } => last_target.as_ref(),
        }
    }

    pub fn local_zone_id(&self, local_endpoint_id: EndpointId) -> Option<&ZoneId> {
        self.target()
            .filter(|target| target.host_endpoint_id == local_endpoint_id)
            .map(|target| &target.zone_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneControlAuthoritySnapshot {
    /// Namespace of the local runtime summaries. The selected target may have
    /// a different host; those remote facts arrive through the Zone stream.
    #[serde(default)]
    pub local_endpoint_id: Option<EndpointId>,
    pub control_authority_revision: u64,
    pub authority: ZoneControlAuthorityState,
    #[serde(default)]
    pub summaries: Vec<ZoneAuthoritySummary>,
}

impl ZoneControlAuthoritySnapshot {
    pub fn local_zone_id(&self) -> Option<&ZoneId> {
        self.authority.local_zone_id(self.local_endpoint_id?)
    }

    pub fn active_local_zone_id(&self) -> Option<&ZoneId> {
        match self.authority {
            ZoneControlAuthorityState::Active { .. } => self.local_zone_id(),
            ZoneControlAuthorityState::Frozen { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneRosterEntry {
    pub id: ZoneId,
    pub name: String,
    #[serde(default)]
    pub devices: Vec<DeviceId>,
    #[serde(default)]
    pub sort_order: u32,
}

/// 全局 control-plane 只读聚合面。
///
/// 该 DTO 只承载 authority、roster-only zones 与 per-zone sync snapshots，
/// 不得重新并入 current-zone bridge、runtime freshness 或 `ZoneInfo` 播放态字段。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneControlPlaneSnapshot {
    #[serde(default)]
    pub authority: ZoneControlAuthoritySnapshot,
    #[serde(default)]
    pub zones: Vec<ZoneRosterEntry>,
    #[serde(default)]
    pub zone_sync_snapshots: Vec<ZoneSyncSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AuthorityLifecyclePhase {
    #[default]
    Unestablished,
    Active,
    Frozen,
    MissingAfterEstablished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ZoneLivenessState {
    #[default]
    Unknown,
    Alive,
    Tombstoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaybackSummaryCompleteness {
    #[default]
    Missing,
    Partial,
    Complete,
}

impl Default for ZoneControlAuthoritySnapshot {
    fn default() -> Self {
        Self {
            local_endpoint_id: None,
            control_authority_revision: 0,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        }
    }
}

/// 播放状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Buffering,
    Playing,
    Pausing,
    Paused,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaybackLoopMode {
    #[default]
    RepeatQueue,
    RepeatOne,
    OneShotQueue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PlaybackOrderMode {
    #[default]
    Sequential,
    Shuffle,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuePlaybackState {
    pub queue_id: MusicListId,
    #[serde(default)]
    pub order_mode: PlaybackOrderMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_entry_id: Option<MusicListEntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_entry_id: Option<MusicListEntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle_seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle_base_kind: Option<WorkingBaseKind>,
}

/// 播放位置
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackPosition {
    pub current_ms: u64,
    pub total_ms: u64,
    pub buffer_fill: f32,
}

/// Timing of the currently committed Precise execution. Its first media
/// position is visible before the scheduled presentation boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrecisePlaybackProgress {
    pub execution_id: Uuid,
    pub advancing: bool,
}

/// 设备状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeviceStatus {
    #[default]
    Disconnected,
    Connected,
    Opening,
    /// 远端设备正在恢复中（Zone 检测到设备重新上线但尚未确认同步成功）
    Recovering,
    Ready,
    Playing,
    Error,
}

/// 区域信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneInfo {
    pub id: ZoneId,
    pub name: String,
    pub playback_state: PlaybackState,
    pub current_track: Option<TrackInfo>,
    pub volume: f32,
    pub devices: Vec<DeviceId>,
    /// Last known names for this Zone's current outputs, keyed by full device ID.
    #[serde(default)]
    pub output_device_names: HashMap<DeviceId, String>,
    /// 排序顺序（数值越小越靠前）
    #[serde(default)]
    pub sort_order: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveZoneInfoResult {
    pub info: ZoneInfo,
    pub runtime_fresh: bool,
}

/// 音轨信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackInfo {
    pub id: TrackId,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub bit_depth: BitDepth,
    pub channels: u8,
    /// Original source evidence belongs to the loaded track, not the output
    /// session. Only the current playback snapshot publishes it.
    #[serde(skip)]
    pub source_format: Option<AudioPathSource>,
}

impl Default for TrackInfo {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            title: String::new(),
            artist: None,
            album: None,
            duration_ms: 0,
            sample_rate: 44100,
            bit_depth: BitDepth::Bit16,
            channels: 2,
            source_format: None,
        }
    }
}

/// 设备信息（运行时）
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub device_type: String,
    pub sample_rate: u32,
    pub delay_ms: f32,
    pub status: DeviceStatus,
}

/// 解码状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DecodingState {
    #[default]
    Idle,
    Loading,
    Decoding,
    Finished,
    Error,
}

/// 缓冲状态
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BufferStatus {
    pub buffered_ms: u64,
    pub buffer_fill: f32,
}

/// 响度信息（从数据库读取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoudnessInfo {
    pub integrated_loudness: f32,
    pub loudness_range: f32,
    pub true_peak: f32,
    pub gain_db: f32,
}

impl Default for LoudnessInfo {
    fn default() -> Self {
        Self {
            integrated_loudness: -14.0,
            loudness_range: 0.0,
            true_peak: 0.0,
            gain_db: 0.0,
        }
    }
}

/// 播放器配置（需要持久化）
///
/// `current_zone_id` 字段已在 authority-first 替换中删除（Task 3 cutover）。
/// 远端 Zone 记录只属于本端导航，不恢复旧的全局 current_zone_id。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlayerConfig {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    _legacy: Option<serde_json::Value>,
    #[serde(default)]
    pub joined_zones: Vec<JoinedZoneTarget>,
    #[serde(default)]
    pub browse_queues: Vec<ZoneQueueRef>,
    #[serde(default)]
    pub provider_zone_consents: Vec<ZoneProviderConsent>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub zone_peer_policies: std::collections::HashMap<crate::EndpointId, (u64, super::zone_control::ZonePeerPolicy)>,
}

/// Zone配置（需要持久化）
#[derive(Debug, Clone, Serialize)]
pub struct ZoneConfig {
    pub id: ZoneId,
    pub name: String,
    pub device_ids: Vec<DeviceId>,
    /// 最近观察到的当前输出成员显示名，键为 Zone 主机视角的完整设备 ID。
    #[serde(default)]
    pub output_device_names: HashMap<DeviceId, String>,
    /// Per-Zone mix levels by configured output ID. Missing entries play at 100%.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub output_levels: HashMap<DeviceId, u8>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub output_channels: ZoneOutputChannels,
    /// 已证明的远端成员关系；启动时仅作为 inactive 持久事实装载。
    #[serde(default)]
    pub remote_device_relations: Vec<RemoteZoneDeviceRelation>,
    #[serde(default)]
    pub collaboration: ZoneCollaborationConfig,
    #[serde(default)]
    pub transport_preference: ZoneTransportPreference,
    #[serde(default)]
    pub source_preference: ZoneSourcePreference,
    #[serde(default)]
    pub mixing: super::audio_input::ZoneMixingSettings,
    pub volume: f32,
    #[serde(default)]
    pub loop_mode: PlaybackLoopMode,
    pub playback_position: Option<PlaybackPosition>,
    pub playback_state: PlaybackState,
    /// explicit queue 当前播放条目光标
    #[serde(default)]
    pub play_cursor: Option<PlayCursor>,
    #[serde(default)]
    pub workspace_state: Option<PersistedZoneWorkspaceState>,
    /// 排序顺序（数值越小越靠前，用于保证每次启动后 zone 顺序一致）
    pub sort_order: u32,
    /// 手动延迟补偿（ms），叠加到自动计算的 buffer_ms 中
    #[serde(default)]
    pub manual_delay_ms: f64,
}

impl ZoneConfig {
    pub fn remove_output_metadata(&mut self, device_id: &str) {
        self.output_device_names.remove(device_id);
        self.output_levels.remove(device_id);
        self.output_channels.remove(device_id);
    }

    /// Configured membership, including remote relations that are not connected.
    /// This roster grants neither runtime admission nor permission to play.
    pub fn member_device_ids(&self) -> Vec<DeviceId> {
        let mut devices = self.device_ids.clone();
        if self.id != DEFAULT_ZONE_ID {
            for relation in &self.remote_device_relations {
                if !devices.contains(&relation.stable_device_id) {
                    devices.push(relation.stable_device_id.clone());
                }
            }
        }
        devices
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoneConfigSerde {
    id: ZoneId,
    name: String,
    device_ids: Vec<DeviceId>,
    #[serde(default)]
    output_device_names: HashMap<DeviceId, String>,
    #[serde(default)]
    output_levels: HashMap<DeviceId, u8>,
    #[serde(default)]
    output_channels: ZoneOutputChannels,
    #[serde(default)]
    remote_device_relations: Vec<RemoteZoneDeviceRelation>,
    #[serde(default)]
    collaboration: ZoneCollaborationConfig,
    #[serde(default)]
    transport_preference: Option<ZoneTransportPreference>,
    #[serde(default)]
    source_preference: ZoneSourcePreference,
    #[serde(default)]
    configured_sync_mode: Option<LegacySyncMode>,
    #[serde(default)]
    mixing: super::audio_input::ZoneMixingSettings,
    volume: f32,
    #[serde(default)]
    loop_mode: Option<PlaybackLoopMode>,
    playback_position: Option<PlaybackPosition>,
    playback_state: PlaybackState,
    #[serde(default)]
    play_cursor: Option<PlayCursor>,
    #[serde(default)]
    workspace_state: Option<PersistedZoneWorkspaceState>,
    sort_order: u32,
    #[serde(default)]
    manual_delay_ms: f64,
}

impl<'de> Deserialize<'de> for ZoneConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut raw = ZoneConfigSerde::deserialize(deserializer)?;
        for relation in &mut raw.remote_device_relations {
            if relation.membership != RemoteOutputMembership::Legacy {
                continue;
            }
            if let Some(member) = raw
                .collaboration
                .members
                .iter()
                .find(|member| member.endpoint_id == relation.owner_endpoint_id)
                && raw.collaboration.joins.iter().any(|join| {
                    join.request.status == super::zone_control::ZoneJoinStatus::Committed
                        && join.request.client_endpoint_id == member.endpoint_id
                        && join.relationship_epoch == member.relationship_epoch
                        && (join.expected_member_id == Some(member.membership_id)
                            || join.request.request_id == member.membership_id)
                        && join.request.output.as_ref().is_some_and(|output| {
                            relation.stable_device_id == format!("remote:{}:{}", member.endpoint_id, output.device_id)
                                && relation.share_revision == output.share_revision
                        })
                })
            {
                relation.membership = RemoteOutputMembership::Member {
                    membership_id: member.membership_id,
                };
            }
        }
        let transport_preference = if raw.id == DEFAULT_ZONE_ID {
            ZoneTransportPreference::Raw
        } else {
            raw.transport_preference.unwrap_or(match raw.configured_sync_mode {
                Some(LegacySyncMode::Precise) => ZoneTransportPreference::Pcm,
                Some(LegacySyncMode::DirectRead) | None => ZoneTransportPreference::Raw,
            })
        };
        Ok(Self {
            id: raw.id,
            name: raw.name,
            device_ids: raw.device_ids,
            output_device_names: raw.output_device_names,
            output_levels: raw.output_levels,
            output_channels: raw.output_channels,
            remote_device_relations: raw.remote_device_relations,
            collaboration: raw.collaboration,
            transport_preference,
            source_preference: raw.source_preference,
            mixing: raw.mixing,
            volume: raw.volume,
            loop_mode: raw.loop_mode.unwrap_or_default(),
            playback_position: raw.playback_position,
            playback_state: raw.playback_state,
            play_cursor: raw.play_cursor,
            workspace_state: raw.workspace_state,
            sort_order: raw.sort_order,
            manual_delay_ms: raw.manual_delay_ms,
        })
    }
}

/// 音频输出质量配置（统一所有平台的音质表示）
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct AudioQuality {
    /// 采样率（Hz），如 44100, 48000, 96000, 192000
    pub sample_rate: u32,
    /// 通道数，1=单声道, 2=立体声
    pub channels: u16,
    /// 位深，如 16, 24, 32, 64
    pub bit_depth: u16,
}

impl std::fmt::Display for AudioQuality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rate_str = if self.sample_rate % 1000 == 0 {
            format!("{}kHz", self.sample_rate / 1000)
        } else {
            format!("{:.1}kHz", self.sample_rate as f64 / 1000.0)
        };
        let ch = match self.channels {
            1 => "单声道".to_string(),
            2 => "立体声".to_string(),
            n => format!("{}ch", n),
        };
        write!(f, "{}/{}bit/{}", rate_str, self.bit_depth, ch)
    }
}

/// 设备配置（需要持久化）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LocalShareIntent {
    #[default]
    Private,
    Shared,
}

/// 自动恢复关系的不可预测代际票据。
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub struct ResumeEpochToken([u8; 32]);

impl ResumeEpochToken {
    pub fn generate() -> Self {
        use rand::TryRngCore;

        loop {
            let mut bytes = [0_u8; 32];
            rand::rngs::OsRng
                .try_fill_bytes(&mut bytes)
                .expect("operating system CSPRNG unavailable");
            if bytes.ct_eq(&[0_u8; 32]).unwrap_u8() == 0 {
                return Self(bytes);
            }
        }
    }

    pub fn matches(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for ResumeEpochToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResumeEpochToken([REDACTED])")
    }
}

impl PartialEq for ResumeEpochToken {
    fn eq(&self, other: &Self) -> bool {
        self.matches(other)
    }
}

impl Eq for ResumeEpochToken {}

impl<'de> Deserialize<'de> for ResumeEpochToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let bytes = <Vec<u8>>::deserialize(deserializer)?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("resume epoch token must contain exactly 32 bytes"))?;
        if bytes.ct_eq(&[0_u8; 32]).into() {
            return Err(serde::de::Error::custom("resume epoch token must not be empty"));
        }
        Ok(Self(bytes))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CleanupGeneration(u64);

impl CleanupGeneration {
    pub const fn initial() -> Self {
        Self(1)
    }

    pub const fn new(value: u64) -> Option<Self> {
        if value == 0 { None } else { Some(Self(value)) }
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

impl<'de> Deserialize<'de> for CleanupGeneration {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = u64::deserialize(deserializer)?;
        if value == 0 {
            return Err(serde::de::Error::custom("cleanup generation must be non-zero"));
        }
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceRestoreQuarantineReason {
    PartialOwnerFields,
    InvalidResumeEpochToken,
    InvalidShareRevision,
    ObservedRevisionAhead,
    GenerationOverflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceRestoreState {
    Valid,
    Quarantined { reason: DeviceRestoreQuarantineReason },
}

/// Whether removing a client membership must also remove this output.
/// Missing fields in saved relations remain unresolved until a proven join or
/// the next device admission supplies the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RemoteOutputMembership {
    #[default]
    Legacy,
    Independent,
    Member {
        membership_id: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteZoneDeviceRelation {
    #[serde(default)]
    pub membership: RemoteOutputMembership,
    pub stable_device_id: DeviceId,
    pub owner_endpoint_id: EndpointId,
    pub share_revision: u64,
    pub resume_epoch_token: ResumeEpochToken,
    pub captured_grant_epoch: u64,
}

/// 设备配置（需要持久化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfigPersist {
    pub id: DeviceId,
    pub name: String,
    /// 用户自定义昵称
    #[serde(default)]
    pub nickname: Option<String>,
    pub delay_ms: f32,
    pub enabled: bool,
    #[serde(default)]
    pub direct: bool,
    /// 音量控制模式
    #[serde(default)]
    pub volume_mode: VolumeMode,
    pub volume_settings: VolumeSettings,
    /// 用户选择的音质配置（None 表示使用系统默认）
    #[serde(default)]
    pub selected_quality: Option<AudioQuality>,
    pub share_intent: LocalShareIntent,
    pub allow_auto_restore: bool,
    /// 本机输出：使用方需要让本机加入 Zone。
    #[serde(default = "default_zone_join_policy")]
    pub require_zone_membership: bool,
    /// 远端输出：允许提供方自动加入本机承载的 Zone。
    #[serde(default = "default_zone_join_policy")]
    pub allow_provider_join_zone: bool,
    pub auto_restore_disable_pending: bool,
    pub share_revision: u64,
    pub resume_epoch_token: ResumeEpochToken,
    pub runtime_cleanup_pending: Option<CleanupGeneration>,
    pub restore_state: DeviceRestoreState,
}

impl DeviceConfigPersist {
    pub fn default_for_device(id: DeviceId) -> Self {
        Self {
            name: id.clone(),
            id,
            nickname: None,
            delay_ms: 0.0,
            enabled: true,
            direct: false,
            volume_mode: VolumeMode::Level,
            volume_settings: Default::default(),
            selected_quality: None,
            share_intent: LocalShareIntent::Private,
            allow_auto_restore: false,
            require_zone_membership: true,
            allow_provider_join_zone: true,
            auto_restore_disable_pending: false,
            share_revision: 1,
            resume_epoch_token: ResumeEpochToken::generate(),
            runtime_cleanup_pending: None,
            restore_state: DeviceRestoreState::Valid,
        }
    }
}

fn default_zone_join_policy() -> bool {
    true
}

/// 设备占用状态（跨客户端使用权互斥锁，owner 视角）
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeviceOccupancy {
    #[default]
    Free,
    OccupiedSelf,
    OccupiedOther {
        owner_endpoint: EndpointId,
        owner_display_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim_request_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_at_ms: Option<i64>,
    },
}

impl DeviceOccupancy {
    /// Resolve the wire value, which is relative to the physical output owner.
    pub fn occupant_endpoint(&self, device_owner: EndpointId) -> Option<EndpointId> {
        match self {
            Self::Free => None,
            Self::OccupiedSelf => Some(device_owner),
            Self::OccupiedOther { owner_endpoint, .. } => Some(*owner_endpoint),
        }
    }

    pub fn is_occupied_by_other(&self, device_owner: EndpointId, viewer: EndpointId) -> bool {
        self.occupant_endpoint(device_owner)
            .is_some_and(|owner| owner != viewer)
    }
}

/// 音量控制模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VolumeMode {
    /// 电平模式：通过软件音量调节（rodio 内部增益）
    #[default]
    Level,
    /// 系统模式：通过操作系统的系统音量调节
    System,
}

/// 可序列化的音频设备信息（用于前端展示和网络传输）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OutputRoutePolicySnapshot {
    /// 仅属于输出路由事实，不复用权限或会话 revision。
    pub version: u64,
    pub headphones_disconnected: bool,
}

/// 可序列化的音频设备信息（用于前端展示和网络传输）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioDeviceInfoSerializable {
    pub id: DeviceId,
    pub name: String,
    /// 用户自定义昵称（优先显示）
    #[serde(default)]
    pub nickname: Option<String>,
    pub device_type: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub is_default: bool,
    /// 设备是否启用
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub status: DeviceStatus,
    #[serde(default)]
    pub occupancy: DeviceOccupancy,
    #[serde(default)]
    pub direct_capable: bool,
    /// 延迟补偿（毫秒）
    #[serde(default)]
    pub delay_ms: f32,
    /// 音量控制模式
    #[serde(default)]
    pub volume_mode: VolumeMode,
    /// 设备当前所属的 Zone ID（设备绑定 / 本地查看上下文），不是全局 control-plane owner。
    pub current_zone_id: ZoneId,
    /// 设备支持的音质选项列表（去重合并后，按品质降序排列）
    #[serde(default)]
    pub supported_qualities: Vec<AudioQuality>,
    /// 当前选择的音质（None 表示使用系统默认；独占模式设备可修改）
    #[serde(default)]
    pub selected_quality: Option<AudioQuality>,
    #[serde(default)]
    pub direct: bool,
    /// 公开 binding generation / freshness stamp。
    /// 本地 non-default 设备在普通 refresh 中保持稳定，只在 owner 侧真实 runtime rebind / actor 重建后轮换。
    /// Android `__default__` 上该值等于同一次默认投影快照的 `projection_instance_id`。
    #[serde(default)]
    pub device_instance_id: Option<String>,
    /// 远程设备所属的端点 ID（None = 本地设备）
    #[serde(default)]
    pub endpoint_id: Option<PublicKey>,
    /// 本次候选投影的 owner 在线事实；不覆盖设备执行状态或已添加成员。
    /// 缺少该字段的远端缓存不能作为当前可选候选。
    #[serde(default)]
    pub candidate_online: Option<bool>,
    /// None 表示该 owner 未交付路由事实，不能证明耳机已恢复。
    #[serde(default)]
    pub output_route_policy: Option<OutputRoutePolicySnapshot>,
    /// 远程设备所属的客户端显示名称
    #[serde(default)]
    pub client_name: Option<String>,
    /// 设备快照所属 owner epoch，仅远程设备使用。
    #[serde(default)]
    pub owner_epoch: Option<u64>,
    /// 当前占用者的显示名称（仅 `OccupiedOther` 时使用）
    #[serde(default)]
    pub remote_owner: Option<String>,
    /// 当前 UI 是否允许发起 claim/release 操作
    #[serde(default = "default_true")]
    pub claim_allowed: bool,
    #[serde(default)]
    pub share_intent: LocalShareIntent,
    #[serde(default)]
    pub allow_auto_restore: bool,
    #[serde(default)]
    pub auto_restore_disable_pending: bool,
    #[serde(default)]
    pub share_revision: u64,
    #[serde(default)]
    pub revocation_state: DeviceRevocationState,
    #[serde(default)]
    pub restore_state: Option<DeviceRestoreState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DeviceRevocationState {
    #[default]
    Idle,
    Revoking,
}

fn default_true() -> bool {
    true
}

/// 精确同步延迟 owner 投影：明确区分 zone 级手动延迟和设备级延迟的归属。
///
/// 虽然该类型是为 R10 precise sync 收口引入，但这里表达的是底层延迟 owner 边界，
/// 不限定于某一种 sync mode。
///
/// - `zone_manual_delay_ms`：zone 级手动延迟（来自 `ZoneConfig.manual_delay_ms`），
///   由 zone 配置写路径修改，set_device_delay 不得触及。
/// - `device_delay_ms`：设备级延迟补偿（来自 `DeviceConfigPersist.delay_ms`），
///   由 set_device_delay 修改，与 zone 延迟相互独立。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreciseSyncDelayOwnerProjection {
    /// 保持 `f64`，与 `ZoneConfig.manual_delay_ms` 的来源类型一致。
    pub zone_manual_delay_ms: f64,
    /// 保持 `f32`，与 `DeviceConfigPersist.delay_ms` / `AudioDeviceInfoSerializable.delay_ms` 一致。
    pub device_delay_ms: f32,
}

impl AudioDeviceInfoSerializable {
    pub fn visible_as_zone_candidate(&self) -> bool {
        self.endpoint_id.is_none() || self.candidate_online == Some(true)
    }

    pub fn is_unavailable_remote_default_output(&self) -> bool {
        self.endpoint_id.is_some()
            && self.device_instance_id.is_none()
            && self.share_intent == LocalShareIntent::Shared
            && self
                .id
                .strip_prefix("remote:")
                .and_then(|id| id.split_once(':'))
                .is_some_and(|(_, stable_id)| stable_id == DEFAULT_DEVICE_ID)
    }

    /// 投影该设备与给定 zone 的延迟 owner 边界，用于验证两者相互独立。
    pub fn precise_sync_delay_owner_projection(&self, zone: &ZoneConfig) -> PreciseSyncDelayOwnerProjection {
        PreciseSyncDelayOwnerProjection {
            zone_manual_delay_ms: zone.manual_delay_ms,
            device_delay_ms: self.delay_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::{
        AudioDeviceInfoSerializable, CleanupGeneration, ExcludedDeviceInfo, ExclusionReason, PlaybackLoopMode,
        PlaybackOrderMode, PlaybackState, PlayerConfig, PlayerState, QueuePlaybackState, RemoteZoneDeviceRelation,
        ResumeEpochToken, ZoneAuthoritySummary, ZoneCapabilitySnapshot, ZoneConfig, ZoneControlAuthoritySnapshot,
        ZoneControlAuthorityState, ZoneControlPlaneSnapshot, ZoneInfo, ZoneRosterEntry, ZoneSyncSnapshot,
        ZoneSyncState, ZoneTransportPreference,
    };
    use crate::structs::playlist_order::{PersistedZoneWorkspaceState, QueueWorkingOrderSummary, WorkingBaseKind};

    #[test]
    fn cli_output_occupancy_is_relative_to_the_viewer() {
        use super::DeviceOccupancy;
        let viewer = iroh::SecretKey::from([1; 32]).public();
        let remote = iroh::SecretKey::from([2; 32]).public();
        let claimed = |owner_endpoint| DeviceOccupancy::OccupiedOther {
            owner_endpoint,
            owner_display_name: "Owner".into(),
            claim_request_id: None,
            claimed_at_ms: None,
        };
        for (occupancy, device_owner, expected) in [
            (DeviceOccupancy::Free, remote, false),
            (DeviceOccupancy::OccupiedSelf, viewer, false),
            (DeviceOccupancy::OccupiedSelf, remote, true),
            (claimed(viewer), remote, false),
            (claimed(remote), viewer, true),
        ] {
            assert_eq!(occupancy.is_occupied_by_other(device_owner, viewer), expected);
        }
    }

    #[test]
    fn output_route_ux_device_wire_preserves_route_policy_and_online_projection() {
        let policy = json!({"version": 7, "headphones_disconnected": true});
        let device: AudioDeviceInfoSerializable = serde_json::from_value(json!({
            "id": "speaker", "name": "Speaker", "device_type": "Speaker",
            "sample_rate": null, "channels": null, "is_default": true,
            "status": "Connected", "current_zone_id": "",
            "output_route_policy": policy, "candidate_online": false
        }))
        .expect("device wire");
        let encoded = serde_json::to_value(device).expect("device wire roundtrip");
        assert_eq!(encoded.get("output_route_policy"), Some(&policy));
        assert_eq!(encoded.get("candidate_online"), Some(&json!(false)));
    }

    #[test]
    fn resume_epoch_token_debug_is_redacted() {
        let token = ResumeEpochToken::generate();
        assert_eq!(format!("{token:?}"), "ResumeEpochToken([REDACTED])");
        assert!(!token.matches(&ResumeEpochToken::generate()));
        let encoded = serde_json::to_value(&token).unwrap();
        assert_eq!(encoded.as_array().unwrap().len(), 32);
        assert!(serde_json::from_value::<ResumeEpochToken>(json!([1, 2, 3])).is_err());
        assert!(serde_json::from_value::<ResumeEpochToken>(serde_json::to_value(vec![0_u8; 32]).unwrap()).is_err());

        let _relation = RemoteZoneDeviceRelation {
            membership: Default::default(),
            stable_device_id: "remote:device".to_string(),
            owner_endpoint_id: iroh::SecretKey::generate().public(),
            share_revision: 1,
            resume_epoch_token: token,
            captured_grant_epoch: 1,
        };
    }

    #[test]
    fn cleanup_generation_checked_advance_rejects_zero_and_overflow() {
        assert!(serde_json::from_value::<CleanupGeneration>(json!(0)).is_err());
        assert_eq!(CleanupGeneration::new(0), None);
        assert_eq!(CleanupGeneration::new(7).unwrap().get(), 7);
        assert_eq!(CleanupGeneration::initial().checked_next(), Some(CleanupGeneration(2)));
        assert_eq!(CleanupGeneration(u64::MAX).checked_next(), None);
    }

    #[test]
    fn audio_device_public_wire_redacts_cleanup_generation() {
        let device: AudioDeviceInfoSerializable = serde_json::from_value(json!({
            "id": "speaker-a",
            "name": "Speaker A",
            "device_type": "Speaker",
            "sample_rate": null,
            "channels": null,
            "is_default": false,
            "status": "Connected",
            "current_zone_id": "",
            "revocation_state": "Revoking",
            "runtime_cleanup_pending": 987654321
        }))
        .expect("deserialize typed public device");

        let value = serde_json::to_value(device).expect("serialize typed public device");
        let wire = serde_json::to_string(&value).expect("encode typed public device");
        assert!(value.get("runtime_cleanup_pending").is_none());
        assert_eq!(value.get("revocation_state"), Some(&json!("Revoking")));
        assert!(!wire.contains("987654321"));
        assert!(!wire.contains("CleanupGeneration"));
    }

    #[test]
    fn audio_device_public_wire_defaults_revocation_state_and_ignores_unknown_fields() {
        let device: AudioDeviceInfoSerializable = serde_json::from_value(json!({
            "id": "speaker-b",
            "name": "Speaker B",
            "device_type": "Speaker",
            "sample_rate": null,
            "channels": null,
            "is_default": false,
            "status": "Connected",
            "current_zone_id": "",
            "future_server_field": {"ignored": true}
        }))
        .expect("deserialize public device with missing revocation state and unknown field");

        let value = serde_json::to_value(device).expect("serialize default public device");
        assert_eq!(value.get("revocation_state"), Some(&json!("Idle")));
        assert!(value.get("future_server_field").is_none());
        assert!(value.get("runtime_cleanup_pending").is_none());
    }

    #[test]
    fn player_config_no_longer_round_trips_current_zone_id() {
        // After Task 3 cutover, PlayerConfig is empty and must not serialize current_zone_id.
        let config = PlayerConfig::default();
        let value = serde_json::to_value(&config).unwrap();
        assert!(
            value.get("current_zone_id").is_none(),
            "PlayerConfig must not contain current_zone_id"
        );

        let roundtrip: PlayerConfig = serde_json::from_value(value).unwrap();
        // Round-trip succeeds.
        let _ = roundtrip;
    }

    #[test]
    fn player_config_accepts_legacy_json_without_crashing() {
        // Old player.json files with current_zone_id must not crash deserialization.
        let legacy = json!({ "current_zone_id": "zone-legacy" });
        let config: PlayerConfig = serde_json::from_value(legacy).unwrap();
        // The struct is empty; the legacy field is silently ignored.
        let value = serde_json::to_value(&config).unwrap();
        assert!(value.get("current_zone_id").is_none());
    }

    #[test]
    fn audio_device_info_direct_capable_defaults_to_false() {
        let value = json!({
            "id": "device-1",
            "name": "Device 1",
            "device_type": "Speaker",
            "sample_rate": null,
            "channels": 2,
            "is_default": false,
            "status": "Connected",
            "current_zone_id": "default"
        });

        let device: AudioDeviceInfoSerializable = serde_json::from_value(value).unwrap();
        assert!(!device.direct_capable);
    }

    #[test]
    fn player_state_defaults_to_no_working_order_summary() {
        let state = PlayerState::default();
        assert_eq!(state.active_working_order, None);

        let value = serde_json::to_value(&state).unwrap();
        let removed_key = format!("active_playlist_{}_view", "order");
        assert!(value.get(removed_key).is_none());
        assert!(value.get("active_working_order").is_none());

        let summary = QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            ..Default::default()
        };
        let seeded = PlayerState::new().with_active_working_order(summary.clone());
        assert_eq!(seeded.active_working_order, Some(summary));
    }

    #[test]
    fn player_state_bootstrap_binding_fields_round_trip() {
        let state = PlayerState {
            control_authority_publication_revision: Some(17),
            zone_sync_snapshot_version: Some(23),
            ..PlayerState::new()
        };

        let value = serde_json::to_value(&state).expect("serialize bootstrap-bound player state");
        let roundtrip: PlayerState = serde_json::from_value(value).expect("deserialize bootstrap-bound player state");

        assert_eq!(roundtrip.control_authority_publication_revision, Some(17));
        assert_eq!(roundtrip.zone_sync_snapshot_version, Some(23));
    }

    #[test]
    fn player_state_bootstrap_binding_fields_default_to_none() {
        let state: PlayerState = serde_json::from_value(json!({
            "zone_id": "zone-a",
            "music_list_id": null,
            "playback_state": null,
            "playback_position": null,
            "volume": null,
            "music_id": null,
            "cover_hash": null,
            "title": null,
            "alias": null,
            "artist": null,
            "album": null,
            "quality": null
        }))
        .expect("deserialize legacy unbound player state");

        assert_eq!(state.control_authority_publication_revision, None);
        assert_eq!(state.zone_sync_snapshot_version, None);
        let value = serde_json::to_value(state).expect("serialize unbound player state");
        assert!(value.get("control_authority_publication_revision").is_none());
        assert!(value.get("zone_sync_snapshot_version").is_none());
    }

    #[test]
    fn queue_playback_state_roundtrips_shuffle_binding() {
        let state = QueuePlaybackState {
            queue_id: "queue-a".to_string(),
            order_mode: PlaybackOrderMode::Shuffle,
            current_entry_id: Some(Uuid::nil().into()),
            last_entry_id: Some(Uuid::from_u128(1).into()),
            shuffle_seed: Some(42),
            shuffle_base_kind: Some(WorkingBaseKind::SortedBaseline),
        };

        let value = serde_json::to_value(&state).unwrap();
        let roundtrip: QueuePlaybackState = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip, state);
    }

    #[test]
    fn player_state_serializes_loop_mode_and_order_mode_separately() {
        let state = PlayerState::new()
            .with_loop_mode(PlaybackLoopMode::RepeatOne)
            .with_playback_order_mode(PlaybackOrderMode::Shuffle);

        let value = serde_json::to_value(&state).unwrap();

        assert_eq!(value.get("loop_mode").and_then(|v| v.as_str()), Some("RepeatOne"));
        assert_eq!(
            value.get("playback_order_mode").and_then(|v| v.as_str()),
            Some("Shuffle")
        );
        assert!(value.get("play_mode").is_none());
    }

    #[test]
    fn zone_shared_membership_legacy_config_has_no_implicit_members() {
        let payload = json!({
            "id": "zone-a",
            "name": "Zone A",
            "device_ids": [],
            "volume": 1.0,
            "playback_position": null,
            "playback_state": "Stopped",
            "sort_order": 0
        });
        let config: ZoneConfig = serde_json::from_value(payload).unwrap();
        let saved = serde_json::to_value(config).unwrap();
        assert_eq!(saved["collaboration"]["members"], json!([]));
        assert_eq!(saved["collaboration"]["revision"], json!(0));

        let mut old_device =
            serde_json::to_value(super::DeviceConfigPersist::default_for_device("device-a".to_owned())).unwrap();
        old_device.as_object_mut().unwrap().remove("require_zone_membership");
        old_device.as_object_mut().unwrap().remove("allow_provider_join_zone");
        let restored: super::DeviceConfigPersist = serde_json::from_value(old_device).unwrap();
        let saved = serde_json::to_value(restored).unwrap();
        assert_eq!(saved["require_zone_membership"], json!(true));
        assert_eq!(saved["allow_provider_join_zone"], json!(true));
    }

    #[test]
    fn zone_transport_migration_preserves_room_settings_and_rewrites_once() {
        for (id, old, new, expected) in [
            ("room", None, None, "raw"),
            ("room", Some("DirectRead"), None, "raw"),
            ("room", Some("Precise"), None, "pcm"),
            ("room", Some("Precise"), Some("opus"), "opus"),
            (super::DEFAULT_ZONE_ID, Some("Precise"), None, "raw"),
            (super::DEFAULT_ZONE_ID, None, Some("pcm"), "raw"),
            (super::DEFAULT_ZONE_ID, None, Some("opus"), "raw"),
        ] {
            let mut saved = json!({
                "id": id, "name": "Room", "device_ids": ["speaker"],
                "volume": 0.5, "playback_position": null, "playback_state": "Paused",
                "sort_order": 2, "manual_delay_ms": 12.0,
                "mixing": { "enabled": true, "background_percent": 37, "latency_limit": { "milliseconds": 180 } }
            });
            if let Some(old) = old {
                saved["configured_sync_mode"] = json!(old);
            }
            if let Some(new) = new {
                saved["transport_preference"] = json!(new);
            }
            let config: ZoneConfig = serde_json::from_value(saved).unwrap();
            let rewritten = serde_json::to_value(config).unwrap();
            assert_eq!(rewritten["transport_preference"], expected);
            assert!(rewritten.get("configured_sync_mode").is_none());
            assert_eq!(
                rewritten["mixing"],
                json!({ "background_percent": 37, "latency_limit": { "milliseconds": 180 } })
            );
            assert_eq!(rewritten["device_ids"], json!(["speaker"]));
            assert_eq!(rewritten["playback_state"], "Paused");
            assert_eq!(rewritten["manual_delay_ms"], 12.0);
            let again: ZoneConfig = serde_json::from_value(rewritten.clone()).unwrap();
            assert_eq!(serde_json::to_value(again).unwrap(), rewritten);
        }
    }

    #[test]
    fn zone_config_roundtrips_workspace_state() {
        let config = ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: "zone-a".to_string(),
            name: "Zone A".to_string(),
            device_ids: vec!["device-a".to_string()],
            remote_device_relations: Vec::new(),
            collaboration: Default::default(),
            transport_preference: ZoneTransportPreference::Raw,
            source_preference: Default::default(),
            volume: 0.8,
            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_position: None,
            playback_state: PlaybackState::Paused,
            play_cursor: None,
            workspace_state: Some(PersistedZoneWorkspaceState {
                revision: 0,
                zone_id: "zone-a".to_string(),
                items: Vec::new(),
                current_queue_id: Some("queue-a".to_string()),
                last_active_queue_id: Some("queue-a".to_string()),
            }),
            sort_order: 3,
            manual_delay_ms: 0.0,
        };

        let value = serde_json::to_value(&config).unwrap();
        let roundtrip: ZoneConfig = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip.workspace_state, config.workspace_state);
    }

    #[test]
    fn zone_info_without_output_names_defaults_to_unknown() {
        let info: ZoneInfo = serde_json::from_value(json!({
            "id": "zone-a", "name": "Room", "playback_state": "Stopped", "current_track": null,
            "volume": 1.0, "devices": ["speaker"], "sort_order": 0
        }))
        .unwrap();
        assert!(info.output_device_names.is_empty());
    }

    #[test]
    fn zone_config_missing_workspace_state_defaults_to_none() {
        let payload = json!({
            "id": "zone-a",
            "name": "Zone A",
            "device_ids": [],
            "volume": 1.0,
            "loop_mode": "RepeatQueue",
            "playback_position": null,
            "playback_state": "Stopped",
            "play_cursor": null,
            "sort_order": 0
        });

        let config: ZoneConfig = serde_json::from_value(payload).unwrap();

        assert_eq!(config.loop_mode, PlaybackLoopMode::RepeatQueue);
        assert_eq!(config.transport_preference, ZoneTransportPreference::Raw);
        assert_eq!(config.workspace_state, None);
        assert!(config.output_device_names.is_empty());
    }

    #[test]
    fn zone_config_legacy_play_mode_field_is_rejected() {
        let payload = json!({
            "id": "zone-a",
            "name": "Zone A",
            "device_ids": [],
            "volume": 1.0,
            "play_mode": "RepeatOne",
            "playback_position": null,
            "playback_state": "Stopped",
            "play_cursor": null,
            "sort_order": 0
        });

        let error = serde_json::from_value::<ZoneConfig>(payload).unwrap_err();

        assert!(error.to_string().contains("unknown field `play_mode`"));
    }

    #[test]
    fn zone_config_legacy_shuffle_play_mode_field_is_rejected() {
        let payload = json!({
            "id": "zone-a",
            "name": "Zone A",
            "device_ids": [],
            "volume": 1.0,
            "play_mode": "ShuffleRepeat",
            "playback_position": null,
            "playback_state": "Stopped",
            "play_cursor": null,
            "sort_order": 0
        });

        let error = serde_json::from_value::<ZoneConfig>(payload).unwrap_err();

        assert!(error.to_string().contains("unknown field `play_mode`"));
    }

    #[test]
    fn zone_sync_snapshot_round_trips_with_snapshot_version() {
        let snapshot = ZoneSyncSnapshot {
            audio_path: None,
            zone_id: "zone-a".to_string(),
            snapshot_version: 7,
            transport_preference: ZoneTransportPreference::Pcm,
            source_preference: Default::default(),
            execution_active: true,
            sync_failure: None,
            sync_state: ZoneSyncState::Locked,
            participants: vec!["device-a".to_string()],
            excluded_devices: Vec::new(),
            capability: ZoneCapabilitySnapshot::default(),
            out_of_sync_devices: Vec::new(),
            max_deviation_ms: Some(12),
        };

        let roundtrip: ZoneSyncSnapshot = serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();

        assert_eq!(roundtrip.snapshot_version, 7);
    }

    #[test]
    fn zone_sync_snapshot_round_trips_with_capability_snapshot() {
        let snapshot = ZoneSyncSnapshot {
            audio_path: None,
            zone_id: "zone-a".to_string(),
            snapshot_version: 1,
            transport_preference: ZoneTransportPreference::Raw,
            source_preference: Default::default(),
            execution_active: true,
            sync_failure: None,
            sync_state: ZoneSyncState::Disabled,
            participants: vec!["device-a".to_string()],
            excluded_devices: vec![ExcludedDeviceInfo {
                device_id: "device-b".to_string(),
                reason: ExclusionReason::Unavailable,
                feedback: Some(super::OutputFeedback::HeadphonesDisconnected),
                resume_version: Some(10),
            }],
            capability: ZoneCapabilitySnapshot {
                eligible_device_ids: vec!["device-a".to_string()],
                supports_precise_sync: true,
                has_remote_participants: false,
            },
            out_of_sync_devices: vec!["device-c".to_string()],
            max_deviation_ms: Some(33),
        };

        let roundtrip: ZoneSyncSnapshot = serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();

        assert_eq!(roundtrip.capability.eligible_device_ids, vec!["device-a".to_string()]);
        assert!(roundtrip.capability.supports_precise_sync);
        assert_eq!(roundtrip.excluded_devices, snapshot.excluded_devices);
    }

    #[test]
    fn authority_snapshot_round_trips_without_current_zone_id_seed() {
        let snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::structs::zone_control::test_target("").host_endpoint_id),
            control_authority_revision: 5,
            authority: ZoneControlAuthorityState::Active {
                target: crate::structs::zone_control::test_target("zone-b".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-b".to_string(),
                sync_state: ZoneSyncState::Locked,
                snapshot_version: Some(9),
                can_accept_controls: true,
                is_available: true,
            }],
        };

        let value = serde_json::to_value(&snapshot).unwrap();
        let roundtrip: ZoneControlAuthoritySnapshot = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(roundtrip.control_authority_revision, 5);
        assert!(value.get("current_zone_id").is_none());
    }

    #[test]
    fn zone_control_plane_snapshot_roundtrips() {
        let snapshot = ZoneControlPlaneSnapshot {
            authority: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::structs::zone_control::test_target("").host_endpoint_id),
                control_authority_revision: 8,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::structs::zone_control::test_target("zone-a".to_string()),
                },
                summaries: vec![ZoneAuthoritySummary {
                    zone_id: "zone-a".to_string(),
                    sync_state: ZoneSyncState::Locked,
                    snapshot_version: Some(13),
                    can_accept_controls: true,
                    is_available: true,
                }],
            },
            zones: vec![ZoneRosterEntry {
                id: "zone-a".to_string(),
                name: "Zone A".to_string(),
                devices: vec!["device-a".to_string(), "device-b".to_string()],
                sort_order: 2,
            }],
            zone_sync_snapshots: vec![ZoneSyncSnapshot {
                audio_path: None,
                zone_id: "zone-a".to_string(),
                snapshot_version: 13,
                transport_preference: ZoneTransportPreference::Pcm,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: ZoneSyncState::Locked,
                participants: vec!["device-a".to_string()],
                excluded_devices: Vec::new(),
                capability: ZoneCapabilitySnapshot::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: Some(11),
            }],
        };

        let value = serde_json::to_value(&snapshot).unwrap();
        let roundtrip: ZoneControlPlaneSnapshot = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(roundtrip, snapshot);
        assert!(value.get("current_zone_id").is_none());
        assert!(value.get("current_zone").is_none());
        assert!(value.get("runtime_fresh").is_none());
        assert!(value.get("current_zone_bridge").is_none());
        assert_eq!(value["zones"][0]["name"], json!("Zone A"));
        assert!(value["zones"][0].get("playback_state").is_none());
        assert!(value["zones"][0].get("current_track").is_none());
        assert!(value["zones"][0].get("volume").is_none());
    }
}

/// 远程设备信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDeviceInfo {
    pub device: AudioDeviceInfoSerializable,
    pub client_id: String,
    pub client_name: String,
    pub latency_ms: u32,
}

/// Action accepted by the Zone if the user toggles now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackControlAction {
    Play,
    Pause,
}

/// Derived by the execution owner; readiness is independent of the next action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackControlProjection {
    pub next_action: PlaybackControlAction,
    pub waiting_for_playback: bool,
}

/// Current source failures, not a history. An empty collection explicitly clears a patch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFailureProjection {
    pub notices: Vec<SourceFailureNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFailureNotice {
    pub notice_id: uuid::Uuid,
    pub scope: SourceFailureNoticeScope,
    pub failure: super::request::PlaybackSourceFailure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFailureNoticeScope {
    CommonSource,
    Target { device_id: DeviceId },
}

/// Accepted manual selection. This correlates UI feedback, not audible playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackSelectionProjection {
    pub request_id: u64,
    pub can_navigate: bool,
    #[serde(default)]
    pub phase: PlaybackSelectionPhase,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSelectionPhase {
    #[default]
    Adopted,
    Preparing,
    SettledUncommitted,
}

/// 播放状态
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlaybackBackgroundIdentity {
    Queue,
    Input { id: Uuid },
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveProgram {
    /// A sender may change tracks without changing the playing input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<Uuid>,
    pub title: String,
    pub artist: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackSourceProjection {
    pub background: PlaybackBackgroundIdentity,
    pub can_seek: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_program: Option<LiveProgram>,
}

/// A host-only handle to the prepared file, distinct from the queue entry.
/// No paths, credentials or local library preferences go on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPlaybackFile {
    Local {
        instance: super::resource::ResourceInstanceId,
        location: HostFileLocation,
    },
    External(MusicId),
    Peer(MusicId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFileLocation {
    Folder,
    NetworkMount,
    Cache,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerState {
    #[serde(skip)]
    pub host_file: Option<HostPlaybackFile>,
    /// None is an omitted patch; complete snapshots always specify the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_source: Option<PlaybackSourceProjection>,
    /// Latest adopted playback intent; distinct from selection preparation identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_input_id: Option<u64>,
    /// Changes when the background is selected, including when selecting the same entry again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_entry_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PlaybackSelectionProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_failure: Option<SourceFailureProjection>,
    pub zone_id: ZoneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_authority_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_authority_publication_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_sync_snapshot_version: Option<u64>,
    pub music_list_id: Option<MusicListId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_working_order: Option<QueueWorkingOrderSummary>,
    #[serde(default)]
    pub play_cursor: Option<PlayCursor>,
    pub playback_state: Option<PlaybackState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_control: Option<PlaybackControlProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_mode: Option<PlaybackLoopMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_order_mode: Option<PlaybackOrderMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_queue_playback_state: Option<QueuePlaybackState>,
    pub playback_position: Option<PlaybackPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precise_progress: Option<PrecisePlaybackProgress>,
    /// Zone 音量 (0.0 - 1.0)
    pub volume: Option<f32>,
    /// 当前播放的音乐ID
    pub music_id: Option<MusicId>,
    /// Local action handle for the displayed occurrence. Never sent to another node.
    #[serde(skip)]
    pub track_selection: Option<super::music::TrackSelection>,
    /// Runtime invalidation revision for the current entry’s lyrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lyrics_revision: Option<u64>,
    /// 当前播放的封面哈希
    pub cover_hash: Option<String>,
    /// 当前播放的标题
    pub title: Option<String>,
    /// 当前播放的别名/译名
    pub alias: Option<Vec<String>>,
    /// 当前播放的艺术家
    pub artist: Option<String>,
    /// 当前播放的专辑
    pub album: Option<String>,
    /// 音质标记 (如 "FLAC", "HQ", "SQ" 等)
    pub quality: Option<String>,
    /// 当前曲目的源格式。暂停释放输出后仍有效，不代表存在实时音频链路。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_format: Option<AudioPathSource>,
}
impl PlayerState {
    pub fn has_input_background(&self) -> bool {
        self.playback_source
            .as_ref()
            .is_some_and(|source| matches!(source.background, PlaybackBackgroundIdentity::Input { .. }))
    }

    pub fn can_navigate(&self) -> bool {
        self.selection.map_or_else(
            || self.music_list_id.is_some() || !self.has_input_background(),
            |selection| selection.can_navigate,
        )
    }

    pub fn playback_progress_held(&self) -> bool {
        self.precise_progress.is_some_and(|progress| !progress.advancing)
    }

    pub fn new() -> Self {
        Self {
            zone_id: DEFAULT_ZONE_ID.to_string(),
            ..Default::default()
        }
    }
    pub fn with_zone_id(mut self, zone_id: ZoneId) -> Self {
        self.zone_id = zone_id;
        self
    }
    pub fn with_control_authority_revision(mut self, control_authority_revision: u64) -> Self {
        self.control_authority_revision = Some(control_authority_revision);
        self
    }
    pub fn with_music_list_id(mut self, music_list_id: MusicListId) -> Self {
        self.music_list_id = Some(music_list_id);
        self
    }
    pub fn with_active_working_order(mut self, summary: QueueWorkingOrderSummary) -> Self {
        self.active_working_order = Some(summary);
        self
    }
    pub fn with_play_cursor(mut self, play_cursor: PlayCursor) -> Self {
        self.play_cursor = Some(play_cursor);
        self
    }
    pub fn with_playback_state(mut self, playback_state: PlaybackState) -> Self {
        self.playback_state = Some(playback_state);
        self
    }
    pub fn with_playback_control(mut self, playback_control: PlaybackControlProjection) -> Self {
        self.playback_control = Some(playback_control);
        self
    }
    pub fn with_loop_mode(mut self, loop_mode: PlaybackLoopMode) -> Self {
        self.loop_mode = Some(loop_mode);
        self
    }
    pub fn with_playback_order_mode(mut self, playback_order_mode: PlaybackOrderMode) -> Self {
        self.playback_order_mode = Some(playback_order_mode);
        self
    }
    pub fn with_active_queue_playback_state(mut self, queue_playback_state: QueuePlaybackState) -> Self {
        self.active_queue_playback_state = Some(queue_playback_state);
        self
    }
    pub fn with_playback_position(mut self, playback_position: PlaybackPosition) -> Self {
        self.playback_position = Some(playback_position);
        self
    }
    /// 从 MusicMeta 设置所有音乐相关属性
    pub fn with_music(mut self, music: &MusicMeta) -> Self {
        self = self.with_music_id(music.id.clone());
        self.track_selection = music.selection.clone();
        self.cover_hash = Some(music.cover_hash.clone());
        self.title = Some(music.title.clone());
        self.alias = None;
        self.artist = Some(music.artist.clone());
        self.album = Some(music.album.clone());
        // A full snapshot clears an unknown badge. Sparse updates omit the field.
        self.quality = Some(music.quality.clone());
        self
    }
    pub fn with_music_id(mut self, music_id: MusicId) -> Self {
        if self.music_id.as_ref() != Some(&music_id) {
            self.track_selection = None;
            self.host_file = None;
            self.source_format = None;
        }
        self.music_id = Some(music_id);
        self
    }
    pub fn with_cover_hash(mut self, cover_hash: String) -> Self {
        self.cover_hash = Some(cover_hash);
        self
    }
    pub fn with_title(mut self, title: String) -> Self {
        self.title = Some(title);
        self
    }
    pub fn with_alias(mut self, alias: Vec<String>) -> Self {
        self.alias = Some(alias);
        self
    }
    pub fn with_artist(mut self, artist: String) -> Self {
        self.artist = Some(artist);
        self
    }
    pub fn with_album(mut self, album: String) -> Self {
        self.album = Some(album);
        self
    }
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = Some(volume);
        self
    }
}

impl PlayerConfig {
    pub fn pending_zone_leave(&self, target: &ZoneTarget) -> Option<&JoinedZoneTarget> {
        self.joined_zones.iter().find(|entry| {
            &entry.target == target
                && matches!(entry.status, super::zone_control::JoinedZoneStatus::PendingLeave { .. })
        })
    }

    pub fn zone_peer_policy(&self, peer: crate::EndpointId, epoch: u64) -> super::zone_control::ZonePeerPolicy {
        self.zone_peer_policies
            .get(&peer)
            .filter(|(saved, _)| *saved == epoch)
            .map(|(_, policy)| *policy)
            .unwrap_or_default()
    }
}

impl PlaybackSourceProjection {
    pub fn input_track(&self) -> Option<(Uuid, Uuid)> {
        let PlaybackBackgroundIdentity::Input { id } = self.background else {
            return None;
        };
        Some((id, self.live_program.as_ref()?.track_id?))
    }
}
