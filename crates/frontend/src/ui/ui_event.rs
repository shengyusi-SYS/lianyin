//! UI 事件定义
//!
//! 前后端通信的 UI 层事件，由 EmitHandler 触发，各 view/widget observer 响应。

use bevy::prelude::*;
use lianyin_share::structs::{
    catalog_metadata::CatalogUpdateView,
    commercial_authorization::{AssistedActivationView, CommercialAuthorizationView},
    emit::{
        AccessRequestReceivedMsg, AccessResponseReceivedMsg, AccessRevokedMsg, ControlAuthorityChangedMsg,
        DiscoveryCandidatesChangedMsg, FavoritedContentUpdatedMsg, LibScanProcessMsg, LibraryScrapeStatsProgressMsg,
        LyricsAuthEpochChangedMsg, MusicMetadataUpdatedMsg, MusicScanProcessMsg, MusiclistChangedMsg,
        RelationshipConvergenceChangedMsg, RemoteCoversDownloadedMsg, RemoteEndpointContent,
        RemoteLibraryReadProgressMsg,
    },
    identity::{DeviceType, LocalIdentityInfo},
    invoke::LibraryPlayScope,
    invoke::{DiscoveredClientInfo, SourceSortDescriptor},
    library::{Library, LibraryId},
    music_list::MusicList,
    musiclist_display::MusicListDisplayMeta,
    player_state::{PlayerState, ZoneControlAuthoritySnapshot, ZoneInfo, ZoneSyncSnapshot},
    sharing::SharingSettings,
};

#[derive(Event, Clone)]
pub struct CatalogScopeChanged(pub lianyin_share::structs::emit::CatalogScopeChangedMsg);

#[derive(Event)]
pub struct CatalogPositionsChanged(pub lianyin_share::structs::emit::CatalogPositionsChangedMsg);

#[derive(Event)]
pub(crate) struct SourceSharingHint(pub lianyin_share::structs::zone_control::ZoneSourceSharingHint);

#[derive(Event, Clone)]
pub struct CatalogUpdateChanged(pub CatalogUpdateView);

/// 设置左侧播放列表
#[derive(Event)]
pub struct SetLeftPlaylists(pub Vec<MusicList>);

/// 扫描进度
#[derive(Event)]
pub struct ScanProgress {
    pub t: ScanProgressType,
}

pub enum ScanProgressType {
    Library(LibScanProcessMsg),
    Music(MusicScanProcessMsg),
}

/// 播放音乐库（由 UI 按钮触发）
#[derive(Event)]
pub struct PlayLibrary {
    pub id: LibraryId,
    pub name: String,
    pub all: bool,
    pub endpoint_id: Option<String>,
}

#[derive(Event, Clone)]
pub struct OpenLocalLibraryActionsDialog {
    pub opener: Entity,
    pub library_id: LibraryId,
    pub library_name: String,
    pub fallback_music_count: u64,
    pub source: Option<lianyin_share::structs::sharing::ContentSource>,
}

#[derive(Event, Clone)]
pub struct OpenDeleteLibraryDialog {
    pub library_id: LibraryId,
    pub library_name: String,
}

#[derive(Event, Clone)]
pub struct ConfirmDeleteLibrary {
    pub library_id: LibraryId,
}

/// 播放状态变化（后端 emit 驱动）
#[derive(Event)]
pub struct PlayerStateChange {
    pub state: PlayerState,
    /// The snapshot was already admitted and installed. Consumers must not
    /// recheck its retained bootstrap fields as a newly arriving seed.
    pub cache_already_applied: bool,
}

#[derive(Event, Clone)]
pub struct ZoneSyncChanged {
    pub snapshot: ZoneSyncSnapshot,
}

/// The full shared baseline was adopted by PlayerStateCache. Consumers read
/// that target's projection; this is not a local partial PlayerState event.
#[derive(Event, Clone)]
pub struct ZoneSharedStateChanged {
    pub target: lianyin_share::structs::zone_control::ZoneTarget,
}

#[derive(Event, Clone)]
pub struct ControlAuthorityChanged {
    pub publication_revision: u64,
    pub snapshot: ZoneControlAuthoritySnapshot,
}

impl ControlAuthorityChanged {
    pub fn publication(&self) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision: self.publication_revision,
            snapshot: self.snapshot.clone(),
        }
    }
}

/// 本机承载的区域列表，包含当前配置的输出。
#[derive(Event)]
pub struct ZoneListChanged {
    pub zones: Vec<ZoneInfo>,
}

#[derive(Event)]
pub struct DiscoveryCandidatesChanged(pub DiscoveryCandidatesChangedMsg);

#[derive(Event)]
pub struct AssistedActivationChanged(pub AssistedActivationView);

#[derive(Event)]
pub struct CommercialAuthorizationChanged(pub CommercialAuthorizationView);

/// 远程客户端设备名变更
#[derive(Event)]
pub struct PeerIdentityChanged {
    pub endpoint_id: String,
    pub display_name: String,
    pub device_type: DeviceType,
}

#[derive(Event)]
pub struct LocalIdentityChanged {
    pub info: LocalIdentityInfo,
}

/// 音频设备列表变化（设备新增/移除/默认设备变更）
#[derive(Event)]
pub struct DevicesChanged;

/// 设备恢复 authority 的精准失效提示；状态仍须通过 Invoke 重新读取。
#[derive(Event, Clone, Debug)]
pub struct DeviceRestoreChanged {
    pub message: lianyin_share::structs::emit::DeviceRestoreChangedMsg,
    pub refresh_generation: u64,
}

/// 后端通用告警事件（i18n key + args），toast observer 消费
#[derive(Event, Clone, Debug)]
pub struct WarningEvent {
    pub i18n_key: String,
    pub args: std::collections::HashMap<String, String>,
}

/// 远程共享歌单列表更新
#[derive(Event)]
pub struct RemoteSharedMusiclistsChanged(pub Vec<RemoteEndpointContent<Vec<MusicListDisplayMeta>>>);

/// 远程共享音乐库列表更新
#[derive(Event)]
pub struct RemoteSharedLibrariesChanged(pub Vec<RemoteEndpointContent<Vec<Library>>>);

/// 库刮削就绪状态变化（刮削完成后通知前端刷新共享开关）
#[derive(Event)]
pub struct LibScrapeReadyChanged(pub Vec<Library>);

#[derive(Event, Clone)]
pub struct RootScanActivityChanged(pub String);

#[derive(Event, Clone)]
pub struct LibraryScrapeStatsProgressEvent(pub LibraryScrapeStatsProgressMsg);

/// 收藏内容更新
#[derive(Event)]
pub struct FavoritedContentChanged(pub FavoritedContentUpdatedMsg);

/// 单个歌单变更
#[derive(Event)]
pub struct MusiclistChangedEvent(pub MusiclistChangedMsg);

#[derive(Event, Clone)]
pub struct AudioInputsChangedEvent(pub lianyin_share::structs::audio_input::ZoneAudioInputs);

#[derive(Event, Clone)]
pub struct AudioSourcesChangedEvent;

/// 共享设置变更
#[derive(Event)]
pub struct SharingSettingsUpdated(pub SharingSettings);

/// 远端歌词授权 epoch 变化
#[derive(Event, Clone)]
pub struct LyricsAuthEpochChanged(pub LyricsAuthEpochChangedMsg);

/// 收到远端访问请求（A 侧 UI 展示）
#[derive(Event)]
pub struct AccessRequestReceived(pub AccessRequestReceivedMsg);

/// 收到访问审批结果（B 侧 UI 展示）
#[derive(Event)]
pub struct AccessResponseReceived(pub AccessResponseReceivedMsg);

/// 被远端撤回权限（B 侧 UI 展示）
#[derive(Event)]
pub struct AccessRevokedEvent(pub AccessRevokedMsg);

/// 待处理请求数量变化
#[derive(Event)]
pub struct PendingRequestsChanged {
    pub count: usize,
}

/// 待审批硬件占用请求数量变化
#[derive(Event)]
pub struct PendingHwOccupyClaimsChanged {
    pub count: usize,
}

#[derive(Event)]
pub struct ZoneMembersChanged {
    pub target: lianyin_share::structs::zone_control::ZoneTarget,
}

/// Result of querying or deciding the original linked join, shared by its UI consumers.
#[derive(Event)]
pub struct ZoneJoinProgressChanged {
    pub request: lianyin_share::structs::zone_control::ZoneJoinRequest,
}

/// 关系收敛 outbox 状态变化
#[derive(Event)]
pub struct RelationshipConvergenceChanged(pub RelationshipConvergenceChangedMsg);

/// 一次发现结果供各视图只读共享，时效仍由 DisplayRead 判定。
pub type ClientSnapshot = std::sync::Arc<[DiscoveredClientInfo]>;

/// 网络关系全量刷新结果
#[derive(Event)]
pub struct NetworkRelationshipsRefreshed {
    pub(crate) read: crate::display_invalidation::DisplayRead,
    pub clients: ClientSnapshot,
    /// Ask the mounted pending area to fetch once; do not fetch and discard a
    /// full pending snapshot merely to pass its count through this event.
    pub refresh_pending: bool,
}

/// 音乐元数据更新（后台扫描完成）
#[derive(Event)]
pub struct MusicMetadataUpdated(pub MusicMetadataUpdatedMsg);

/// 远端库读取进度更新
#[derive(Event, Clone)]
pub struct RemoteLibraryReadProgressEvent(pub RemoteLibraryReadProgressMsg);

/// 远端封面下载完成通知
#[derive(Event)]
pub struct RemoteCoversDownloaded(pub RemoteCoversDownloadedMsg);

#[derive(Clone, Debug)]
pub struct RemoteLibraryAllSubtreeAttempt {
    pub page_instance_id: String,
    pub pending_attempt_seq: u64,
    pub endpoint_id: String,
    pub library_id: String,
    pub sort: SourceSortDescriptor,
    pub play_scope: LibraryPlayScope,
}

#[derive(Event, Clone, Debug)]
pub struct RemoteLibraryAllSubtreeAttemptStarted {
    pub attempt: RemoteLibraryAllSubtreeAttempt,
}

#[derive(Clone, Debug)]
pub enum RemoteLibraryAllSubtreeAttemptOutcome {
    Success,
    Failure,
    ContextInvalidated,
}

#[derive(Event, Clone, Debug)]
pub struct RemoteLibraryAllSubtreeAttemptFinished {
    pub page_instance_id: String,
    pub pending_attempt_seq: u64,
    pub outcome: RemoteLibraryAllSubtreeAttemptOutcome,
}

pub(crate) fn has_catalog_read_permission(client: &DiscoveredClientInfo) -> bool {
    client
        .relationship_view
        .facts
        .effective_remote_permissions
        .is_some_and(|permissions| permissions.contains(lianyin_share::structs::permission::Permissions::LIB_READ_META))
}

pub(crate) fn remote_musiclist_source_unavailable(clients: &[DiscoveredClientInfo], endpoint: &str) -> bool {
    use lianyin_share::structs::{
        identity::PeerRelationViewKind, invoke::RemoteBrowseAvailability, permission::Permissions,
    };

    clients
        .iter()
        .find(|client| client.endpoint_id == endpoint)
        .is_some_and(|client| {
            let facts = &client.relationship_view.facts;
            client.browse_availability == RemoteBrowseAvailability::Offline
                || facts.kinds.contains(&PeerRelationViewKind::Blocked)
                || match facts.effective_remote_permissions {
                    Some(permissions) => {
                        !permissions.contains(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL)
                    }
                    None => matches!(client.browse_availability, RemoteBrowseAvailability::Ready { .. }),
                }
        })
}

#[cfg(test)]
impl NetworkRelationshipsRefreshed {
    pub(crate) fn clients_mut(&mut self) -> &mut [DiscoveredClientInfo] {
        std::sync::Arc::make_mut(&mut self.clients)
    }
}

#[cfg(test)]
pub(crate) fn browse_snapshot(endpoints: &[&str]) -> NetworkRelationshipsRefreshed {
    NetworkRelationshipsRefreshed {
        read: Default::default(),
        refresh_pending: false,
        clients: endpoints
            .iter()
            .map(|endpoint| {
                let mut client: DiscoveredClientInfo = serde_json::from_value(serde_json::json!({
                    "endpoint_id": endpoint, "display_name": endpoint, "device_type": "Desktop", "is_reachable": true
                }))
                .unwrap();
                client.relationship_view.facts.effective_remote_permissions =
                    Some(lianyin_share::structs::permission::Permissions::LIB_READ_META);
                client
            })
            .collect(),
    }
}
