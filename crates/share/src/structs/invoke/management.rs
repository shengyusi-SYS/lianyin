//! 数据管理、文件系统、身份、设置相关的 Invoke 类型

use std::{collections::HashMap, net::SocketAddr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::structs::{
    commercial_authorization::{
        AssistedActivationAccountChoice, AssistedActivationDecision, AssistedActivationFailure, AssistedActivationView,
        CommercialAuthorizationMutationOutcome, CommercialAuthorizationView, CommercialBrowserLoginIntent,
        CommercialCurrentLoginState, CommercialDeviceLoginPoll, CommercialDeviceLoginStart,
        CommercialLoginRefreshOutcome, CommercialLoginStartOutcome, CommercialPageKind, DiscoveryCandidateInfo,
    },
    filesystem::{FsEntry, StorageRoot},
    identity::{
        DeviceType, DirectAddress, InboundTrust, LocalIdentityInfo, OfferingLevel, OutboundTrust, PeerRelationshipView,
    },
    library::{Library, LibraryId, LibraryMeta, RootLibraryScrapeStatsSnapshot},
    music::{Music, MusicId, MusicListEntryId, MusicMeta},
    music_list::{MusicList, MusicListId, SortField, SortOrder},
    musiclist_display::MusicListDisplayMeta,
    network_policy::NetworkPolicy,
    permission::{DeviceRole, Permissions, UserRelation},
    player_state::{AudioDeviceInfoSerializable, QueuePlaybackState, ZoneId},
    playlist_order::{
        PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, PlaylistMoveTarget, QueueWorkingOrderSummary,
        ResolvedPlaylistTrackOrderView, ZoneWorkspaceSnapshot,
    },
    query::{
        AlbumSortField, ArtistDetailPayload, ArtistSortField, GetAlbumTracksQuery, GetAlbumsQuery,
        GetArtistTracksQuery, GetArtistsQuery, GetLibraryMusicsQuery, GetListTracksQuery, PaginatedAlbums,
        PaginatedArtists, PaginatedMusics, SearchAlbumsQuery, SearchArtistsQuery, SearchMatchMode, SearchMusicsQuery,
    },
    resource::{ResourceInstanceId, ResourceObservation, ResourceRetention},
    settings::{
        BackendSettings, CatalogUpdatePolicy, DisplayMode, FontSelection, FrameRateLimit, FrontendSettings, LyricFont,
        PlayerPreferences, ShellGlassSettings, UiScalePreference,
    },
    sharing::{ContentSource, FavoritedSyncMetaDto},
    zone_control::{ZoneQueueReadVersion, ZoneQueueRef, ZoneTarget, ZoneWorkspaceEditOutcome},
};

// ── Ping/网络诊断 ──

#[derive(Serialize, Deserialize)]
pub struct PingInvoke {
    pub timestamp_ms: chrono::DateTime<chrono::Utc>,
    pub public_key: iroh::PublicKey,
}

#[derive(Serialize, Deserialize)]
pub struct PingReturn {
    pub success: bool,
    pub timestamp_ms: chrono::DateTime<chrono::Utc>,
    pub recv_latency_ms: u32,
}

#[derive(Serialize, Deserialize)]
pub struct PingAllReturn {
    pub success: std::collections::HashMap<iroh::PublicKey, PingReturn>,
    pub errors: std::collections::HashMap<iroh::PublicKey, PingReturn>,
}

// ── 元数据和内容发现 ──

pub type GetMusiclistsReturn = Vec<MusicListDisplayMeta>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FavoritedMusiclistInfo {
    pub meta: MusicListDisplayMeta,
    pub source: ContentSource,
    pub sync_meta: FavoritedSyncMetaDto,
}
pub type GetFavoritedMusiclistsReturn = Vec<FavoritedMusiclistInfo>;

// ── 音乐库管理 ──

/// 库查询的 parent_id 过滤条件
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub enum ParentFilter {
    /// 不过滤（返回全部）
    #[default]
    Any,
    /// 根库（parent_id IS NULL）
    Root,
    /// 指定父库的直接子库（parent_id = ?）
    ChildOf(LibraryId),
}

#[derive(Serialize, Deserialize, Default)]
pub struct GetLibraryInvoke {
    pub ids: Option<Vec<LibraryId>>,
    #[serde(default)]
    pub parent_filter: ParentFilter,
}
pub type GetLibraryReturn = Vec<Library>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCursor {
    pub name: String,
    pub id: LibraryId,
}

/// Current libraries in stable (name, id) order. Explicit IDs override the
/// parent filter, matching GetLibrary; continuations retain the same scope.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetLibraryPageInvoke {
    pub ids: Option<Vec<LibraryId>>,
    pub parent_filter: ParentFilter,
    pub cursor: Option<LibraryCursor>,
    pub limit: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetLibraryPageReturn {
    pub items: Vec<Library>,
    pub has_more: bool,
    pub next_cursor: Option<LibraryCursor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetLocalRootLibraryScanPageInvoke {
    pub cursor: Option<LibraryCursor>,
    pub limit: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetLocalRootLibraryScanPageReturn {
    pub items: Vec<RootLibraryScrapeStatsSnapshot>,
    pub has_more: bool,
    pub next_cursor: Option<LibraryCursor>,
}

#[derive(Default)]
pub struct SetLibraryScanPolicyInvoke {
    /// Omitted = unchanged, Some(None) = resume following the root default.
    pub retention: Option<Option<crate::structs::settings::AudioRetention>>,
    pub network_mount: Option<bool>,
    pub library_id: LibraryId,
    pub basic_mode: Option<bool>,
    pub auto_watch: Option<bool>,
}
pub type SetLibraryScanPolicyReturn = crate::structs::library::LibraryScanPolicy;

#[derive(Default)]
pub struct AddLibraryInvoke {
    pub network_mount: bool,
    pub folder_path: String,
}

/// Initial scan submission after the library has been persisted, not completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LibraryInitialScan {
    Started,
    AlreadyRunning,
    StartFailed,
}

/// Explicit local conversion, independent of playback retention and directory scans.
pub struct ImportCueInvoke {
    pub path: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportCueReturn {
    MainLibraryUnavailable,
    InvalidImage,
    DestinationConflict,
    Published {
        library_id: LibraryId,
        reused: bool,
        initial_scan: LibraryInitialScan,
    },
}

pub struct AddLibraryReturn {
    pub msg: String,
    pub library_id: LibraryId,
    pub initial_scan: LibraryInitialScan,
    pub scan: Option<LibraryScanSubmission>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoveLibraryRejection {
    NotFound,
    RootBusy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveLibraryInvoke {
    pub id: LibraryId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoveLibraryReturn {
    Removed,
    Rejected(RemoveLibraryRejection),
}

pub struct RescanLibraryInvoke {
    pub id: LibraryId,
}

/// Submission receipt only. Local scans and external updates retain distinct owners.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LibraryScanSubmission {
    Local { activity_id: String },
    CatalogUpdate { operation_id: String },
}
pub type RescanLibraryReturn = LibraryScanSubmission;

pub struct GetRootScanStatusInvoke {
    pub library_id: LibraryId,
}
pub type GetRootScanStatusReturn = crate::structs::library::RootScanStatus;

pub struct StopRootScanInvoke {
    pub library_id: LibraryId,
    pub activity_id: String,
}
pub type StopRootScanReturn = crate::structs::library::RootScanStopReturn;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescanAllLibrariesInvoke;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescanAllLibrariesReturn {
    pub accepted_root_ids: Vec<LibraryId>,
    pub skipped_busy_root_ids: Vec<LibraryId>,
    #[serde(default)]
    pub submissions: Vec<RootScanSubmission>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootScanSubmission {
    pub library_id: LibraryId,
    pub scan: LibraryScanSubmission,
}

pub type GetLocalRootLibraryScanSnapshotsReturn = Vec<RootLibraryScrapeStatsSnapshot>;

// ── 播放列表和歌单 ──

pub struct GetPlaylistInvoke {
    pub id: MusicListId,
}

/// 播放列表详情返回（包含元数据和关联的 music_ids）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetPlaylistReturn {
    pub music_list: MusicList,
    pub music_ids: Vec<MusicId>,
}

pub struct DeletePlaylistInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub expected_revision: u64,
    pub playlist_id: MusicListId,
}
/// Returned only after the queue mutation committed. Issues describe remaining obligations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDeletionOutcome {
    pub issues: Vec<QueueMutationIssue>,
    /// A later valid intent replaced the playback successor, independently of issues.
    pub superseded_zones: Vec<ZoneId>,
    /// The committed mutation removed the queue itself.
    #[serde(default)]
    pub queue_deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueMutationIssue {
    pub kind: QueueMutationIssueKind,
    pub zone_id: Option<ZoneId>,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueMutationIssueKind {
    PlaybackHandoff,
    WorkspacePersistence,
    ProjectionRefresh,
}

pub type DeletePlaylistReturn = crate::structs::zone_control::ZoneWorkspaceEditOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenamePlaylistInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    #[serde(default)]
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub playlist_id: MusicListId,
    pub expected_name: String,
    pub name: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueWorkspaceMutationOutcome {
    pub zone_id: ZoneId,
    pub queue_id: MusicListId,
    pub snapshot: Option<ZoneWorkspaceSnapshot>,
    pub issues: Vec<QueueMutationIssue>,
}
pub type RenamePlaylistReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveZoneWorkspaceQueueInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub expected_revision: u64,
    pub playlist_id: MusicListId,
    /// None appends to the end of the workspace.
    pub before_queue_id: Option<MusicListId>,
}
pub type MoveZoneWorkspaceQueueReturn = crate::structs::zone_control::ZoneWorkspaceEditOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteOtherZoneQueuesInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub expected_revision: u64,
    pub keep_playlist_id: MusicListId,
}
pub type DeleteOtherZoneQueuesReturn = crate::structs::zone_control::ZoneWorkspaceEditOutcome;

pub struct GetMusiclistInvoke {
    pub id: MusicListId,
}

/// 歌单详情返回（包含元数据和关联的 music_ids）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusiclistReturn {
    pub music_list: MusicList,
    pub music_ids: Vec<MusicId>,
    pub resolved_cover_hash: String,
    /// Whether the backend authority permits ordinary local deletion.
    pub can_delete: bool,
    /// Whether the backend authority permits ordinary local rename.
    pub can_rename: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetMusiclistEntriesInvoke {
    pub musiclist_id: MusicListId,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetMusiclistEntriesReturn {
    pub items: Vec<PlaylistTrackEntry>,
    pub total: u64,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendMusiclistEntryInvoke {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub musiclist_id: MusicListId,
    pub music_id: MusicId,
}

pub type AppendMusiclistEntryReturn = ();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveMusiclistEntryInvoke {
    pub musiclist_id: MusicListId,
    pub entry_id: MusicListEntryId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveMusiclistEntryInvoke {
    pub musiclist_id: MusicListId,
    pub entry_id: MusicListEntryId,
    pub target: PlaylistMoveTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicLikeUnavailableReason {
    SelectionChanged,
    MusicNotLocalized,
    DefaultMusiclistUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicLikeState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub requested_music_id: MusicId,
    pub resolved_music_id: MusicId,
    pub musiclist_id: MusicListId,
    pub musiclist_revision: u64,
    pub is_liked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetMusicLikeStateInvoke {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub music_id: MusicId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GetMusicLikeStateReturn {
    Available(MusicLikeState),
    Unavailable(MusicLikeUnavailableReason),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMusicLikedInvoke {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub music_id: MusicId,
    pub is_liked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetMusicLikedReturn {
    Applied { state: MusicLikeState, changed: bool },
    Rejected(MusicLikeUnavailableReason),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateMusiclistInvoke {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub note: String,
    /// One-time local input. Only the imported artwork hash belongs to the collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_upload_path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateMusiclistReturn {
    pub musiclist: MusicList,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavePlaylistAsMusiclistInvoke {
    pub queue: crate::structs::zone_control::ZoneQueueRef,
    pub name: String,
    #[serde(default)]
    pub expected_version: Option<crate::structs::zone_control::ZoneQueueReadVersion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavePlaylistAsMusiclistReturn {
    pub musiclist: MusicList,
}

pub struct UpdateMusiclistInvoke {
    pub musiclist: MusicList,
    pub cover_upload_path: Option<String>,
}
pub type UpdateMusiclistReturn = ();

/// Omitted fields retain their current values. An empty note or description clears that field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMusiclistFieldsInvoke {
    pub musiclist_id: MusicListId,
    pub name: Option<String>,
    pub description: Option<String>,
    pub note: Option<String>,
}

pub struct DeleteMusiclistInvoke {
    pub musiclist_id: MusicListId,
}
pub type DeleteMusiclistReturn = ();

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PlaylistImportFormat {
    M3u,
    M3u8,
    Pls,
    Xspf,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PlaylistImportSkipReason {
    NotInLibrary,
    LibraryPathMissing,
    AmbiguousMatch,
    RemoteUrlUnsupported,
    InvalidEntry,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaylistImportSkipCount {
    pub reason: PlaylistImportSkipReason,
    pub count: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaylistImportSkippedSample {
    pub display: String,
    pub reason: PlaylistImportSkipReason,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaylistImportWarning {
    pub key: String,
    pub args: HashMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateMusiclistImportDraftInvoke {
    pub file_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanMusiclistImportDirectoryInvoke {
    pub directory: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusiclistImportFile {
    pub file_path: String,
    pub relative_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanMusiclistImportDirectoryReturn {
    pub files: Vec<MusiclistImportFile>,
    /// Relative display paths; includes the root when it cannot be read.
    pub unreadable_paths: Vec<String>,
}

/// Batch preparation returns a stable per-file failure instead of emitting a warning toast.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PrepareMusiclistImportFileReturn {
    Prepared(CreateMusiclistImportDraftReturn),
    Failed { warning_key: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistImportPreview {
    pub detected_format: PlaylistImportFormat,
    pub suggested_name: String,
    pub total_entries: u32,
    pub matched_entries: u32,
    pub title_matched_entries: u32,
    pub duplicate_entries: u32,
    pub remote_url_entries: u32,
    pub invalid_entries: u32,
    pub skipped_entries: u32,
    pub skip_breakdown: Vec<PlaylistImportSkipCount>,
    pub skipped_samples: Vec<PlaylistImportSkippedSample>,
    pub warnings: Vec<PlaylistImportWarning>,
}

impl PlaylistImportPreview {
    pub fn assert_count_invariants(&self) {
        assert_eq!(
            self.total_entries,
            self.matched_entries + self.skipped_entries,
            "playlist import total must equal matched plus skipped"
        );
        assert_eq!(
            self.skipped_entries,
            self.skip_breakdown.iter().map(|item| item.count).sum::<u32>(),
            "playlist import skipped total must equal its breakdown"
        );
        assert!(
            self.title_matched_entries <= self.matched_entries,
            "title matches must be a subset of matched entries"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateMusiclistImportDraftReturn {
    Ready {
        draft_musiclist_id: MusicListId,
        preview: PlaylistImportPreview,
    },
    NoMatches {
        preview: PlaylistImportPreview,
        library_empty: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfirmMusiclistImportDraftInvoke {
    pub musiclist_id: MusicListId,
    pub override_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfirmMusiclistImportDraftReturn {
    pub musiclist: MusicList,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CancelMusiclistImportDraftInvoke {
    pub musiclist_id: MusicListId,
}

pub type CancelMusiclistImportDraftReturn = ();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMusiclistM3u8Invoke {
    pub musiclist_id: MusicListId,
    pub destination_directory: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportMusiclistM3u8Result {
    pub output_path: String,
    pub total_entries: u32,
    pub written_entries: u32,
    pub filename_entries: u32,
    pub title_fallback_entries: u32,
    pub excluded_entries: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportMusiclistM3u8ErrorKind {
    MusiclistNotExportable,
    DestinationRequired,
    DestinationNotAllowed,
    DestinationUnavailable,
    SafeFilenameUnavailable,
    FileCommitFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportMusiclistM3u8Return {
    Success(ExportMusiclistM3u8Result),
    Failure(ExportMusiclistM3u8ErrorKind),
}

// ── 输出设备 ──

pub struct GetOutputDevicesInvoke;
pub type GetOutputDevicesReturn = Vec<AudioDeviceInfoSerializable>;

// ── 文件系统/存储 ──

pub struct ListDirectoryInvoke {
    pub path: String,
    /// Look up the current directory in the local catalog when choosing a library root.
    pub check_library_membership: bool,
}
pub struct ListDirectoryReturn {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub entries: Vec<FsEntry>,
    /// None when the caller did not ask or this observation could not be made.
    pub library_membership: Option<bool>,
}

pub struct GetStorageRootsInvoke;
pub type GetStorageRootsReturn = Vec<StorageRoot>;

// ── 已发现客户端 ──

/// Latest conclusive observation for browsing a remote catalog in this runtime.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteBrowseAvailability {
    #[default]
    Unconfirmed,
    Offline,
    Ready {
        publication: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredClientInfo {
    pub endpoint_id: String,
    pub display_name: String,
    #[serde(default)]
    pub nickname: String,
    pub device_type: DeviceType,
    pub is_reachable: bool,
    #[serde(default)]
    pub browse_availability: RemoteBrowseAvailability,
    #[serde(default)]
    pub outbound_trust: OutboundTrust,
    #[serde(default)]
    pub inbound_trust: InboundTrust,
    #[serde(default)]
    pub remote_permissions: Permissions,
    #[serde(default)]
    pub granted_permissions: Permissions,
    #[serde(default)]
    pub granted_role: Option<DeviceRole>,
    #[serde(default)]
    pub granted_relation: Option<UserRelation>,
    #[serde(default)]
    pub offering: Option<OfferingLevel>,
    #[serde(default)]
    pub last_seen_ts: u64,
    #[serde(default)]
    pub direct_addresses: Vec<DirectAddress>,
    #[serde(default)]
    pub relationship_view: PeerRelationshipView,
}

pub struct GetDiscoveredClientsInvoke;
pub type GetDiscoveredClientsReturn = Vec<DiscoveredClientInfo>;

pub struct GetDiscoveryCandidatesInvoke;
pub type GetDiscoveryCandidatesReturn = Vec<DiscoveryCandidateInfo>;

// ── 远程内容 ──

#[derive(Default)]
pub struct GetRemoteLibraryInvoke {
    pub endpoint_id: Option<String>,
    pub ids: Option<Vec<String>>,
    pub parent_filter: ParentFilter,
}
pub type GetRemoteLibraryReturn = Vec<(String, Vec<Library>)>;

#[derive(Debug, thiserror::Error)]
pub enum RemoteLibraryScopeError {
    #[error("remote library is not visible")]
    Unavailable,
    #[error("remote child library scope could not be confirmed")]
    Incomplete,
}

pub struct GetRemoteOutputDevicesInvoke {
    pub endpoint_id: Option<String>,
}
pub type GetRemoteOutputDevicesReturn = Vec<(String, Vec<AudioDeviceInfoSerializable>)>;

// ── 身份 ──

pub struct GetLocalIdentityInvoke;
pub type GetLocalIdentityReturn = LocalIdentityInfo;

pub struct UpdateDisplayNameInvoke {
    pub display_name: String,
}
pub type UpdateDisplayNameReturn = LocalIdentityInfo;

// ── 数据库管理 ──

#[derive(Debug, Clone)]
pub enum DbTableKind {
    Library,
    MusicList,
    DeviceConfig,
    ZoneConfig,
    Loudness,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbStats {
    pub music_count: u64,
    pub library_count: u64,
    pub music_list_count: u64,
    pub device_config_count: u64,
    pub zone_config_count: u64,
    pub loudness_count: u64,
    pub cover_cache_size_bytes: u64,
    pub audio_cache: AudioCacheStats,
    #[serde(default)]
    pub main_library_audio: AudioCacheStats,
    pub audio_retention: crate::structs::settings::AudioRetention,
    pub main_shared: bool,
    pub skip_lossy_upscales: bool,
    pub automatic_auxiliary_fetch: bool,
    pub retain_referenced_covers: bool,
    pub catalog_update_policy: crate::structs::settings::CatalogUpdatePolicy,
    pub cleanup_libraries: Vec<LibraryMeta>,
}

pub struct GetDbStatsInvoke;
pub type GetDbStatsReturn = DbStats;

pub struct ClearDbTableInvoke {
    pub table_kind: DbTableKind,
}
pub type ClearDbTableReturn = u64;

pub struct ClearCoverCacheInvoke;
pub type ClearCoverCacheReturn = u64;

pub struct ClearAudioCacheInvoke;
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCacheStats {
    pub files: u64,
    pub bytes: u64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearAudioCacheReturn {
    pub deleted_files: u64,
    pub deleted_bytes: u64,
    pub busy: u64,
    pub changed: u64,
    pub missing: u64,
    pub failed: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetAudioRetentionInvoke {
    pub retention: crate::structs::settings::AudioRetention,
}
pub type SetAudioRetentionReturn = crate::structs::library::LibraryRetention;
pub type GetNetworkAudioRetentionReturn = crate::structs::library::LibraryRetention;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSkipLossyUpscalesInvoke {
    pub enabled: bool,
}
pub type SetSkipLossyUpscalesReturn = bool;

/// A local management selection. A song alone cannot identify a cached file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAudioRef {
    pub original_id: MusicId,
    pub content_key: crate::structs::resource::FileContentKey,
    pub observation: ResourceObservation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedAudio {
    pub path: String,
    pub file: CachedAudioRef,
    pub meta: MusicMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetAudioCachePageInvoke {
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GetAudioCachePageReturn {
    pub total: u32,
    /// Same complete cache files as `total`, across all pages.
    pub total_bytes: u64,
    pub items: Vec<CachedAudio>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveToLibraryInvoke {
    Cache(CachedAudioRef),
    /// File already present in the main library, with a different association.
    Existing {
        original_id: MusicId,
        content_key: crate::structs::resource::FileContentKey,
        /// Before the upgrade backfill finishes, a file may have only its old reference.
        selection: Option<CatalogPositionSelection>,
    },
}
pub type SaveToLibraryReturn = CatalogEditOutcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ResourceFileTarget {
    /// A single OS open request, in delivery order. Paths stay on the local device.
    Opened(crate::frontend_wake::ForegroundActivation),
    Cache(CachedAudioRef),
    Library {
        original_id: MusicId,
        observation: ResourceObservation,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayResourceFileInvoke {
    pub guard: super::PlaybackAuthorityGuard,
    pub file: ResourceFileTarget,
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub queue_name: String,
}
pub type PlayResourceFileReturn = super::PlaybackReceipt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetCatalogUpdatePolicyInvoke {
    pub policy: CatalogUpdatePolicy,
}
pub type SetCatalogUpdatePolicyReturn = CatalogUpdatePolicy;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCatalogInvoke {
    pub library_id: Option<String>,
    pub limit: u32,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanupCatalogReturn {
    pub deleted: u64,
    pub skipped: u64,
    pub has_more: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteMusicResourceFileInvoke {
    pub observation: ResourceObservation,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceFileDeleteOutcome {
    Deleted,
    AlreadyMissing,
    Changed,
    Busy,
    Failed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteMusicResourceFileReturn {
    pub outcome: ResourceFileDeleteOutcome,
    pub deleted_bytes: u64,
    pub detail: Option<MusicFileDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactoryResetMode {
    Basic,
    Full,
}

pub struct FactoryResetInvoke {
    pub mode: FactoryResetMode,
}
pub type FactoryResetReturn = ();

pub struct SubscribeControlBarInvoke;
pub type SubscribeControlBarReturn = ();
/// Correlates one current-baseline read with its ordered delivery proof.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshCurrentPlaybackBaselineInvoke {
    pub request_id: Uuid,
}
pub type RefreshCurrentPlaybackBaselineReturn = ();

// ── 应用设置 ──

pub struct GetFrontendSettingsInvoke;
pub type GetFrontendSettingsReturn = FrontendSettings;

/// A UI gesture writes its own setting, never a previously read snapshot.
/// Theme mode and accent are one user choice.
#[derive(Debug, Clone)]
pub enum SetFrontendSettingsInvoke {
    Locale(Option<String>),
    CloseBehavior(crate::structs::settings::CloseBehavior),
    RenderBackend(crate::structs::settings::RenderBackend),
    Theme { id: String, accent: Option<[u8; 3]> },
    HomeShortcutsOpen(bool),
    MusiclistRows(bool),
}

impl SetFrontendSettingsInvoke {
    pub fn apply_to(self, settings: &mut FrontendSettings) {
        match self {
            Self::Locale(locale) => settings.locale = locale,
            Self::CloseBehavior(value) => settings.close_behavior = value,
            Self::RenderBackend(value) => settings.render_backend = value,
            Self::Theme { id, accent } => {
                settings.theme_id = id;
                settings.theme_accent = accent;
            }
            Self::HomeShortcutsOpen(value) => settings.home_shortcuts_open = value,
            Self::MusiclistRows(value) => settings.musiclist_rows = value,
        }
    }
}
pub type SetFrontendSettingsReturn = ();

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetAppearancePreferencesInvoke {
    pub player: PlayerPreferences,
    #[serde(default)]
    pub lyric_font: LyricFont,
    pub shell_glass: ShellGlassSettings,
}
pub type SetAppearancePreferencesReturn = SetAppearancePreferencesInvoke;

impl SetAppearancePreferencesInvoke {
    pub fn normalized(self) -> Self {
        Self {
            player: self.player.normalized(),
            lyric_font: self.lyric_font,
            shell_glass: self.shell_glass.normalized(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetUpdateCheckEnabledInvoke {
    pub enabled: bool,
}
pub type SetUpdateCheckEnabledReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFontSelectionInvoke {
    pub font_selection: FontSelection,
}
pub type SetFontSelectionReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDisplayModeInvoke {
    pub display_mode: DisplayMode,
}
pub type SetDisplayModeReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetFrameRateLimitInvoke {
    pub frame_rate_limit: FrameRateLimit,
}
pub type SetFrameRateLimitReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetUiScaleInvoke {
    pub ui_scale: UiScalePreference,
}
pub type SetUiScaleReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDesktopLoginAutostartInvoke {
    pub enabled: bool,
}
pub type SetDesktopLoginAutostartReturn = DesktopLoginAutostartStatus;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetDesktopLoginAutostartStatusInvoke;
pub type GetDesktopLoginAutostartStatusReturn = DesktopLoginAutostartStatus;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopLoginAutostartStatus {
    pub desired_enabled: bool,
    pub actual_state: DesktopLoginAutostartActualState,
    pub can_modify: bool,
}

#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopLoginAutostartActualState {
    Enabled,
    Disabled,
    DisabledByOs,
    Mismatched { found: String },
    Broken { found: String },
    Unknown(DesktopLoginAutostartUnknownReason),
}

#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopLoginAutostartUnknownReason {
    UnsupportedPlatform,
    MissingExecutablePath,
    UnsupportedPackageLayout,
    CommandLineTooLong,
    PermissionDenied,
    ReadFailed,
    InvalidOsEntry,
}

pub struct GetBackendSettingsInvoke;
pub type GetBackendSettingsReturn = BackendSettings;

/// One atomic update, shared by desktop controls and the local controller.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetNetworkPreferencesInvoke {
    pub enabled: Option<bool>,
    pub port: Option<crate::structs::settings::ListenPort>,
    pub nat: Option<bool>,
    pub congestion: Option<crate::structs::settings::CongestionControl>,
    pub ip_history_probe: Option<bool>,
}

impl SetNetworkPreferencesInvoke {
    pub fn apply(self, settings: &mut BackendSettings) {
        if let Some(enabled) = self.enabled {
            settings.network_services_enabled = enabled;
        }
        if let Some(port) = self.port {
            settings.set_listen_port(port.fixed());
        }
        if let Some(nat) = self.nat {
            settings.enhanced_connection_enabled = nat;
        }
        if let Some(algorithm) = self.congestion {
            settings.congestion_control = algorithm;
        }
        if let Some(probe) = self.ip_history_probe {
            settings.ip_history_probe_enabled = probe;
        }
    }
}

/// Saved preferences, the bound endpoint and settings that require a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkServicesSettingsStatus {
    pub enabled: bool,
    pub runtime: crate::structs::lifecycle::NetworkStatus,
    pub restart_required: bool,
    pub saved: crate::structs::settings::NetworkStartupPreferences,
    pub active: Option<crate::structs::settings::NetworkStartupPreferences>,
    pub ip_history_probe: bool,
}

impl NetworkServicesSettingsStatus {
    pub fn new(
        settings: &BackendSettings,
        runtime: crate::structs::lifecycle::NetworkStatus,
        active: Option<crate::structs::settings::NetworkStartupPreferences>,
    ) -> Self {
        let enabled = settings.network_services_enabled;
        let running = matches!(runtime, crate::structs::lifecycle::NetworkStatus::Running { .. });
        let saved = settings.into();
        Self {
            enabled,
            runtime,
            saved,
            active,
            ip_history_probe: settings.ip_history_probe_enabled,
            restart_required: enabled != running || active.is_some_and(|bound| bound != saved),
        }
    }
}

/// Runtime view of this device's connection to the configured cross-network relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IrohRelayStatus {
    Disabled,
    Connecting,
    Connected,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetEnhancedScanInvoke {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetEnhancedScanReturn {
    pub enabled: bool,
}

// ── 网络策略 ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetNetworkPolicyReturn {
    pub policy: NetworkPolicy,
}

// ── 刮削请求 ──

/// 请求优先刮削指定音乐的元数据（用户查看详情/播放时触发）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestScrapeInvoke {
    pub music_ids: Vec<MusicId>,
    /// 远端 endpoint_id：非空时表示所有 music_ids 均为远端 ID，直接转发
    pub endpoint_id: Option<String>,
}

// ── 直连管理 ──

pub type GetLocalPairingAddressesReturn = Vec<SocketAddr>;

#[derive(Serialize, Deserialize)]
pub struct ConnectDirectInvoke {
    /// 用户输入的地址（支持 IP、IP:port、域名、域名:port）
    pub address: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConnectDirectStatus {
    /// 新设备连接成功，已添加到陌生列表（不持久化）
    NewDevice,
    /// PublicKey 已知，地址已合并到已有设备
    Merged,
    /// 已自动发现的陌生设备，无需重复操作
    AlreadyExists,
    /// 设备已被屏蔽
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectDirectReturn {
    /// 连接结果状态
    pub status: ConnectDirectStatus,
    /// 连接后的对端设备信息（Blocked 时可能为空）
    pub client_info: Option<DiscoveredClientInfo>,
}

#[derive(Serialize, Deserialize)]
pub struct RetryOfflineClientProbeInvoke {
    pub endpoint_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetryOfflineClientProbeStatus {
    Connected,
    AlreadyReachable,
    NoUsableAddress,
    Blocked,
    NetworkUnavailable,
    Busy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryOfflineClientProbeReturn {
    pub status: RetryOfflineClientProbeStatus,
}

#[derive(Serialize, Deserialize)]
pub struct RemoveDirectAddressInvoke {
    /// 目标设备的 endpoint ID (PublicKey string)
    pub endpoint_id: String,
    /// 要移除的地址主机部分
    pub host: String,
    /// 要移除的地址端口
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixFirewallReturn {
    /// 修复结果："added" | "already_exists" | "not_needed" | "error"
    pub status: String,
    /// 错误或提示信息
    pub message: String,
}

// ── 分页查询 ──

/// A local catalog filter is part of the ordered view. Peer browse requests stay unchanged.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetLibraryMusicsInvoke {
    #[serde(flatten)]
    pub query: GetLibraryMusicsQuery,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub filter: String,
}

impl From<GetLibraryMusicsQuery> for GetLibraryMusicsInvoke {
    fn from(query: GetLibraryMusicsQuery) -> Self {
        Self {
            query,
            filter: String::new(),
        }
    }
}

pub type GetLibraryMusicsReturn = PaginatedMusics;

pub type GetAlbumsInvoke = GetAlbumsQuery;
pub type GetAlbumsReturn = PaginatedAlbums;

pub type GetArtistsInvoke = GetArtistsQuery;
pub type GetArtistsReturn = PaginatedArtists;

pub type GetAlbumTracksInvoke = GetAlbumTracksQuery;
pub type GetAlbumTracksReturn = crate::structs::query::AlbumDetailPayload;

pub type GetArtistTracksInvoke = GetArtistTracksQuery;
pub type GetArtistTracksReturn = ArtistDetailPayload;

pub type GetListTracksInvoke = GetListTracksQuery;
pub type GetListTracksReturn = PaginatedMusics;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetPlaylistTracksInvoke {
    pub playlist_id: MusicListId,
    pub offset: u32,
    pub limit: u32,
    #[serde(default)]
    pub view: Option<ResolvedPlaylistTrackOrderView>,
}

/// Presentation for a network queue entry. The source address remains on its owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueLiveSource {
    pub owner: Option<crate::EndpointId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaylistTrackEntry {
    pub entry_id: MusicListEntryId,
    pub sort_order: i64,
    /// Retained member target; use for playback, copying and file operations.
    pub music_id: MusicId,
    /// Effective catalog metadata for display, independent of the member target.
    pub music: MusicMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_source: Option<QueueLiveSource>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetPlaylistTracksReturn {
    pub items: Vec<PlaylistTrackEntry>,
    pub total: u64,
    pub has_more: bool,
    #[serde(default)]
    pub resolved_view: ResolvedPlaylistTrackOrderView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_order: Option<QueueWorkingOrderSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_playback_state: Option<QueuePlaybackState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editable_authority: Option<PlaylistEditableAuthoritySnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemovePlaylistTrackInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub playlist_id: MusicListId,
    pub entry_id: MusicListEntryId,
}

pub type RemovePlaylistTrackReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetPlaylistTrackIndexInvoke {
    pub playlist_id: MusicListId,
    pub entry_id: MusicListEntryId,
    #[serde(default)]
    pub view: Option<ResolvedPlaylistTrackOrderView>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetPlaylistTrackIndexReturn {
    pub index: Option<u64>,
    #[serde(default)]
    pub resolved_view: ResolvedPlaylistTrackOrderView,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetZoneWorkspaceSnapshotInvoke {
    pub zone_id: ZoneId,
}
pub type GetZoneWorkspaceSnapshotReturn = ZoneWorkspaceSnapshot;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetZoneWorkspaceCurrentQueueInvoke {
    pub zone_id: ZoneId,
    pub playlist_id: MusicListId,
}
pub type SetZoneWorkspaceCurrentQueueReturn = QueueWorkspaceMutationOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopyPlaylistVisibleOrderToZoneInvoke {
    pub source: ZoneQueueRef,
    pub expected_version: Option<ZoneQueueReadVersion>,
    pub target: ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub expected_revision: u64,
    pub name: Option<String>,
}

pub type CopyPlaylistVisibleOrderToZoneReturn = ZoneWorkspaceEditOutcome;

/// Local catalog search. Library membership does not change the P2P query.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchMusicsInvoke {
    #[serde(flatten)]
    pub query: SearchMusicsQuery,
    #[serde(default)]
    pub library_id: Option<LibraryId>,
}
pub type SearchMusicsReturn = PaginatedMusics;

pub type SearchAlbumsInvoke = SearchAlbumsQuery;
pub type SearchAlbumsReturn = PaginatedAlbums;

pub type SearchArtistsInvoke = SearchArtistsQuery;
pub type SearchArtistsReturn = PaginatedArtists;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueInsertPosition {
    Next,
    End,
}

/// A catalog ID belongs to its provider; a shared Queue occurrence belongs to
/// its host. Keep these namespaces explicit when submitting selected content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ZoneQueueAddSource {
    Music {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<crate::structs::music::TrackSelection>,
        music_id: MusicId,
        endpoint_id: Option<String>,
    },
    Entry {
        entry: crate::structs::zone_control::ZoneEntryRef,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddSearchMusicToPlaylistInvoke {
    pub source: ZoneQueueAddSource,
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub queue_id: MusicListId,
    pub position: QueueInsertPosition,
}
pub type AddSearchMusicToPlaylistReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

// ── 播放列表排序 ──

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReorderPlaylistInvoke {
    pub zone_target: ZoneTarget,
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub expected_version: ZoneQueueReadVersion,
    pub playlist_id: MusicListId,
    pub sort_field: SortField,
    pub sort_order: SortOrder,
}

pub type ReorderPlaylistReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovePlaylistEntryInvoke {
    pub zone_target: crate::structs::zone_control::ZoneTarget,
    #[serde(default)]
    pub remote: Option<super::RemoteZonePlaybackAuthority>,
    pub queue_id: MusicListId,
    pub moved_entry_id: MusicListEntryId,
    pub target: PlaylistMoveTarget,
    pub authority_guard: PlaylistMoveAuthorityGuard,
}

pub type MovePlaylistEntryReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

// ── 远程搜索 ──

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRemoteMusicsInvoke {
    pub endpoint_id: String,
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    #[serde(default)]
    pub match_mode: SearchMatchMode,
    #[serde(default)]
    pub sort_by: Option<SortField>,
    #[serde(default)]
    pub sort_order: Option<SortOrder>,
}
pub type SearchRemoteMusicsReturn = PaginatedMusics;

impl SearchRemoteMusicsInvoke {
    pub fn query(&self) -> SearchMusicsQuery {
        SearchMusicsQuery {
            keyword: self.keyword.clone(),
            offset: self.offset,
            limit: self.limit,
            match_mode: self.match_mode,
            sort_by: self.sort_by,
            sort_order: self.sort_order,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRemoteAlbumsInvoke {
    pub endpoint_id: String,
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    pub match_mode: SearchMatchMode,
    pub sort_by: AlbumSortField,
    pub sort_order: SortOrder,
}
pub type SearchRemoteAlbumsReturn = PaginatedAlbums;

impl SearchRemoteAlbumsInvoke {
    pub fn query(&self) -> SearchAlbumsQuery {
        SearchAlbumsQuery {
            keyword: self.keyword.clone(),
            offset: self.offset,
            limit: self.limit,
            match_mode: self.match_mode,
            sort_by: self.sort_by,
            sort_order: self.sort_order,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchRemoteArtistsInvoke {
    pub endpoint_id: String,
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    pub match_mode: SearchMatchMode,
    pub sort_by: ArtistSortField,
    pub sort_order: SortOrder,
}
pub type SearchRemoteArtistsReturn = PaginatedArtists;

impl SearchRemoteArtistsInvoke {
    pub fn query(&self) -> SearchArtistsQuery {
        SearchArtistsQuery {
            keyword: self.keyword.clone(),
            offset: self.offset,
            limit: self.limit,
            match_mode: self.match_mode,
            sort_by: self.sort_by,
            sort_order: self.sort_order,
        }
    }
}

// ── Commercial authorization ───────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StartAssistedActivationInvoke {
    pub endpoint_id: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CancelAssistedActivationInvoke {
    pub operation_id: uuid::Uuid,
}
/// Current projection, including Installed if installation won the race.
pub type CancelAssistedActivationReturn = std::result::Result<AssistedActivationView, AssistedActivationFailure>;
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PrepareAssistedActivationAccountInvoke {
    pub operation_id: uuid::Uuid,
    pub choice: AssistedActivationAccountChoice,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DecideAssistedActivationInvoke {
    pub operation_id: uuid::Uuid,
    pub decision: AssistedActivationDecision,
}
pub type StartAssistedActivationReturn = std::result::Result<uuid::Uuid, AssistedActivationFailure>;
pub type PrepareAssistedActivationAccountReturn = std::result::Result<(), AssistedActivationFailure>;
pub type DecideAssistedActivationReturn = std::result::Result<(), AssistedActivationFailure>;
pub type GetAssistedActivationReturn = AssistedActivationView;

pub type GetCommercialAuthorizationReturn = CommercialAuthorizationView;
pub type RefreshCommercialAuthorizationReturn = CommercialAuthorizationView;
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StartCommercialLoginInvoke {
    pub intent: CommercialBrowserLoginIntent,
}
pub type StartCommercialLoginReturn = CommercialLoginStartOutcome;
pub type GetCurrentCommercialLoginReturn = CommercialCurrentLoginState;
pub type RefreshCurrentCommercialLoginReturn = CommercialLoginRefreshOutcome;
pub type ReopenCurrentCommercialLoginReturn = ();
pub type StartCommercialDeviceLoginReturn = CommercialDeviceLoginStart;
pub type PollCommercialDeviceLoginReturn = CommercialDeviceLoginPoll;
pub type CancelCommercialDeviceLoginReturn = ();
pub type LogoutCommercialPlatformSessionReturn = CommercialAuthorizationView;
pub type StartCommercialTrialReturn = CommercialAuthorizationMutationOutcome;
pub type EnableCommercialCurrentDeviceReturn = CommercialAuthorizationMutationOutcome;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct OpenCommercialPageInvoke {
    pub page: CommercialPageKind,
}

pub type GetCommercialPageUrlInvoke = OpenCommercialPageInvoke;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PollCommercialDeviceLoginInvoke {
    pub attempt_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CancelCommercialDeviceLoginInvoke {
    pub attempt_id: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn export_musiclist_m3u8_dtos_roundtrip_json() {
        let request = ExportMusiclistM3u8Invoke {
            musiclist_id: "list-a".to_string(),
            destination_directory: Some("chosen-directory".to_string()),
        };
        let request_json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            serde_json::from_value::<ExportMusiclistM3u8Invoke>(request_json).unwrap(),
            request
        );

        let response = ExportMusiclistM3u8Return::Success(ExportMusiclistM3u8Result {
            output_path: "export.m3u8".to_string(),
            total_entries: 5,
            written_entries: 4,
            filename_entries: 3,
            title_fallback_entries: 1,
            excluded_entries: 1,
        });
        let response_json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            serde_json::from_value::<ExportMusiclistM3u8Return>(response_json).unwrap(),
            response
        );
    }

    #[test]
    fn export_musiclist_m3u8_failure_variants_roundtrip_json() {
        let kinds = [
            ExportMusiclistM3u8ErrorKind::MusiclistNotExportable,
            ExportMusiclistM3u8ErrorKind::DestinationRequired,
            ExportMusiclistM3u8ErrorKind::DestinationNotAllowed,
            ExportMusiclistM3u8ErrorKind::DestinationUnavailable,
            ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable,
            ExportMusiclistM3u8ErrorKind::FileCommitFailed,
        ];
        for kind in kinds {
            let value = ExportMusiclistM3u8Return::Failure(kind);
            let json = serde_json::to_value(&value).unwrap();
            assert_eq!(
                serde_json::from_value::<ExportMusiclistM3u8Return>(json).unwrap(),
                value
            );
        }
    }

    use super::{
        AddSearchMusicToPlaylistInvoke, AppendMusiclistEntryInvoke, CreateMusiclistImportDraftReturn,
        CreateMusiclistInvoke, ExportMusiclistM3u8ErrorKind, ExportMusiclistM3u8Invoke, ExportMusiclistM3u8Result,
        ExportMusiclistM3u8Return, GetMusicLikeStateInvoke, GetMusicLikeStateReturn, GetMusiclistEntriesInvoke,
        GetMusiclistEntriesReturn, GetPlaylistTracksReturn, MoveMusiclistEntryInvoke, MovePlaylistEntryInvoke,
        MusicLikeState, MusicLikeUnavailableReason, PlaylistEditableAuthoritySnapshot, PlaylistImportFormat,
        PlaylistImportPreview, PlaylistImportSkipCount, PlaylistImportSkipReason, PlaylistImportSkippedSample,
        PlaylistMoveAuthorityGuard, PlaylistMoveTarget, QueueInsertPosition, RemoveLibraryInvoke,
        RemoveLibraryRejection, RemoveLibraryReturn, RemoveMusiclistEntryInvoke, ReorderPlaylistInvoke,
        SetMusicLikedInvoke, SetMusicLikedReturn, StartCommercialDeviceLoginReturn, ZoneQueueAddSource,
    };
    use crate::structs::{
        music::MusicListEntryId,
        music_list::{SortField, SortOrder},
        player_state::PlaybackOrderMode,
        playlist_order::{ResolvedPlaylistTrackOrderView, WorkingBaseKind, WorkingOrderAuthorityState},
    };

    fn entry_id(value: u128) -> MusicListEntryId {
        uuid::Uuid::from_u128(value).into()
    }

    fn music_id(value: u128) -> crate::structs::music::MusicId {
        uuid::Uuid::from_u128(value).into()
    }

    fn music_like_state() -> MusicLikeState {
        MusicLikeState {
            selection: None,
            requested_music_id: music_id(1),
            resolved_music_id: music_id(2),
            musiclist_id: "owner:Favorites".to_string(),
            musiclist_revision: 17,
            is_liked: true,
        }
    }

    #[test]
    fn remove_library_contract_roundtrips_single_action_and_typed_outcome() {
        let request = RemoveLibraryInvoke { id: "library-a".into() };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json, serde_json::json!({"id":"library-a"}));
        assert_eq!(serde_json::from_value::<RemoveLibraryInvoke>(json).unwrap(), request);

        for (outcome, expected_json) in [
            (RemoveLibraryReturn::Removed, serde_json::json!("Removed")),
            (
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound),
                serde_json::json!({ "Rejected": "NotFound" }),
            ),
            (
                RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy),
                serde_json::json!({ "Rejected": "RootBusy" }),
            ),
        ] {
            let json = serde_json::to_value(outcome).unwrap();
            assert_eq!(json, expected_json);
            assert_eq!(serde_json::from_value::<RemoveLibraryReturn>(json).unwrap(), outcome);
        }
    }

    fn playlist_import_preview() -> PlaylistImportPreview {
        PlaylistImportPreview {
            detected_format: PlaylistImportFormat::M3u8,
            suggested_name: "Round trip".to_string(),
            total_entries: 3,
            matched_entries: 1,
            title_matched_entries: 1,
            duplicate_entries: 0,
            remote_url_entries: 0,
            invalid_entries: 0,
            skipped_entries: 2,
            skip_breakdown: vec![PlaylistImportSkipCount {
                reason: PlaylistImportSkipReason::AmbiguousMatch,
                count: 2,
            }],
            skipped_samples: vec![PlaylistImportSkippedSample {
                display: "track.flac".to_string(),
                reason: PlaylistImportSkipReason::AmbiguousMatch,
            }],
            warnings: Vec::new(),
        }
    }

    #[test]
    fn playlist_import_roundtrip_dto_ready_and_no_matches_keep_typed_shape() {
        let preview = playlist_import_preview();
        preview.assert_count_invariants();
        let ready = CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id: "draft-a".to_string(),
            preview: preview.clone(),
        };
        let ready_json = serde_json::to_value(&ready).unwrap();
        assert_eq!(
            serde_json::from_value::<CreateMusiclistImportDraftReturn>(ready_json.clone()).unwrap(),
            ready
        );
        assert!(ready_json.get("Ready").is_some());
        assert!(ready_json.get("draft_musiclist_id").is_none());
        assert_eq!(ready_json["Ready"]["preview"]["title_matched_entries"], json!(1));

        let no_matches_preview = PlaylistImportPreview {
            total_entries: 2,
            matched_entries: 0,
            title_matched_entries: 0,
            skipped_entries: 2,
            ..preview
        };
        no_matches_preview.assert_count_invariants();
        let no_matches = CreateMusiclistImportDraftReturn::NoMatches {
            preview: no_matches_preview,
            library_empty: true,
        };
        let no_matches_json = serde_json::to_value(&no_matches).unwrap();
        assert_eq!(
            serde_json::from_value::<CreateMusiclistImportDraftReturn>(no_matches_json.clone()).unwrap(),
            no_matches
        );
        assert_eq!(no_matches_json["NoMatches"]["library_empty"], json!(true));
        assert_eq!(
            no_matches_json["NoMatches"]["preview"]["skip_breakdown"][0]["reason"],
            json!("AmbiguousMatch")
        );
    }

    #[test]
    fn music_like_dto_state_and_applied_variants_roundtrip_json() {
        let state = music_like_state();
        let available = GetMusicLikeStateReturn::Available(state.clone());
        let available_json = serde_json::to_value(&available).unwrap();
        assert_eq!(
            serde_json::from_value::<GetMusicLikeStateReturn>(available_json).unwrap(),
            available
        );

        for changed in [true, false] {
            let applied = SetMusicLikedReturn::Applied {
                state: state.clone(),
                changed,
            };
            let json = serde_json::to_value(&applied).unwrap();
            assert_eq!(serde_json::from_value::<SetMusicLikedReturn>(json).unwrap(), applied);
        }
    }

    #[test]
    fn music_like_dto_unavailable_variants_roundtrip_json() {
        for reason in [
            MusicLikeUnavailableReason::MusicNotLocalized,
            MusicLikeUnavailableReason::DefaultMusiclistUnavailable,
        ] {
            let unavailable = GetMusicLikeStateReturn::Unavailable(reason.clone());
            let json = serde_json::to_value(&unavailable).unwrap();
            assert_eq!(
                serde_json::from_value::<GetMusicLikeStateReturn>(json).unwrap(),
                unavailable
            );

            let rejected = SetMusicLikedReturn::Rejected(reason);
            let json = serde_json::to_value(&rejected).unwrap();
            assert_eq!(serde_json::from_value::<SetMusicLikedReturn>(json).unwrap(), rejected);
        }
    }

    #[test]
    fn music_like_dto_invoke_requests_have_stable_json_shape() {
        let get = GetMusicLikeStateInvoke {
            selection: None,
            music_id: music_id(3),
        };
        let get_json = serde_json::to_value(&get).unwrap();
        assert_eq!(get_json, json!({ "music_id": get.music_id.to_string() }));
        assert_eq!(
            serde_json::from_value::<GetMusicLikeStateInvoke>(get_json).unwrap(),
            get
        );

        for is_liked in [true, false] {
            let set = SetMusicLikedInvoke {
                selection: None,
                music_id: music_id(4),
                is_liked,
            };
            let set_json = serde_json::to_value(&set).unwrap();
            assert_eq!(
                set_json,
                json!({ "music_id": set.music_id.to_string(), "is_liked": is_liked })
            );
            assert_eq!(serde_json::from_value::<SetMusicLikedInvoke>(set_json).unwrap(), set);
        }
    }

    #[test]
    fn create_musiclist_invoke_defaults_missing_description_and_note_to_empty_strings() {
        let payload = json!({
            "name": "Legacy list"
        });

        let decoded: CreateMusiclistInvoke = serde_json::from_value(payload).unwrap();
        assert_eq!(decoded.description, "");
        assert_eq!(decoded.note, "");

        let encoded = serde_json::to_value(&decoded).unwrap();

        assert_eq!(encoded.get("description"), Some(&json!("")));
        assert_eq!(encoded.get("note"), Some(&json!("")));
    }

    #[test]
    fn create_musiclist_invoke_roundtrip_preserves_description_and_note() {
        let payload = json!({
            "name": "New list",
            "description": "public description",
            "note": "private note"
        });

        let decoded: CreateMusiclistInvoke = serde_json::from_value(payload).unwrap();
        assert_eq!(decoded.description, "public description");
        assert_eq!(decoded.note, "private note");

        let encoded = serde_json::to_value(&decoded).unwrap();

        assert_eq!(encoded.get("description"), Some(&json!("public description")));
        assert_eq!(encoded.get("note"), Some(&json!("private note")));
    }

    fn ready_guard(
        order_mode: PlaybackOrderMode,
        shuffle_base_kind: Option<WorkingBaseKind>,
    ) -> PlaylistMoveAuthorityGuard {
        PlaylistMoveAuthorityGuard {
            queue_id: "queue-a".to_string(),
            working_order_epoch: 7,
            authority_revision: 11,
            order_mode,
            working_state: WorkingOrderAuthorityState::Ready,
            current_base_kind: WorkingBaseKind::SortedBaseline,
            shuffle_base_kind,
        }
    }

    #[test]
    fn move_playlist_entry_invoke_roundtrips_with_authority_guard() {
        let invoke = MovePlaylistEntryInvoke {
            zone_target: crate::structs::zone_control::test_target("zone-a"),
            remote: None,
            queue_id: "queue-a".to_string(),
            moved_entry_id: entry_id(1),
            target: PlaylistMoveTarget::After(entry_id(2)),
            authority_guard: ready_guard(PlaybackOrderMode::Shuffle, Some(WorkingBaseKind::SortedBaseline)),
        };

        let value = serde_json::to_value(&invoke).unwrap();
        let roundtrip: MovePlaylistEntryInvoke = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip.queue_id, invoke.queue_id);
        assert_eq!(roundtrip.moved_entry_id, invoke.moved_entry_id);
        assert_eq!(roundtrip.target, invoke.target);
        assert_eq!(roundtrip.authority_guard, invoke.authority_guard);
    }

    #[test]
    fn search_playlist_add_contract_roundtrips_exact_target_and_position() {
        let host = crate::structs::zone_control::test_target("").host_endpoint_id;
        let invoke = AddSearchMusicToPlaylistInvoke {
            source: ZoneQueueAddSource::Music {
                selection: None,
                music_id: music_id(7),
                endpoint_id: Some("endpoint-a".to_string()),
            },
            zone_target: crate::structs::zone_control::ZoneTarget {
                zone_id: "zone-b".to_string(),
                host_endpoint_id: host,
            },
            remote: None,
            queue_id: "queue-same-name-b".to_string(),
            position: QueueInsertPosition::Next,
        };

        let value = serde_json::to_value(&invoke).unwrap();
        assert_eq!(
            value,
            json!({
                "source": {"kind": "music", "music_id": "00000000-0000-0000-0000-000000000007", "endpoint_id": "endpoint-a"},
                "zone_target": {"zone_id": "zone-b", "host_endpoint_id": host},
                "remote": null,
                "queue_id": "queue-same-name-b",
                "position": "Next",
            })
        );
        let roundtrip: AddSearchMusicToPlaylistInvoke = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip.source, invoke.source);
        assert_eq!(roundtrip.zone_target, invoke.zone_target);
        assert_eq!(roundtrip.queue_id, invoke.queue_id);
        assert_eq!(roundtrip.position, QueueInsertPosition::Next);
    }

    #[test]
    fn musiclist_entry_invoke_roundtrips_with_exact_field_contracts() {
        let entry_id = entry_id(1);
        let music_id: crate::structs::music::MusicId = uuid::Uuid::from_u128(2).into();
        let get = GetMusiclistEntriesInvoke {
            musiclist_id: "list-a".to_string(),
            offset: 3,
            limit: 20,
        };
        let append = AppendMusiclistEntryInvoke {
            selection: None,
            musiclist_id: "list-a".to_string(),
            music_id: music_id.clone(),
        };
        let remove = RemoveMusiclistEntryInvoke {
            musiclist_id: "list-a".to_string(),
            entry_id: entry_id.clone(),
        };
        let move_entry = MoveMusiclistEntryInvoke {
            musiclist_id: "list-a".to_string(),
            entry_id: entry_id.clone(),
            target: PlaylistMoveTarget::After(entry_id.clone()),
        };
        let cases = [
            serde_json::to_value(&get).unwrap(),
            serde_json::to_value(&append).unwrap(),
            serde_json::to_value(&remove).unwrap(),
            serde_json::to_value(&move_entry).unwrap(),
        ];

        assert_eq!(cases[0], json!({"musiclist_id": "list-a", "offset": 3, "limit": 20}));
        assert_eq!(cases[1], json!({"musiclist_id": "list-a", "music_id": music_id}));
        assert_eq!(cases[2], json!({"musiclist_id": "list-a", "entry_id": entry_id}));
        assert_eq!(
            cases[3],
            json!({"musiclist_id": "list-a", "entry_id": entry_id, "target": {"After": entry_id}})
        );

        assert_eq!(
            serde_json::from_value::<GetMusiclistEntriesInvoke>(cases[0].clone()).unwrap(),
            get
        );
        assert_eq!(
            serde_json::from_value::<AppendMusiclistEntryInvoke>(cases[1].clone()).unwrap(),
            append
        );
        assert_eq!(
            serde_json::from_value::<RemoveMusiclistEntryInvoke>(cases[2].clone()).unwrap(),
            remove
        );
        assert_eq!(
            serde_json::from_value::<MoveMusiclistEntryInvoke>(cases[3].clone()).unwrap(),
            move_entry
        );

        let return_value = serde_json::to_value(GetMusiclistEntriesReturn {
            items: Vec::new(),
            total: 0,
            has_more: false,
        })
        .unwrap();
        assert_eq!(return_value, json!({"items": [], "total": 0, "has_more": false}));
        let return_roundtrip: GetMusiclistEntriesReturn = serde_json::from_value(return_value).unwrap();
        assert!(return_roundtrip.items.is_empty());
        assert_eq!(return_roundtrip.total, 0);
        assert!(!return_roundtrip.has_more);
    }

    #[test]
    fn move_playlist_entry_invoke_rejects_unknown_sort_fields() {
        let payload = json!({
            "queue_id": "queue-a",
            "zone_target": crate::structs::zone_control::test_target("zone-a"),
            "moved_entry_id": entry_id(1).to_string(),
            "target": "Head",
            "authority_guard": ready_guard(PlaybackOrderMode::Sequential, None),
            "sort_field": "Title"
        });

        let err = serde_json::from_value::<MovePlaylistEntryInvoke>(payload).unwrap_err();

        assert!(err.to_string().contains("unknown field"));
    }

    #[test]
    fn move_target_roundtrips_head_tail_before_after() {
        let targets = [
            PlaylistMoveTarget::Head,
            PlaylistMoveTarget::Tail,
            PlaylistMoveTarget::Before(entry_id(1)),
            PlaylistMoveTarget::After(entry_id(2)),
        ];

        for target in targets {
            let value = serde_json::to_value(&target).unwrap();
            let roundtrip: PlaylistMoveTarget = serde_json::from_value(value).unwrap();

            assert_eq!(roundtrip, target);
        }
    }

    #[test]
    fn move_target_json_shape_is_stable() {
        assert_eq!(serde_json::to_value(PlaylistMoveTarget::Head).unwrap(), json!("Head"));
        assert_eq!(serde_json::to_value(PlaylistMoveTarget::Tail).unwrap(), json!("Tail"));
        assert_eq!(
            serde_json::to_value(PlaylistMoveTarget::Before(entry_id(1))).unwrap(),
            json!({ "Before": entry_id(1).to_string() })
        );
        assert_eq!(
            serde_json::to_value(PlaylistMoveTarget::After(entry_id(2))).unwrap(),
            json!({ "After": entry_id(2).to_string() })
        );
    }

    #[test]
    fn move_action_shuffle_guard_requires_shuffle_base_kind_only_when_shuffle_ready() {
        assert!(ready_guard(PlaybackOrderMode::Sequential, None).is_ready_move_authority_binding_valid());
        assert!(
            !ready_guard(PlaybackOrderMode::Sequential, Some(WorkingBaseKind::DefaultBaseline))
                .is_ready_move_authority_binding_valid()
        );
        assert!(!ready_guard(PlaybackOrderMode::Shuffle, None).is_ready_move_authority_binding_valid());
        assert!(
            ready_guard(PlaybackOrderMode::Shuffle, Some(WorkingBaseKind::DefaultBaseline))
                .is_ready_move_authority_binding_valid()
        );

        let pending_guard = PlaylistMoveAuthorityGuard {
            working_state: WorkingOrderAuthorityState::ShufflePending,
            ..ready_guard(PlaybackOrderMode::Shuffle, Some(WorkingBaseKind::DefaultBaseline))
        };
        assert!(!pending_guard.is_ready_move_authority_binding_valid());
    }

    #[test]
    fn reorder_playlist_sort_invoke_carries_target_and_complete_read_version() {
        let target = crate::structs::zone_control::ZoneTarget {
            host_endpoint_id: iroh::SecretKey::from_bytes(&[7; 32]).public(),
            zone_id: "zone-a".into(),
        };
        let version = crate::structs::zone_control::ZoneQueueReadVersion {
            baseline_revision: 7,
            working_order: None,
        };
        let invoke = ReorderPlaylistInvoke {
            zone_target: target.clone(),
            remote: None,
            expected_version: version.clone(),
            playlist_id: "queue-a".to_string(),
            sort_field: SortField::Title,
            sort_order: SortOrder::Asc,
        };

        let value = serde_json::to_value(&invoke).unwrap();

        assert_eq!(value.get("playlist_id"), Some(&json!("queue-a")));
        assert_eq!(value.get("sort_field"), Some(&json!("Title")));
        assert_eq!(value.get("sort_order"), Some(&json!("Asc")));
        assert_eq!(value["zone_target"], serde_json::to_value(&target).unwrap());
        assert_eq!(value["expected_version"], serde_json::to_value(&version).unwrap());
        let parsed: ReorderPlaylistInvoke = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(parsed.zone_target, target);
        assert_eq!(parsed.expected_version, version);
        assert_eq!(value.as_object().expect("object").len(), 6);
        assert!(value.get("moved_entry_id").is_none());
        assert!(value.get("target").is_none());
        assert!(value.get("authority_guard").is_none());
    }

    #[test]
    fn playlist_editable_authority_snapshot_exposes_current_base_kind_to_frontend() {
        let guard = ready_guard(PlaybackOrderMode::Sequential, None);
        let response = GetPlaylistTracksReturn {
            items: vec![],
            total: 0,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: None,
            queue_playback_state: None,
            editable_authority: Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
        };

        let snapshot = response.editable_authority.expect("editable authority");

        assert_eq!(snapshot.authority_guard().current_base_kind, guard.current_base_kind);
        assert_eq!(snapshot.authority_guard().working_order_epoch, 7);
    }

    #[test]
    fn commercial_device_login_start_dto_exposes_only_public_device_flow_values() {
        let response = StartCommercialDeviceLoginReturn {
            attempt_id: "opaque-attempt".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://issuer.example/device".into(),
            verification_uri_complete: Some("https://issuer.example/device?user_code=ABCD-EFGH".into()),
            expires_at: 1_000,
            poll_interval_seconds: 5,
        };

        let object = serde_json::to_value(response)
            .expect("serialize public device login response")
            .as_object()
            .expect("public device login response object")
            .clone();

        assert_eq!(object.len(), 6);
        for secret in ["device_code", "access_token", "id_token", "refresh_token"] {
            assert!(!object.contains_key(secret), "public DTO leaked {secret}");
        }
    }
}

/// Locate associated files by catalog reference, or follow an explicitly selected instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum MusicFileDetailTarget {
    Music(MusicId),
    Resource(ResourceInstanceId),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetMusicFileDetailInvoke {
    pub target: MusicFileDetailTarget,
    /// Entry that opened the file selector. It need not own the selected copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_id: Option<MusicId>,
}
pub type GetMusicFileDetailReturn = MusicFileDetail;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalFileAvailability {
    Unknown,
    Available,
    Missing,
    Unavailable,
}

impl LocalFileAvailability {
    /// Stored eligibility; the actual file is checked again before extraction.
    pub fn allows_refresh(self) -> bool {
        matches!(self, Self::Unknown | Self::Available)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAudioOrigin {
    pub source_library: Option<String>,
    pub retention: crate::structs::settings::AudioRetention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalMusicFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_origin: Option<CachedAudioOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_to_library: Option<SaveToLibraryInvoke>,
    pub retention: ResourceRetention,
    pub library_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_name: Option<String>,
    pub observation: ResourceObservation,
    pub local_path: String,
    pub availability: LocalFileAvailability,
}

/// Local optimistic handle. An open preview belongs to the exact group it showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPositionSelection {
    pub member_id: i64,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogPositionLocation {
    Local {
        path: String,
        library: Option<String>,
        cached: bool,
    },
    External {
        library: String,
    },
    Remote {
        endpoint: String,
    },
}

/// Raw entry and paths of one file, never a playback selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPositionEntry {
    pub selection: CatalogPositionSelection,
    pub music_id: MusicId,
    pub basis: crate::structs::resource::ResourceSourceBasis,
    pub quality: String,
    pub locations: Vec<CatalogPositionLocation>,
    pub save_to_library: Option<SaveToLibraryInvoke>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPositionDetail {
    /// First entry describes this position. Other entries retain their own raw tags.
    pub entries: Vec<CatalogPositionEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CorrectCatalogPositionInvoke {
    Merge {
        source: CatalogPositionSelection,
        target: CatalogPositionSelection,
    },
    Split {
        source: CatalogPositionSelection,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CatalogEditOutcome {
    Applied,
    Stale,
}

pub type CorrectCatalogPositionReturn = CatalogEditOutcome;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicFileDetail {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positions: Vec<CatalogPositionDetail>,
    pub catalog_music_id: MusicId,
    /// Adopted catalog description when the selected file belongs to another record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_music: Option<Music>,
    /// Stored description of the selected resource's original catalog owner.
    /// Maintenance policy still applies; this is not a fresh dump of embedded tags.
    pub music: Music,
    pub resources: Vec<LocalMusicFile>,
    pub selected_resource: Option<ResourceInstanceId>,
}

impl MusicFileDetail {
    /// Build a local mutation handle for the exact occurrence shown in details.
    pub fn selections(&self) -> Vec<crate::structs::music::TrackSelection> {
        let mut choices = Vec::new();
        for group in &self.positions {
            let mut ids = group.entries.iter().map(|e| e.selection.member_id).collect::<Vec<_>>();
            ids.sort_unstable();
            let members = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            for entry in group
                .entries
                .iter()
                .filter(|entry| entry.music_id == self.catalog_music_id)
            {
                choices.push(crate::structs::music::TrackSelection {
                    member_id: entry.selection.member_id,
                    members: members.clone(),
                });
            }
        }
        choices
    }

    /// Reloads keep the original member and refresh its group. A stale member
    /// must never retarget a write to another release of these same bytes.
    pub fn select_member(&mut self, member: Option<i64>) -> bool {
        let choices = self.selections();
        let id = match member {
            Some(id) => id,
            None if choices.len() == 1 => choices[0].member_id,
            None => return true,
        };
        let first = choices.iter().map(|s| s.member_id).min();
        let Some(choice) = choices.into_iter().find(|s| s.member_id == id) else {
            return false;
        };
        let Some(index) = self
            .positions
            .iter()
            .position(|g| g.entries.iter().any(|e| e.selection.member_id == id))
        else {
            return false;
        };
        self.positions[..=index].rotate_right(1);
        let group = &self.positions[0];
        let meta = &mut self.catalog_music.as_mut().unwrap_or(&mut self.music).meta;
        if !group.entries.iter().any(|e| Some(e.selection.member_id) == first)
            && let Some(entry) = group.entries.iter().find(|entry| entry.selection.member_id == id)
        {
            meta.apply_edition(&entry.basis);
        }
        meta.selection = Some(choice);
        true
    }

    pub fn display_music(&self) -> &Music {
        self.catalog_music.as_ref().unwrap_or(&self.music)
    }

    pub fn selected_file(&self) -> Option<&LocalMusicFile> {
        self.resources
            .iter()
            .find(|file| Some(file.observation.instance_id) == self.selected_resource)
    }
}

/// 强制重新解析明确的本地资源；核心资料已提交时返回详情和辅助警告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshMusicMetadataInvoke {
    pub observation: ResourceObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_id: Option<MusicId>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicMetadataRefreshWarning {
    LyricsUnavailable,
    MetadataNotificationUnavailable,
    ProgressNotificationUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshMusicMetadataReturn {
    pub detail: MusicFileDetail,
    pub warnings: Vec<MusicMetadataRefreshWarning>,
}

/// Persist the local device's assisted-activation receiving preference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAssistedActivationReceivingInvoke {
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAssistedActivationReceivingReturn {
    pub enabled: bool,
}
