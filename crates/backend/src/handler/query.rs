//! # Query 模块
//!
//! 分页查询 Handler 方法。
//!
//! ## 方法列表
//!
//! - [`Handler::get_library_musics`] - 库内曲目 keyset 分页
//! - [`Handler::get_albums`] - 专辑列表 OFFSET 分页
//! - [`Handler::get_artists`] - 艺术家列表 OFFSET 分页
//! - [`Handler::get_album_tracks`] - 专辑曲目与关联艺术家分页
//! - [`Handler::get_list_tracks`] - 歌单曲目 OFFSET 分页
//! - [`Handler::search_musics`] - FTS5 全文搜索

mod remote;
use anyhow::Result;
use lianyin_share::structs::invoke::{
    GetAlbumTracksInvoke, GetAlbumTracksReturn, GetAlbumsInvoke, GetAlbumsReturn, GetArtistTracksInvoke,
    GetArtistTracksReturn, GetArtistsInvoke, GetArtistsReturn, GetLibraryMusicsInvoke, GetLibraryMusicsReturn,
    GetListTracksInvoke, GetListTracksReturn, SearchAlbumsInvoke, SearchAlbumsReturn, SearchArtistsInvoke,
    SearchArtistsReturn, SearchMusicsInvoke, SearchMusicsReturn, SearchRemoteAlbumsInvoke, SearchRemoteAlbumsReturn,
    SearchRemoteArtistsInvoke, SearchRemoteArtistsReturn, SearchRemoteMusicsInvoke, SearchRemoteMusicsReturn,
};
use lianyin_share::structs::{
    music_list::{SortField, SortOrder},
    permission::Permissions,
    query::{PaginatedAlbums, PaginatedArtists, PaginatedMusics, SearchMatchMode},
    request::SearchMusicsRequest,
};
use remote::TrackWindow;

use super::Handler;

impl Handler {
    fn ensure_music_search_sort_supported(sort_by: Option<SortField>) -> Result<()> {
        if sort_by == Some(SortField::FileModified) {
            anyhow::bail!("music search sort is not supported: FileModified")
        }
        Ok(())
    }

    /// 库内曲目 keyset 分页查询
    #[tracing::instrument(skip_all, fields(library_id = %params.query.library_id))]
    pub async fn get_library_musics(&self, params: GetLibraryMusicsInvoke) -> Result<GetLibraryMusicsReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.catalog_page(&params.query, &params.filter)).await?
    }

    /// 专辑列表 OFFSET 分页查询
    #[tracing::instrument(skip_all, fields(library_id = %params.library_id))]
    pub async fn get_albums(&self, params: GetAlbumsInvoke) -> Result<GetAlbumsReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            db.query_albums(
                &params.library_id,
                params.offset,
                params.limit,
                crate::db::CatalogRange::new(params.personal, params.has_file),
                &params.sort_by,
                &params.sort_order,
            )
        })
        .await?
    }

    /// 艺术家列表 OFFSET 分页查询
    #[tracing::instrument(skip_all, fields(library_id = %params.library_id))]
    pub async fn get_artists(&self, params: GetArtistsInvoke) -> Result<GetArtistsReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            db.query_artists(
                &params.library_id,
                params.offset,
                params.limit,
                crate::db::CatalogRange::new(params.personal, params.has_file),
                &params.sort_by,
                &params.sort_order,
            )
        })
        .await?
    }

    /// 专辑曲目与关联对象独立分页
    #[tracing::instrument(skip_all, fields(album = %params.album, album_artist = %params.album_artist))]
    pub async fn get_album_tracks(&self, mut params: GetAlbumTracksInvoke) -> Result<GetAlbumTracksReturn> {
        if let Some(endpoint) = params.scope.endpoint_id.clone() {
            self.check_permission(&endpoint, Permissions::LIB_READ_META)?;
            let api = self.endpoint_or_err()?.request_api();
            let mut page = TrackWindow::detail(params.offset, params.limit, params.continuation.take());
            let mut detail = loop {
                params.offset = page.cursor.raw_offset;
                params.limit = page.remaining();
                let mut detail = api.catalog_album(&endpoint, params.clone()).await?;
                if page
                    .accept(
                        self,
                        &endpoint,
                        std::mem::take(&mut detail.tracks),
                        detail.total,
                        detail.has_more,
                        Some(&detail.revision),
                    )
                    .await?
                {
                    break detail;
                }
            };
            detail.tracks = page.items;
            detail.total = page.cursor.displayed;
            detail.has_more = page.more;
            detail.album.scope.endpoint_id = Some(endpoint.clone());
            detail.album.track_count = detail.total as u32;
            detail.album.total_duration_ms = page.cursor.duration_ms;
            detail.continuation = Some(page.cursor);
            for related in &mut detail.artists {
                related.scope.endpoint_id = Some(endpoint.clone());
            }
            return Ok(detail);
        }
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.catalog_album_detail(&params)).await?
    }

    /// 艺术家曲目与关联对象独立分页
    #[tracing::instrument(skip_all, fields(artist = %params.artist))]
    pub async fn get_artist_tracks(&self, mut params: GetArtistTracksInvoke) -> Result<GetArtistTracksReturn> {
        if let Some(endpoint) = params.scope.endpoint_id.clone() {
            self.check_permission(&endpoint, Permissions::LIB_READ_META)?;
            let api = self.endpoint_or_err()?.request_api();
            let mut page = TrackWindow::detail(params.offset, params.limit, params.continuation.take());
            let mut detail = loop {
                params.offset = page.cursor.raw_offset;
                params.limit = page.remaining();
                let mut detail = api.catalog_artist(&endpoint, params.clone()).await?;
                if page
                    .accept(
                        self,
                        &endpoint,
                        std::mem::take(&mut detail.tracks),
                        detail.total,
                        detail.has_more,
                        Some(&detail.revision),
                    )
                    .await?
                {
                    break detail;
                }
            };
            detail.tracks = page.items;
            detail.total = page.cursor.displayed;
            detail.has_more = page.more;
            detail.total_duration_ms = page.cursor.duration_ms;
            detail.continuation = Some(page.cursor);
            for related in &mut detail.albums {
                related.scope.endpoint_id = Some(endpoint.clone());
            }
            return Ok(detail);
        }
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.catalog_artist_detail(&params)).await?
    }

    /// 歌单曲目 OFFSET 分页查询
    #[tracing::instrument(skip_all, fields(list_id = %params.list_id))]
    pub async fn get_list_tracks(&self, params: GetListTracksInvoke) -> Result<GetListTracksReturn> {
        if params.sort_by == Some(SortField::FileModified) {
            anyhow::bail!("list tracks sort is not supported: FileModified")
        }
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            db.query_list_tracks(
                &params.list_id,
                params.offset,
                params.limit,
                params.sort_by.as_ref(),
                params.sort_order.as_ref(),
            )
        })
        .await?
    }

    /// FTS5 全文搜索
    #[tracing::instrument(skip_all)]
    pub async fn search_musics(&self, params: SearchMusicsInvoke) -> Result<SearchMusicsReturn> {
        let SearchMusicsInvoke {
            query: params,
            library_id,
        } = params;
        let keyword = params.keyword.trim().to_string();
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        Self::ensure_music_search_sort_supported(params.sort_by)?;
        if keyword.is_empty() {
            return Ok(PaginatedMusics {
                items: vec![],
                total: 0,
                display_total: None,
                next_cursor: None,
                has_more: false,
            });
        }
        let keyword: String = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        let limit = params.limit.min(crate::search::MAX_SEARCH_LIMIT);
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || match params.match_mode {
            SearchMatchMode::Fuzzy => {
                if params.sort_by.is_some() || params.sort_order.is_some() {
                    tracing::debug!("fuzzy music search ignores sort params");
                }
                db.search_musics_scoped(&keyword, params.offset, limit, library_id.as_deref())
            }
            SearchMatchMode::Exact => {
                let sort_by = params.sort_by.unwrap_or(SortField::Title);
                let sort_order = params.sort_order.unwrap_or(SortOrder::Asc);
                db.search_musics_exact_scoped(
                    &keyword,
                    params.offset,
                    limit,
                    &sort_by,
                    &sort_order,
                    library_id.as_deref(),
                )
            }
        })
        .await?
    }

    /// 远程搜索（通过 P2P 转发到目标设备）
    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id))]
    pub async fn search_remote_musics(&self, params: SearchRemoteMusicsInvoke) -> Result<SearchRemoteMusicsReturn> {
        let keyword = params.keyword.trim().to_string();
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        if params.sort_by == Some(SortField::FileModified) {
            self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
            Self::ensure_music_search_sort_supported(params.sort_by)?;
        }
        if keyword.is_empty() {
            return Ok(PaginatedMusics {
                items: vec![],
                total: 0,
                display_total: None,
                next_cursor: None,
                has_more: false,
            });
        }
        let keyword: String = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        let limit = params.limit.min(crate::search::MAX_SEARCH_LIMIT);
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        Self::ensure_music_search_sort_supported(params.sort_by)?;
        if limit == 0 {
            return Ok(PaginatedMusics::default());
        }
        let api = self.endpoint_or_err()?.request_api();
        let mut page = TrackWindow::new(params.offset, limit, None);
        loop {
            let result = api
                .search_musics(
                    &params.endpoint_id,
                    SearchMusicsRequest {
                        keyword: keyword.clone(),
                        offset: page.cursor.raw_offset,
                        limit: page.remaining(),
                        match_mode: params.match_mode,
                        sort_by: params.sort_by,
                        sort_order: params.sort_order,
                    },
                )
                .await?;
            if page
                .accept(
                    self,
                    &params.endpoint_id,
                    result.items,
                    result.total,
                    result.has_more,
                    None,
                )
                .await?
            {
                break;
            }
        }
        Ok(PaginatedMusics {
            items: page.items,
            total: page.cursor.displayed,
            has_more: page.more,
            ..Default::default()
        })
    }

    #[tracing::instrument(skip_all)]
    pub async fn search_albums(&self, params: SearchAlbumsInvoke) -> Result<SearchAlbumsReturn> {
        params.ensure_exact()?;
        let keyword = params.keyword.trim().to_string();
        if keyword.is_empty() {
            return Ok(PaginatedAlbums::default());
        }
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        let keyword: String = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        let limit = params.limit.min(crate::search::MAX_SEARCH_LIMIT);
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            db.search_albums(&keyword, params.offset, limit, &params.sort_by, &params.sort_order)
        })
        .await?
    }

    #[tracing::instrument(skip_all)]
    pub async fn search_artists(&self, params: SearchArtistsInvoke) -> Result<SearchArtistsReturn> {
        params.ensure_exact()?;
        let keyword = params.keyword.trim().to_string();
        if keyword.is_empty() {
            return Ok(PaginatedArtists::default());
        }
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        let keyword: String = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        let limit = params.limit.min(crate::search::MAX_SEARCH_LIMIT);
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            db.search_artists(&keyword, params.offset, limit, &params.sort_by, &params.sort_order)
        })
        .await?
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id))]
    pub async fn search_remote_albums(&self, params: SearchRemoteAlbumsInvoke) -> Result<SearchRemoteAlbumsReturn> {
        let mut query = params.query();
        query.ensure_exact()?;
        let keyword = query.keyword.trim().to_string();
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        if keyword.is_empty() {
            return Ok(PaginatedAlbums::default());
        }
        query.keyword = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        query.limit = query.limit.min(crate::search::MAX_SEARCH_LIMIT);
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        let mut result = self
            .endpoint_or_err()?
            .request_api()
            .search_albums(&params.endpoint_id, query)
            .await?;
        for item in &mut result.items {
            item.scope.endpoint_id = Some(params.endpoint_id.clone());
            item.scope.has_file = false;
        }
        Ok(result)
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id))]
    pub async fn search_remote_artists(&self, params: SearchRemoteArtistsInvoke) -> Result<SearchRemoteArtistsReturn> {
        let mut query = params.query();
        query.ensure_exact()?;
        let keyword = query.keyword.trim().to_string();
        if keyword.contains('\0') {
            anyhow::bail!("Invalid search keyword");
        }
        if keyword.is_empty() {
            return Ok(PaginatedArtists::default());
        }
        query.keyword = keyword.chars().take(crate::search::MAX_KEYWORD_CHARS).collect();
        query.limit = query.limit.min(crate::search::MAX_SEARCH_LIMIT);
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        let mut result = self
            .endpoint_or_err()?
            .request_api()
            .search_artists(&params.endpoint_id, query)
            .await?;
        for item in &mut result.items {
            item.scope.endpoint_id = Some(params.endpoint_id.clone());
            item.scope.has_file = false;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lianyin_share::structs::{
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        invoke::{SearchRemoteAlbumsInvoke, SearchRemoteArtistsInvoke, SearchRemoteMusicsInvoke},
        permission::Permissions,
        query::{AlbumSortField, ArtistSortField, SearchMatchMode},
    };
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::{
        db::AppDb,
        device_access::DeviceAccessCoordinator,
        emit_sender::{EmitSender, EmitSenderArc},
        handler::{
            NetworkRuntimeCell, QueueWorkingOrderRuntime, RemoteLibraryReadRuntime,
            cover_download::CoverDownloadManager, new_lyrics_auth_epoch_runtime, relay::RemoteStreamRelayStore,
        },
        music_player::MusicPlayerController,
        pending_requests::PendingRequestStore,
    };

    struct QueryHandlerTestContext {
        handler: Arc<Handler>,
        emt_rx: tokio::sync::mpsc::UnboundedReceiver<lianyin_share::structs::emit::Emt>,
        _temp_dir: tempfile::TempDir,
        _emit_sender: EmitSenderArc,
    }

    impl QueryHandlerTestContext {
        async fn new(name: &str) -> Self {
            Self::new_with_endpoint(name, None).await
        }

        async fn new_with_endpoint(name: &str, server: Option<Arc<crate::endpoint_server::EndpointServer>>) -> Self {
            let temp_dir = tempfile::Builder::new()
                .prefix(&format!("lianyin-query-handler-test-{name}-"))
                .tempdir()
                .expect("tempdir");
            let db = AppDb::new_for_test(temp_dir.path()).expect("test db");
            let (emt_tx, emt_rx) = unbounded_channel();
            let emit_sender = Arc::new(EmitSender { emt_tx });
            let music_player_controller = MusicPlayerController::new().await.expect("music player");
            music_player_controller
                .set_emit_sender(emit_sender.clone())
                .await
                .expect("set emit sender");
            let network = server
                .as_ref()
                .map(|server| NetworkRuntimeCell::active(server.clone(), 0))
                .unwrap_or_else(NetworkRuntimeCell::disabled);
            let local_id = server
                .as_ref()
                .map(|server| server.id().to_string())
                .unwrap_or_else(|| "query-handler-test".into());
            let owner_epoch = server.as_ref().map(|server| server.owner_epoch()).unwrap_or_default();
            let handler = Arc::new(Handler::new(
                db.clone(),
                server.clone(),
                network,
                local_id,
                owner_epoch,
                emit_sender.clone(),
                music_player_controller,
                QueueWorkingOrderRuntime::new(),
                Arc::new(DeviceAccessCoordinator::new()),
                RemoteStreamRelayStore::new(),
                PendingRequestStore::new(),
                crate::handler::scrape::ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
                Arc::new(CoverDownloadManager::new(emit_sender.clone())),
                RemoteLibraryReadRuntime::default(),
                new_lyrics_auth_epoch_runtime(),
            ));
            if let Some(server) = server {
                server.set_handler(Arc::downgrade(&handler));
            }
            Self {
                handler,
                emt_rx,
                _temp_dir: temp_dir,
                _emit_sender: emit_sender,
            }
        }

        fn save_peer(&self, peer: PeerProfile) {
            self.handler
                .db
                .update_peers(|peers| {
                    peers.push(peer.clone());
                    Ok(())
                })
                .expect("save peer");
        }

        async fn cleanup(self) {
            let _ = self.handler.music_player_controller.shutdown().await;
        }
    }

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/query.rs");

    fn denied_peer(endpoint_id: &str) -> PeerProfile {
        PeerProfile {
            public_key: endpoint_id.parse().expect("valid endpoint id"),
            display_name: "Denied".to_string(),
            alias: String::new(),
            device_type: DeviceType::Desktop,
            outbound_trust: OutboundTrust::Unknown,
            permissions: Permissions::empty(),
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust: InboundTrust::Authorized,
            remote_permissions: Some(Permissions::empty()),
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: Some(1),
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        }
    }

    fn readable_peer(endpoint_id: &str) -> PeerProfile {
        let mut peer = denied_peer(endpoint_id);
        peer.outbound_trust = OutboundTrust::Authorized;
        peer.permissions = Permissions::LIB_READ_META;
        peer.remote_permissions = Some(Permissions::LIB_READ_META);
        peer
    }

    #[tokio::test]
    async fn library_file_modified_sort_local_search_rejects_private_file_mtime() {
        let ctx = QueryHandlerTestContext::new("file-modified-local-search").await;

        let error = ctx
            .handler
            .search_musics(SearchMusicsInvoke {
                library_id: None,
                query: lianyin_share::structs::query::SearchMusicsQuery {
                    keyword: "beatles".to_string(),
                    offset: 0,
                    limit: 20,
                    match_mode: SearchMatchMode::Exact,
                    sort_by: Some(SortField::FileModified),
                    sort_order: Some(SortOrder::Desc),
                },
            })
            .await
            .expect_err("private file mtime must not enter home search");

        assert!(error.to_string().contains("music search sort is not supported"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn library_file_modified_sort_list_tracks_rejects_before_database_read() {
        let ctx = QueryHandlerTestContext::new("file-modified-list-tracks").await;

        let error = ctx
            .handler
            .get_list_tracks(GetListTracksInvoke {
                list_id: "missing-list".to_string(),
                offset: 0,
                limit: 20,
                sort_by: Some(SortField::FileModified),
                sort_order: Some(SortOrder::Desc),
            })
            .await
            .expect_err("private file mtime must be rejected before the list query");

        assert!(error.to_string().contains("list tracks sort is not supported"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn library_file_modified_sort_empty_local_search_still_rejects_private_file_mtime() {
        let ctx = QueryHandlerTestContext::new("file-modified-empty-local-search").await;

        let error = ctx
            .handler
            .search_musics(SearchMusicsInvoke {
                library_id: None,
                query: lianyin_share::structs::query::SearchMusicsQuery {
                    keyword: "".to_string(),
                    offset: 0,
                    limit: 20,
                    match_mode: SearchMatchMode::Exact,
                    sort_by: Some(SortField::FileModified),
                    sort_order: Some(SortOrder::Desc),
                },
            })
            .await
            .expect_err("empty search must not bypass private file mtime rejection");

        assert!(error.to_string().contains("music search sort is not supported"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn library_file_modified_sort_empty_remote_search_keeps_permission_before_sort_rejection() {
        let ctx = QueryHandlerTestContext::new("file-modified-empty-remote-search-permission").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(denied_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_musics(SearchRemoteMusicsInvoke {
                endpoint_id,
                keyword: "".to_string(),
                offset: 0,
                limit: 20,
                match_mode: SearchMatchMode::Exact,
                sort_by: Some(SortField::FileModified),
                sort_order: Some(SortOrder::Desc),
            })
            .await
            .expect_err("permission denial must remain before empty-search sort rejection");

        assert!(error.to_string().contains("permission denied"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn library_file_modified_sort_empty_remote_search_rejects_before_network_request() {
        let ctx = QueryHandlerTestContext::new("file-modified-empty-remote-search").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(readable_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_musics(SearchRemoteMusicsInvoke {
                endpoint_id,
                keyword: "".to_string(),
                offset: 0,
                limit: 20,
                match_mode: SearchMatchMode::Exact,
                sort_by: Some(SortField::FileModified),
                sort_order: Some(SortOrder::Desc),
            })
            .await
            .expect_err("empty search must not bypass private file mtime rejection");

        assert!(error.to_string().contains("music search sort is not supported"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn library_file_modified_sort_remote_search_rejects_before_network_request() {
        let ctx = QueryHandlerTestContext::new("file-modified-remote-search").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(readable_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_musics(SearchRemoteMusicsInvoke {
                endpoint_id,
                keyword: "beatles".to_string(),
                offset: 0,
                limit: 20,
                match_mode: SearchMatchMode::Exact,
                sort_by: Some(SortField::FileModified),
                sort_order: Some(SortOrder::Desc),
            })
            .await
            .expect_err("private file mtime must be rejected before the endpoint request");

        assert!(error.to_string().contains("music search sort is not supported"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn search_remote_musics_checks_permission_before_network_request() {
        let ctx = QueryHandlerTestContext::new("music-permission-precheck").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(denied_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_musics(SearchRemoteMusicsInvoke {
                endpoint_id,
                keyword: "beatles".to_string(),
                offset: 0,
                limit: 20,
                match_mode: SearchMatchMode::Fuzzy,
                sort_by: None,
                sort_order: None,
            })
            .await
            .expect_err("permission denial should happen before network lookup");

        assert!(error.to_string().contains("permission denied"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn search_remote_albums_checks_permission_before_network_request() {
        let ctx = QueryHandlerTestContext::new("album-permission-precheck").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(denied_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_albums(SearchRemoteAlbumsInvoke {
                endpoint_id,
                keyword: "beatles".to_string(),
                offset: 0,
                limit: 20,
                sort_by: AlbumSortField::Name,
                sort_order: SortOrder::Asc,
                match_mode: SearchMatchMode::Exact,
            })
            .await
            .expect_err("permission denial should happen before network lookup");

        assert!(error.to_string().contains("permission denied"));
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn search_remote_artists_checks_permission_before_network_request() {
        let ctx = QueryHandlerTestContext::new("artist-permission-precheck").await;
        let endpoint_id = iroh::SecretKey::generate().public().to_string();
        ctx.save_peer(denied_peer(&endpoint_id));

        let error = ctx
            .handler
            .search_remote_artists(SearchRemoteArtistsInvoke {
                endpoint_id,
                keyword: "beatles".to_string(),
                offset: 0,
                limit: 20,
                sort_by: ArtistSortField::Name,
                sort_order: SortOrder::Asc,
                match_mode: SearchMatchMode::Exact,
            })
            .await
            .expect_err("permission denial should happen before network lookup");

        assert!(error.to_string().contains("permission denied"));
        ctx.cleanup().await;
    }
}
