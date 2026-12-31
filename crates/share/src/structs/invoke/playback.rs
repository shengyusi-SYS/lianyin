//! 播放控制和设备/区域管理相关的 Invoke 类型

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::EndpointId;
use crate::structs::zone_control::{
    ZoneCommand, ZoneCommandReceipt, ZoneEntryIntent, ZoneQueueReadVersion, ZoneQueueRef, ZoneQueues,
    ZoneSharedSnapshot, ZoneTarget,
};
use crate::structs::{
    emit::ControlAuthorityChangedMsg,
    library::LibraryId,
    lyrics::MusicLyrics,
    music::{Music, MusicId, MusicListEntryId},
    music_list::{MusicList, MusicListId, SortField, SortOrder},
    player_state::{
        AudioDeviceInfoSerializable, AudioQuality, AuthorityLifecyclePhase, DeviceId, PlaybackLoopMode,
        PlaybackOrderMode, PlayerState, VolumeMode, ZoneControlPlaneSnapshot, ZoneId, ZoneInfo, ZoneSyncSnapshot,
    },
    query::{SearchMatchMode, SearchTarget},
};

pub type GetPlaylistMetaReturn = Vec<MusicList>;

/// In-process platform observation; it changes local output admission, not Zone intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportLocalAudioSessionInvoke {
    pub revision: u64,
    pub available: bool,
}
pub struct GetZoneDirectoryInvoke {
    pub endpoint_id: Option<EndpointId>,
}
pub type GetZoneDirectoryReturn = crate::structs::zone_control::ZoneDirectory;
pub type GetJoinedZonesReturn = Vec<crate::structs::zone_control::JoinedZoneTarget>;
pub struct GetZoneMemberDetailsInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
}
pub type GetZoneMemberDetailsReturn = crate::structs::zone_control::ZoneMemberDetails;
pub type GetZoneCatalogUpdatesInvoke = ZoneTarget;
pub type GetZoneCatalogUpdatesReturn = Vec<crate::structs::catalog_metadata::CatalogUpdateView>;
pub struct InviteZoneClientInvoke {
    pub retry_request_id: Option<Uuid>,
    pub target: ZoneTarget,
    pub client_endpoint_id: EndpointId,
    pub initial_capabilities: crate::structs::zone_control::ZoneCapabilities,
}
pub type InviteZoneClientReturn = RequestZoneJoinReturn;
pub type GetZonePeerPolicyInvoke = EndpointId;
pub type GetZonePeerPolicyReturn = crate::structs::zone_control::ZonePeerPolicy;
pub struct SetZonePeerPolicyInvoke {
    pub endpoint_id: EndpointId,
    pub policy: GetZonePeerPolicyReturn,
}
pub type SetZonePeerPolicyReturn = ();
pub struct RequestZoneJoinInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
}
pub type RequestZoneJoinReturn = crate::structs::zone_control::ZoneJoinRequest;
pub struct GetZoneJoinStatusInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub request_id: Uuid,
}
pub type GetZoneJoinStatusReturn = crate::structs::zone_control::ZoneJoinRequest;
pub struct RespondZoneJoinInvoke {
    pub initial_capabilities: crate::structs::zone_control::ZoneCapabilities,
    pub target: crate::structs::zone_control::ZoneTarget,
    pub request_id: Uuid,
    pub accept: bool,
}
pub type RespondZoneJoinReturn = crate::structs::zone_control::ZoneJoinRequest;
pub type CancelZoneJoinInvoke = GetZoneJoinStatusInvoke;
pub type CancelZoneJoinReturn = crate::structs::zone_control::ZoneJoinRequest;
pub struct SetZoneClientCapabilitiesInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub client_endpoint_id: EndpointId,
    pub membership_id: Uuid,
    pub capabilities: crate::structs::zone_control::ZoneCapabilities,
}
pub type SetZoneClientCapabilitiesReturn = ();
pub struct RemoveZoneClientInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub client_endpoint_id: EndpointId,
    pub membership_id: Uuid,
}
pub type RemoveZoneClientReturn = ();
pub struct LeaveSharedZoneInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub membership_id: Uuid,
}
pub type LeaveSharedZoneReturn = ();
pub type GetPendingZoneJoinsReturn = Vec<crate::structs::zone_control::ZoneJoinRequest>;
pub struct GetDeviceZoneJoinPolicyInvoke {
    pub device_id: DeviceId,
}
pub type GetDeviceZoneJoinPolicyReturn = crate::structs::zone_control::DeviceZoneJoinPolicy;
pub struct GetDeviceZoneUsageInvoke {
    pub device_id: DeviceId,
    pub scope: DeviceZoneUsageScope,
}

pub enum DeviceZoneUsageScope {
    /// Complete report for CLI callers.
    All,
    /// Return local facts and the joined regions that can supply more.
    Local,
    Joined(crate::structs::zone_control::ZoneTarget),
}

pub type GetDeviceZoneUsageReturn = crate::structs::zone_control::DeviceZoneUsage;
pub struct SetDeviceZoneJoinPolicyInvoke {
    pub device_id: DeviceId,
    pub enabled: bool,
}
pub type SetDeviceZoneJoinPolicyReturn = crate::structs::zone_control::DeviceZoneJoinPolicy;

/// Typed cause carried by the existing in-process Invoke error result.
/// This is not a serialized remote-device response or playback-state field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackActionFailure {
    NoReadableAudioFiles,
    LocalHlsManifest,
    RemoteSourceConnection,
    RemoteSourceAccessDenied,
    RemoteSourceUnavailable,
    RemoteSourceServiceUnavailable,
}

impl std::fmt::Display for PlaybackActionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoReadableAudioFiles => f.write_str("no readable audio files"),
            Self::LocalHlsManifest => f.write_str("an HLS manifest is not a song queue"),
            Self::RemoteSourceConnection => f.write_str("remote audio source connection failed"),
            Self::RemoteSourceAccessDenied => f.write_str("remote audio source access denied"),
            Self::RemoteSourceUnavailable => f.write_str("remote audio source unavailable"),
            Self::RemoteSourceServiceUnavailable => f.write_str("remote audio source service unavailable"),
        }
    }
}

impl std::error::Error for PlaybackActionFailure {}

/// The playback owner cancelled this unfinished request.
/// Kept in the existing in-process error chain so callers stop their continuation
/// without reporting a playback failure. This is not a wire response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackActionCancelled;

impl std::fmt::Display for PlaybackActionCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("playback owner cancelled the unfinished request")
    }
}

impl std::error::Error for PlaybackActionCancelled {}

/// The original Zone accepted and published this failure notice. In-process only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackSourceFailureReported {
    pub notice_id: uuid::Uuid,
    pub failure: crate::structs::request::PlaybackSourceFailure,
}
impl std::fmt::Display for PlaybackSourceFailureReported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.failure.fmt(f)
    }
}
impl std::error::Error for PlaybackSourceFailureReported {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.failure)
    }
}

pub const SEARCH_WINDOW_DESCRIPTOR_LIMIT: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSortDescriptor {
    pub field: SortField,
    pub order: SortOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryPlayScope {
    Directory,
    AllSubtree,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompleteSourceDescriptor {
    Library {
        library_id: LibraryId,
        include_children: bool,
        play_scope: LibraryPlayScope,
        sort: SourceSortDescriptor,
        visible_music_ids_hint: Vec<MusicId>,
    },
    AllSongs {
        #[serde(default)]
        personal: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        filter: String,
        sort: SourceSortDescriptor,
        visible_music_ids_hint: Vec<MusicId>,
    },
    Album {
        #[serde(default)]
        catalog: Option<crate::structs::query::CatalogObjectRef>,
        album_name: String,
        album_artist: Option<String>,
        sort: SourceSortDescriptor,
        visible_music_ids_hint: Vec<MusicId>,
    },
    Artist {
        #[serde(default)]
        catalog: Option<crate::structs::query::CatalogObjectRef>,
        artist_name: String,
        sort: SourceSortDescriptor,
        visible_music_ids_hint: Vec<MusicId>,
    },
    RemoteLibrary {
        endpoint_id: String,
        library_id: LibraryId,
        library_name: String,
        include_children: bool,
        play_scope: LibraryPlayScope,
        sort: SourceSortDescriptor,
        visible_tracks: Vec<crate::structs::music::CatalogTrackRef>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchWindowDescriptor {
    pub keyword: String,
    pub endpoint_id: Option<String>,
    pub match_mode: SearchMatchMode,
    pub target: SearchTarget,
    pub tracks: Vec<crate::structs::music::CatalogTrackRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueSourceDescriptor {
    Complete(CompleteSourceDescriptor),
    SearchWindow(SearchWindowDescriptor),
}

/// 播放来源上下文，用于决定是否创建新 playlist
#[derive(Debug, Clone)]
pub enum PlaySourceContext {
    /// Capture the source Queue independently of the playback target.
    Playlist {
        source: ZoneQueueRef,
        expected_version: Option<ZoneQueueReadVersion>,
        entry_id: Option<MusicListEntryId>,
    },
    /// 从音乐库详情页点击，创建新 playlist 并保存
    Library {
        library_id: LibraryId,
        play_scope: LibraryPlayScope,
        music_ids: Vec<MusicId>,
    },
    /// 从歌单页点击，创建新 playlist 并保存
    Musiclist {
        musiclist_id: MusicListId,
        entry_id: Option<MusicListEntryId>,
    },
    /// 从全部歌曲页点击
    AllSongs { music_ids: Vec<MusicId> },
    /// 从专辑详情页点击
    Album {
        album_name: String,
        music_ids: Vec<MusicId>,
    },
    /// 从艺术家详情页点击
    Artist {
        artist_name: String,
        music_ids: Vec<MusicId>,
    },
    /// 从搜索结果页点击，服务 `PlaybackContext` 队列。
    /// 完整搜索会话 key 使用 `keyword + endpoint_id + match_mode + target`。
    Search {
        keyword: String,
        /// 远程设备 endpoint_id，None 表示本机搜索
        endpoint_id: Option<String>,
        /// 搜索匹配模式，用于 PlaybackContext 的完整搜索会话 key
        match_mode: SearchMatchMode,
        /// 搜索目标，用于 PlaybackContext 的完整搜索会话 key
        target: SearchTarget,
        /// 当前搜索结果中所有歌曲 ID
        music_ids: Vec<MusicId>,
    },
}

/// 远程播放上下文，浏览远程库时附带
#[derive(Debug, Clone)]
pub struct RemotePlayContext {
    /// 远端设备的 endpoint_id
    pub endpoint_id: String,
    /// 远端库 ID
    pub library_id: LibraryId,
}

#[derive(Clone)]
pub struct LianYinInvoke {
    pub music_id: MusicId,
    pub selection: Option<crate::structs::music::TrackSelection>,
    pub guard: PlaybackAuthorityGuard,
    pub source_context: PlaySourceContext,
    pub source_descriptor: Option<QueueSourceDescriptor>,
    /// 远程浏览场景下附带，用于从远端流式获取音频
    pub remote_context: Option<RemotePlayContext>,
}
/// Completion of the original Handler operation; playback state is queried separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PlaybackReceipt {
    Accepted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_sharing: Option<crate::structs::zone_control::ZoneSourceSharingHint>,
        target: ZoneTarget,
        receipt: ZoneCommandReceipt,
    },
    Handled {
        zone_id: ZoneId,
    },
    Prepared {
        zone_id: ZoneId,
    },
    NoopFrozen,
}

pub type LianYinReturn = PlaybackReceipt;

pub struct SwitchPlayPauseMusicInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type SwitchPlayPauseMusicReturn = PlaybackReceipt;

pub struct PlayZoneInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type PlayZoneReturn = PlaybackReceipt;

pub struct PauseZoneInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type PauseZoneReturn = PlaybackReceipt;

pub struct StopZoneInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type StopZoneReturn = PlaybackReceipt;

pub struct PrevMusicInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type PrevMusicReturn = PlaybackReceipt;

pub struct NextMusicInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type NextMusicReturn = PlaybackReceipt;

pub struct CyclePlaybackLoopModeInvoke {
    pub guard: PlaybackAuthorityGuard,
}
pub type CyclePlaybackLoopModeReturn = PlaybackReceipt;

pub struct SetPlaybackOrderModeInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub queue_id: MusicListId,
    pub expected_version: ZoneQueueReadVersion,
    pub mode: PlaybackOrderMode,
}
pub type SetPlaybackOrderModeReturn = crate::structs::zone_control::ZoneQueueEditOutcome;

pub struct SetPlaybackLoopModeInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub mode: PlaybackLoopMode,
}
pub type SetPlaybackLoopModeReturn = PlaybackReceipt;

#[derive(Clone)]
pub struct PlayLibraryInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub library_id: LibraryId,
    pub include_children: bool,
    pub music_ids: Vec<MusicId>,
    pub source_descriptor: Option<CompleteSourceDescriptor>,
    /// 远程浏览场景下附带
    pub remote_context: Option<RemotePlayContext>,
}
pub type PlayLibraryReturn = PlaybackReceipt;

#[derive(Clone)]
pub struct PlayPlaylistInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub source: ZoneQueueRef,
    pub expected_version: Option<ZoneQueueReadVersion>,
    pub entry_id: Option<MusicListEntryId>,
}
pub type PlayPlaylistReturn = PlaybackReceipt;

#[derive(Clone)]
pub struct LianYinlistInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub musiclist_id: MusicListId,
}
pub type LianYinlistReturn = PlaybackReceipt;

pub struct SeekMusicInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub entry: Option<ZoneEntryIntent>,
    pub position_ms: u64,
}
pub type SeekMusicReturn = PlaybackReceipt;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackAuthorityGuard {
    pub control_authority_revision: u64,
    pub target: ZoneTarget,
    pub remote: Option<RemoteZonePlaybackAuthority>,
    pub authority_phase: AuthorityLifecyclePhase,
}

/// Read one complete projection without changing the local selected target.
pub struct GetZonePlaybackSnapshotInvoke {
    pub target: ZoneTarget,
}
pub type GetZonePlaybackSnapshotReturn = ZoneSharedSnapshot;

/// Explicit-target transport/parameter input; selection revision is not authority here.
pub struct ControlZonePlaybackInvoke {
    pub target: ZoneTarget,
    pub remote: Option<RemoteZonePlaybackAuthority>,
    pub command: ZoneCommand,
}
pub type ControlZonePlaybackReturn = PlaybackReceipt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetCurrentPlaybackControlReturn {
    pub guard: PlaybackAuthorityGuard,
    pub entry: Option<ZoneEntryIntent>,
    pub player: PlayerState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteZonePlaybackAuthority {
    pub host_runtime_epoch: Uuid,
    pub membership_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemMediaTransportCommand {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    SeekTo {
        position_ms: u64,
        entry: Option<ZoneEntryIntent>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemMediaTransportRejectReason {
    StaleRevision,
    PhaseBlocked,
    ZoneMismatch,
    Unavailable,
    Uncontrollable,
    MissingAuthority,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemMediaTransportOutcome {
    Accepted,
    Rejected { reason: SystemMediaTransportRejectReason },
}

#[derive(Debug, Clone)]
pub struct SystemMediaTransportInvoke {
    pub command_id: Uuid,
    pub guard: PlaybackAuthorityGuard,
    pub command: SystemMediaTransportCommand,
}
pub type SystemMediaTransportReturn = SystemMediaTransportOutcome;

pub struct GetAllZonesInvoke;
pub type GetAllZonesReturn = Vec<ZoneInfo>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetZoneControlPlaneSnapshotInvoke;
pub type GetZoneControlPlaneSnapshotReturn = ZoneControlPlaneSnapshot;

#[derive(Debug, Clone)]
pub struct SetZonePreferenceInvoke {
    pub control_authority_revision: u64,
    pub zone_id: ZoneId,
    pub preference: crate::structs::player_state::ZonePreference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetZonePreferenceRejectReason {
    StaleRevision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetZonePreferenceOutcome {
    Accepted {
        snapshot: ZoneSyncSnapshot,
        issues: Vec<ZonePreferenceIssue>,
    },
    Rejected {
        reason: SetZonePreferenceRejectReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum ZonePreferenceIssue {
    Execution { message: String },
    Publication { message: String },
}

pub type SetZonePreferenceReturn = SetZonePreferenceOutcome;

#[derive(Debug, Clone)]
pub struct GetZoneSyncSnapshotInvoke {
    pub zone_id: ZoneId,
}
pub type GetZoneSyncSnapshotReturn = ZoneSyncSnapshot;

#[derive(Debug, Clone)]
pub struct GetControlAuthoritySnapshotInvoke;
pub type GetControlAuthoritySnapshotReturn = ControlAuthorityChangedMsg;

pub struct GetPlayerStateInvoke {
    pub zone_id: ZoneId,
}
pub type GetPlayerStateReturn = PlayerState;

/// authority migration 请求；不表达 local focus，也不把 current-zone bridge 抬回 control-plane owner。
pub struct SetCurrentZoneInvoke {
    pub target: ZoneTarget,
}
pub type SetCurrentZoneReturn = ();

pub type SetZoneViewInterestsInvoke = crate::structs::zone_control::ZoneViewInterests;
pub type SetZoneViewInterestsReturn = ();

pub struct SetZoneVolumeInvoke {
    pub guard: PlaybackAuthorityGuard,
    pub volume: f32,
    pub output: Option<DeviceId>,
}
pub type SetZoneVolumeReturn = PlaybackReceipt;

#[derive(Clone)]
pub struct AddDeviceToZoneInvoke {
    /// Consent for this addition only; does not change the saved preference.
    pub allow_provider_view: bool,
    pub zone_id: ZoneId,
    pub device_id: DeviceId,
}
pub type AddDeviceToZoneReturn = crate::structs::zone_control::ZoneOutputJoinOutcome;

pub struct ResumeZoneOutputInvoke {
    pub observed_version: u64,
    pub zone_id: ZoneId,
    pub device_id: DeviceId,
}
pub type ResumeZoneOutputReturn = ();

pub struct RemoveDeviceFromZoneInvoke {
    pub zone_id: ZoneId,
    pub device_id: DeviceId,
}
pub type RemoveDeviceFromZoneReturn = ();

pub struct CreateZoneInvoke {
    pub name: String,
    pub device_ids: Vec<DeviceId>,
}
pub type CreateZoneReturn = ZoneId;

pub struct DeleteZoneInvoke {
    pub zone_id: ZoneId,
}
pub type DeleteZoneReturn = ();

pub struct RenameZoneInvoke {
    pub zone_id: ZoneId,
    pub name: String,
}
pub type RenameZoneReturn = ();

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedOutputConfig {
    pub device_id: DeviceId,
    pub enabled: bool,
    pub nickname: Option<String>,
    pub delay_ms: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum OutputConfigIssue {
    ZoneProjection { message: String },
    DelayHandoff { zone_id: ZoneId, message: String },
    Publication { message: String },
    PeerNotification { endpoint_id: EndpointId, message: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputConfigMutationOutcome {
    pub saved: SavedOutputConfig,
    pub issues: Vec<OutputConfigIssue>,
}

pub struct SetDeviceDelayInvoke {
    pub device_id: DeviceId,
    pub delay_ms: f32,
}
pub type SetDeviceDelayReturn = OutputConfigMutationOutcome;

pub struct SetDeviceVolumeModeInvoke {
    pub device_id: DeviceId,
    pub volume_mode: VolumeMode,
}
pub type SetDeviceVolumeModeReturn = ();

pub struct SetDeviceEnabledInvoke {
    pub device_id: DeviceId,
    pub enabled: bool,
}
pub type SetDeviceEnabledReturn = OutputConfigMutationOutcome;

pub struct RenameDeviceInvoke {
    pub device_id: DeviceId,
    pub nickname: Option<String>,
}
pub type RenameDeviceReturn = OutputConfigMutationOutcome;

pub struct SetDeviceQualityInvoke {
    pub device_id: DeviceId,
    /// None = 恢复系统默认
    pub quality: Option<AudioQuality>,
}
pub type SetDeviceQualityReturn = ();

pub struct ClaimDeviceInvoke {
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
}
pub type ClaimDeviceReturn = ();

pub struct ReleaseDeviceInvoke {
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
}
pub type ReleaseDeviceReturn = ();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForceReleaseDeviceInvoke {
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
    pub expected_share_revision: u64,
    pub occupant_endpoint_id: EndpointId,
    pub occupant_claim_request_id: Option<uuid::Uuid>,
}
pub type ForceReleaseDeviceReturn = DeviceOwnerMutationOutcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeviceOwnerMutationOutcome {
    Committed { device: AudioDeviceInfoSerializable },
    Conflict { current_share_revision: u64 },
    SuspendedRetryable { reason: DeviceOwnerRetryableReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceOwnerRetryableReason {
    StateTransitionInProgress,
    BackendUnavailable,
    RuntimeUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetDeviceAutoRestoreInvoke {
    pub device_id: DeviceId,
    pub expected_share_revision: u64,
    pub allow_auto_restore: bool,
}
pub type SetDeviceAutoRestoreReturn = DeviceOwnerMutationOutcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForceRevokeDeviceSharingInvoke {
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
    pub expected_share_revision: u64,
}
pub type ForceRevokeDeviceSharingReturn = DeviceOwnerMutationOutcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetRemoteRelationRestoreAuthorityInvoke {
    pub owner_endpoint_id: EndpointId,
    pub stable_device_id: DeviceId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRelationRestoreAuthority {
    pub share_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetRemoteRelationRestoreAuthorityReturn {
    pub relation: Option<RemoteRelationRestoreAuthority>,
    pub terminal_delete_pending: bool,
}

pub struct RequestRemoteClaimInvoke {
    pub endpoint_id: String,
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
}

#[derive(Debug, Clone)]
pub enum RequestRemoteClaimReturn {
    Granted,
    Pending { request_id: Uuid, expires_at_ms: i64 },
}

pub struct ReleaseRemoteClaimInvoke {
    pub endpoint_id: String,
    pub device_id: DeviceId,
    pub device_instance_id: Option<String>,
}
pub type ReleaseRemoteClaimReturn = ();

#[derive(Debug, Clone)]
pub struct SetClaimAutoApproveInvoke {
    pub enabled: bool,
}
pub type SetClaimAutoApproveReturn = ();

#[derive(Debug, Clone)]
pub struct PendingHwOccupyClaimInfo {
    pub request_id: Uuid,
    pub requester_endpoint_id: String,
    pub requester_name: String,
    pub device_id: DeviceId,
    pub device_name: String,
    pub device_instance_id: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

pub struct ListPendingHwOccupyClaimsInvoke;
pub type ListPendingHwOccupyClaimsReturn = Vec<PendingHwOccupyClaimInfo>;

pub struct RespondHwOccupyClaimInvoke {
    pub request_id: Uuid,
    pub approve: bool,
}
pub type RespondHwOccupyClaimReturn = ();

pub struct CancelRemoteClaimRequestInvoke {
    pub endpoint_id: String,
    pub request_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRemoteClaimRequestReturn {
    Cancelled,
    AlreadyResolving,
    NotFound,
}

pub struct GetMusicInvoke {
    pub ids: Vec<MusicId>,
}
pub type GetMusicReturn = Vec<Music>;

pub struct GetMusicLyricsInvoke {
    pub music_id: MusicId,
}
pub type GetMusicLyricsReturn = MusicLyrics;

// ─── Zone Popup Direct-Control Invoke（卡片局部直控，不经过 authority redirect） ───

/// Zone popup 卡片内的播放/暂停按钮 — 直接作用于卡片绑定的 zone，
/// 不会切换到 authority zone。
#[derive(Debug, Clone)]
pub struct ZonePopupPlayPauseInvoke {
    pub zone_id: ZoneId,
}
pub type ZonePopupPlayPauseReturn = PlaybackReceipt;
/// Zone popup 卡片内的上一曲控制，直接作用于卡片绑定的 zone。
#[derive(Debug, Clone)]
pub struct ZonePopupPrevMusicInvoke {
    pub zone_id: ZoneId,
}
pub type ZonePopupPrevMusicReturn = PlaybackReceipt;

/// Zone popup 卡片内的下一曲控制，直接作用于卡片绑定的 zone。
#[derive(Debug, Clone)]
pub struct ZonePopupNextMusicInvoke {
    pub zone_id: ZoneId,
}
pub type ZonePopupNextMusicReturn = PlaybackReceipt;

/// Zone popup 卡片内的音量滑块 — 直接作用于卡片绑定的 zone。
#[derive(Debug, Clone)]
pub struct ZonePopupSetVolumeInvoke {
    pub zone_id: ZoneId,
    pub volume: f32,
}
pub type ZonePopupSetVolumeReturn = PlaybackReceipt;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        DeviceOwnerMutationOutcome, ForceReleaseDeviceInvoke, ForceReleaseDeviceReturn, ForceRevokeDeviceSharingInvoke,
        ForceRevokeDeviceSharingReturn, GetRemoteRelationRestoreAuthorityReturn, GetZoneControlPlaneSnapshotInvoke,
        GetZoneControlPlaneSnapshotReturn, PlaybackAuthorityGuard, RemoteRelationRestoreAuthority,
        SystemMediaTransportCommand, SystemMediaTransportOutcome, SystemMediaTransportRejectReason,
    };
    use crate::structs::player_state::{
        ZoneAuthoritySummary, ZoneCapabilitySnapshot, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
        ZoneRosterEntry, ZoneSyncSnapshot, ZoneSyncState, ZoneTransportPreference,
    };

    #[test]
    fn get_zone_control_plane_snapshot_invoke_roundtrips() {
        let value = serde_json::to_value(&GetZoneControlPlaneSnapshotInvoke).unwrap();
        let roundtrip: GetZoneControlPlaneSnapshotInvoke = serde_json::from_value(value).unwrap();

        let _ = roundtrip;
    }

    #[test]
    fn device_owner_retryable_wire_uses_stable_reason_without_message() {
        let outcome = DeviceOwnerMutationOutcome::SuspendedRetryable {
            reason: super::DeviceOwnerRetryableReason::StateTransitionInProgress,
        };

        let value = serde_json::to_value(outcome).expect("serialize typed owner mutation outcome");
        let wire = serde_json::to_string(&value).expect("encode typed owner mutation outcome");
        assert!(value["SuspendedRetryable"].get("reason").is_some());
        assert!(value["SuspendedRetryable"].get("message").is_none());
        for secret in [
            "cleanup_generation",
            "attempt",
            "speaker-a",
            "devices.json",
            "actor mailbox",
            "41",
        ] {
            assert!(!wire.contains(secret), "public retryable wire leaked {secret}");
        }
    }

    #[test]
    fn device_owner_committed_wire_roundtrips_idle_revocation_state() {
        let device = serde_json::from_value(json!({
            "id": "speaker-normal",
            "name": "Normal Speaker",
            "device_type": "Speaker",
            "sample_rate": null,
            "channels": null,
            "is_default": false,
            "status": "Connected",
            "current_zone_id": ""
        }))
        .expect("deserialize normal committed device");
        let wire = serde_json::to_value(DeviceOwnerMutationOutcome::Committed { device })
            .expect("serialize normal committed outcome");
        let roundtrip: DeviceOwnerMutationOutcome =
            serde_json::from_value(wire).expect("deserialize normal committed outcome");

        let DeviceOwnerMutationOutcome::Committed { device } = roundtrip else {
            panic!("expected committed outcome");
        };
        assert_eq!(
            device.revocation_state,
            crate::structs::player_state::DeviceRevocationState::Idle
        );
    }

    #[test]
    fn force_release_and_revoke_have_distinct_typed_contracts() {
        let occupant_endpoint_id = iroh::SecretKey::generate().public();
        let claim_request_id = uuid::Uuid::now_v7();
        let force_release = ForceReleaseDeviceInvoke {
            device_id: "speaker-a".to_string(),
            device_instance_id: Some("instance-a".to_string()),
            expected_share_revision: 7,
            occupant_endpoint_id,
            occupant_claim_request_id: Some(claim_request_id),
        };
        let force_revoke = ForceRevokeDeviceSharingInvoke {
            device_id: "speaker-a".to_string(),
            device_instance_id: Some("instance-a".to_string()),
            expected_share_revision: 7,
        };

        let release_wire = serde_json::to_value(force_release).expect("serialize force release contract");
        let revoke_wire = serde_json::to_value(force_revoke).expect("serialize force revoke contract");
        assert_eq!(release_wire["expected_share_revision"], 7);
        assert!(release_wire.get("occupant_endpoint_id").is_some());
        assert_eq!(
            release_wire["occupant_claim_request_id"],
            serde_json::to_value(claim_request_id).expect("serialize claim request id")
        );
        assert!(revoke_wire.get("occupant_endpoint_id").is_none());
        assert!(revoke_wire.get("occupant_claim_request_id").is_none());

        fn assert_same_return_type(_: ForceReleaseDeviceReturn, _: ForceRevokeDeviceSharingReturn) {}
        let _ = assert_same_return_type;
    }

    #[test]
    fn get_zone_control_plane_snapshot_return_roundtrips_roster_only_payload() {
        let snapshot = GetZoneControlPlaneSnapshotReturn {
            authority: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::structs::zone_control::test_target("").host_endpoint_id),
                control_authority_revision: 3,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::structs::zone_control::test_target("zone-a".to_string()),
                },
                summaries: vec![ZoneAuthoritySummary {
                    zone_id: "zone-a".to_string(),
                    sync_state: ZoneSyncState::Disabled,
                    snapshot_version: Some(4),
                    can_accept_controls: true,
                    is_available: true,
                }],
            },
            zones: vec![ZoneRosterEntry {
                id: "zone-a".to_string(),
                name: "Zone A".to_string(),
                devices: vec!["device-a".to_string()],
                sort_order: 0,
            }],
            zone_sync_snapshots: vec![ZoneSyncSnapshot {
                audio_path: None,
                zone_id: "zone-a".to_string(),
                snapshot_version: 4,
                transport_preference: ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: ZoneSyncState::Disabled,
                participants: vec!["device-a".to_string()],
                excluded_devices: Vec::new(),
                capability: ZoneCapabilitySnapshot::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: None,
            }],
        };

        let value = serde_json::to_value(&snapshot).unwrap();
        let roundtrip: GetZoneControlPlaneSnapshotReturn = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(roundtrip, snapshot);
        assert!(value.get("current_zone_id").is_none());
        assert!(value.get("current_zone").is_none());
        assert!(value.get("runtime_fresh").is_none());
        assert_eq!(
            value["zones"][0],
            json!({
                "id": "zone-a",
                "name": "Zone A",
                "devices": ["device-a"],
                "sort_order": 0
            })
        );
        assert!(value["zones"][0].get("playback_state").is_none());
    }

    // JUSTIFY(default/T0): pure serde roundtrips, with no IO or process-global state.
    #[test]
    fn system_media_transport_guard_command_and_outcome_roundtrip() {
        let guard = PlaybackAuthorityGuard {
            control_authority_revision: 7,
            target: crate::structs::zone_control::ZoneTarget {
                zone_id: "zone-a".into(),
                host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
                    .parse()
                    .unwrap(),
            },
            remote: None,
            authority_phase: crate::structs::player_state::AuthorityLifecyclePhase::Frozen,
        };
        let command = SystemMediaTransportCommand::SeekTo {
            position_ms: 42_000,
            entry: Some(crate::structs::zone_control::ZoneEntryIntent::Queue {
                queue_id: "queue-a".into(),
                cursor: crate::structs::query::PlayCursor::Keyset(crate::structs::query::MusicCursor {
                    member_id: None,
                    sort_value: "A song".into(),
                    id: uuid::Uuid::from_u128(10).into(),
                }),
                input_id: 8,
            }),
        };
        let outcome = SystemMediaTransportOutcome::Rejected {
            reason: SystemMediaTransportRejectReason::Uncontrollable,
        };

        let guard_roundtrip: PlaybackAuthorityGuard =
            serde_json::from_value(serde_json::to_value(&guard).unwrap()).unwrap();
        let command_roundtrip: SystemMediaTransportCommand =
            serde_json::from_value(serde_json::to_value(&command).unwrap()).unwrap();
        let outcome_roundtrip: SystemMediaTransportOutcome =
            serde_json::from_value(serde_json::to_value(&outcome).unwrap()).unwrap();
        assert_eq!(guard_roundtrip, guard);
        assert_eq!(command_roundtrip, command);
        assert_eq!(outcome_roundtrip, outcome);
    }

    #[test]
    fn remote_relation_restore_authority_payload_contains_presence_and_revision_only() {
        let snapshot = GetRemoteRelationRestoreAuthorityReturn {
            relation: Some(RemoteRelationRestoreAuthority { share_revision: 7 }),
            terminal_delete_pending: true,
        };

        let value = serde_json::to_value(&snapshot).unwrap();

        assert_eq!(
            value,
            serde_json::json!({
                "relation": {"share_revision": 7},
                "terminal_delete_pending": true
            })
        );
        assert!(value.to_string().find("token").is_none());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetZoneQueueWindowInvoke {
    /// Start after this occurrence, wrapping at most once and excluding the anchor.
    /// Unset for ordinary offset reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_entry_id: Option<crate::structs::music::MusicListEntryId>,
    pub target: ZoneTarget,
    pub queue_id: String,
    pub offset: u32,
    pub limit: u32,
    pub expected_version: Option<crate::structs::zone_control::ZoneQueueReadVersion>,
}
pub type GetZoneQueueWindowReturn = crate::structs::zone_control::ZoneQueueWindow;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnsureZoneEntryCoverInvoke {
    pub entry: crate::structs::zone_control::ZoneEntryRef,
    pub expected_cover_hash: String,
}
pub type EnsureZoneEntryCoverReturn = crate::structs::zone_control::ZoneEntryCover;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetZoneEntryLyricsInvoke {
    pub entry: crate::structs::zone_control::ZoneEntryRef,
}
pub type GetZoneEntryLyricsReturn = crate::structs::zone_control::ZoneEntryLyrics;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetZoneQueuesInvoke {
    pub target: ZoneTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetZoneQueuesReturn {
    pub directory: ZoneQueues,
    pub browse_queue_id: Option<String>,
}

pub type SetZoneBrowseQueueInvoke = ZoneQueueRef;
pub type SetZoneBrowseQueueReturn = ();

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnsureInputCoverInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub input_id: uuid::Uuid,
    pub track_id: uuid::Uuid,
    pub cover_hash: String,
}
pub type EnsureInputCoverReturn = ();
