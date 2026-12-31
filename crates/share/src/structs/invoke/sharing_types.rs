//! 共享、克隆、收藏相关的 Invoke 类型

use serde::{Deserialize, Serialize};

use crate::structs::{
    catalog_metadata::{CatalogUpdateDecision, CatalogUpdateTarget, CatalogUpdateView},
    emit::RemoteEndpointContent,
    invoke::SourceSortDescriptor,
    library::{Library, LibraryId},
    music::{MusicId, MusicMeta},
    music_list::{MusicList, MusicListId, SortField},
    musiclist_display::MusicListDisplayMeta,
    sharing::SharingSettings,
};

pub struct StartCatalogUpdateInvoke {
    pub target: CatalogUpdateTarget,
    pub request_id: String,
}
pub type StartCatalogUpdateReturn = CatalogUpdateView;

/// Read the latest operation for a local target without starting or retrying it.
pub struct GetCatalogUpdateInvoke {
    pub target: CatalogUpdateTarget,
}
pub type GetCatalogUpdateReturn = Option<CatalogUpdateView>;

/// All operations currently retained by the local catalog runtime.
pub struct ListCatalogUpdatesInvoke {}
pub type ListCatalogUpdatesReturn = Vec<CatalogUpdateView>;

pub struct RetryCatalogUpdateInvoke {
    pub operation_id: String,
    pub request_id: String,
}
pub type RetryCatalogUpdateReturn = CatalogUpdateView;

pub struct DecideCatalogUpdateInvoke {
    pub operation_id: String,
    pub view_revision: u64,
    pub decision: CatalogUpdateDecision,
}
pub type DecideCatalogUpdateReturn = CatalogUpdateView;

pub struct CancelCatalogUpdateInvoke {
    pub operation_id: String,
}
pub type CancelCatalogUpdateReturn = Option<CatalogUpdateView>;

pub struct SetCatalogSubscriptionAutoUpdateInvoke {
    pub target: CatalogUpdateTarget,
    pub enabled: bool,
}

/// 更新本端对对方的授权态度
pub struct UpdateOutboundTrustInvoke {
    pub endpoint_id: String,
    pub level: crate::structs::identity::OutboundTrust,
}

/// 更新对端备注名
pub struct UpdatePeerNicknameInvoke {
    pub endpoint_id: String,
    pub nickname: String,
}

/// 更新音乐库共享开关
pub struct UpdateLibrarySharedInvoke {
    pub library_id: LibraryId,
    pub shared: bool,
}

/// 更新歌单共享开关
pub struct UpdateMusiclistSharedInvoke {
    pub musiclist_id: MusicListId,
    pub shared: bool,
}

/// 获取远端共享歌单列表
pub struct GetRemoteSharedMusiclistsInvoke {
    pub endpoint_id: Option<String>,
}
pub type GetRemoteSharedMusiclistsReturn = Vec<RemoteBrowseSourceResult<MusicListDisplayMeta>>;

/// A completed read for one actual target, including successful empty content.
pub type RemoteBrowseSourceResult<T> = RemoteEndpointContent<Result<Vec<T>, RemoteBrowseReadFailure>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteBrowseReadFailure {
    Unavailable,
    Revalidating,
    AccessDenied,
    InvalidResponse,
    Failed,
}

/// 获取远端共享音乐库列表
pub struct GetRemoteSharedLibrariesInvoke {
    pub endpoint_id: Option<String>,
}
pub type GetRemoteSharedLibrariesReturn = Vec<RemoteBrowseSourceResult<Library>>;

#[derive(Debug, thiserror::Error)]
#[error("remote musiclist is unavailable")]
pub struct RemoteMusiclistUnavailable;

/// 获取远端歌单详情
pub struct GetRemoteMusiclistDetailInvoke {
    pub endpoint_id: String,
    pub musiclist_id: MusicListId,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetRemoteMusiclistDetailReturn {
    pub music_list: MusicList,
    pub music_ids: Vec<MusicId>,
    pub resolved_cover_hash: String,
    pub revision_id: String,
}

/// 将在线远程歌单的完整快照物化为本地隐藏歌单。
pub struct MaterializeRemoteMusiclistSnapshotInvoke {
    pub endpoint_id: String,
    pub musiclist_id: MusicListId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializeRemoteMusiclistSnapshotReturn {
    pub local_musiclist_id: MusicListId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteLibraryReadScope {
    pub page_instance_id: String,
    pub request_generation: u64,
    pub endpoint_id: String,
    pub library_id: LibraryId,
    pub sort: SourceSortDescriptor,
}

pub fn remote_library_sort_is_supported(field: SortField) -> bool {
    matches!(
        field,
        SortField::Title | SortField::Artist | SortField::Album | SortField::Duration
    )
}

/// 获取远端音乐库中的音乐列表
pub struct GetRemoteLibraryMusicsInvoke {
    pub scope: RemoteLibraryReadScope,
    /// 远端库的显示名称（前端从 LibraryMeta.name 传入，用于 Queue 命名）
    pub library_name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RemoteLibraryMusicsResult {
    pub items: Vec<MusicMeta>,
    pub raw_total_count: u64,
    pub display_total_count: u64,
    pub fully_loaded: bool,
}

pub type GetRemoteLibraryMusicsReturn = RemoteLibraryMusicsResult;

pub struct InvalidateRemoteLibraryReadInvoke {
    pub scope: RemoteLibraryReadScope,
}
pub type InvalidateRemoteLibraryReadReturn = ();

/// 批量获取远端封面并缓存到本地
pub struct FetchRemoteCoversInvoke {
    pub endpoint_id: String,
    pub cover_hashes: Vec<String>,
}
pub type FetchRemoteCoversReturn = ();

/// Resolve and cache the cover for a song displayed with its original peer identity.
pub struct GetRemoteSongCoverInvoke {
    pub endpoint_id: String,
    pub music_id: MusicId,
    pub cover_hash: String,
    pub manual: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteSongCoverResult {
    Available(String),
    NoImage,
    Unavailable,
}

pub type GetRemoteSongCoverReturn = RemoteSongCoverResult;

/// Only transport interruptions and temporary service failures carry this
/// context. Absence, policy and stale references must not start a retry.
#[derive(Debug, thiserror::Error)]
#[error("cover transfer temporarily unavailable")]
pub struct CoverTemporarilyUnavailable;

/// 按需补全封面：后端从 DB 查找来源端点自动路由下载（调用方无需知道 endpoint_id）
#[derive(Default)]
pub struct EnsureCoversInvoke {
    pub catalog_objects: Vec<crate::structs::query::CatalogObjectRef>,
    pub cover_hashes: Vec<String>,
    pub music_ids: Vec<MusicId>,
    /// Explicit user retry bypasses automatic acquisition preference.
    pub manual: bool,
}
pub type EnsureCoversReturn = ();

/// 克隆远端歌单到本地
pub struct CloneRemoteMusiclistInvoke {
    pub endpoint_id: String,
    pub musiclist_id: MusicListId,
}
pub type CloneRemoteMusiclistReturn = MusicListId;

/// 克隆远端音乐库到本地
pub struct CloneRemoteLibraryInvoke {
    pub endpoint_id: String,
    pub library_id: LibraryId,
}
/// Creation is committed even if its initial update cannot be started.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogLibraryCreated {
    pub library_id: LibraryId,
    pub initial_update: CatalogInitialUpdate,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CatalogInitialUpdate {
    Started(CatalogUpdateView),
    StartFailed,
    /// The subscription already exists; no initial update was started.
    Existing,
}

pub type CloneRemoteLibraryReturn = CatalogLibraryCreated;

/// 从已收藏内容克隆歌单
pub struct CloneFromFavoriteInvoke {
    pub musiclist_id: MusicListId,
}
pub type CloneFromFavoriteReturn = MusicListId;

/// 收藏远端歌单
pub struct FavoriteRemoteMusiclistInvoke {
    pub endpoint_id: String,
    pub musiclist_id: MusicListId,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogMusiclistCreated {
    pub musiclist_id: MusicListId,
    pub initial_update: CatalogInitialUpdate,
}
pub type FavoriteRemoteMusiclistReturn = CatalogMusiclistCreated;

/// 收藏远端音乐库
pub struct FavoriteRemoteLibraryInvoke {
    pub endpoint_id: String,
    pub library_id: LibraryId,
}
pub type FavoriteRemoteLibraryReturn = CatalogLibraryCreated;

/// 取消收藏歌单
pub struct UnfavoriteMusiclistInvoke {
    pub musiclist_id: MusicListId,
}

/// 手动同步单个收藏歌单
pub struct SyncFavoritedMusiclistInvoke {
    pub musiclist_id: MusicListId,
}
pub type SyncFavoritedMusiclistReturn = CatalogUpdateView;

/// 取消收藏音乐库
pub struct UnfavoriteLibraryInvoke {
    pub library_id: LibraryId,
}

/// 更新共享设置
pub struct UpdateSharingSettingsInvoke {
    pub settings: SharingSettings,
}

pub type GetSharingSettingsReturn = SharingSettings;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structs::music_list::SortOrder;

    #[test]
    fn remote_library_contract_accepts_only_stable_sort_fields() {
        assert!(remote_library_sort_is_supported(SortField::Title));
        assert!(remote_library_sort_is_supported(SortField::Artist));
        assert!(remote_library_sort_is_supported(SortField::Album));
        assert!(remote_library_sort_is_supported(SortField::Duration));
        assert!(!remote_library_sort_is_supported(SortField::DateAdded));
        assert!(!remote_library_sort_is_supported(SortField::Random));
    }

    #[test]
    fn remote_library_contract_scope_roundtrip_preserves_sort_descriptor() {
        let scope = RemoteLibraryReadScope {
            page_instance_id: "page-1".into(),
            request_generation: 7,
            endpoint_id: "peer-1".into(),
            library_id: "lib-1".into(),
            sort: SourceSortDescriptor {
                field: SortField::Album,
                order: SortOrder::Desc,
            },
        };

        let json = serde_json::to_string(&scope).unwrap();
        let decoded: RemoteLibraryReadScope = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded, scope);
    }

    #[test]
    fn file_modified_sort_contract_roundtrip_preserves_distinct_field() {
        let descriptor = SourceSortDescriptor {
            field: SortField::FileModified,
            order: SortOrder::Desc,
        };

        let json = serde_json::to_string(&descriptor).unwrap();
        let decoded: SourceSortDescriptor = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded, descriptor);
        assert!(json.contains("FileModified"));
        assert!(!json.contains("DateAdded"));
    }

    #[test]
    fn file_modified_sort_contract_rejects_remote_library_scope() {
        assert!(!remote_library_sort_is_supported(SortField::FileModified));
    }

    #[test]
    fn remote_musiclist_snapshot_materialize_invoke_contract_returns_only_local_identity() {
        let invoke = MaterializeRemoteMusiclistSnapshotInvoke {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "remote-list-a".to_string(),
        };
        let result = MaterializeRemoteMusiclistSnapshotReturn {
            local_musiclist_id: "local-snapshot-a".to_string(),
        };

        assert_eq!(invoke.endpoint_id, "endpoint-a");
        assert_eq!(invoke.musiclist_id, "remote-list-a");
        assert_eq!(result.local_musiclist_id, "local-snapshot-a");
    }
}

/// Narrow setting mutation; unrelated engine settings cannot be overwritten.
pub struct SetAuxiliaryPreferenceInvoke {
    pub automatic_fetch: Option<bool>,
    pub retain_referenced_covers: Option<bool>,
}
pub type SetAuxiliaryPreferenceReturn = crate::structs::settings::BackendSettings;
