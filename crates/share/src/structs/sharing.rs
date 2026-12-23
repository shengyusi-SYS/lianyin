use serde::{Deserialize, Serialize};

use super::identity::OutboundTrust;
use super::library::LibraryId;
use super::music::{CoverHash, MusicId};
use super::music_list::MusicListId;
use super::permission::{DeviceRole, Permissions, UserRelation, compute_tag_permissions};
use super::public_musiclist::PublicMusicList;

// === 共享模式 ===

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SharedContentMode {
    Cloned,
    Favorited,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum SubscriptionState {
    #[default]
    Subscribed,
    PendingSubscribe,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum ContentSyncState {
    #[default]
    Synced,
    Dirty,
    SyncFailed,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum AvailabilityState {
    #[default]
    Reachable,
    SourceOffline,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum FavoriteSourceState {
    #[default]
    Available,
    NotShared,
    SourceDeleted,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum FavoriteAccessState {
    #[default]
    Allowed,
    AccessRevoked,
    PermissionDenied,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SyncErrorKind {
    SubscribeFailed,
    TransportFailed { retryable: bool },
    SnapshotFailed,
    PermissionDenied,
    AccessRevoked,
    SourceOffline,
    Unknown,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct TrackResolutionSummary {
    pub total_count: usize,
    pub resolved_count: usize,
    pub unavailable_count: usize,
}

#[derive(Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct FavoritedSyncMetaDto {
    #[serde(default)]
    pub subscription_state: SubscriptionState,
    #[serde(default)]
    pub content_sync_state: ContentSyncState,
    #[serde(default)]
    pub availability_state: AvailabilityState,
    #[serde(default)]
    pub source_state: FavoriteSourceState,
    #[serde(default)]
    pub access_state: FavoriteAccessState,
    #[serde(default)]
    pub last_seen_revision_id: Option<String>,
    #[serde(default)]
    pub last_sync_error: Option<SyncErrorKind>,
    #[serde(default)]
    pub last_sync_attempt_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub last_successful_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub next_auto_sync_after: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub last_track_resolution: Option<TrackResolutionSummary>,
}

impl FavoritedSyncMetaDto {
    pub fn from_source(source: &ContentSource) -> Option<Self> {
        if source.mode != SharedContentMode::Favorited {
            return None;
        }

        Some(Self {
            subscription_state: source.subscription_state.clone(),
            content_sync_state: source.content_sync_state.clone(),
            availability_state: source.availability_state.clone(),
            source_state: source.source_state.clone(),
            access_state: source.access_state.clone(),
            last_seen_revision_id: source.last_seen_revision_id.clone(),
            last_sync_error: source.last_sync_error.clone(),
            last_sync_attempt_at: source.last_sync_attempt_at,
            last_successful_sync_at: source.last_successful_sync_at,
            next_auto_sync_after: source.next_auto_sync_after,
            last_track_resolution: source.last_track_resolution.clone(),
        })
    }
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum FavoriteSyncCheckOutcome {
    Reachable(FavoriteRemoteContentStatus),
    SourceOffline,
    AccessRevoked,
    PermissionDenied,
    TransportFailed { retryable: bool },
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum FavoriteRemoteContentStatus {
    Available { revision_id: String },
    NotShared,
    Deleted,
}

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct ContentSource {
    pub origin_endpoint_id: String,
    pub origin_id: String,
    pub origin_display_name: String,
    pub mode: SharedContentMode,
    #[serde(default = "catalog_auto_update_default")]
    pub auto_update: bool,
    #[serde(default)]
    pub resolved_cover_hash_snapshot: Option<CoverHash>,
    #[serde(default)]
    pub last_synced: Option<chrono::DateTime<chrono::Utc>>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub subscription_state: SubscriptionState,
    #[serde(default)]
    pub content_sync_state: ContentSyncState,
    #[serde(default)]
    pub availability_state: AvailabilityState,
    #[serde(default)]
    pub source_state: FavoriteSourceState,
    #[serde(default)]
    pub access_state: FavoriteAccessState,
    #[serde(default)]
    pub last_seen_revision_id: Option<String>,
    #[serde(default)]
    pub last_sync_error: Option<SyncErrorKind>,
    #[serde(default)]
    pub last_sync_attempt_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub last_successful_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub next_auto_sync_after: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub last_track_resolution: Option<TrackResolutionSummary>,
}

fn catalog_auto_update_default() -> bool {
    true
}

impl Default for ContentSource {
    fn default() -> Self {
        Self {
            origin_endpoint_id: String::new(),
            origin_id: String::new(),
            origin_display_name: String::new(),
            mode: SharedContentMode::Cloned,
            auto_update: true,
            resolved_cover_hash_snapshot: None,
            last_synced: None,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            subscription_state: SubscriptionState::default(),
            content_sync_state: ContentSyncState::default(),
            availability_state: AvailabilityState::default(),
            source_state: FavoriteSourceState::default(),
            access_state: FavoriteAccessState::default(),
            last_seen_revision_id: None,
            last_sync_error: None,
            last_sync_attempt_at: None,
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: None,
        }
    }
}

// === 内容类型 ===

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SharedContentType {
    Library,
    Musiclist,
}

// === Music 来源 ===

/// 远端音乐来源
#[derive(Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct RemoteSource {
    pub endpoint_id: String,
    pub remote_id: MusicId,
}

/// 音乐来源标记
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum MusicOrigin {
    Local,
    Remote {
        /// 多来源列表，按最近发现排序（最近的在前），上限 16
        endpoints: Vec<RemoteSource>,
    },
}

impl Default for MusicOrigin {
    fn default() -> Self {
        MusicOrigin::Local
    }
}

// === 共享通知 ===

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SharingAction {
    Updated,
    Deleted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharingNotification {
    pub content_type: SharedContentType,
    pub content_id: String,
    pub action: SharingAction,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub updated_data: Option<SharingNotificationData>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SharingNotificationData {
    Library(super::library::Library),
    Musiclist(PublicMusicList),
}

// === 共享状态 ===

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharingStatus {
    pub shared_libraries: Vec<LibraryId>,
    pub shared_musiclists: Vec<MusicListId>,
    pub favorited_count: u32,
    pub cloned_count: u32,
    pub total_subscribers: u32,
}

// === 音频传输 ===

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscodeProfile {
    pub format: AudioFormat,
    pub bitrate: u32,
    pub sample_rate: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AudioFormat {
    Aac,
    Opus,
    Mp3,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioRequest {
    pub music_id: MusicId,
    pub intent: AudioIntent,
    pub preferred_quality: AudioQualityPreference,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AudioIntent {
    Stream,
    Download,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AudioQualityPreference {
    Original,
    Transcoded(TranscodeProfile),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AudioTransferPreference {
    StreamOnly,
    DownloadOriginal,
    DownloadTranscoded { profile: TranscodeProfile },
}

impl Default for AudioTransferPreference {
    fn default() -> Self {
        AudioTransferPreference::StreamOnly
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum StreamQuality {
    Original,
    Transcoded { profile: TranscodeProfile },
}

impl Default for StreamQuality {
    fn default() -> Self {
        StreamQuality::Original
    }
}

// === 共享设置 ===

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharingSettings {
    #[serde(default)]
    pub audio_preference: AudioTransferPreference,
    #[serde(default)]
    pub stream_quality: StreamQuality,
}

impl Default for SharingSettings {
    fn default() -> Self {
        Self {
            audio_preference: AudioTransferPreference::default(),
            stream_quality: StreamQuality::default(),
        }
    }
}

// === OutboundTrust 权限默认值 ===

impl OutboundTrust {
    pub fn default_permissions(&self) -> Permissions {
        match self {
            OutboundTrust::Bound => Permissions::all(),
            OutboundTrust::Authorized => compute_tag_permissions(DeviceRole::Full, UserRelation::Friend),
            OutboundTrust::Blocked | OutboundTrust::Unknown => Permissions::empty(),
        }
    }
}
