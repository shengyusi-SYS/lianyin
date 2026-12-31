//! # Emit 定义模块
//!
//! 定义后端→前端的所有推送（Emit）消息类型。
//!
//! ## 架构说明
//!
//! 通过 `with_emit_table!` 宏在一处定义所有 Emit 变体，
//! 自动生成 `Emt` 枚举和 `EmitSenderTrait` trait，
//! 并导出宏供 `emit_sender.rs` 自动生成实现代码。
//!
//! ## 添加新 Emit
//!
//! 1. 在本文件中定义 `XxxMsg` 类型
//! 2. 在 `with_emit_table!` 宏中添加一行定义
//! 3. 在 `emit_handler.rs` 中添加对应的 Bevy 事件处理分支
//! 4. 完成！EmitSender impl 自动生成

use crate::structs::{
    commercial_authorization::{AssistedActivationView, CommercialAuthorizationView, DiscoveryCandidateInfo},
    identity::{DeviceType, LocalIdentityInfo, RelationshipConvergenceStatus},
    invoke::{DiscoveredClientInfo, RemoteLibraryReadScope},
    library::{LibraryScanProcess, LibraryScanScope, RootLibraryScrapeStatsSnapshot},
    music::{MusicId, MusicMeta, MusicScanProcess},
    music_list::{MusicList, MusicListId},
    musiclist_display::MusicListDisplayMeta,
    player_state::{AuthorityLifecyclePhase, PlayerState, ZoneInfo},
    resource::MusicIdentityRedirect,
    sharing::{FavoritedSyncMetaDto, SharedContentType, SharingSettings, TrackResolutionSummary},
    zone_control::{ZoneAccessError, ZoneSharedSnapshot, ZoneTarget},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A committed local catalog library membership change, independent of metadata.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CatalogScopeChangedMsg {
    /// Without a scan scope, None invalidates all current local catalog queries.
    pub library_id: Option<super::library::LibraryId>,
    /// Scan completion refreshes affected directories and invalidates reads with departed members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_scope: Option<LibraryScanScope>,
    /// Committed library relationship removals, including the removed descendants.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_library_ids: Vec<super::library::LibraryId>,
}

/// Local invalidation only. File identity, display tags and playback did not change.
pub type CatalogPositionsChangedMsg = Vec<MusicId>;

pub type ZoneSourceSharingHint = super::zone_control::ZoneSourceSharingHint;

pub type CatalogUpdateChangedMsg = super::catalog_metadata::CatalogUpdateView;

// ============================================================================
// Emit 消息类型定义
// ============================================================================

pub type LibScanProcessMsg = Vec<LibraryScanProcess>;

pub type MusicScanProcessMsg = Vec<MusicScanProcess>;

pub type PlayerStateChangedMsg = PlayerState;
/// Saved source configurations changed; consumers reload the complete list.
pub type AudioSourcesChangedMsg = ();

pub type AudioInputsChangedMsg = super::audio_input::ZoneAudioInputs;

pub type PlaylistsChangedMsg = Vec<MusicList>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusiclistChangeKind {
    Created,
    Updated,
    Deleted,
    Imported,
}

/// 单个普通本地歌单变更通知。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusiclistChangedMsg {
    pub kind: MusiclistChangeKind,
    pub musiclist_id: MusicListId,
    #[serde(default)]
    pub musiclist: Option<MusicListDisplayMeta>,
}

/// 应用生命周期变更通知
pub type AppLifecycleChangedMsg = super::lifecycle::AppLifecycle;
pub type BlockingStartupErrorMsg = super::lifecycle::BlockingStartupError;
pub type NetworkStatusChangedMsg = super::lifecycle::NetworkStatus;
pub type IrohRelayStatusChangedMsg = super::invoke::IrohRelayStatus;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSyncChangedMsg {
    pub snapshot: crate::structs::player_state::ZoneSyncSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlAuthorityChangedMsg {
    pub publication_revision: u64,
    pub snapshot: crate::structs::player_state::ZoneControlAuthoritySnapshot,
}

/// Scope of a baseline already accepted and queued through the original owner.
/// AuthorityOnly proves authority installation, never playback freshness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackBaselineProof {
    LocalExact {
        publication_revision: u64,
        control_authority_revision: u64,
        snapshot_version: u64,
    },
    Shared {
        control_authority_revision: u64,
        generation: u64,
        membership_id: Uuid,
        host_runtime_epoch: Uuid,
        snapshot_revision: u64,
    },
    AuthorityOnly {
        publication_revision: u64,
        control_authority_revision: u64,
        phase: AuthorityLifecyclePhase,
    },
}

/// Ordered after the corresponding baseline on the same Emt channel. This is
/// a delivery proof, not a UI acknowledgement or a playback command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackBaselineRefreshedMsg {
    pub request_id: Uuid,
    /// Frozen authority preserves its remembered target here.
    pub target: Option<ZoneTarget>,
    pub proof: PlaybackBaselineProof,
}

impl std::ops::Deref for ControlAuthorityChangedMsg {
    type Target = crate::structs::player_state::ZoneControlAuthoritySnapshot;

    fn deref(&self) -> &Self::Target {
        &self.snapshot
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAuthorityPublicationDisposition {
    Apply,
    Idempotent,
    RejectStale,
    RejectConflict,
}

pub fn control_authority_publication_disposition(
    current: Option<&ControlAuthorityChangedMsg>,
    incoming: &ControlAuthorityChangedMsg,
) -> ControlAuthorityPublicationDisposition {
    let Some(current) = current else {
        return ControlAuthorityPublicationDisposition::Apply;
    };

    match incoming.publication_revision.cmp(&current.publication_revision) {
        std::cmp::Ordering::Greater => ControlAuthorityPublicationDisposition::Apply,
        std::cmp::Ordering::Less => ControlAuthorityPublicationDisposition::RejectStale,
        std::cmp::Ordering::Equal if incoming.snapshot == current.snapshot => {
            ControlAuthorityPublicationDisposition::Idempotent
        }
        std::cmp::Ordering::Equal => ControlAuthorityPublicationDisposition::RejectConflict,
    }
}

/// Zone 列表变更通知（Zone 新增/删除时触发）
pub type ZoneListChangedMsg = Vec<ZoneInfo>;

/// 发现新的远程客户端
pub type ClientDiscoveredMsg = DiscoveredClientInfo;

/// 远程客户端过期/断开（携带 endpoint_id）
pub type ClientExpiredMsg = String;

/// Bounded delta for the in-memory, untrusted LAN candidate projection.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DiscoveryCandidatesChangedMsg {
    pub upserted: Option<DiscoveryCandidateInfo>,
    pub removed_endpoint_ids: Vec<String>,
}

pub type AssistedActivationChangedMsg = AssistedActivationView;

pub type CommercialAuthorizationChangedMsg = CommercialAuthorizationView;

/// 对端设备名或设备类型变更通知
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerIdentityChangedMsg {
    pub endpoint_id: String,
    pub display_name: String,
    pub device_type: DeviceType,
}

pub type LocalIdentityChangedMsg = LocalIdentityInfo;

/// 音频设备列表变化通知（设备新增/移除/默认设备变更时触发，前端收到后应重新获取设备列表）
pub type DevicesChangedMsg = ();

/// 精准设备恢复状态失效范围。
///
/// 该范围只定位需要重新读取 authority snapshot 的对象，不承载可直接应用的状态。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceRestoreChangeScope {
    LocalDevice {
        stable_device_id: String,
    },
    RemoteRelation {
        owner_endpoint_id: crate::EndpointId,
        stable_device_id: String,
    },
}

/// 设备恢复状态精准失效提示。
///
/// `share_revision` 仅是提示；消费者必须重新读取 authority snapshot。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRestoreChangedMsg {
    pub scope: DeviceRestoreChangeScope,
    pub share_revision: u64,
}

/// 后端通用告警消息（i18n key + args），由前端 toast 展示
///
/// i18n_key 使用 kebab-case（如 `zone-devices-unavailable`、`device-lost-runtime-error`），
/// 对应前端 Fluent 文件中的 key；args 为模板参数，按 key 提供对应的 `$var`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WarningMsg {
    pub i18n_key: String,
    pub args: std::collections::HashMap<String, String>,
}

/// Committed display metadata and identity invalidations. Raw Queue references
/// remain owned by their entries; redirects never command a new audio load.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MusicMetadataUpdatedMsg {
    pub metas: Vec<MusicMeta>,
    pub redirects: Vec<MusicIdentityRedirect>,
    #[serde(default)]
    pub covers_only: bool,
}

impl From<Vec<MusicMeta>> for MusicMetadataUpdatedMsg {
    fn from(metas: Vec<MusicMeta>) -> Self {
        Self {
            metas,
            ..Default::default()
        }
    }
}

impl MusicMetadataUpdatedMsg {
    pub fn covers(metas: Vec<MusicMeta>) -> Self {
        Self {
            metas,
            covers_only: true,
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.metas.is_empty() && self.redirects.is_empty()
    }

    pub fn affects(&self, id: &MusicId) -> bool {
        self.metas.iter().any(|meta| &meta.id == id)
            || self
                .redirects
                .iter()
                .any(|route| &route.previous_id == id || &route.effective_id == id)
    }

    pub fn append(&mut self, other: Self) {
        self.metas.extend(other.metas);
        self.redirects.extend(other.redirects);
    }
}

/// 刮削队列清空后推送各库最新状态，供前端刷新库列表和进度。
pub type LibScrapeReadyChangedMsg = Vec<super::library::Library>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryScrapeStatsProgressMsg {
    pub snapshot: RootLibraryScrapeStatsSnapshot,
    pub is_complete: bool,
}

/// A retry belongs to the original route. A published file, in contrast, is
/// usable by every view of its content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverDemand {
    Hash { hash: String, endpoint_id: Option<String> },
    Track(MusicId),
    Catalog(crate::structs::query::CatalogObjectRef),
}

/// 本次封面获取的结果。临时失败由仍在展示该内容的视图决定是否重试。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteCoversDownloadedMsg {
    /// Successfully published, validated files only.
    pub cover_hashes: Vec<String>,
    #[serde(default)]
    pub settled_hashes: Vec<String>,
    #[serde(default)]
    pub settled_music_ids: Vec<MusicId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retryable: Vec<CoverDemand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteLibraryReadStage {
    Started,
    FirstPageReceived,
    LoadingMore,
    Finished,
    TimedOut,
    Failed,
    ContextInvalidated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteLibraryReadProgressMsg {
    pub scope: RemoteLibraryReadScope,
    pub stage: RemoteLibraryReadStage,
    pub loaded_count: u64,
    pub total_count: Option<u64>,
    pub display_loaded_count: u64,
    pub display_total_count: Option<u64>,
    pub page_index: u32,
    pub has_more: bool,
    pub elapsed_ms: u64,
    pub message: Option<String>,
}

// === 共享功能 Emit ===

/// 远端共享内容的端点信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteEndpointContent<T> {
    pub endpoint_id: String,
    pub display_name: String,
    pub items: T,
}

/// 收藏内容更新通知
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FavoriteContentUpdateKind {
    Created,
    DirtyMarked,
    SyncMetaChanged,
    SnapshotUpdated,
    Unfavorited,
}

/// 收藏内容更新通知
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FavoritedContentUpdatedMsg {
    pub update_kind: FavoriteContentUpdateKind,
    pub content_type: SharedContentType,
    #[serde(default)]
    pub local_musiclist_id: Option<MusicListId>,
    pub origin_endpoint_id: String,
    pub origin_id: String,
    #[serde(default)]
    pub favorite: Option<MusicListDisplayMeta>,
    #[serde(default)]
    pub sync_meta: Option<FavoritedSyncMetaDto>,
    #[serde(default)]
    pub track_resolution: Option<TrackResolutionSummary>,
}

/// 共享设置变更通知
pub type SharingSettingsChangedMsg = SharingSettings;

/// 远端歌词授权 epoch 变化通知。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LyricsAuthEpochChangedMsg {
    pub endpoint_id: String,
    pub epoch: u64,
}

// === 访问请求 Emit ===

/// 访问请求结果（需求方 B 侧 UI 显示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessResponseReceivedMsg {
    pub request_id: uuid::Uuid,
    pub responder_name: String,
    pub accepted: bool,
}

/// 权限被撤回通知（B 侧）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessRevokedMsg {
    pub revoker_name: String,
    pub revoker_endpoint_id: String,
}

/// 待处理请求列表更新
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRequestsChangedMsg {
    pub count: usize,
}

/// 待审批硬件占用请求列表更新
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingHwOccupyClaimsChangedMsg {
    pub count: usize,
}

pub type ZoneMembersChangedMsg = crate::structs::zone_control::ZoneTarget;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSharedObservationMsg {
    pub target: ZoneTarget,
    pub generation: u64,
    pub update: ZoneSharedObservationUpdate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ZoneSharedObservationUpdate {
    Started,
    /// A live observation changes its display window without losing its
    /// playback baseline. Transport failures still publish Unavailable.
    ScopeChanged,
    /// No local view or selected playback target still needs this observation.
    Stopped,
    Snapshot(Box<ZoneSharedSnapshot>),
    Unavailable(ZoneAccessError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelationshipConvergenceChangedMsg {
    pub endpoint_id: String,
    pub operation_id: uuid::Uuid,
    pub status: RelationshipConvergenceStatus,
}

/// Current feedback for a local attempt or an established pairing session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingProgressMsg {
    pub endpoint_id: String,
    pub operation_id: Option<uuid::Uuid>,
    pub session: Option<super::invoke::PairingSessionRef>,
    pub status: super::invoke::PairingStatus,
}

/// 配对流程结束通知
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingEndedMsg {
    pub endpoint_id: String,
    pub request_id: uuid::Uuid,
    pub pairing_session_id: uuid::Uuid,
    pub reason: super::invoke::PairingEndReason,
}

// ============================================================================
// Emit 调度表宏
// ============================================================================

/// Emit 调度表
///
/// 统一定义所有 Emit 变体。添加新 Emit 只需在此表中新增一行。
/// 自动生成：`Emt` 枚举、`EmitSenderTrait`、EmitSender impl。
///
/// 消费者需 `use lianyin_share::structs::emit::*;` 以使类型名在作用域内。
///
/// 格式：`[fn_name, Variant, MsgType]`
#[macro_export]
macro_rules! with_emit_table {
    ($cb:ident) => {
        $cb! {
            [lib_scan_process, LibScanProcess, LibScanProcessMsg],
            [music_scan_process, MusicScanProcess, MusicScanProcessMsg],
            [player_state_changed, PlayerStateChanged, PlayerStateChangedMsg],
            [audio_sources_changed, AudioSourcesChanged, AudioSourcesChangedMsg],
            [audio_inputs_changed, AudioInputsChanged, AudioInputsChangedMsg],
            [playlists_changed, PlaylistsChanged, PlaylistsChangedMsg],
            [musiclist_changed, MusiclistChanged, MusiclistChangedMsg],
            [zone_sync_changed, ZoneSyncChanged, ZoneSyncChangedMsg],
            [control_authority_changed, ControlAuthorityChanged, ControlAuthorityChangedMsg],
            [playback_baseline_refreshed, PlaybackBaselineRefreshed, PlaybackBaselineRefreshedMsg],
            [zone_list_changed, ZoneListChanged, ZoneListChangedMsg],
            [client_discovered, ClientDiscovered, ClientDiscoveredMsg],
            [client_expired, ClientExpired, ClientExpiredMsg],
            [remote_browse_sources_changed, RemoteBrowseSourcesChanged, ()],
            [discovery_candidates_changed, DiscoveryCandidatesChanged, DiscoveryCandidatesChangedMsg],
            [assisted_activation_changed, AssistedActivationChanged, AssistedActivationChangedMsg],
            [commercial_authorization_changed, CommercialAuthorizationChanged, CommercialAuthorizationChangedMsg],
            [devices_changed, DevicesChanged, DevicesChangedMsg],
            [device_restore_changed, DeviceRestoreChanged, DeviceRestoreChangedMsg],
            [warning, Warning, WarningMsg],
            [favorited_content_updated, FavoritedContentUpdated, FavoritedContentUpdatedMsg],
            [catalog_scope_changed, CatalogScopeChanged, CatalogScopeChangedMsg],
            [catalog_positions_changed, CatalogPositionsChanged, CatalogPositionsChangedMsg],
            [catalog_update_changed, CatalogUpdateChanged, CatalogUpdateChangedMsg],
            [sharing_settings_changed, SharingSettingsChanged, SharingSettingsChangedMsg],
            [lyrics_auth_epoch_changed, LyricsAuthEpochChanged, LyricsAuthEpochChangedMsg],
            // 访问请求功能
            [access_response_received, AccessResponseReceived, AccessResponseReceivedMsg],
            [access_revoked, AccessRevoked, AccessRevokedMsg],
            [pending_requests_changed, PendingRequestsChanged, PendingRequestsChangedMsg],
            [pending_hw_occupy_claims_changed, PendingHwOccupyClaimsChanged, PendingHwOccupyClaimsChangedMsg],
            [zone_members_changed, ZoneMembersChanged, ZoneMembersChangedMsg],
            [source_sharing_hint, SourceSharingHint, ZoneSourceSharingHint],
            [zone_shared_observation_changed, ZoneSharedObservationChanged, ZoneSharedObservationMsg],
            [relationship_convergence_changed, RelationshipConvergenceChanged, RelationshipConvergenceChangedMsg],
            // PIN 绑定配对
            [pairing_progress, PairingProgress, PairingProgressMsg],
            [pairing_ended, PairingEnded, PairingEndedMsg],
            // 刮削完成通知
            [music_metadata_updated, MusicMetadataUpdated, MusicMetadataUpdatedMsg],
            [library_scrape_stats_progress, LibraryScrapeStatsProgress, LibraryScrapeStatsProgressMsg],
            [root_scan_activity_changed, RootScanActivityChanged, String],
            // 刮削队列清空，库 scrape_ready 状态变化
            [lib_scrape_ready_changed, LibScrapeReadyChanged, LibScrapeReadyChangedMsg],
            [remote_library_read_progress, RemoteLibraryReadProgress, RemoteLibraryReadProgressMsg],
            // 远端封面下载完成
            [remote_covers_downloaded, RemoteCoversDownloaded, RemoteCoversDownloadedMsg],
            [local_identity_changed, LocalIdentityChanged, LocalIdentityChangedMsg],
            // 对端设备名变更
            [peer_identity_changed, PeerIdentityChanged, PeerIdentityChangedMsg],
            [app_lifecycle_changed, AppLifecycleChanged, AppLifecycleChangedMsg],
            [blocking_startup_error, BlockingStartupError, BlockingStartupErrorMsg],
            [iroh_relay_status_changed, IrohRelayStatusChanged, IrohRelayStatusChangedMsg],
            [network_status_changed, NetworkStatusChanged, NetworkStatusChangedMsg]
        }
    };
}

// ============================================================================
// 本地生成 Emt 枚举和 EmitSenderTrait
// ============================================================================

macro_rules! gen_emit_core {
    ( $( [$fn_name:ident, $variant:ident, $msg_ty:ty] ),* $(,)? ) => {
        #[derive(Debug)]
        pub enum Emt {
            $( $variant($msg_ty), )*
        }

        impl Emt {
            pub fn variant_name(&self) -> &'static str {
                $( if matches!(self, Emt::$variant(_)) { return stringify!($variant); } )*
                unreachable!()
            }
        }

        #[async_trait::async_trait]
        pub trait EmitSenderTrait: Send + Sync {
            $( async fn $fn_name(&self, msg: $msg_ty); )*
        }
    };
}

with_emit_table!(gen_emit_core);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structs::{
        invoke::SourceSortDescriptor,
        music_list::{SortField, SortOrder},
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };

    fn authority_publication(
        publication_revision: u64,
        authority: ZoneControlAuthorityState,
    ) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::structs::zone_control::test_target("").host_endpoint_id),
                control_authority_revision: 7,
                authority,
                summaries: Vec::new(),
            },
        }
    }

    #[test]
    fn control_authority_changed_round_trips_publication_revision() {
        let message = authority_publication(
            11,
            ZoneControlAuthorityState::Active {
                target: crate::structs::zone_control::test_target("zone-a".to_string()),
            },
        );

        let wire = serde_json::to_value(&message).expect("serialize authority publication");
        let roundtrip: ControlAuthorityChangedMsg =
            serde_json::from_value(wire).expect("deserialize authority publication");

        assert_eq!(roundtrip, message);
        assert_eq!(roundtrip.publication_revision, 11);
    }

    #[test]
    fn control_authority_publication_orders_new_stale_idempotent_and_conflict() {
        let current = authority_publication(
            11,
            ZoneControlAuthorityState::Active {
                target: crate::structs::zone_control::test_target("zone-a".to_string()),
            },
        );
        let newer = authority_publication(
            12,
            ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::structs::zone_control::test_target("zone-a".to_string())),
            },
        );
        let stale = authority_publication(10, ZoneControlAuthorityState::Frozen { last_target: None });
        let conflict = authority_publication(
            11,
            ZoneControlAuthorityState::Active {
                target: crate::structs::zone_control::test_target("zone-b".to_string()),
            },
        );

        assert_eq!(
            control_authority_publication_disposition(None, &current),
            ControlAuthorityPublicationDisposition::Apply
        );
        assert_eq!(
            control_authority_publication_disposition(Some(&current), &newer),
            ControlAuthorityPublicationDisposition::Apply
        );
        assert_eq!(
            control_authority_publication_disposition(Some(&current), &stale),
            ControlAuthorityPublicationDisposition::RejectStale
        );
        assert_eq!(
            control_authority_publication_disposition(Some(&current), &current),
            ControlAuthorityPublicationDisposition::Idempotent
        );
        assert_eq!(
            control_authority_publication_disposition(Some(&current), &conflict),
            ControlAuthorityPublicationDisposition::RejectConflict
        );
    }

    #[test]
    fn remote_library_contract_progress_message_carries_scope_and_counts() {
        let msg = RemoteLibraryReadProgressMsg {
            scope: RemoteLibraryReadScope {
                page_instance_id: "page-1".into(),
                request_generation: 3,
                endpoint_id: "peer-1".into(),
                library_id: "lib-1".into(),
                sort: SourceSortDescriptor {
                    field: SortField::Title,
                    order: SortOrder::Asc,
                },
            },
            stage: RemoteLibraryReadStage::LoadingMore,
            loaded_count: 400,
            total_count: Some(1000),
            display_loaded_count: 398,
            display_total_count: Some(998),
            page_index: 2,
            has_more: true,
            elapsed_ms: 1234,
            message: None,
        };

        assert_eq!(msg.scope.request_generation, 3);
        assert_eq!(msg.total_count, Some(1000));
        assert_eq!(msg.display_total_count, Some(998));
    }

    #[test]
    fn zone_sync_emit_variant_name_is_registered() {
        let msg = ZoneSyncChangedMsg {
            snapshot: crate::structs::player_state::ZoneSyncSnapshot {
                audio_path: None,
                zone_id: "zone-a".to_string(),
                snapshot_version: 2,
                transport_preference: crate::structs::player_state::ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: crate::structs::player_state::ZoneSyncState::Disabled,
                participants: vec!["device-a".to_string()],
                excluded_devices: Vec::new(),
                capability: crate::structs::player_state::ZoneCapabilitySnapshot::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: None,
            },
        };

        let emt = Emt::ZoneSyncChanged(msg);
        assert_eq!(emt.variant_name(), "ZoneSyncChanged");
    }

    #[test]
    fn emit_variant_names_include_startup_error_and_network_status() {
        let error = crate::structs::lifecycle::BlockingStartupError {
            origin: crate::structs::lifecycle::BlockingErrorOrigin::ProcessStartup,
            stage: crate::structs::lifecycle::BlockingErrorStage::StorageOpen,
            kind: crate::structs::lifecycle::BlockingStartupErrorKind::StorageOpenFailed,
            technical_message: "storage failed".to_string(),
            recovery_actions: vec![crate::structs::lifecycle::StartupRecoveryAction::Exit],
        };

        assert_eq!(Emt::BlockingStartupError(error).variant_name(), "BlockingStartupError");
        assert_eq!(
            Emt::NetworkStatusChanged(crate::structs::lifecycle::NetworkStatus::Disabled).variant_name(),
            "NetworkStatusChanged"
        );
    }

    #[test]
    fn device_restore_changed_contract_carries_only_scope_and_revision_hint() {
        let msg = DeviceRestoreChangedMsg {
            scope: DeviceRestoreChangeScope::LocalDevice {
                stable_device_id: "speaker-a".to_string(),
            },
            share_revision: 7,
        };

        let wire = serde_json::to_value(&msg).expect("serialize invalidation hint");
        assert_eq!(wire.as_object().expect("object").len(), 2);
        assert!(wire.get("scope").is_some());
        assert_eq!(wire.get("share_revision"), Some(&serde_json::json!(7)));
        let emt = Emt::DeviceRestoreChanged(msg);
        assert_eq!(emt.variant_name(), "DeviceRestoreChanged");
    }
}
