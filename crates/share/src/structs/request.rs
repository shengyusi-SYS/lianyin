//! # Request 定义模块
//!
//! 定义 P2P 远程请求（HTTP/3）的请求和响应类型。
//!
//! ## 架构说明
//!
//! P2P 请求通过 iroh + HTTP/3 传输，使用 JSON 序列化。
//! 尽量复用 `invoke.rs` 中已定义的类型，仅在需要时定义请求专用类型。
//!
//! ## 类型复用规则
//!
//! - 请求参数：复用 `XxxInvoke` 类型（需实现 Serialize/Deserialize）
//! - 响应体：复用 `XxxReturn` 类型
//! - 不可序列化的 Invoke 类型：定义请求专用类型
//!
//! ## 常用路由摘录
//!
//! | 方法 | 路径 | 请求类型 | 响应类型 |
//! |------|------|----------|----------|
//! | GET | `/api/v1/ping` | Header `t` | `PingResponse` (`String`) |
//! | GET | `/api/v1/ping_all` | 无 | `PingAllResponse` |
//! | GET | `/api/v1/get_musiclists_meta` | 无 | `GetMusiclistsResponse` |
//! | GET | `/api/v1/get_playlists_meta` | 无 | `GetPlaylistMetaResponse` |
//! | GET | `/api/v1/get_library` | `GetLibraryRequest` (Query) | `GetLibraryResponse` |
//! | POST | `/api/v1/get_library_by_ids` | `GetLibraryByIdsRequest` (JSON) | `GetLibraryResponse` |
//! | GET | `/api/v1/get_identity` | 无 | `GetIdentityResponse` |
//! | POST | `/api/v1/notify_identity_changed` | `IdentityChangedNotification` (JSON) | `200 OK` |
//! | POST | `/api/v1/notify_devices_changed` | `DevicesChangedNotification` (JSON) | `200 OK` |
//! | POST | `/api/v1/notify_claim_request_resolution` | `ClaimRequestResolutionNotification` (JSON) | `200 OK` |
//! | GET | `/api/v1/get_shared_musiclists_meta` | 无 | `GetSharedMusiclistsMetaResponse` |
//! | GET | `/api/v1/get_shared_libraries` | 无 | `GetSharedLibrariesResponse` |
//! | GET | `/api/v1/get_musiclist_detail` | `GetMusiclistDetailRequest` (Query) | `GetMusiclistDetailResponse` |
//! | POST | `/api/v1/batch_check_musiclist_revisions` | `BatchCheckMusiclistRevisionRequest` (JSON) | `BatchCheckMusiclistRevisionResponse` |
//! | POST | `/api/v1/get_shared_musiclist_snapshot` | `SharedMusiclistSnapshotRequest` (JSON) | `SharedMusiclistSnapshotResponse` |
//! | POST | `/api/v1/subscribe_content` | `SubscribeContentRequest` (JSON) | `200 OK` |
//! | POST | `/api/v1/unsubscribe_content` | `SubscribeContentRequest` (JSON) | `200 OK` |
//! | POST | `/api/v1/notify_sharing_update` | `SharingNotification` (JSON) | `200 OK` |
//! | GET | `/api/v1/get_sharing_status` | 无 | `SharingStatus` |
//! | POST | `/api/v1/request_musiclist_edit` | `MusiclistEditRequest` (JSON) | `200 OK` / no-body `400 Bad Request` for manageable-field text validation / `403` / `404` / `503` |
//! | POST | `/api/v1/get_library_musics` | `GetLibraryMusicsRequest` (JSON) | `GetLibraryMusicsResponse` |
//! | GET | `/api/v1/get_albums` | `GetAlbumsRequest` (Query) | `GetAlbumsResponse` |
//! | GET | `/api/v1/get_artists` | `GetArtistsRequest` (Query) | `GetArtistsResponse` |
//! | POST | `/api/v1/get_musics_by_ids` | `GetMusicsByIdsRequest` (JSON) | `GetMusicsByIdsResponse` |
//! | GET | `/api/v1/devices` | 无 | `GetOutputDevicesResponse` |
//! | GET | `/api/v1/relay_music` | `RelayMusicQuery` (Query) | 音频 bytes stream |
//! | POST | `/api/v1/add_library` | 已废弃：P2P 禁用，旧客户端固定返回 410 Gone | `String` |
//! | POST | `/api/v1/get_music_lyrics` | `GetMusicLyricsRequest` (Body) | `GetMusicLyricsResponse` |
//! | POST | `/api/v1/device/request` | `DeviceSessionRequest` | `DeviceSessionResponse` |
//! | POST | `/api/v1/device/release` | `DeviceReleaseBody` | `()` |
//! | POST | `/api/v1/device/{session}/volume` | `DeviceVolumeBody` | `()` |

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::structs::{
    catalog_metadata::{CatalogMetadata, MetadataGroup},
    clock::{ClockSample, Generation, StreamId},
    commercial_authorization::{AssistedActivationFailure, CredentialKind, CredentialStatus},
    identity::{DeviceType, OfferingLevel, OutboundTrust},
    invoke::{GetLibraryReturn, PairingSessionRef, ParentFilter, PingAllReturn},
    library::Library,
    lyrics::MusicLyrics,
    music::{Music, MusicId, MusicMeta},
    music_list::{MusicList, MusicListId},
    permission::{DeviceRole, Permissions, UserRelation},
    player_state::{AudioDeviceInfoSerializable, DeviceOccupancy, OutputRoutePolicySnapshot, ResumeEpochToken},
    public_musiclist::{PublicMusicList, PublicMusicListDisplayMeta},
    query::{
        GetAlbumsQuery, GetArtistsQuery, GetLibraryMusicsQuery, PaginatedAlbums, PaginatedArtists, PaginatedMusics,
        SearchAlbumsQuery, SearchArtistsQuery, SearchMusicsQuery,
    },
    sharing::{FavoriteSyncCheckOutcome, SharedContentType},
    transport_profile::TransportProfileMetadata,
};

pub type OwnerEpoch = u64;

pub const ASSISTED_ACTIVATION_REQUEST_PATH: &str = "/commercial/assisted-activation/request";
pub const DEVICE_DISCOVERY_PATH: &str = "/access/discovery";
pub const ASSISTED_ACTIVATION_PROOF_PATH: &str = "/commercial/assisted-activation/proof";
pub const ASSISTED_ACTIVATION_CANCEL_PATH: &str = "/commercial/assisted-activation/cancel";
pub const ASSISTED_ACTIVATION_DELIVERY_PATH: &str = "/commercial/assisted-activation/delivery";

// ============================================================================
// Commercial peer qualification over the authenticated Iroh connection
// ============================================================================

pub const COMMERCIAL_PEER_QUALIFY_PATH: &str = "/commercial/peer-run/qualify";
pub const COMMERCIAL_PEER_RUN_REQUIRED_CODE: &str = "commercial_peer_run_required";
pub const COMMERCIAL_CAPABILITY_UNAVAILABLE_CODE: &str = "commercial_capability_unavailable";
pub const COMMERCIAL_QUALIFICATION_REJECTED_CODE: &str = "commercial_qualification_rejected";

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommercialPeerQualificationV1 {
    pub credential_jws: String,
    pub run_nonce: [u8; 32],
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommercialPeerFailure {
    pub code: String,
}

// ============================================================================
// 复用 Invoke 类型的请求/响应别名
// ============================================================================

/// GET /api/v1/get_library 请求参数（Query，无参数时返回所有库）
///
/// 使用扁平字段以兼容 serde_urlencoded（Query params 不支持 tagged enum）。
/// `filter`: "any"（默认）| "root" | "child_of"
/// `parent_id`: 当 filter = "child_of" 时必填
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetLibraryRequest {
    pub ids: Option<Vec<String>>,
    #[serde(default)]
    pub filter: ParentFilterParam,
    pub parent_id: Option<String>,
}

/// URL-safe 的 ParentFilter 表示，配合 [`GetLibraryRequest`] 使用
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentFilterParam {
    #[default]
    Any,
    Root,
    ChildOf,
}

impl GetLibraryRequest {
    pub fn parent_filter(&self) -> ParentFilter {
        match self.filter {
            ParentFilterParam::Root => ParentFilter::Root,
            ParentFilterParam::ChildOf => ParentFilter::ChildOf(self.parent_id.clone().unwrap_or_default()),
            ParentFilterParam::Any => ParentFilter::Any,
        }
    }
}

/// POST /api/v1/get_library_by_ids 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetLibraryByIdsRequest {
    pub ids: Vec<String>,
}

pub const COVER_HASH_HEADER: &str = "x-lianyin-cover-hash";
pub const COVER_ABSENT_HEADER: &str = "x-lianyin-cover-absent";

/// GET /api/v1/get_cover 查询参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetCoverQuery {
    #[serde(default)]
    pub cover_hash: String,
    #[serde(default)]
    pub music_id: Option<MusicId>,
}

/// GET /api/v1/get_library 响应
pub type GetLibraryResponse = GetLibraryReturn;

/// GET /api/v1/get_musiclists_meta 响应
pub type GetMusiclistsResponse = Vec<PublicMusicListDisplayMeta>;

/// GET /api/v1/get_playlists_meta 响应
pub type GetPlaylistMetaResponse = Vec<PublicMusicList>;

/// GET /api/v1/ping_all 响应
pub type PingAllResponse = PingAllReturn;

/// GET /api/v1/devices 响应
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GetOutputDevicesResponse {
    pub devices: Vec<AudioDeviceInfoSerializable>,
    pub owner_epoch: OwnerEpoch,
    pub sequence: u64,
}

// ============================================================================
// 请求专用类型（不直接复用 Invoke 类型，因原始类型未实现 Serialize）
// ============================================================================

/// 已废弃：POST /api/v1/add_library P2P 入口固定返回 410 Gone。
#[deprecated(note = "P2P add_library is disabled; use local Invoke add_library instead")]
#[derive(Serialize, Deserialize)]
pub struct AddLibraryRequest {
    pub folder_path: String,
}

/// GET /api/v1/ping 响应（纯文本）
pub type PingResponse = String;

/// GET /api/v1/get_identity 响应
///
/// 返回节点的身份信息，用于发现时交换设备名称和类型
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GetIdentityResponse {
    pub display_name: String,
    pub device_type: DeviceType,
}

/// POST /notify_identity_changed 请求体
///
/// 节点名称变更后主动通知已授权/绑定的对端
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct IdentityChangedNotification {
    pub display_name: String,
    pub device_type: DeviceType,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum DevicesChangedNotificationReason {
    RemoteDeviceGone,
    PermissionRevoked,
    RemoteOffline,
}

/// POST /notify_devices_changed 请求体
///
/// owner 侧按当前 peer 可见性生成的全量设备快照。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DevicesChangedNotification {
    pub devices: Vec<AudioDeviceInfoSerializable>,
    pub reason: DevicesChangedNotificationReason,
    pub owner_epoch: OwnerEpoch,
    pub sequence: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceClaimBody {
    pub device_instance_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceReleaseClaimBody {
    pub device_instance_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachZoneStreamRequest {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub device_id: String,
    pub zone_id: Option<String>,
    /// Background read independently by this output; no background PCM body is sent.
    pub file: Option<FileSupplyDescriptor>,
    /// An old execution that this receiver explicitly retired for same-track Seek.
    pub reuse_output_from: Option<uuid::Uuid>,
    pub transport_metadata: TransportProfileMetadata,
    /// Canonical device static delay in microseconds (`0..=5_000_000`).
    pub device_delay_us: u64,
    /// 目标队列深度（毫秒），已由 Zone 折叠的值。
    pub target_queue_depth_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachZoneStreamRequestWire {
    stream_id: StreamId,
    generation: Generation,
    participant_epoch: u64,
    device_id: String,
    #[serde(default)]
    zone_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<FileSupplyDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reuse_output_from: Option<uuid::Uuid>,
    transport_metadata: TransportProfileMetadata,
    device_delay_us: u64,
    target_queue_depth_ms: i64,
}

impl AttachZoneStreamRequest {
    pub fn new(
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: u64,
        device_id: String,
        transport_metadata: TransportProfileMetadata,
        device_delay_us: u64,
        target_queue_depth_ms: i64,
    ) -> Self {
        Self {
            stream_id,
            generation,
            participant_epoch,
            device_id,
            zone_id: None,
            file: None,
            reuse_output_from: None,
            transport_metadata,
            device_delay_us,
            target_queue_depth_ms,
        }
    }
}

impl Serialize for AttachZoneStreamRequest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        AttachZoneStreamRequestWire {
            stream_id: self.stream_id,
            generation: self.generation,
            participant_epoch: self.participant_epoch,
            device_id: self.device_id.clone(),
            zone_id: self.zone_id.clone(),
            file: self.file.clone(),
            reuse_output_from: self.reuse_output_from,
            transport_metadata: self.transport_metadata.clone(),
            device_delay_us: self.device_delay_us,
            target_queue_depth_ms: self.target_queue_depth_ms,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AttachZoneStreamRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = AttachZoneStreamRequestWire::deserialize(deserializer)?;
        if wire.device_delay_us > 5_000_000 {
            return Err(serde::de::Error::custom("device_delay_us must be in 0..=5_000_000"));
        }

        Ok(Self {
            stream_id: wire.stream_id,
            generation: wire.generation,
            participant_epoch: wire.participant_epoch,
            device_id: wire.device_id,
            zone_id: wire.zone_id,
            file: wire.file,
            reuse_output_from: wire.reuse_output_from,
            transport_metadata: wire.transport_metadata,
            device_delay_us: wire.device_delay_us,
            target_queue_depth_ms: wire.target_queue_depth_ms,
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OutputDeviceFormat {
    pub rate_hz: u32,
    pub channels: u16,
    /// Application stream sample format (e.g. f32 or i16), not hardware resolution.
    pub sample_format: String,
    pub resampled: bool,
    pub channel_conversion: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AttachZoneStreamResponse {
    pub accepted: bool,
    pub output: OutputAttachment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_format: Option<OutputDeviceFormat>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub defers_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_failure: Option<PlaybackSourceFailure>,
    #[serde(default)]
    pub rejection_reason: Option<crate::structs::player_state::ExclusionReason>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clock_not_ready: bool,
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
}

/// Actual state of the physical output after this attachment.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum OutputAttachment {
    #[default]
    Unattached,
    Opened,
    Reused {
        previous_execution_id: uuid::Uuid,
        timing: Option<ReusedOutputTiming>,
    },
}

/// Recent measured timing on the same physical stream, in the Zone time domain.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReusedOutputTiming {
    pub observed_zone_us: i64,
    pub callback_period_us: u32,
    pub lead_us: u32,
}

pub const ATTACH_RESPOND_ASYNC_PREFERENCE: &str = "respond-async";
pub const ATTACH_PREPARED_AUDIO_PREFERENCE: &str = "respond-async, lianyin-prepared-audio";
pub const ATTACH_WAIT_PREFERENCE: &str = "wait=5";

/// HTTP 202 for an accepted attachment whose renderer is still preparing.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingZoneStreamAttach {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PreciseExecutionMapping {
    pub track_origin_position_ms: u64,
    pub timeline_origin_zone_us: i64,
    pub transport_sample_rate_hz: u32,
}

impl PreciseExecutionMapping {
    /// Zone time of an absolute file frame, including a seek or a later join.
    pub fn file_frame_time_us(&self, frame: u64) -> Option<i64> {
        let rate = u128::from(self.transport_sample_rate_hz);
        let first = u128::from(self.track_origin_position_ms) * rate / 1000;
        let elapsed = u128::from(frame)
            .checked_sub(first)?
            .checked_mul(1_000_000)?
            .checked_div(rate)?;
        self.timeline_origin_zone_us.checked_add(i64::try_from(elapsed).ok()?)
    }

    /// Preserve the renderer's source-media coordinate. An untouched scope
    /// projects its immutable origin, never elapsed wall time or frame counts.
    pub fn project_media_boundary(&self, source_boundary_us: Option<i64>) -> Option<i64> {
        (self.transport_sample_rate_hz != 0).then(|| {
            source_boundary_us
                .unwrap_or(self.timeline_origin_zone_us)
                .max(self.timeline_origin_zone_us)
        })
    }

    pub fn position_ms(&self, boundary_zone_us: i64, track_total_ms: u64) -> Option<u64> {
        let elapsed_us = boundary_zone_us.checked_sub(self.timeline_origin_zone_us)?;
        if elapsed_us < 0 {
            return None;
        }
        let elapsed_ms = u64::try_from(elapsed_us / 1_000).ok()?;
        Some(
            self.track_origin_position_ms
                .saturating_add(elapsed_ms)
                .min(track_total_ms),
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ScheduleStartRequest {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    pub mapping: PreciseExecutionMapping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<PreparedOutputRelease>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct PreparedOutputRelease {
    pub gain: f32,
    pub output_budget: OutputPlaybackBudget,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ScheduleStartResponse {
    pub accepted: bool,
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ClearZoneStreamRequest {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub member_only: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputPlaybackBudget {
    Hold,
    Automatic,
    Milliseconds(std::num::NonZeroU32),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RenewZoneExecutionLivenessRequest {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    /// Changes playout policy on this execution. An ordinary lease probe leaves it alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_budget: Option<OutputPlaybackBudget>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PresentationTimeQuality {
    Device,
    HostEstimate,
}

/// Media position and device timing from the same output callback, all in the producing Zone clock.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputFramePresentation {
    pub media_zone_us: i64,
    pub presented_zone_us: i64,
    pub observed_zone_us: i64,
    pub quality: PresentationTimeQuality,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputLatencyFeedback {
    pub muted: bool,
    pub frame: Option<OutputFramePresentation>,
    /// How far a file reader may mix ahead of its expected presentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_mix_lead_us: Option<u32>,
}

/// Source-media half-open interval consumed by this output, on the Zone clock.
/// A cursor jump, retired input, and synthetic underrun silence are not media.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderedMediaSpan {
    pub start_us: i64,
    pub end_us: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ExecutionLivenessAck {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rendered_media: Vec<RenderedMediaSpan>,
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    pub boundary_zone_us: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<OutputLatencyFeedback>,
    /// Retained normal background EOF, bound by this acknowledgement's execution scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_end: Option<FileSourceEnd>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileSupplyDescriptor {
    pub source: DeviceLoadSource,
    /// Version constraints also apply when the source is a relay grant.
    pub resource: super::resource::ResourceReadConstraint,
    pub track_id: uuid::Uuid,
    pub position_ms: u64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileSourceEnd {
    pub track_id: uuid::Uuid,
    pub final_frame: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum RenewZoneExecutionLivenessResponse {
    Accepted(ExecutionLivenessAck),
    /// No renewal was committed: the exact output has failed. This is not
    /// evidence that its renderer, feeder or output slot has been released.
    OutputTerminated(PreciseOutputTermination),
    Rejected,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackOutputFailure {
    RouteInvalidated,
    RendererTerminal,
    Source(PlaybackSourceFailure),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PreciseOutputTermination {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    pub failure: PlaybackOutputFailure,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PreciseTeardownAck {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rendered_media: Vec<RenderedMediaSpan>,
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    /// Final presentation sample; resource release is valid even without a sample.
    pub boundary_zone_us: Option<i64>,
    pub ingress_closed: bool,
    pub feeder_stopped: bool,
    pub callback_stopped: bool,
    pub stream_released: bool,
    pub output_slot_released: bool,
}

impl PreciseTeardownAck {
    pub fn confirms_full_release(&self) -> bool {
        self.ingress_closed
            && self.feeder_stopped
            && self.callback_stopped
            && self.stream_released
            && self.output_slot_released
    }

    pub fn confirms_media_retirement(&self) -> bool {
        self.ingress_closed
            && self.feeder_stopped
            && !self.callback_stopped
            && !self.stream_released
            && !self.output_slot_released
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TeardownZoneExecutionRequest {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: u64,
    pub execution_id: uuid::Uuid,
    pub authority_revision: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub member_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retain_output: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum TeardownZoneExecutionResponse {
    Released(PreciseTeardownAck),
    MediaRetired(PreciseTeardownAck),
    Rejected,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ClockProbeRequest {
    pub sent_monotonic_us: i64,
    /// Attach sessions at this peer whose canonical renderer clock is ready.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ready_renderer_sessions: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ClockProbeResponse {
    pub sample: ClockSample,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EpochRecoveryRequired {
    pub owner_epoch: OwnerEpoch,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PendingClaimLimitExceeded {
    pub limit: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceClaimPendingResponse {
    pub device_id: String,
    pub request_id: uuid::Uuid,
    pub expires_at_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum ClaimRequestResolutionKind {
    Approved,
    Rejected,
    Cancelled,
    Expired,
    Conflict,
    DeviceGone,
    PermissionRevoked,
    RemoteOffline,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ClaimRequestResolutionNotification {
    pub request_id: uuid::Uuid,
    pub device_id: String,
    pub device_name: String,
    pub owner_name: String,
    pub resolution: ClaimRequestResolutionKind,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CancelClaimRequestBody {
    pub request_id: uuid::Uuid,
}

// ============================================================================
// 远程设备控制协议类型
// ============================================================================

/// Device relationship mode carried by `POST /api/v1/device/request`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceSessionRequestMode {
    ExplicitBind {
        observed_share_revision: u64,
    },
    AutomaticResume {
        share_revision: u64,
        resume_epoch_token: ResumeEpochToken,
        captured_grant_epoch: u64,
    },
    /// A user's Play on an existing relationship can prepare the logical system output.
    ExplicitResume {
        share_revision: u64,
        resume_epoch_token: ResumeEpochToken,
        captured_grant_epoch: u64,
    },
}

/// Typed device-session request used by explicit binding and automatic restore.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceSessionRequest {
    /// Actual receiving Zone, independent of a membership preparation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_target: Option<super::zone_control::ZoneTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_join: Option<super::zone_control::ZoneDeviceJoinContext>,
    pub mode: DeviceSessionRequestMode,
    pub stable_device_id: String,
    /// Empty only when ExplicitBind or ExplicitResume asks to prepare the system default.
    pub device_instance_id: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRestoreAction {
    TerminalRemoveRelation,
    SuspendedRetryable,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceSessionRejectionReason {
    MembershipRequired,
    AutoRestoreFenced,
    RevisionMismatch,
    TokenMismatch,
    CapturedGrantEpochMismatch,
    PermissionEpochRevoked,
    RelationProofMissingOrCorrupt,
    AutoFenceRequired,
    RuntimeUnavailable,
    DeviceOccupied,
    DeviceInstanceChanged,
    AuthorityConflict,
    SessionConflict,
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceSessionRejected {
    pub action: DeviceRestoreAction,
    pub reason: DeviceSessionRejectionReason,
    #[serde(deserialize_with = "deserialize_required_share_revision")]
    pub current_share_revision: Option<u64>,
}

fn deserialize_required_share_revision<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer)
}

/// The prepared logical output's instance and the existing visible-device publication version.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparedDefaultOutput {
    pub device_instance_id: String,
    pub owner_epoch: OwnerEpoch,
    pub sequence: u64,
}

/// Structured response for typed device-session admission.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceSessionResponse {
    ExplicitEstablished {
        provisional_session_id: String,
        share_revision: u64,
        resume_epoch_token: ResumeEpochToken,
        grant_epoch: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared_output: Option<PreparedDefaultOutput>,
    },
    ResumeEstablished {
        session_id: String,
        share_revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared_output: Option<PreparedDefaultOutput>,
    },
    Rejected(DeviceSessionRejected),
}

/// POST /api/v1/devices/{device_id}/claim 响应
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceClaimResponse {
    pub device_id: String,
    pub occupancy: DeviceOccupancy,
}

/// POST /api/v1/devices/{device_id}/release-claim 响应
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceReleaseClaimResponse {
    pub device_id: String,
    pub occupancy: DeviceOccupancy,
}

/// POST /api/v1/device/release 请求体
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceReleaseBody {
    pub session_id: String,
}

/// Source facts are independent of output draining and resource retirement.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSourceOutcome {
    Completed,
    Failed(PlaybackSourceFailure),
    Cancelled,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSourceStage {
    Preparation,
    Read,
    Demux,
    Codec,
    Seek,
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSourceScope {
    ControllerSourceResolution,
    ReceiverLibraryResolution,
    LocalFileOpen,
    LocalFileRead,
    InputStream,
    RelayConnection,
    RemoteContentHead,
    RelayHead,
    RemoteContentRange,
    RelayRange,
    Decode,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSourceIo {
    NotFound,
    PermissionDenied,
    TimedOut,
    BrokenPipe,
    Interrupted,
    ConnectionRefused,
    ConnectionReset,
    ConnectionAborted,
    NotConnected,
    InvalidData,
    UnexpectedEof,
    Unsupported,
    Other,
    Unclassified,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSourceCause {
    SourceResolutionUnavailable,
    Io(PlaybackSourceIo),
    HttpStatus(u16),
    TransportTimeout,
    TransportConnection,
    Transport,
    DecodeError,
    Unsupported,
    LimitError,
    ResetRequired,
    Unknown,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackSourceFailure {
    pub stage: PlaybackSourceStage,
    pub scope: PlaybackSourceScope,
    pub cause: PlaybackSourceCause,
}

impl std::fmt::Display for PlaybackSourceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "source failure ({:?}, {:?}, {:?})",
            self.stage, self.scope, self.cause
        )
    }
}
impl std::error::Error for PlaybackSourceFailure {}

/// POST /api/v1/device/{session}/volume 请求体
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeviceVolumeBody {
    pub volume: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<super::sync_types::StreamExecutionTuple>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceLoadSource {
    DeviceLocalLibrary(DeviceLocalLibrarySource),
    RelayStream(RelayStreamSource),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeviceLocalLibrarySource {
    pub music_id: MusicId,
    #[serde(default, skip_serializing_if = "super::resource::ResourceReadConstraint::is_empty")]
    pub resource: super::resource::ResourceReadConstraint,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RelayStreamSource {
    pub relay_endpoint: String,
    pub relay_id: String,
    pub relay_token: String,
}

// ============================================================================
// 共享功能 P2P 请求/响应类型
// ============================================================================

/// GET /api/v1/get_shared_musiclists_meta 响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetSharedMusiclistsMetaResponse {
    pub musiclists: Vec<PublicMusicListDisplayMeta>,
}

/// GET /api/v1/get_shared_libraries 响应。
///
/// 该接口是远程库主列表入口，只返回 sanitized projected roots：
/// - 物理根库；
/// - 或父级不在 public shared scope 内、需要作为主列表入口暴露的共享子库。
///
/// 共享根库下的子库不在此列表出现；调用方进入某个库后应使用
/// `/get_library?filter=child_of&parent_id=...` 分层读取子库。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetSharedLibrariesResponse {
    pub libraries: Vec<Library>,
}

/// GET /api/v1/get_musiclist_detail 请求参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusiclistDetailRequest {
    pub id: MusicListId,
}

/// GET /api/v1/get_musiclist_detail 响应（包含 MusicList 元数据和关联的 music_ids）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusiclistDetailResponse {
    pub music_list: PublicMusicList,
    pub music_ids: Vec<MusicId>,
    pub resolved_cover_hash: String,
    pub revision_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusiclistRevisionCheckItem {
    pub musiclist_id: MusicListId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchCheckMusiclistRevisionRequest {
    pub items: Vec<MusiclistRevisionCheckItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusiclistRevisionCheckResult {
    pub musiclist_id: MusicListId,
    pub outcome: FavoriteSyncCheckOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchCheckMusiclistRevisionResponse {
    pub results: Vec<MusiclistRevisionCheckResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedMusiclistSnapshotRequest {
    pub musiclist_id: MusicListId,
    #[serde(default)]
    pub expected_revision_id: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteMusicSnapshot {
    pub remote_music_id: String,
    /// Original occurrence on the publisher. Never a local position or correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::structs::resource::CatalogEntryOrigin>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedMusiclistSnapshotResponse {
    pub musiclist: PublicMusicListDisplayMeta,
    pub tracks: Vec<RemoteMusicSnapshot>,
    #[serde(default)]
    pub resolved_cover_hash: Option<String>,
    pub revision_id: String,
}

/// POST /api/v1/get_library_musics 请求参数（JSON，keyset 分页）
pub type GetLibraryMusicsRequest = GetLibraryMusicsQuery;

/// POST /api/v1/get_library_musics 响应
pub type GetLibraryMusicsResponse = PaginatedMusics;

/// GET /api/v1/get_albums 请求参数（OFFSET 分页）
pub type GetAlbumsRequest = GetAlbumsQuery;

/// GET /api/v1/get_albums 响应
pub type GetAlbumsResponse = PaginatedAlbums;

/// GET /api/v1/get_artists 请求参数（OFFSET 分页）
pub type GetArtistsRequest = GetArtistsQuery;

/// GET /api/v1/get_artists 响应
pub type GetArtistsResponse = PaginatedArtists;

/// GET /api/v1/search_musics 请求参数
pub type SearchMusicsRequest = SearchMusicsQuery;

/// GET /api/v1/search_musics 响应
pub type SearchMusicsResponse = PaginatedMusics;

/// GET /api/v1/search_albums 请求参数
pub type SearchAlbumsRequest = SearchAlbumsQuery;

/// GET /api/v1/search_albums 响应
pub type SearchAlbumsResponse = PaginatedAlbums;

/// GET /api/v1/search_artists 请求参数
pub type SearchArtistsRequest = SearchArtistsQuery;

/// GET /api/v1/search_artists 响应
pub type SearchArtistsResponse = PaginatedArtists;

/// POST /api/v1/subscribe_content 请求体
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscribeContentRequest {
    pub content_type: SharedContentType,
    pub content_id: String,
}

/// POST /api/v1/request_musiclist_edit 请求体。
///
/// 可管理字段文本校验失败返回无 body `400 Bad Request`；不建立自由错误文本 wire contract。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusiclistEditRequest {
    pub musiclist_id: MusicListId,
    pub updated_data: MusicList,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// GET /api/v1/stream_music 请求参数
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamMusicQuery {
    pub music_id: MusicId,
    /// "stream" | "download"
    pub intent: String,
    /// "original" | "transcoded"
    #[serde(default = "default_quality")]
    pub quality: String,
    pub format: Option<String>,
    pub bitrate: Option<u32>,
}

/// GET /api/v1/relay_music 请求参数
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayMusicQuery {
    pub relay_id: String,
    pub relay_token: String,
    pub intent: String,
    #[serde(default = "default_quality")]
    pub quality: String,
}

fn default_quality() -> String {
    "original".to_string()
}

/// POST /get_musics_by_ids 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusicsByIdsRequest {
    pub music_ids: Vec<MusicId>,
    #[serde(default)]
    pub include_catalog_metadata: bool,
}

/// POST /get_music_lyrics 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusicLyricsRequest {
    pub music_id: MusicId,
}

/// `LIB_READ_META` 下安全返回的远端歌曲摘要。
///
/// 返回项按请求顺序排列，但缺失歌曲会被省略；调用方必须基于
/// `requested_music_id` / `resolved_music_id` 做显式映射并处理缺失项。
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SharedMusicSummary {
    pub requested_music_id: MusicId,
    pub resolved_music_id: MusicId,
    pub meta: MusicMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_metadata: Option<CatalogMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_empty_groups: Vec<MetadataGroup>,
}

impl SharedMusicSummary {
    pub fn from_resolved_music(
        requested_music_id: MusicId,
        requested_content_key: Option<super::resource::FileContentKey>,
        mut music: Music,
    ) -> Self {
        let resolved_music_id = music.meta.id.clone();
        // A legacy display route does not prove the requested bytes equal its
        // target. The producer must supply evidence for the requested locator.
        music.meta.content_key = requested_content_key;
        Self {
            requested_music_id,
            resolved_music_id,
            meta: music.meta,
            catalog_metadata: None,
            known_empty_groups: Vec::new(),
        }
    }
}

/// POST /get_musics_by_ids 响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusicsByIdsResponse {
    pub musics: Vec<SharedMusicSummary>,
}

/// POST /get_music_lyrics 响应
pub type GetMusicLyricsResponse = MusicLyrics;

/// POST /scrape_and_return 请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapeAndReturnRequest {
    pub music_ids: Vec<MusicId>,
}

/// POST /scrape_and_return 响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrapeAndReturnResponse {
    pub items: Vec<SharedMusicSummary>,
}

// ============================================================================
// 访问请求协议类型
// ============================================================================

/// B → A：请求访问
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRequest {
    pub request_id: uuid::Uuid,
    pub message: Option<String>,
    /// 请求方希望获得的设备角色
    pub requested_role: DeviceRole,
    /// 请求方希望获得的用户关系
    pub requested_relation: UserRelation,
}

/// 请求方撤回仍处于 pending 的普通访问请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRequestCancel {
    pub request_id: uuid::Uuid,
}

/// A → B：审批结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessResponse {
    pub request_id: uuid::Uuid,
    pub accepted: bool,
    #[serde(serialize_with = "serialize_optional_peer_permission_mask")]
    pub granted_permissions: Option<Permissions>,
    #[serde(default)]
    pub grant_epoch: Option<u64>,
}

/// Consumer -> owner: relinquish an inbound access grant observed by the consumer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelinquishInboundAccessRequest {
    pub operation_id: uuid::Uuid,
    pub observed_grant_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelinquishInboundAccessResult {
    Applied,
    AlreadyUnknown,
    Stale,
    Rejected,
}

/// A → B：撤回权限（或解除绑定）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRevokeMessage {
    #[serde(default)]
    pub trust_epoch: u64,
    #[serde(default)]
    pub grant_epoch: Option<u64>,
    #[serde(default)]
    pub relationship_epoch: u64,
    /// 是否为解除绑定操作（Bound → Unknown 双向降级）
    #[serde(default)]
    pub is_unbind: bool,
}

/// 信任级别变更通知（单向通知，告知对方本端对其的信任已变化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustChangedMessage {
    /// 本端对对方的新信任级别
    pub outbound_trust: OutboundTrust,
    /// 本端授予对方的新有效权限（已根据 outbound_trust + policy 计算）
    #[serde(serialize_with = "serialize_peer_permission_mask")]
    pub effective_permissions: Permissions,
    #[serde(default)]
    pub trust_epoch: u64,
    #[serde(default)]
    pub grant_epoch: Option<u64>,
    #[serde(default)]
    pub relationship_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_session: Option<PairingSessionRef>,
}

/// 连接建立后双方交换
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerHandshake {
    #[serde(serialize_with = "serialize_peer_permission_mask")]
    pub effective_permissions: Permissions,
    /// 告知对方本端对其的信任级别
    #[serde(default)]
    pub outbound_trust: OutboundTrust,
    /// 本端对陌生设备的 offering 级别
    #[serde(default)]
    pub offering: Option<OfferingLevel>,
    #[serde(default)]
    pub trust_epoch: u64,
    #[serde(default)]
    pub grant_epoch: Option<u64>,
    #[serde(default)]
    pub relationship_epoch: u64,
}

// Older bitflags readers already accept hexadecimal masks, including bits
// introduced after their release. The default deserializer also accepts names.
fn serialize_peer_permission_mask<S: Serializer>(permissions: &Permissions, serializer: S) -> Result<S::Ok, S::Error> {
    if serializer.is_human_readable() {
        serializer.collect_str(&format_args!("{:#x}", permissions.bits()))
    } else {
        permissions.serialize(serializer)
    }
}

fn serialize_optional_peer_permission_mask<S: Serializer>(
    permissions: &Option<Permissions>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if serializer.is_human_readable() {
        permissions
            .map(|permissions| format!("{:#x}", permissions.bits()))
            .serialize(serializer)
    } else {
        permissions.serialize(serializer)
    }
}

#[cfg(test)]
mod peer_permission_wire_tests {
    use super::*;

    bitflags::bitflags! {
        #[derive(Deserialize)]
        #[serde(transparent)]
        struct LegacyPermissions: u64 {
            const LIB_READ_META = 1 << 0;
        }
    }

    #[test]
    fn peer_handshake_with_new_permission_is_readable_by_older_peer() {
        let handshake = PeerHandshake {
            effective_permissions: Permissions::LIB_READ_META | Permissions::AUDIO_SOURCE_READ,
            outbound_trust: OutboundTrust::Bound,
            offering: None,
            trust_epoch: 1,
            grant_epoch: Some(2),
            relationship_epoch: 3,
        };
        let wire = serde_json::to_value(&handshake).unwrap();
        let old = serde_json::from_value::<LegacyPermissions>(wire["effective_permissions"].clone())
            .expect("the previous permission schema must be able to read the handshake");
        assert!(old.contains(LegacyPermissions::LIB_READ_META));
        let new = serde_json::from_value::<PeerHandshake>(wire).unwrap();
        assert_eq!(new.effective_permissions, handshake.effective_permissions);

        let mut legacy_wire = serde_json::to_value(&handshake).unwrap();
        legacy_wire["effective_permissions"] = serde_json::json!("LIB_READ_META");
        let received = serde_json::from_value::<PeerHandshake>(legacy_wire).unwrap();
        assert_eq!(received.effective_permissions, Permissions::LIB_READ_META);
    }
}

// ============================================================================
// 双端比对配对协议类型
// ============================================================================

/// Pairing-request-specific conflict payload returned with HTTP 409.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairingRequestConflict {
    SimultaneousInitiationLost {
        winner_request_id: uuid::Uuid,
        winner_pairing_session_id: uuid::Uuid,
    },
}

/// 双向: 取消配对
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCancel {
    pub request_id: uuid::Uuid,
    pub pairing_session_id: uuid::Uuid,
}

pub const PAIRING_START_PATH: &str = "/access/pairing/compare/start";
pub const PAIRING_REVEAL_PATH: &str = "/access/pairing/compare/reveal";
pub const PAIRING_CONFIRM_PATH: &str = "/access/pairing/compare/confirm";
pub const PAIRING_CANCEL_PATH: &str = "/access/pairing/compare/cancel";

/// 配对消息不携带发送方 Endpoint ID，身份取自认证连接。
#[derive(Clone, Serialize, Deserialize)]
pub struct PairingStart {
    pub session: PairingSessionRef,
    pub commitment: [u8; 32],
    pub identity: GetIdentityResponse,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PairingChallenge {
    pub session: PairingSessionRef,
    pub nonce: [u8; 32],
    pub identity: GetIdentityResponse,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PairingReveal {
    pub session: PairingSessionRef,
    pub nonce: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PairingConsent {
    pub session: PairingSessionRef,
    pub transcript: [u8; 32],
}

/// 认证对端已经受理本次同意；只有本机此前明确同意时才回送本机同意。
/// 此回执不是关系已保存的证明。
#[derive(Clone, Serialize, Deserialize)]
pub struct PairingConsentReceipt {
    pub session: PairingSessionRef,
    pub consent: Option<PairingConsent>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_session_response_debug_never_exposes_resume_token() {
        let token = crate::structs::player_state::ResumeEpochToken::generate();
        let token_wire = serde_json::to_string(&token).unwrap();
        let response = DeviceSessionResponse::ExplicitEstablished {
            provisional_session_id: "provisional-session".to_string(),
            share_revision: 7,
            resume_epoch_token: token,
            grant_epoch: 11,
            prepared_output: None,
        };

        let debug = format!("{response:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(&token_wire));
    }

    #[test]
    fn device_session_requests_have_exact_wire_shape_and_roundtrip() {
        let explicit = DeviceSessionRequest {
            zone_target: None,
            zone_join: None,
            mode: DeviceSessionRequestMode::ExplicitBind {
                observed_share_revision: 7,
            },
            stable_device_id: "stable-device".to_string(),
            device_instance_id: "instance-a".to_string(),
        };
        let token = crate::structs::player_state::ResumeEpochToken::generate();
        let token_value = serde_json::to_value(&token).unwrap();
        let automatic = DeviceSessionRequest {
            zone_target: None,
            zone_join: None,
            mode: DeviceSessionRequestMode::AutomaticResume {
                share_revision: 9,
                resume_epoch_token: token,
                captured_grant_epoch: 11,
            },
            stable_device_id: "stable-device".to_string(),
            device_instance_id: "instance-b".to_string(),
        };

        assert_eq!(
            serde_json::to_value(&explicit).unwrap(),
            serde_json::json!({
                "mode": {"type": "explicit_bind", "observed_share_revision": 7},
                "stable_device_id": "stable-device",
                "device_instance_id": "instance-a"
            })
        );
        assert_eq!(
            serde_json::to_value(&automatic).unwrap(),
            serde_json::json!({
                "mode": {
                    "type": "automatic_resume",
                    "share_revision": 9,
                    "resume_epoch_token": token_value,
                    "captured_grant_epoch": 11
                },
                "stable_device_id": "stable-device",
                "device_instance_id": "instance-b"
            })
        );
        for request in [explicit, automatic] {
            let wire = serde_json::to_value(&request).unwrap();
            assert_eq!(serde_json::from_value::<DeviceSessionRequest>(wire).unwrap(), request);
        }
    }

    #[test]
    fn device_session_responses_have_exact_wire_shape_and_roundtrip() {
        let token = crate::structs::player_state::ResumeEpochToken::generate();
        let token_value = serde_json::to_value(&token).unwrap();
        let cases = [
            (
                DeviceSessionResponse::ExplicitEstablished {
                    provisional_session_id: "provisional-session".to_string(),
                    share_revision: 7,
                    resume_epoch_token: token,
                    grant_epoch: 11,
                    prepared_output: None,
                },
                serde_json::json!({
                    "type": "explicit_established",
                    "provisional_session_id": "provisional-session",
                    "share_revision": 7,
                    "resume_epoch_token": token_value,
                    "grant_epoch": 11
                }),
            ),
            (
                DeviceSessionResponse::ResumeEstablished {
                    session_id: "session-a".to_string(),
                    share_revision: 9,
                    prepared_output: None,
                },
                serde_json::json!({
                    "type": "resume_established",
                    "session_id": "session-a",
                    "share_revision": 9
                }),
            ),
            (
                DeviceSessionResponse::Rejected(DeviceSessionRejected {
                    action: DeviceRestoreAction::SuspendedRetryable,
                    reason: DeviceSessionRejectionReason::RuntimeUnavailable,
                    current_share_revision: Some(13),
                }),
                serde_json::json!({
                    "type": "rejected",
                    "action": "suspended_retryable",
                    "reason": "runtime_unavailable",
                    "current_share_revision": 13
                }),
            ),
        ];

        for (response, expected) in cases {
            assert_eq!(serde_json::to_value(&response).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<DeviceSessionResponse>(expected).unwrap(),
                response
            );
        }
    }

    #[test]
    fn device_session_wire_rejects_unknown_and_missing_fields() {
        let invalid_requests = [
            serde_json::json!({
                "mode": {"type": "explicit_bind", "observed_share_revision": 7},
                "stable_device_id": "stable-device",
                "device_instance_id": "instance-a",
                "unexpected": true
            }),
            serde_json::json!({
                "mode": {"type": "explicit_bind", "observed_share_revision": 7, "unexpected": true},
                "stable_device_id": "stable-device",
                "device_instance_id": "instance-a"
            }),
            serde_json::json!({
                "mode": {"type": "explicit_bind"},
                "stable_device_id": "stable-device",
                "device_instance_id": "instance-a"
            }),
            serde_json::json!({
                "mode": {"type": "explicit_bind", "observed_share_revision": 7},
                "device_instance_id": "instance-a"
            }),
        ];
        for value in invalid_requests {
            assert!(serde_json::from_value::<DeviceSessionRequest>(value).is_err());
        }

        let invalid_responses = [
            serde_json::json!({
                "type": "resume_established",
                "session_id": "session-a",
                "share_revision": 9,
                "unexpected": true
            }),
            serde_json::json!({"type": "resume_established", "share_revision": 9}),
            serde_json::json!({
                "type": "rejected",
                "action": "suspended_retryable",
                "reason": "runtime_unavailable"
            }),
        ];
        for value in invalid_responses {
            assert!(serde_json::from_value::<DeviceSessionResponse>(value).is_err());
        }
    }

    #[test]
    fn device_session_request_debug_never_exposes_resume_token() {
        let token = crate::structs::player_state::ResumeEpochToken::generate();
        let token_wire = serde_json::to_string(&token).unwrap();
        let request = DeviceSessionRequest {
            zone_target: None,
            zone_join: None,
            mode: DeviceSessionRequestMode::AutomaticResume {
                share_revision: 7,
                resume_epoch_token: token,
                captured_grant_epoch: 11,
            },
            stable_device_id: "stable-device".to_string(),
            device_instance_id: "instance-a".to_string(),
        };

        let debug = format!("{request:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(&token_wire));
    }
    use serde_json::json;

    use crate::structs::{music::Music, transport_profile::TransportProfile};

    #[test]
    fn request_contract_does_not_keep_legacy_sync_compat_dtos() {
        let source = include_str!("request.rs");
        let sync_status_request = ["Device", "SyncStatus", "Request"].concat();
        let sync_status_response = ["Device", "SyncStatus", "Response"].concat();
        let sync_directive_request = ["Sync", "Directive", "Request"].concat();

        assert!(!source.contains(&sync_status_request));
        assert!(!source.contains(&sync_status_response));
        assert!(!source.contains(&sync_directive_request));
    }

    #[test]
    fn access_request_requires_requested_role() {
        let json = serde_json::json!({
            "request_id": uuid::Uuid::now_v7(),
            "message": null,
            "requested_relation": "Friend"
        });

        let err = serde_json::from_value::<AccessRequest>(json).unwrap_err();
        assert!(err.to_string().contains("requested_role"));
    }

    #[test]
    fn access_request_requires_requested_relation() {
        let json = serde_json::json!({
            "request_id": uuid::Uuid::now_v7(),
            "message": null,
            "requested_role": "Library"
        });

        let err = serde_json::from_value::<AccessRequest>(json).unwrap_err();
        assert!(err.to_string().contains("requested_relation"));
    }

    #[test]
    fn file_supply_rejects_unknown_source_and_stream_music_fields() {
        let music_id = MusicId::default();
        let source = serde_json::json!({"type": "device_local_library", "music_id": music_id, "unknown": true});
        assert!(serde_json::from_value::<DeviceLoadSource>(source).is_err());
        let unknown_field_stream_music = json!({
            "music_id": music_id,
            "intent": "stream",
            "quality": "original",
            "token": "unexpected-token"
        });
        let stream_music_err = serde_json::from_value::<StreamMusicQuery>(unknown_field_stream_music).unwrap_err();
        assert!(stream_music_err.to_string().contains("unknown field"));
    }

    #[test]
    fn unified_supply_file_descriptor_and_scoped_eof_roundtrip() {
        let stream_id = uuid::Uuid::from_u128(1);
        let track_id = uuid::Uuid::from_u128(2);
        let mut attach = AttachZoneStreamRequest::new(
            stream_id,
            7,
            3,
            "output".into(),
            TransportProfileMetadata::pcm_f32le(48_000, 2),
            0,
            100,
        );
        attach.file = Some(FileSupplyDescriptor {
            source: DeviceLoadSource::RelayStream(RelayStreamSource {
                relay_endpoint: "controller".into(),
                relay_id: "grant".into(),
                relay_token: "synthetic-token".into(),
            }),
            resource: super::super::resource::ResourceReadConstraint::default(),
            track_id,
            position_ms: 1234,
        });
        let wire = serde_json::to_value(&attach).unwrap();
        assert_eq!(wire["file"]["source"]["type"], "relay_stream");
        assert_eq!(wire["file"]["track_id"], track_id.to_string());
        assert_eq!(wire["file"]["position_ms"], 1234);
        assert!(wire["file"]["source"].get("path").is_none());
        assert_eq!(serde_json::from_value::<AttachZoneStreamRequest>(wire).unwrap(), attach);
        let eof = ExecutionLivenessAck {
            rendered_media: Vec::new(),
            stream_id,
            generation: 7,
            participant_epoch: 3,
            execution_id: uuid::Uuid::from_u128(3),
            authority_revision: 9,
            boundary_zone_us: 9_000_000,
            latency: None,
            file_end: Some(FileSourceEnd {
                track_id,
                final_frame: 384_000,
            }),
        };
        let wire = serde_json::to_value(&eof).unwrap();
        assert_eq!(wire["file_end"]["final_frame"], 384_000);
        assert_eq!(serde_json::from_value::<ExecutionLivenessAck>(wire).unwrap(), eof);
        let legacy = json!({ "muted": false, "frame": null });
        let mut feedback: OutputLatencyFeedback = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(feedback.file_mix_lead_us, None);
        assert_eq!(serde_json::to_value(feedback).unwrap(), legacy);
        feedback.file_mix_lead_us = Some(180_000);
        assert_eq!(serde_json::to_value(feedback).unwrap()["file_mix_lead_us"], 180_000);
    }

    #[test]
    fn attach_zone_stream_request_roundtrips_pcm_metadata() {
        let expected = json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 7,
            "participant_epoch": 11,
            "device_id": "device-1",
            "zone_id": null,
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 96_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 0,
            "target_queue_depth_ms": 0
        });

        let roundtrip =
            serde_json::to_value(serde_json::from_value::<AttachZoneStreamRequest>(expected.clone()).unwrap()).unwrap();

        assert_eq!(roundtrip, expected);
    }

    #[test]
    fn attach_zone_stream_request_serialization_omits_transport_profile() {
        let input = json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 7,
            "participant_epoch": 11,
            "device_id": "device-1",
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 96_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 0,
            "target_queue_depth_ms": 0
        });

        let roundtrip =
            serde_json::to_value(serde_json::from_value::<AttachZoneStreamRequest>(input).unwrap()).unwrap();

        assert!(roundtrip.get("transport_profile").is_none());
        assert_eq!(roundtrip["transport_metadata"]["profile"], json!("Pcm"));
    }

    #[test]
    fn attach_zone_stream_request_runtime_shape_uses_transport_metadata_as_truth() {
        let metadata = TransportProfileMetadata {
            profile: TransportProfile::Pcm,
            delay_ms: 0,
            sample_rate_hz: Some(96_000),
            channels: Some(2),
            codec: Some("pcm_f32le".to_string()),
            channel_layout: None,
        };
        let request = serde_json::from_value::<AttachZoneStreamRequest>(json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 7,
            "participant_epoch": 11,
            "device_id": "device-1",
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 96_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 0,
            "target_queue_depth_ms": 0
        }))
        .unwrap();

        assert_eq!(
            request,
            AttachZoneStreamRequest::new(
                "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11".parse().unwrap(),
                7,
                11,
                "device-1".to_string(),
                metadata,
                0,
                0,
            )
        );
    }

    #[test]
    fn attach_zone_stream_request_rejects_legacy_transport_profile_field() {
        let input = json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 7,
            "participant_epoch": 11,
            "device_id": "device-1",
            "transport_profile": "Pcm",
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 96_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 0,
            "target_queue_depth_ms": 0
        });

        let error = serde_json::from_value::<AttachZoneStreamRequest>(input).unwrap_err();

        assert!(error.to_string().contains("unknown field `transport_profile`"));
    }

    #[test]
    fn attach_zone_stream_request_roundtrips_target_queue_depth_ms() {
        let wire = json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 5,
            "participant_epoch": 2,
            "device_id": "device-2",
            "zone_id": null,
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 48_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 0,
            "target_queue_depth_ms": 500
        });

        let deserialized = serde_json::from_value::<AttachZoneStreamRequest>(wire.clone()).unwrap();
        assert_eq!(deserialized.target_queue_depth_ms, 500);

        let roundtrip = serde_json::to_value(&deserialized).unwrap();
        assert_eq!(roundtrip, wire);
    }

    #[test]
    fn attach_zone_stream_request_roundtrips_device_delay_us() {
        let wire = json!({
            "stream_id": "018f12f5-62d8-7d3f-8c5f-2a7b6f0a4d11",
            "generation": 5,
            "participant_epoch": 2,
            "device_id": "device-2",
            "zone_id": null,
            "transport_metadata": {
                "profile": "Pcm",
                "delay_ms": 0,
                "sample_rate_hz": 48_000,
                "channels": 2,
                "codec": "pcm_f32le"
            },
            "device_delay_us": 123_456,
            "target_queue_depth_ms": 500
        });
        let request = serde_json::from_value::<AttachZoneStreamRequest>(wire.clone()).unwrap();
        assert_eq!(request.device_delay_us, 123_456);
        assert_eq!(serde_json::to_value(request).unwrap(), wire);

        for invalid in [json!(-1), json!(1.5), json!(5_000_001)] {
            let mut rejected = wire.clone();
            rejected["device_delay_us"] = invalid;
            assert!(serde_json::from_value::<AttachZoneStreamRequest>(rejected).is_err());
        }
        let mut missing = wire;
        missing.as_object_mut().unwrap().remove("device_delay_us");
        assert!(serde_json::from_value::<AttachZoneStreamRequest>(missing).is_err());
    }

    #[test]
    fn get_musics_by_ids_response_omits_detail_and_private_fields_from_items() {
        let mut music = Music::default();
        music.detail.comment = "internal note".to_string();
        music
            .detail
            .extra_tags
            .insert("secret".to_string(), "hidden".to_string());
        music.private.local_path = "/private/music.flac".to_string();
        music.private.play_count = 42;
        let summary =
            SharedMusicSummary::from_resolved_music(music.meta.id.clone(), music.meta.content_key.clone(), music);

        let value = serde_json::to_value(GetMusicsByIdsResponse { musics: vec![summary] }).unwrap();
        let item = &value["musics"][0];

        assert!(item.get("detail").is_none(), "detail must not be serialized");
        assert!(
            item.get("comment").is_none(),
            "detail fields must not be flattened into shared responses"
        );
        assert!(item.get("local_path").is_none(), "local_path must not be serialized");
        assert!(item.get("play_count").is_none(), "play_count must not be serialized");
    }

    #[test]
    fn get_music_lyrics_request_and_response_roundtrip() {
        let requested_music_id = MusicId::new();
        let resolved_music_id = MusicId::new();
        let request = GetMusicLyricsRequest {
            music_id: requested_music_id.clone(),
        };
        let response = MusicLyrics {
            requested_music_id: requested_music_id.clone(),
            resolved_music_id: resolved_music_id.clone(),
            source_endpoint_id: Some("endpoint-a".to_string()),
            source_auth_epoch: Some(11),
            status: crate::structs::lyrics::LyricsStatus::Plain,
            format: crate::structs::lyrics::LyricsFormat::Plain,
            source: crate::structs::lyrics::LyricsSource::Embedded,
            content_hash: "lyrics-hash".to_string(),
            parse_status: crate::structs::lyrics::LyricsParseStatus::Ok,
            lines: Vec::new(),
            plain_text: "hello lyrics".to_string(),
            updated_at_ms: 42,
        };

        let request_value = serde_json::to_value(&request).unwrap();
        let request_roundtrip: GetMusicLyricsRequest = serde_json::from_value(request_value.clone()).unwrap();
        assert_eq!(request_roundtrip.music_id, requested_music_id);
        assert_eq!(request_value, json!({ "music_id": requested_music_id }));

        let response_value = serde_json::to_value(&response).unwrap();
        let response_roundtrip: GetMusicLyricsResponse = serde_json::from_value(response_value.clone()).unwrap();
        assert_eq!(response_roundtrip, response);
        assert_eq!(response_value["requested_music_id"], json!(requested_music_id));
        assert_eq!(response_value["resolved_music_id"], json!(resolved_music_id));
        assert_eq!(response_value["source_endpoint_id"], json!("endpoint-a"));
        assert_eq!(response_value["source_auth_epoch"], json!(11));
        assert_eq!(response_value["status"], json!("plain"));
    }
}

#[cfg(test)]
mod music_file_name_tests {
    use super::*;

    #[test]
    fn music_file_name_summary_serde_default_and_roundtrip() {
        let mut music = Music::default();
        music.meta.file_name = "01 - 夜航.flac".into();
        music.private.local_path = "/private/01 - 夜航.flac".into();
        let summary =
            SharedMusicSummary::from_resolved_music(music.meta.id.clone(), music.meta.content_key.clone(), music);
        let mut wire = serde_json::to_value(&summary).unwrap();
        assert!(!wire.to_string().contains("local_path"));
        let decoded: SharedMusicSummary = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(decoded.meta.file_name, "01 - 夜航.flac");
        wire["meta"].as_object_mut().unwrap().remove("file_name");
        let old: SharedMusicSummary = serde_json::from_value(wire).unwrap();
        assert_eq!(old.meta.file_name, "");
    }
}

// Minimal assisted-activation wire contract. No helper session or account projection.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommercialDeviceChallengeDelivery {
    pub challenge_id: [u8; 32],
    pub request_context: [u8; 32],
    pub device_pk: [u8; 32],
    pub expires_at: u64,
    pub server_nonce: [u8; 32],
    pub revision: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommercialCredentialDelivery {
    pub credential_id: String,
    pub compact_jws: String,
    pub status: CredentialStatus,
    pub credential_kind: CredentialKind,
    pub rights_id: String,
    pub space_device_id: String,
    pub association_generation: String,
    pub trial_starts_at: Option<u64>,
    pub trial_ends_at: Option<u64>,
    pub revision: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationRequest {
    pub operation_id: uuid::Uuid,
    pub display_name: String,
    pub device_pk: [u8; 32],
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationCancel {
    pub operation_id: uuid::Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationAccepted {
    pub operation_id: uuid::Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationProofRequest {
    pub operation_id: uuid::Uuid,
    pub challenge: CommercialDeviceChallengeDelivery,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationProofResponse {
    #[serde(deserialize_with = "deserialize_assisted_signature")]
    pub signature: Vec<u8>,
}

fn deserialize_assisted_signature<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let signature = Vec::<u8>::deserialize(deserializer)?;
    if signature.len() != 64 {
        return Err(serde::de::Error::custom("expected a 64-byte Ed25519 signature"));
    }
    Ok(signature)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum AssistedActivationOutcome {
    Credential {
        account_ref: String,
        delivery: CommercialCredentialDelivery,
    },
    Failed {
        failure: AssistedActivationFailure,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationDelivery {
    pub operation_id: uuid::Uuid,
    pub result: AssistedActivationOutcome,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistedActivationRejection {
    pub failure: AssistedActivationFailure,
}

#[cfg(test)]
mod assisted_activation_wire_tests {
    use super::*;

    #[test]
    fn assisted_activation_proof_rejects_non_ed25519_signature_lengths() {
        for length in [0, 63, 65] {
            let body = serde_json::json!({"signature": vec![0_u8; length]});
            assert!(
                serde_json::from_value::<AssistedActivationProofResponse>(body).is_err(),
                "length {length}"
            );
        }
        let valid = serde_json::json!({"signature": vec![0_u8; 64]});
        assert!(serde_json::from_value::<AssistedActivationProofResponse>(valid).is_ok());
    }
}

#[cfg(test)]
mod media_mapping_tests {
    use super::PreciseExecutionMapping;
    #[test]
    fn precise_media_mapping_preserves_discontinuous_source_time_and_origin() {
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 300,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        assert_eq!(mapping.project_media_boundary(None), Some(1_000_000));
        assert_eq!(mapping.project_media_boundary(Some(1_810_000)), Some(1_810_000));
        assert_eq!(mapping.position_ms(1_810_000, 10_000), Some(1110));
    }
}

/// Internal output-only operation; it never starts playback.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ResumeOutputRouteRequest {
    pub observed_version: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ResumeOutputRouteResponse {
    pub released: bool,
    pub policy: OutputRoutePolicySnapshot,
}

/// File-only requests and replies keep their original wire shape. A host
/// may additionally ask for candidates using one original release's tags.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceKeyLookupRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_key: Option<crate::structs::resource::FileContentKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<crate::structs::resource::ResourceSourceBasis>,
}

/// One directly accessible representation. No library path, local member
/// number or provider grouping crosses the endpoint boundary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceTrackCandidate {
    pub music_id: MusicId,
    pub resource: crate::structs::resource::ResourceReadConstraint,
    pub basis: crate::structs::resource::ResourceSourceBasis,
    pub derivation: crate::structs::resource::FileDerivation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceKeyLookupCandidate {
    pub music_id: MusicId,
    pub resource: crate::structs::resource::ResourceReadConstraint,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceKeyLookupResponse {
    pub candidate: Option<ResourceKeyLookupCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<ResourceTrackCandidate>,
}
