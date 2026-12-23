//! # Handler 核心模块
//!
//! 该文件定义了 `Handler` 结构体，它是后端业务逻辑的核心处理器。
//! 同时供 `invoke_handler`（本地前端调用）和 `request_handler`（远程 P2P 请求）共用。
//!
//! ## 架构说明
//!
//! `Handler` 持有以下核心组件：
//! - `db` - 数据库访问层，用于持久化数据
//! - `endpoint_server` - 可选端点服务器，仅共享开启且网络启动成功时存在
//! - `emit_sender` - 事件发送器，用于向前端推送状态变更
//! - `music_player_controller` - 音乐播放控制器，管理播放状态
//!
//! ## 调用链路
//!
//! ### 本地前端调用
//! ```text
//! Frontend -> InvokeSender -> Ivk -> InvokeHandler -> Handler.xxx() -> Return
//! ```
//!
//! ### 远程 P2P 请求
//! ```text
//! RemoteClient -> HTTP/3 -> RequestHandler -> Handler.xxx() -> JSON Response
//! ```
//!
//! ## 数据聚合策略
//!
//! 对于需要聚合本地+远程数据的 API（如 get_musiclists_meta），采用两阶段响应：
//! 1. Invoke Return 立即返回本地数据
//! 2. Handler 异步通过 EndpointRequestApi 获取远程数据，经 Emit 推送给前端
//!
//! ## 方法分类
//!
//! Handler 的方法按功能拆分到 `handler/` 目录下的子模块中：
//!
//! | 模块 | 功能 | 主要方法 |
//! |------|------|----------|
//! | `ping` | 网络连接测试 | `ping`, `ping_all` |
//! | `playlist` | 播放列表管理 | `get_playlists_meta`, `get_playlist`, `delete_playlist`, `play_playlist` |
//! | `musiclist` | 歌单管理 | `get_musiclists_meta`, `get_musiclist`, `play_musiclist` |
//! | `library` | 音乐库管理 | `get_library`, `add_library`, `remove_library`, `play_library` |
//! | `music` | 音乐操作 | `get_music`, `play_music` |
//! | `playback` | 播放控制 | `switch_play_pause_music`, `prev_music`, `next_music`, `cycle_playback_loop_mode`, `set_playback_order_mode` |
//! | `zone` | Zone、设备与 authority/control-plane | `get_all_zones`, `get_control_authority_snapshot`, `get_zone_control_plane_snapshot`, `set_current_zone`, `set_zone_preference`, `enum_output_devices` |
//! | `remote` | 远程数据 | `get_discovered_clients`, `get_remote_library`, `get_remote_output_devices` |
//! | `filesystem` | 文件浏览 | `list_directory`, `get_storage_roots` |
//!
//! ## 添加新方法
//!
//! 1. 在 `invoke.rs` 中定义类型并在 `with_invoke_table!` 中添加一行
//! 2. 在对应子模块文件中实现 `Handler::xxx()` 方法
//! 3. 完成！sender 和 handler dispatch 代码自动生成

// 供invoke_handler和request_handler共用

// ============================================================================
// 子模块声明
// ============================================================================
// 以下模块包含 Handler 的具体方法实现，按功能分类

/// 访问请求审批相关方法
#[cfg(not(feature = "local-preview"))]
mod access;
mod audio_input;
mod auxiliary;
#[cfg(not(feature = "local-preview"))]
mod commercial_authorization;
/// 远程封面下载队列管理
pub(crate) mod cover_download;
/// 数据管理相关方法（数据库清理、封面缓存清理）
mod data;
/// 文件系统浏览相关方法
mod filesystem;
/// 本机身份信息相关方法
mod identity;
pub(crate) mod identity_sync;
/// 音乐库（Library）相关方法，包括扫描
mod library;
#[cfg(feature = "local-preview")]
mod local_only;
/// 音乐文件相关方法
mod music;
#[cfg(not(feature = "local-preview"))]
pub(crate) use music::is_lyrics_content_status;
/// 歌单（Musiclist）相关方法
mod musiclist;
/// 歌单 M3U8 导出相关方法
mod musiclist_export;
/// 歌单导入草稿生命周期相关方法
mod musiclist_import;
/// 网络直连管理（域名/IP 直连、地址管理）
#[cfg_attr(feature = "local-preview", path = "handler/network_local.rs")]
mod network;
/// 网络连接测试相关方法
#[cfg(not(feature = "local-preview"))]
mod ping;
/// 播放控制相关方法（播放/暂停/上一曲/下一曲/切换模式）
mod playback;
/// 播放列表（Playlist）相关方法
mod playlist;
/// 分页查询（库曲目、专辑、艺术家、搜索）
mod query;
#[cfg(all(test, not(feature = "local-preview")))]
mod query_contention_tests;
/// 授权关系归一化与后台收敛
#[cfg(not(feature = "local-preview"))]
pub(crate) mod relationship_convergence;
/// 远程音源 relay 授权与生命周期
#[cfg(not(feature = "local-preview"))]
pub(crate) mod relay;
#[cfg(feature = "local-preview")]
pub(crate) use local_only::relay;
/// 远程客户端发现和远程数据获取
#[cfg(not(feature = "local-preview"))]
mod remote;
/// Explicit remote summary association and catalog admission.
pub(crate) mod remote_music;
/// 授权关系变化后的运行态清理 outbox
#[cfg(not(feature = "local-preview"))]
pub(crate) mod runtime_cleanup;
/// 后台刮削调度器（Phase 2 元数据刮削）
pub(crate) mod scrape;
mod selection;
/// 应用设置读写
mod settings;
/// 共享相关方法（信任等级、共享开关、远程浏览、克隆、收藏）
mod sharing;
/// 播放区域和音频设备相关方法
mod zone;

pub(crate) use playback::{PreciseGrantEntryPoint, PreciseGrantIssuer};
pub(crate) use sharing::remote_library_read::RemoteLibraryReadRuntime;

use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::{
    commercial_authorization::manager::CommercialAuthorizationManager, db::AppDb,
    device_access::DeviceAccessCoordinator, emit_sender::EmitSenderArc, endpoint_server::EndpointServer,
    favorite_sync::runtime::FavoriteSyncRuntime, lifecycle::network::NetworkRuntimeCell,
    music_player::MusicPlayerController, pending_requests::PendingRequestStore,
    queue_working_order::QueueWorkingOrderRuntime,
};
use lianyin_share::structs::{
    emit::{EmitSenderTrait, LyricsAuthEpochChangedMsg},
    identity::OutboundTrust,
    permission::Permissions,
};

/// Handler 的 Arc 包装类型，用于在多个异步任务间共享
pub type HandlerArc = Arc<Handler>;

/// endpoint_id -> lyrics authorization epoch.
pub(crate) type LyricsAuthEpochRuntime = Arc<tokio::sync::Mutex<HashMap<String, u64>>>;

pub(crate) fn new_lyrics_auth_epoch_runtime() -> LyricsAuthEpochRuntime {
    Arc::new(tokio::sync::Mutex::new(HashMap::new()))
}

#[cfg(test)]
pub(crate) fn lyrics_detail_auth_visibility_changed(
    old_permissions: Option<Permissions>,
    new_permissions: Option<Permissions>,
) -> bool {
    let old_can_read_detail = old_permissions.is_some_and(lyrics_detail_permission_allowed);
    let new_can_read_detail = new_permissions.is_some_and(lyrics_detail_permission_allowed);
    old_can_read_detail != new_can_read_detail
}

#[cfg(test)]
pub(crate) fn lyrics_detail_auth_visibility_changed_with_default(
    old_permissions: Option<Permissions>,
    old_default_permissions: Permissions,
    new_permissions: Option<Permissions>,
    new_default_permissions: Permissions,
) -> bool {
    let old_can_read_detail = lyrics_detail_permission_allowed(old_permissions.unwrap_or(old_default_permissions));
    let new_can_read_detail = lyrics_detail_permission_allowed(new_permissions.unwrap_or(new_default_permissions));
    old_can_read_detail != new_can_read_detail
}

fn lyrics_detail_permission_allowed(permissions: Permissions) -> bool {
    permissions
        .normalize()
        .contains(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL)
}

pub(crate) fn lyrics_detail_remote_read_allowed(
    outbound_trust: OutboundTrust,
    remote_permissions: Option<Permissions>,
    unknown_default_permissions: Permissions,
) -> bool {
    if outbound_trust == OutboundTrust::Blocked {
        return false;
    }

    lyrics_detail_permission_allowed(remote_permissions.unwrap_or(unknown_default_permissions))
}

pub(crate) fn lyrics_detail_remote_read_visibility_changed(
    old_outbound_trust: OutboundTrust,
    old_remote_permissions: Option<Permissions>,
    old_default_permissions: Permissions,
    new_outbound_trust: OutboundTrust,
    new_remote_permissions: Option<Permissions>,
    new_default_permissions: Permissions,
) -> bool {
    lyrics_detail_remote_read_allowed(old_outbound_trust, old_remote_permissions, old_default_permissions)
        != lyrics_detail_remote_read_allowed(new_outbound_trust, new_remote_permissions, new_default_permissions)
}

/// 后端核心业务处理器
///
/// Handler 是整个后端的业务逻辑中心，负责处理来自前端的所有请求。
/// 它通过组合模式持有各个功能组件，并将具体的业务逻辑委托给子模块实现。
///
/// # 字段说明
///
/// - `db`: 数据库访问层，提供音乐、播放列表、音乐库等数据的 CRUD 操作
/// - `network`: 网络能力 facade — 共享关闭/降级时 endpoint 为 None，
///   本地方法不触碰此字段；远端方法通过 facade 获取 endpoint。
/// - `emit_sender`: 事件发送器，用于向前端推送实时状态更新
/// - `music_player_controller`: 音乐播放控制器，封装底层播放器操作
/// - `device_access_coordinator`: 远端设备 session/claim 生命周期协调器
///
/// # 线程安全
///
/// Handler 实现了 Clone，可以安全地在多个异步任务间共享。
/// 内部组件已通过 Arc 或其他同步原语保证线程安全。
#[derive(Clone)]
pub struct Handler {
    /// 数据库访问层
    pub db: AppDb,
    /// 端点服务器（网络通信），仅 request-context 和远端能力 accessor 可使用。
    endpoint_server: Option<Arc<EndpointServer>>,
    /// 网络能力 facade
    pub network: NetworkRuntimeCell,
    /// 本地持久身份 ID，不依赖网络 endpoint。
    local_endpoint_id: String,
    /// 本次 activated owner epoch，不依赖网络 endpoint。
    owner_epoch: u64,
    /// 事件发送器（前端通知）
    pub emit_sender: EmitSenderArc,
    /// 音乐播放控制器
    pub music_player_controller: MusicPlayerController,
    pub(crate) local_audio_receivers: Arc<tokio::sync::Mutex<crate::local_audio_http::Receivers>>,
    local_capture_route: Arc<tokio::sync::Mutex<audio_input::CaptureRoute>>,
    #[cfg(not(feature = "local-preview"))]
    pub(crate) source_presentations: crate::music_player::audio_input::shared::SourcePresentations,
    /// Queue working-order 运行期请求与 workspace 状态
    pub queue_working_order_runtime: QueueWorkingOrderRuntime,
    /// 远端设备访问协调器
    pub device_access_coordinator: Arc<DeviceAccessCoordinator>,
    /// 唯一商业授权运行期投影 owner。
    pub commercial_authorization: Arc<CommercialAuthorizationManager>,
    /// 三端远程播放 relay 授权存储
    pub relay_store: relay::RemoteStreamRelayStore,
    /// 待处理访问请求队列
    pub pending_requests: PendingRequestStore,
    /// 后台刮削调度器
    pub scrape_scheduler: Arc<scrape::ScrapeScheduler>,
    /// 远程封面下载管理器
    pub cover_download: Arc<cover_download::CoverDownloadManager>,
    /// 远端库分页聚合读取运行期
    pub remote_library_read_runtime: RemoteLibraryReadRuntime,
    #[cfg(not(feature = "local-preview"))]
    pub(crate) runtime_cleanup_wake_queue: runtime_cleanup::RuntimeCleanupWakeQueue,
    /// 收藏歌单同步运行期门闩
    pub(crate) favorite_sync_runtime: FavoriteSyncRuntime,
    /// 远端歌词授权 epoch 运行期状态（endpoint_id -> epoch）
    pub(crate) lyrics_auth_epochs: LyricsAuthEpochRuntime,
    pub(crate) shutdown_requested: CancellationToken,
}

impl Handler {
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(crate) fn new(
        db: AppDb,
        endpoint_server: Option<Arc<EndpointServer>>,
        network: NetworkRuntimeCell,
        local_endpoint_id: String,
        owner_epoch: u64,
        emit_sender: EmitSenderArc,
        music_player_controller: MusicPlayerController,
        queue_working_order_runtime: QueueWorkingOrderRuntime,
        device_access_coordinator: Arc<DeviceAccessCoordinator>,
        relay_store: relay::RemoteStreamRelayStore,
        pending_requests: PendingRequestStore,
        scrape_scheduler: Arc<scrape::ScrapeScheduler>,
        cover_download: Arc<cover_download::CoverDownloadManager>,
        remote_library_read_runtime: RemoteLibraryReadRuntime,
        lyrics_auth_epochs: LyricsAuthEpochRuntime,
    ) -> Self {
        #[cfg(feature = "local-preview")]
        let commercial_authorization = Arc::new(CommercialAuthorizationManager);
        #[cfg(not(feature = "local-preview"))]
        let commercial_authorization = Arc::new(
            CommercialAuthorizationManager::for_runtime(
                db.clone(),
                db.get_auth_identity()
                    .expect("Handler requires the initialized local identity")
                    .secret_key(),
            )
            .expect("Handler requires readable commercial authorization state"),
        );
        Self::new_with_commercial_authorization(
            db,
            endpoint_server,
            network,
            local_endpoint_id,
            owner_epoch,
            emit_sender,
            music_player_controller,
            queue_working_order_runtime,
            device_access_coordinator,
            relay_store,
            pending_requests,
            scrape_scheduler,
            cover_download,
            remote_library_read_runtime,
            lyrics_auth_epochs,
            commercial_authorization,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_commercial_authorization(
        db: AppDb,
        endpoint_server: Option<Arc<EndpointServer>>,
        network: NetworkRuntimeCell,
        local_endpoint_id: String,
        owner_epoch: u64,
        emit_sender: EmitSenderArc,
        music_player_controller: MusicPlayerController,
        queue_working_order_runtime: QueueWorkingOrderRuntime,
        device_access_coordinator: Arc<DeviceAccessCoordinator>,
        relay_store: relay::RemoteStreamRelayStore,
        pending_requests: PendingRequestStore,
        scrape_scheduler: Arc<scrape::ScrapeScheduler>,
        cover_download: Arc<cover_download::CoverDownloadManager>,
        remote_library_read_runtime: RemoteLibraryReadRuntime,
        lyrics_auth_epochs: LyricsAuthEpochRuntime,
        commercial_authorization: Arc<CommercialAuthorizationManager>,
    ) -> Self {
        Self {
            db,
            endpoint_server,
            network,
            local_endpoint_id,
            owner_epoch,
            emit_sender,
            music_player_controller,
            queue_working_order_runtime,
            device_access_coordinator,
            commercial_authorization,
            relay_store,
            pending_requests,
            scrape_scheduler,
            cover_download,
            remote_library_read_runtime,
            local_audio_receivers: Default::default(),
            local_capture_route: Default::default(),
            #[cfg(not(feature = "local-preview"))]
            source_presentations: Default::default(),
            #[cfg(not(feature = "local-preview"))]
            runtime_cleanup_wake_queue: runtime_cleanup::RuntimeCleanupWakeQueue::default(),
            favorite_sync_runtime: FavoriteSyncRuntime::default(),
            lyrics_auth_epochs,
            shutdown_requested: CancellationToken::new(),
        }
    }

    /// Get the endpoint server for remote operations.
    ///
    /// Returns `None` when sharing is disabled or network services are not running.
    pub fn endpoint(&self) -> Option<Arc<EndpointServer>> {
        self.endpoint_server.clone()
    }

    /// Get the endpoint server or return a "network services disabled" error.
    pub fn endpoint_or_err(&self) -> anyhow::Result<Arc<EndpointServer>> {
        self.endpoint().ok_or_else(Self::sharing_disabled)
    }

    fn sharing_disabled() -> anyhow::Error {
        anyhow::anyhow!("Network services disabled — sharing is off")
    }

    /// Get the endpoint server for inbound request handling.
    ///
    /// Request routers are only installed when an endpoint exists, so a panic
    /// here indicates an internal lifecycle wiring bug.
    pub fn endpoint_server_in_request_context(&self) -> Arc<EndpointServer> {
        self.endpoint_server
            .clone()
            .expect("request handler called without active endpoint server")
    }

    /// Local persistent endpoint id, available even when network is disabled.
    pub fn local_endpoint_id(&self) -> &str {
        &self.local_endpoint_id
    }

    /// Activated owner epoch, available even when network is disabled.
    pub fn owner_epoch(&self) -> u64 {
        self.owner_epoch
    }

    pub(crate) fn current_peer_trust_epoch(&self, endpoint_id: &str) -> Option<u64> {
        self.db
            .get_peers()
            .ok()?
            .into_iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| peer.trust_epoch)
    }

    pub(crate) fn current_peer_grant_epoch(&self, endpoint_id: &str) -> Option<u64> {
        self.db
            .get_peers()
            .ok()?
            .into_iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| peer.grant_epoch)
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn wake_runtime_cleanup_endpoint(&self, endpoint_id: &str) {
        self.runtime_cleanup_wake_queue.wake_endpoint(endpoint_id);
    }

    pub(crate) fn current_peer_relationship_epoch(&self, endpoint_id: &str) -> Option<u64> {
        self.db
            .get_peers()
            .ok()?
            .into_iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .map(|peer| peer.relationship_epoch)
    }

    pub(crate) async fn bump_lyrics_auth_epoch(&self, endpoint_id: &str) {
        let epoch = {
            let mut epochs = self.lyrics_auth_epochs.lock().await;
            let epoch = epochs.entry(endpoint_id.to_string()).or_insert(0);
            *epoch = epoch.saturating_add(1);
            *epoch
        };

        self.emit_sender
            .lyrics_auth_epoch_changed(LyricsAuthEpochChangedMsg {
                endpoint_id: endpoint_id.to_string(),
                epoch,
            })
            .await;
    }

    pub(crate) async fn ensure_lyrics_auth_epoch_visible(&self, endpoint_id: &str) -> u64 {
        let (epoch, inserted) = {
            let mut epochs = self.lyrics_auth_epochs.lock().await;
            match epochs.get(endpoint_id).copied() {
                Some(epoch) => (epoch, false),
                None => {
                    epochs.insert(endpoint_id.to_string(), 1);
                    (1, true)
                }
            }
        };

        if inserted {
            self.emit_sender
                .lyrics_auth_epoch_changed(LyricsAuthEpochChangedMsg {
                    endpoint_id: endpoint_id.to_string(),
                    epoch,
                })
                .await;
        }

        epoch
    }

    pub(crate) async fn current_lyrics_auth_epoch(&self, endpoint_id: &str) -> u64 {
        self.lyrics_auth_epochs
            .lock()
            .await
            .get(endpoint_id)
            .copied()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::permission::Permissions;

    use lianyin_share::structs::identity::OutboundTrust;

    use super::{
        lyrics_detail_auth_visibility_changed, lyrics_detail_auth_visibility_changed_with_default,
        lyrics_detail_remote_read_visibility_changed,
    };

    #[test]
    fn lyrics_auth_epoch_visibility_changes_when_detail_is_granted_or_removed() {
        assert!(lyrics_detail_auth_visibility_changed(
            None,
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL)
        ));
        assert!(lyrics_detail_auth_visibility_changed(
            Some(Permissions::LIB_READ_DETAIL | Permissions::LIB_READ_META),
            Some(Permissions::LIB_READ_META)
        ));
        assert!(lyrics_detail_auth_visibility_changed(
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL),
            None
        ));
    }

    #[test]
    fn lyrics_auth_epoch_visibility_ignores_non_detail_changes() {
        assert!(!lyrics_detail_auth_visibility_changed(None, None));
        assert!(!lyrics_detail_auth_visibility_changed(
            Some(Permissions::LIB_READ_META),
            Some(Permissions::LIB_STREAM_AUDIO)
        ));
        assert!(!lyrics_detail_auth_visibility_changed(
            Some(Permissions::LIB_READ_DETAIL),
            Some(Permissions::LIB_READ_DETAIL | Permissions::LIB_STREAM_AUDIO)
        ));
        assert!(lyrics_detail_auth_visibility_changed(
            Some(Permissions::LIB_READ_DETAIL),
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL)
        ));
    }

    #[test]
    fn lyrics_auth_epoch_visibility_uses_default_for_unknown_remote_permissions() {
        assert!(lyrics_detail_auth_visibility_changed_with_default(
            None,
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
            Some(Permissions::empty()),
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
        ));
        assert!(!lyrics_detail_auth_visibility_changed_with_default(
            None,
            Permissions::LIB_READ_DETAIL,
            Some(Permissions::LIB_READ_DETAIL),
            Permissions::empty(),
        ));
    }

    #[test]
    fn lyrics_auth_epoch_visibility_respects_blocked_outbound_trust() {
        assert!(!lyrics_detail_remote_read_visibility_changed(
            OutboundTrust::Blocked,
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL),
            Permissions::empty(),
            OutboundTrust::Blocked,
            Some(Permissions::empty()),
            Permissions::empty(),
        ));
        assert!(lyrics_detail_remote_read_visibility_changed(
            OutboundTrust::Bound,
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL),
            Permissions::empty(),
            OutboundTrust::Blocked,
            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL),
            Permissions::empty(),
        ));
    }
}
