//! # Library 模块
//!
//! 提供音乐库（Library）相关的处理方法。
//!
//! ## 概念说明
//!
//! - **Library（音乐库）**: 本机文件或外部来源的收录范围
//! - 支持层级结构（父库、子库）
//! - 添加音乐库后会自动扫描目录中的音乐文件
//!
//! ## 方法列表
//!
//! - [`Handler::get_library`] - 获取指定音乐库列表
//! - [`Handler::add_library`] - 添加新的音乐库
//! - [`Handler::remove_library`] - 移除音乐库
//! - [`Handler::play_library`] - 播放指定音乐库中的所有音乐
//! - [`Handler::scan_library`] - 扫描音乐库中的音乐文件（内部方法）
//!
//! ## AI 开发者注意事项
//!
//! - 添加音乐库后会异步启动扫描任务
//! - 扫描过程中会通过 `emit_sender.lib_scan_process` 报告进度
//! - 音乐库支持递归扫描子文件夹
//! - 播放音乐库时可选择是否包含子文件夹

#[cfg(test)]
mod cli_release_tests;
#[cfg(test)]
mod root_scan_entry_tests;
#[cfg(test)]
mod t45_scrape_progress_tests;
#[cfg(test)]
mod webdav_tree_tests;

mod cue_import;
mod scan;
#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    target_os = "android"
))]
mod watch;

use super::playlist::SourceQueueReusePolicy;

use std::collections::{HashSet, VecDeque};

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    emit::EmitSenderTrait,
    invoke::{
        AddLibraryInvoke, AddLibraryReturn, GetLibraryInvoke, GetLibraryReturn, GetLocalRootLibraryScanSnapshotsReturn,
        LibraryInitialScan, LibraryPlayScope, ParentFilter, PlayLibraryInvoke, RemoveLibraryInvoke,
        RemoveLibraryRejection, RemoveLibraryReturn, RescanAllLibrariesInvoke, RescanAllLibrariesReturn,
        RescanLibraryInvoke, SourceSortDescriptor, StopRootScanInvoke, StopRootScanReturn,
    },
    library::{Library, RootLibraryScrapeStatsSnapshot},
    music::MusicId,
    music_list::SourceType,
    permission::Permissions,
    query::GetLibraryMusicsQuery,
    zone_control::ZoneQueueSubmission,
};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::handler::PreciseGrantEntryPoint;

use super::{Handler, playlist::queue_name_for_library_scope};
use crate::library_path;

use lianyin_share::structs::music::CatalogTrackRef;

struct ResolvedRemoteMusicRef {
    track: CatalogTrackRef,
    position: Option<i64>,
    remote_id: MusicId,
}

#[cfg(test)]
mod remove_library_tests {
    use std::{fs, sync::Arc};

    use lianyin_share::structs::{
        emit::Emt,
        invoke::{ParentFilter, RemoveLibraryInvoke, RemoveLibraryRejection, RemoveLibraryReturn},
        library::Library,
        music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
        music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    };
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use uuid::Uuid;

    use crate::{
        db::AppDb,
        device_access::DeviceAccessCoordinator,
        emit_sender::{EmitSender, EmitSenderArc},
        handler::{
            Handler, NetworkRuntimeCell, QueueWorkingOrderRuntime, RemoteLibraryReadRuntime,
            cover_download::CoverDownloadManager, new_lyrics_auth_epoch_runtime, relay::RemoteStreamRelayStore,
            scrape::ScrapeScheduler,
        },
        music_player::{MusicPlayerController, audio_input::test_samples::decode_fixture_samples},
        pending_requests::PendingRequestStore,
    };

    pub(super) struct Context {
        pub(super) handler: Handler,
        _dir: tempfile::TempDir,
        _emit: EmitSenderArc,
        pub(super) rx: UnboundedReceiver<Emt>,
    }

    impl Context {
        pub(super) async fn new(name: &str) -> Self {
            Self::new_with_endpoint(name, false).await
        }

        pub(super) async fn new_with_controller(name: &str, player: MusicPlayerController) -> Self {
            Self::build(name, false, Some(player)).await
        }

        async fn new_with_endpoint(name: &str, with_endpoint: bool) -> Self {
            Self::build(name, with_endpoint, None).await
        }

        async fn build(name: &str, with_endpoint: bool, player: Option<MusicPlayerController>) -> Self {
            let dir = tempfile::Builder::new()
                .prefix(&format!("remove-library-{name}-"))
                .tempdir()
                .unwrap();
            Self::open(dir, with_endpoint, player).await
        }

        async fn open(dir: tempfile::TempDir, with_endpoint: bool, player: Option<MusicPlayerController>) -> Self {
            let db = AppDb::new_for_test(dir.path()).unwrap();
            let (tx, rx) = unbounded_channel();
            let emit = Arc::new(EmitSender { emt_tx: tx });
            let player = match player {
                Some(player) => player,
                None => MusicPlayerController::new().await.unwrap(),
            };
            player.set_emit_sender(emit.clone()).await.unwrap();
            let endpoint_server = crate::test_harness::handler_endpoint(&db, with_endpoint).await;
            let network = endpoint_server
                .as_ref()
                .map(|server| NetworkRuntimeCell::active(server.clone(), 0))
                .unwrap_or_else(NetworkRuntimeCell::disabled);
            let handler = Handler::new(
                db.clone(),
                endpoint_server,
                network,
                db.get_auth_identity().unwrap().secret_key().public().to_string(),
                0,
                emit.clone(),
                player,
                QueueWorkingOrderRuntime::new(),
                Arc::new(DeviceAccessCoordinator::new()),
                RemoteStreamRelayStore::new(),
                PendingRequestStore::new(),
                ScrapeScheduler::disabled_for_tests(db, emit.clone()),
                Arc::new(CoverDownloadManager::new(emit.clone())),
                RemoteLibraryReadRuntime::default(),
                new_lyrics_auth_epoch_runtime(),
            );
            Self {
                handler,
                _dir: dir,
                _emit: emit,
                rx,
            }
        }

        pub(super) async fn reopen(self) -> Self {
            let Self { handler, _dir, .. } = self;
            handler.favorite_sync_runtime.shutdown_catalog_updates().await;
            handler.music_player_controller.shutdown().await.unwrap();
            drop(handler);
            Self::open(_dir, false, None).await
        }

        pub(super) async fn cleanup(self) {
            let _ = self.handler.music_player_controller.shutdown().await;
        }

        fn drain(&mut self) -> Vec<Emt> {
            let mut events = Vec::new();
            while let Ok(event) = self.rx.try_recv() {
                events.push(event);
            }
            events
        }
    }

    fn mk_music(id: &str, library_id: &str) -> Music {
        Music {
            meta: MusicMeta {
                id: MusicId::from(Uuid::now_v7()),
                hash: format!("hash-{id}"),
                title: id.to_string(),
                artist: "artist".to_string(),
                album: "album".to_string(),
                album_artist: "artist".to_string(),
                origin_type: "Local".to_string(),
                ..Default::default()
            },
            detail: Default::default(),
            private: MusicPrivate {
                local_path: format!("/tmp/{library_id}/{id}.mp3"),
                library_id: Some(library_id.to_string()),
                scrape_status: ScrapeStatus::Completed,
                ..Default::default()
            },
        }
    }

    fn list(id: &str, kind: ListKind) -> MusicList {
        MusicList {
            id: id.into(),
            name: id.into(),
            kind,
            source_type: SourceType::Explicit,
            sort_by: SortField::SortOrder,
            sort_order: SortOrder::Asc,
            is_visible: true,
            ..Default::default()
        }
    }

    fn create_root(db: &AppDb, path: &std::path::Path) -> Library {
        let root = Library::new("root".into(), path).unwrap();
        db.create_library(&root).unwrap();
        root
    }

    #[test]
    fn remove_library_recursively_retires_descendants_and_preserves_catalog_rows() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(temp_dir.path()).unwrap();

        let root_path = temp_dir.path().join("root");
        let child_path = root_path.join("child");
        let grandchild_path = child_path.join("grandchild");
        fs::create_dir_all(&grandchild_path).unwrap();

        let root = Library::new("root".to_string(), &root_path).unwrap();
        let mut child = Library::new("child".to_string(), &child_path).unwrap();
        child.parent_id = Some(root.meta.id.clone());
        let mut grandchild = Library::new("grandchild".to_string(), &grandchild_path).unwrap();
        grandchild.parent_id = Some(child.meta.id.clone());

        db.create_library(&root).unwrap();
        db.create_library(&child).unwrap();
        db.create_library(&grandchild).unwrap();
        db.batch_insert_music(vec![
            mk_music("root-song", &root.meta.id),
            mk_music("child-song", &child.meta.id),
            mk_music("grandchild-song", &grandchild.meta.id),
        ])
        .unwrap();
        let ids_before = db.get_all_music_ids().unwrap();

        super::remove_library_subtree(&db, &root.meta.id).unwrap();

        assert!(db.get_list_library(None, &ParentFilter::Any).unwrap().is_empty());
        assert_eq!(db.get_all_music_ids().unwrap(), ids_before);
        for id in ids_before {
            assert!(
                db.resolve_music_resources(&id).unwrap().is_empty(),
                "retired source is not readable"
            );
            let detail = db
                .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(id))
                .unwrap()
                .unwrap();
            assert_eq!(detail.resources.len(), 1, "retirement retains the physical record");
            assert!(
                detail.resources[0].library_id.is_none(),
                "retired membership is detached"
            );
            assert_eq!(
                detail.resources[0].availability,
                lianyin_share::structs::invoke::LocalFileAvailability::Unavailable
            );
        }
    }

    #[tokio::test]
    async fn remove_library_scan_rebinds_unchanged_detached_music_without_duplicates() {
        let context = Context::new("scan-rebind").await;
        let root_path = context._dir.path().join("root");
        fs::create_dir_all(&root_path).unwrap();
        let song_path = root_path.join("song.mp3");
        fs::write(&song_path, b"not parsed because unchanged").unwrap();
        let root = create_root(&context.handler.db, &root_path);
        let mut song = mk_music("song", &root.meta.id);
        let file_size = fs::metadata(&song_path).unwrap().len();
        song.meta.size = file_size;
        song.private.local_path = lianyin_share::normalize_path(&song_path);
        song.private.last_modified = fs::metadata(&song_path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let song_id = song.meta.id.clone();
        context.handler.db.batch_insert_music(vec![song]).unwrap();
        let collection = list("scan-rebind-list", ListKind::Collection);
        context.handler.db.create_music_list(&collection).unwrap();
        context
            .handler
            .db
            .list_music_append(&collection.id, &[song_id.clone()])
            .unwrap();
        let entry_ids_before = context.handler.db.get_list_entry_ids(&collection.id).unwrap();

        assert_eq!(
            context
                .handler
                .remove_library(RemoveLibraryInvoke {
                    id: root.meta.id.clone(),
                })
                .await
                .unwrap(),
            RemoveLibraryReturn::Removed
        );
        let replacement = create_root(&context.handler.db, &root_path);

        context
            .handler
            .scan_library(
                replacement.meta.id.clone(),
                context
                    .handler
                    .scrape_scheduler
                    .begin_accepted_scan(&replacement.meta.id),
            )
            .await
            .unwrap();

        assert_eq!(context.handler.db.get_all_music_ids().unwrap(), vec![song_id.clone()]);
        assert_eq!(
            context.handler.db.get_library_music_ids(&replacement.meta.id).unwrap(),
            vec![song_id]
        );
        assert_eq!(
            context.handler.db.get_list_entry_ids(&collection.id).unwrap(),
            entry_ids_before
        );
        assert_eq!(context.handler.db.get_list_music_ids(&collection.id).unwrap().len(), 1);
        let rebound_library = context
            .handler
            .db
            .get_list_library(Some(vec![replacement.meta.id]), &ParentFilter::Any)
            .unwrap()
            .into_iter()
            .next()
            .expect("replacement library remains after scan");
        assert_eq!(rebound_library.stats.music_count, 1);
        assert_eq!(rebound_library.stats.total_size, file_size);
        context.cleanup().await;
    }

    #[tokio::test]
    async fn remove_library_scan_rediscovers_child_removed_by_low_level_invoke() {
        let context = Context::new("scan-child-rediscovery").await;
        let root_path = context._dir.path().join("root");
        let child_path = root_path.join("child");
        let sibling_path = root_path.join("sibling");
        fs::create_dir_all(&child_path).unwrap();
        fs::create_dir_all(&sibling_path).unwrap();
        let song_path = child_path.join("song.mp3");
        let sibling_song_path = sibling_path.join("sibling.mp3");
        fs::write(&song_path, b"unchanged").unwrap();
        fs::write(&sibling_song_path, b"unchanged sibling").unwrap();
        let root = create_root(&context.handler.db, &root_path);
        let mut child = Library::new("child".into(), &child_path).unwrap();
        child.parent_id = Some(root.meta.id.clone());
        context.handler.db.create_library(&child).unwrap();
        let mut sibling = Library::new("sibling".into(), &sibling_path).unwrap();
        sibling.parent_id = Some(root.meta.id.clone());
        context.handler.db.create_library(&sibling).unwrap();
        let mut song = mk_music("song", &child.meta.id);
        let file_size = fs::metadata(&song_path).unwrap().len();
        song.meta.size = file_size;
        song.private.local_path = lianyin_share::normalize_path(&song_path);
        song.private.last_modified = fs::metadata(&song_path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let song_id = song.meta.id.clone();
        let mut sibling_song = mk_music("sibling", &sibling.meta.id);
        sibling_song.private.local_path = lianyin_share::normalize_path(&sibling_song_path);
        sibling_song.private.last_modified = fs::metadata(&sibling_song_path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let sibling_song_id = sibling_song.meta.id.clone();
        context.handler.db.batch_insert_music(vec![song, sibling_song]).unwrap();
        assert_eq!(
            context
                .handler
                .remove_library(RemoveLibraryInvoke { id: child.meta.id })
                .await
                .unwrap(),
            RemoveLibraryReturn::Removed
        );

        context
            .handler
            .scan_library(
                root.meta.id.clone(),
                context.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id),
            )
            .await
            .unwrap();

        let children = context
            .handler
            .db
            .get_list_library(None, &ParentFilter::ChildOf(root.meta.id))
            .unwrap();
        assert_eq!(children.len(), 2);
        let rediscovered = children
            .iter()
            .find(|library| library.meta.path == lianyin_share::normalize_path(&child_path))
            .expect("removed child directory must be rediscovered");
        assert_eq!(
            context.handler.db.get_library_music_ids(&rediscovered.meta.id).unwrap(),
            vec![song_id.clone()]
        );
        assert_eq!(rediscovered.stats.music_count, 1);
        assert_eq!(rediscovered.stats.total_size, file_size);
        assert_eq!(
            context.handler.db.get_library_music_ids(&sibling.meta.id).unwrap(),
            vec![sibling_song_id.clone()]
        );
        let mut all_ids = context.handler.db.get_all_music_ids().unwrap();
        all_ids.sort();
        let mut expected = vec![song_id, sibling_song_id];
        expected.sort();
        assert_eq!(all_ids, expected);
        context.cleanup().await;
    }

    #[tokio::test]
    async fn remove_library_handler_rejects_missing_and_removes_a_busy_root() {
        let context = Context::new("handler-rejections").await;
        let handler = &context.handler;
        assert_eq!(
            handler
                .remove_library(RemoveLibraryInvoke { id: "missing".into() })
                .await
                .unwrap(),
            RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound)
        );
        let path = context._dir.path().join("busy");
        fs::create_dir_all(&path).unwrap();
        let mut root = create_root(&handler.db, &path);
        root.private.is_scanning = true;
        handler
            .db
            .update_library(root.meta.id.clone(), |_| Ok(root.clone()))
            .unwrap();
        let activity_id = handler.scrape_scheduler.begin_accepted_scan(&root.meta.id);
        let enumeration = handler
            .scrape_scheduler
            .enumeration_cancellation(&root.meta.id, &activity_id)
            .unwrap();
        let mut pending = mk_music("pending", &root.meta.id);
        pending.private.scrape_status = ScrapeStatus::Pending;
        let music_id = pending.meta.id.clone();
        handler.db.batch_insert_music(vec![pending]).unwrap();

        assert_eq!(
            handler
                .remove_library(RemoveLibraryInvoke {
                    id: root.meta.id.clone()
                })
                .await
                .unwrap(),
            RemoveLibraryReturn::Removed
        );
        assert!(enumeration.is_cancelled());
        assert!(handler.scrape_scheduler.root_activity(&root.meta.id).is_none());
        assert!(handler.db.finish_root_observation(&root.meta.id).unwrap().is_none());
        assert!(
            handler
                .db
                .get_list_library(None, &ParentFilter::Any)
                .unwrap()
                .is_empty()
        );
        assert!(handler.db.get_music_file_detail(&music_id).unwrap().is_some());
        context.cleanup().await;
    }

    #[tokio::test]
    async fn remove_library_handler_keep_emits_no_musiclist_publication() {
        let mut context = Context::new("handler-keep").await;
        let path = context._dir.path().join("root");
        fs::create_dir_all(&path).unwrap();
        let root = create_root(&context.handler.db, &path);
        let song = mk_music("song", &root.meta.id);
        let song_id = song.meta.id.clone();
        context.handler.db.batch_insert_music(vec![song]).unwrap();
        let collection = list("collection", ListKind::Collection);
        context.handler.db.create_music_list(&collection).unwrap();
        context
            .handler
            .db
            .list_music_append(&collection.id, &[song_id])
            .unwrap();
        assert_eq!(
            context
                .handler
                .remove_library(RemoveLibraryInvoke { id: root.meta.id })
                .await
                .unwrap(),
            RemoveLibraryReturn::Removed
        );
        assert!(!context.drain().iter().any(|e| matches!(
            e,
            Emt::MusiclistChanged(_) | Emt::FavoritedContentUpdated(_) | Emt::PlaylistsChanged(_)
        )));
        context.cleanup().await;
    }

    // T2: the real WebDAV catalog worker enters Symphonia against a stalled
    // HTTP body. A per-operation exit latch proves runtime shutdown joins the
    // actual blocking extractor rather than only its async wrapper.
    #[tokio::test]
    async fn external_source_shutdown_joins_cancelled_tag_extraction() {
        use crate::external_source::tests::{ExtractionObserver, ProtocolFixture};
        use lianyin_share::structs::external_source::ExternalSourceKind;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        };
        use std::time::Duration;
        let context = Context::new("external-extraction-shutdown").await;
        let service = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
        let resource = service.admit(&context.handler.db, "cancelled-extraction").await;
        let before = context
            .handler
            .db
            .get_music_file_detail(&resource.music_id)
            .unwrap()
            .unwrap()
            .meta
            .title;
        let (release, receiver) = std::sync::mpsc::channel();
        let observer = Arc::new(ExtractionObserver {
            started: Default::default(),
            extracted: Default::default(),
            release: Mutex::new(receiver),
            exited: AtomicBool::new(false),
            reader_workers_joined: AtomicBool::new(false),
        });
        service.blocked_range.enabled.store(true, Ordering::SeqCst);
        context
            .handler
            .start_external_catalog_update_observed(
                "cancelled-extraction",
                "cancel-test".into(),
                false,
                None,
                Some(observer.clone()),
            )
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            observer.started.notified().await;
            service.blocked_range.blocked.notified().await;
        })
        .await
        .expect("real tag extraction must enter the blocked Range body");
        assert!(
            futures_util::FutureExt::now_or_never(observer.extracted.notified()).is_none(),
            "the real scraper must still be waiting for bytes before cancellation"
        );
        let shutdown = context.handler.favorite_sync_runtime.shutdown_catalog_updates();
        tokio::pin!(shutdown);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = &mut shutdown => panic!("shutdown detached the real extractor"),
                _ = observer.extracted.notified() => {}
            }
        })
        .await
        .expect("cancellation must return from the real scraper");
        assert!(!observer.exited.load(Ordering::SeqCst));
        assert!(!observer.reader_workers_joined.load(Ordering::SeqCst));
        assert!(
            futures_util::poll!(&mut shutdown).is_pending(),
            "shutdown must retain the worker until actual exit"
        );
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), &mut shutdown)
            .await
            .expect("shutdown must join the extractor and local reader/request workers");
        assert!(observer.exited.load(Ordering::SeqCst));
        assert!(observer.reader_workers_joined.load(Ordering::SeqCst));
        assert_eq!(
            context
                .handler
                .db
                .get_music_file_detail(&resource.music_id)
                .unwrap()
                .unwrap()
                .meta
                .title,
            before
        );
        let _ = context.handler.music_player_controller.shutdown().await;
    }

    // T2: real source -> directory selection -> background scan -> query ->
    // byte reader/decoder. A different file holds scraping open deterministically.
    #[tokio::test]
    async fn external_source_selected_directory_plays_before_scan_finishes() {
        use lianyin_share::structs::{
            external_source::*,
            invoke::*,
            music_list::{SortField, SortOrder},
        };
        use std::sync::atomic::Ordering;
        let mut context = Context::new("source-directory").await;
        let service = crate::external_source::tests::ProtocolFixture::new(ExternalSourceKind::WebDav).await;
        service.dav_nested.store(true, Ordering::SeqCst);
        service.blocked_range.enabled.store(true, Ordering::SeqCst);
        let source = context
            .handler
            .save_external_source(SaveExternalSourceInvoke {
                name: "Source".into(),
                connection: service.connection.clone(),
            })
            .await
            .unwrap();
        assert_eq!(context.handler.get_external_sources().await.unwrap().len(), 1);
        assert!(
            context
                .handler
                .db
                .get_list_library(None, &ParentFilter::Root)
                .unwrap()
                .iter()
                .all(|lib| lib.private.external.is_none())
        );
        let root = context
            .handler
            .browse_external_source(BrowseExternalSourceInvoke {
                source_id: source.id.clone(),
                path: None,
            })
            .await
            .unwrap();
        assert_eq!(
            root.entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
            ["/music/", "/other/"]
        );
        assert!(
            service
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|(method, _, _)| method == "PROPFIND")
        );
        let chosen = context
            .handler
            .browse_external_source(BrowseExternalSourceInvoke {
                source_id: source.id.clone(),
                path: Some("/music/".into()),
            })
            .await
            .unwrap();
        assert_eq!(chosen.parent_path.as_deref(), Some("/"));
        assert!(chosen.entries.is_empty());
        let request = AddExternalLibraryInvoke {
            name: String::new(),
            source_id: source.id.clone(),
            scope: ExternalLibraryScope::WebDav { path: "/music/".into() },
            auto_update: false,
        };
        let added = context.handler.add_external_library(request.clone()).await.unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            service.blocked_range.blocked.notified(),
        )
        .await
        .unwrap();
        assert_eq!(
            context
                .handler
                .db
                .external_source_config(&added.library_id)
                .unwrap()
                .unwrap()
                .connection
                .server_url,
            format!("{}music/", service.connection.server_url)
        );
        let listed = context
            .handler
            .get_library_musics(
                lianyin_share::structs::query::GetLibraryMusicsQuery {
                    personal: false,
                    library_id: added.library_id.clone(),
                    cursor: None,
                    limit: 200,
                    sort_by: SortField::Title,
                    sort_order: SortOrder::Asc,
                    has_file: false,
                    include_total: true,
                }
                .into(),
            )
            .await
            .unwrap();
        assert_eq!(listed.total, 2);
        let music = listed.items.iter().find(|m| m.file_name == "native-one.wav").unwrap();
        assert!(music.cover_hash.is_empty() && music.content_key.is_none());
        let target =
            crate::resource_reader::open_external_resource(&context.handler.db, &music.id, &Default::default())
                .await
                .unwrap()
                .unwrap();
        let original_target = target.clone();
        let reader = crate::music_player::http_range_reader::HttpRangeReader::new_external(
            context.handler.db.clone(),
            target,
            Default::default(),
            None,
            false,
        )
        .await
        .unwrap();
        let pcm = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, Some(1)))
            .await
            .unwrap();
        assert_eq!(
            pcm.samples,
            [0.0],
            "actual decoder reads the chosen song while another file is still scraping"
        );
        let snapshots = context.handler.get_local_root_library_scan_snapshots().await.unwrap();
        assert!(
            snapshots
                .iter()
                .find(|s| s.root_library_id == added.library_id)
                .unwrap()
                .is_busy
        );
        assert_eq!(
            context.handler.add_external_library(request).await.unwrap().library_id,
            added.library_id
        );
        let requests = service.requests.lock().unwrap().clone();
        assert!(requests.iter().all(|(_, path, _)| path != "/other/"));
        assert!(
            requests
                .iter()
                .filter(|(method, _, _)| method == "PROPFIND")
                .all(|(_, _, body)| !body.contains("getetag") && !body.contains("getcontentlength"))
        );
        // The same names-only tree must still discover a changed representation
        // on a later refresh, without making normal playback relax its pin.
        service.blocked_range.enabled.store(false, Ordering::SeqCst);
        context
            .handler
            .cancel_catalog_update(CancelCatalogUpdateInvoke {
                operation_id: added.update.as_ref().unwrap().operation_id.clone(),
            })
            .await
            .unwrap();
        service.missing.store(true, Ordering::SeqCst);
        assert!(original_target.range(&context.handler.db, 0, 0).await.is_err());
        assert!(
            context
                .handler
                .db
                .external_resource(original_target.instance_id)
                .unwrap()
                .is_none()
        );
        service.missing.store(false, Ordering::SeqCst);
        service.version.store(2, Ordering::SeqCst);
        let update = context
            .handler
            .start_catalog_update(StartCatalogUpdateInvoke {
                target: lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(
                    added.library_id.clone(),
                ),
                request_id: uuid::Uuid::now_v7().to_string(),
            })
            .await
            .unwrap();
        let finished = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(Emt::CatalogUpdateChanged(view)) = context.rx.recv().await {
                    if view.operation_id == update.operation_id
                        && view.phase == lianyin_share::structs::catalog_metadata::CatalogUpdatePhase::Finished
                    {
                        break view;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(finished.counts.failed, 0);
        let current = context
            .handler
            .db
            .external_resource(original_target.instance_id)
            .unwrap()
            .unwrap();
        assert!(current.revision > original_target.revision);
        assert_eq!(current.version.etag.as_deref(), Some("\"v2\""));
        let recovered =
            crate::resource_reader::open_external_resource(&context.handler.db, &current.music_id, &Default::default())
                .await
                .unwrap()
                .unwrap();
        let reader = crate::music_player::http_range_reader::HttpRangeReader::new_external(
            context.handler.db.clone(),
            recovered,
            Default::default(),
            None,
            false,
        )
        .await
        .unwrap();
        let pcm = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, Some(1)))
            .await
            .unwrap();
        assert_eq!(pcm.samples, [0.0]);
        assert!(original_target.range(&context.handler.db, 0, 0).await.is_err());
        context.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
        context.cleanup().await;
    }

    // T2: only the real adapter -> worker -> commit -> Handler query can catch
    // missing handoffs. Temp profiles, generated WAV and ephemeral loopback only.
    #[tokio::test]
    async fn resource_continuity_external_rescan_moves_and_preserves_saved_catalog() {
        use lianyin_share::structs::{
            catalog_metadata::*, external_source::*, invoke::*, query::GetLibraryMusicsQuery,
        };
        use std::sync::atomic::Ordering;

        async fn finished(
            context: &mut Context,
            operation_id: &str,
        ) -> (CatalogUpdateView, usize, Vec<lianyin_share::structs::music::MusicMeta>) {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let mut scope_events = 0;
                let mut updates = Vec::new();
                loop {
                    match context.rx.recv().await {
                        Some(Emt::CatalogScopeChanged(_)) => scope_events += 1,
                        Some(Emt::MusicMetadataUpdated(update)) => updates.extend(update.metas),
                        Some(Emt::CatalogUpdateChanged(view))
                            if view.operation_id == operation_id
                                && matches!(view.phase, CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted) =>
                        {
                            return (view, scope_events, updates);
                        }
                        _ => {}
                    }
                }
            })
            .await
            .unwrap()
        }
        async fn scan(context: &mut Context, root: &str) -> (CatalogUpdateView, usize) {
            let view = context
                .handler
                .start_catalog_update(StartCatalogUpdateInvoke {
                    target: CatalogUpdateTarget::Library(root.to_owned()),
                    request_id: Uuid::now_v7().to_string(),
                })
                .await
                .unwrap();
            let (view, scopes, _) = finished(context, &view.operation_id).await;
            (view, scopes)
        }
        async fn contents(context: &Context, root: &str, count: u64) -> Vec<MusicId> {
            let page = context
                .handler
                .get_library_musics(
                    GetLibraryMusicsQuery {
                        personal: false,
                        library_id: root.to_owned(),
                        cursor: None,
                        limit: 100,
                        sort_by: SortField::Title,
                        sort_order: SortOrder::Asc,
                        has_file: false,
                        include_total: true,
                    }
                    .into(),
                )
                .await
                .unwrap();
            assert_eq!(page.total, count);
            assert_eq!(page.items.len() as u64, count);
            let stats = context
                .handler
                .db
                .get_list_library(Some(vec![root.to_owned()]), &ParentFilter::Any)
                .unwrap();
            assert_eq!(stats[0].stats.music_count, count);
            page.items.into_iter().map(|meta| meta.id).collect()
        }
        for kind in [ExternalSourceKind::WebDav, ExternalSourceKind::Navidrome] {
            let mut context = Context::new("source-current-inventory").await;
            let service = crate::external_source::tests::ProtocolFixture::new(kind).await;
            service.listed_tracks.store(2, Ordering::SeqCst);
            let source = context
                .handler
                .save_external_source(SaveExternalSourceInvoke {
                    name: "Current source".into(),
                    connection: service.connection.clone(),
                })
                .await
                .unwrap();
            let added = context
                .handler
                .add_external_library(AddExternalLibraryInvoke {
                    name: "Current range".into(),
                    source_id: source.id,
                    scope: match kind {
                        ExternalSourceKind::WebDav => ExternalLibraryScope::WebDav { path: "/".into() },
                        ExternalSourceKind::Navidrome => ExternalLibraryScope::Navidrome { music_folder_id: None },
                    },
                    auto_update: false,
                })
                .await
                .unwrap();
            let (view, _, _) = finished(&mut context, &added.update.unwrap().operation_id).await;
            assert_eq!(view.counts.failed, 0);
            let root = added.library_id;
            let original = contents(&context, &root, 2).await;
            let native = if kind == ExternalSourceKind::WebDav {
                "/native-two.wav"
            } else {
                "native-two"
            };
            let instance = context
                .handler
                .db
                .external_instance_for_native(&root, native)
                .unwrap()
                .unwrap();
            let removed = context
                .handler
                .db
                .external_resource(instance)
                .unwrap()
                .unwrap()
                .music_id;
            context.handler.db.set_music_liked(&removed, true).unwrap();
            let liked = context.handler.db.get_music_like_state(&removed).unwrap();
            context
                .handler
                .db
                .create_music_list(&MusicList {
                    id: "retained-source-list".into(),
                    kind: ListKind::Collection,
                    source_type: SourceType::Explicit,
                    name: "Saved".into(),
                    ..Default::default()
                })
                .unwrap();
            context
                .handler
                .db
                .list_music_append("retained-source-list", &[removed.clone(), removed.clone()])
                .unwrap();
            let entries = context
                .handler
                .db
                .query_musiclist_entries("retained-source-list", 0, 10)
                .unwrap()
                .items
                .into_iter()
                .map(|entry| (entry.entry_id, entry.sort_order, entry.music_id))
                .collect::<Vec<_>>();

            service.listed_tracks.store(1, Ordering::SeqCst);
            service.partial.store(true, Ordering::SeqCst);
            let (failed, _) = scan(&mut context, &root).await;
            assert!(failed.counts.failed > 0);
            assert_eq!(
                contents(&context, &root, 2).await,
                original,
                "an incomplete scan does not remove unseen resources"
            );
            service.partial.store(false, Ordering::SeqCst);
            let retry = context
                .handler
                .retry_catalog_update(RetryCatalogUpdateInvoke {
                    operation_id: failed.operation_id,
                    request_id: Uuid::now_v7().to_string(),
                })
                .await
                .unwrap();
            let (retried, _, _) = finished(&mut context, &retry.operation_id).await;
            assert_eq!(retried.counts.failed, 0);
            if kind == ExternalSourceKind::WebDav {
                assert!(
                    !retried.enumeration_complete,
                    "retrying a child does not certify the root"
                );
                assert_eq!(
                    contents(&context, &root, 2).await,
                    original,
                    "a partial retry that only sees A must preserve B"
                );
            }
            let (view, _) = scan(&mut context, &root).await;
            assert_eq!(view.counts.failed, 0);
            let current = contents(&context, &root, 1).await;
            assert!(!current.contains(&removed));
            assert!(context.handler.db.external_resource(instance).unwrap().is_none());
            assert_eq!(
                context.handler.db.external_instance_for_native(&root, native).unwrap(),
                Some(instance)
            );
            assert!(context.handler.db.get_music_file_detail(&removed).unwrap().is_some());

            // A malformed successful HTTP body must not masquerade as an empty inventory.
            service.listed_tracks.store(0, Ordering::SeqCst);
            service.invalid_listing.store(true, Ordering::SeqCst);
            let (view, _) = scan(&mut context, &root).await;
            assert!(view.counts.failed > 0);
            assert_eq!(contents(&context, &root, 1).await, current);
            service.invalid_listing.store(false, Ordering::SeqCst);
            context.drain();
            let (view, notifications) = scan(&mut context, &root).await;
            assert_eq!(view.counts.failed, 0);
            assert!(view.enumeration_complete);
            assert!(
                notifications > 0,
                "empty completion must refresh the real UI scope consumer"
            );
            assert!(contents(&context, &root, 0).await.is_empty());
            let stats = context
                .handler
                .db
                .get_list_library(Some(vec![root.clone()]), &ParentFilter::Any)
                .unwrap();
            assert_eq!(stats[0].stats.total_size, 0);
            assert_eq!(context.handler.db.get_music_like_state(&removed).unwrap(), liked);
            assert_eq!(
                context
                    .handler
                    .db
                    .query_musiclist_entries("retained-source-list", 0, 10)
                    .unwrap()
                    .items
                    .into_iter()
                    .map(|entry| (entry.entry_id, entry.sort_order, entry.music_id))
                    .collect::<Vec<_>>(),
                entries
            );

            service.listed_tracks.store(2, Ordering::SeqCst);
            let (view, _) = scan(&mut context, &root).await;
            assert_eq!(view.counts.failed, 0);
            assert_eq!(contents(&context, &root, 2).await, original);
            assert_eq!(
                context.handler.db.external_instance_for_native(&root, native).unwrap(),
                Some(instance)
            );
            // T2 continuation: real adapter extraction, source-side missing proof,
            // identity commit, notification and the final saved-reference reader.
            let old_native = if kind == ExternalSourceKind::WebDav {
                "/native-one.wav"
            } else {
                "native-one"
            };
            let new_native = if kind == ExternalSourceKind::WebDav {
                "/renamed.wav"
            } else {
                "renamed"
            };
            let moving = context
                .handler
                .db
                .external_instance_for_native(&root, old_native)
                .unwrap()
                .unwrap();
            let before_move = context.handler.db.external_resource(moving).unwrap().unwrap();
            context
                .handler
                .db
                .create_music_list_tx(
                    &MusicList {
                        id: "moved-queue".into(),
                        kind: ListKind::Queue,
                        ..Default::default()
                    },
                    &[before_move.music_id.clone(), before_move.music_id.clone()],
                )
                .unwrap();
            let saved_entries = context.handler.db.get_list_entry_ids("moved-queue").unwrap();
            service.relocated.store(true, Ordering::SeqCst);
            service.old_location_status.store(503, Ordering::SeqCst);
            let (unconfirmed, _) = scan(&mut context, &root).await;
            assert!(unconfirmed.counts.failed > 0);
            assert_eq!(contents(&context, &root, 2).await, original);
            assert!(
                context
                    .handler
                    .db
                    .external_instance_for_native(&root, new_native)
                    .unwrap()
                    .is_none(),
                "a failed old-location check must not first admit another catalog"
            );
            service.old_location_status.store(404, Ordering::SeqCst);
            context.drain();
            let update = context
                .handler
                .start_catalog_update(StartCatalogUpdateInvoke {
                    target: CatalogUpdateTarget::Library(root.clone()),
                    request_id: Uuid::now_v7().to_string(),
                })
                .await
                .unwrap();
            let (view, _, updates) = finished(&mut context, &update.operation_id).await;
            assert_eq!(view.counts.failed, 0);
            // Updating a previously unknown track number may legitimately change
            // the library tie-break order; saved Queue order is checked below.
            assert_eq!(
                contents(&context, &root, 2)
                    .await
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>(),
                original.iter().cloned().collect::<std::collections::BTreeSet<_>>()
            );
            let moved = context.handler.db.external_resource(moving).unwrap().unwrap();
            assert_eq!(moved.native_id, new_native);
            assert_eq!(moved.music_id, before_move.music_id);
            assert!(moved.revision > before_move.revision);
            assert_eq!(
                context.handler.db.get_list_entry_ids("moved-queue").unwrap(),
                saved_entries
            );
            assert_eq!(
                context.handler.db.get_list_music_ids("moved-queue").unwrap(),
                [before_move.music_id.clone(), before_move.music_id.clone()]
            );
            assert!(
                updates.iter().any(|meta| meta.id == before_move.music_id
                    && meta.resource_facts.iter().any(|fact| fact
                        .single
                        .as_ref()
                        .is_some_and(|single| single.instance_id == moving && single.revision == moved.revision))),
                "resource-only moves must reach the existing metadata notification consumer"
            );
            let selected = crate::resource_reader::open_external_resource(
                &context.handler.db,
                &before_move.music_id,
                &Default::default(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(selected.instance_id, moving);
            let tasks = crate::music_player::http_range_reader::SourceWorkerTasks::default();
            let reader = crate::music_player::http_range_reader::HttpRangeReader::new_external(
                context.handler.db.clone(),
                selected,
                Default::default(),
                Some(&tasks),
                false,
            )
            .await
            .unwrap();
            let pcm = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, Some(1)))
                .await
                .unwrap();
            assert_eq!(pcm.samples, [0.0]);
            tasks.join(true).await;
            context.cleanup().await;
        }
    }

    // T2: actual add/update runtime emits a partial result after saving the first
    // protocol page; retry keeps that catalog and removal cancels its read authority.
    #[tokio::test]
    async fn external_source_handler_partial_retry_auth_and_removal() {
        use lianyin_share::structs::{catalog_metadata::CatalogUpdatePhase, external_source::*, invoke::*};
        for kind in [ExternalSourceKind::Navidrome, ExternalSourceKind::WebDav] {
            let mut context = Context::new("external-catalog").await;
            let service = crate::external_source::tests::ProtocolFixture::new(kind).await;
            let mut invalid = service.connection.clone();
            invalid.password = "incorrect".into();
            assert!(
                context
                    .handler
                    .check_external_source(CheckExternalSourceInvoke { connection: invalid })
                    .await
                    .is_err()
            );
            context
                .handler
                .check_external_source(CheckExternalSourceInvoke {
                    connection: service.connection.clone(),
                })
                .await
                .unwrap();
            if kind == ExternalSourceKind::WebDav {
                assert_eq!(
                    service.root_propfinds.load(std::sync::atomic::Ordering::SeqCst),
                    0,
                    "connection checks must not enumerate the root"
                );
            }
            service.partial.store(true, std::sync::atomic::Ordering::SeqCst);
            let source = context
                .handler
                .save_external_source(SaveExternalSourceInvoke {
                    name: "Remote source".into(),
                    connection: service.connection.clone(),
                })
                .await
                .unwrap();
            let scope = match kind {
                ExternalSourceKind::WebDav => ExternalLibraryScope::WebDav { path: "/".into() },
                ExternalSourceKind::Navidrome => ExternalLibraryScope::Navidrome {
                    music_folder_id: Some("one".into()),
                },
            };
            let added = context
                .handler
                .add_external_library(AddExternalLibraryInvoke {
                    name: "Remote catalog".into(),
                    source_id: source.id.clone(),
                    scope,
                    auto_update: false,
                })
                .await
                .unwrap();
            let operation = added.update.unwrap().operation_id;
            let mut progress = Vec::new();
            let partial = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    match context.rx.recv().await {
                        Some(Emt::LibraryScrapeStatsProgress(message))
                            if message.snapshot.root_library_id == added.library_id =>
                        {
                            progress.push(message.snapshot);
                        }
                        Some(Emt::CatalogUpdateChanged(view))
                            if view.operation_id == operation && view.phase == CatalogUpdatePhase::Finished =>
                        {
                            break view;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .unwrap();
            if kind == ExternalSourceKind::Navidrome {
                assert!(
                    service
                        .requests
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(_, path, query)| path.contains("search3") && query.contains("musicFolderId=one"))
                );
            }
            // This fixture returns 503 for WebDAV audio reads, after admitting
            // the filename. Admission is not successful tag extraction.
            let completed = if kind == ExternalSourceKind::Navidrome { 1 } else { 0 };
            assert_eq!(partial.counts.obtained, completed);
            assert!(partial.counts.failed > 0);
            assert!(
                progress
                    .iter()
                    .any(|snapshot| snapshot.is_busy && !snapshot.can_manual_scan)
            );
            let snapshot = context
                .handler
                .get_local_root_library_scan_snapshots()
                .await
                .unwrap()
                .into_iter()
                .find(|snapshot| snapshot.root_library_id == added.library_id)
                .unwrap();
            assert!(!snapshot.is_busy && snapshot.can_manual_scan);
            assert_eq!(snapshot.total_count, 1);
            assert_eq!(snapshot.completed_count, completed as u64);
            assert!(snapshot.failed_count > 0);
            assert_eq!(
                progress.last(),
                Some(&snapshot),
                "the real worker publishes the final card snapshot"
            );
            let native = if kind == ExternalSourceKind::Navidrome {
                "native-one"
            } else {
                "/native-one.wav"
            };
            let instance = context
                .handler
                .db
                .external_instance_for_native(&added.library_id, native)
                .unwrap()
                .unwrap();
            let music = context
                .handler
                .db
                .external_resource(instance)
                .unwrap()
                .unwrap()
                .music_id;
            context
                .handler
                .update_external_library_auth(UpdateExternalLibraryAuthInvoke {
                    library_id: added.library_id.clone(),
                    password: service.connection.password.clone(),
                })
                .await
                .unwrap();
            service.partial.store(false, std::sync::atomic::Ordering::SeqCst);
            let root_reads = service.root_propfinds.load(std::sync::atomic::Ordering::SeqCst);
            let retried = context
                .handler
                .retry_catalog_update(RetryCatalogUpdateInvoke {
                    operation_id: operation,
                    request_id: uuid::Uuid::now_v7().to_string(),
                })
                .await
                .unwrap();
            let complete = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(Emt::CatalogUpdateChanged(view)) = context.rx.recv().await {
                        if view.operation_id == retried.operation_id && view.phase == CatalogUpdatePhase::Finished {
                            break view;
                        }
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(complete.counts.failed, 0);
            assert_eq!(
                context.handler.db.get_library_music_ids(&added.library_id).unwrap(),
                vec![music.clone()],
                "a successful local retry preserves the current member"
            );
            if kind == ExternalSourceKind::WebDav {
                assert_eq!(
                    service.root_propfinds.load(std::sync::atomic::Ordering::SeqCst),
                    root_reads,
                    "known directory/file failures retry their paths without re-enumerating the successful root"
                );
                assert_eq!(
                    context
                        .handler
                        .db
                        .get_music_file_detail(&music)
                        .unwrap()
                        .unwrap()
                        .meta
                        .title,
                    "Embedded WebDAV title",
                    "the real Symphonia reader adopts an embedded tag, not the filename"
                );
            }
            assert_eq!(
                context
                    .handler
                    .db
                    .external_instance_for_native(&added.library_id, native)
                    .unwrap(),
                Some(instance)
            );
            let started = context
                .handler
                .rescan_all_libraries(RescanAllLibrariesInvoke)
                .await
                .unwrap();
            assert!(
                started.accepted_root_ids.contains(&added.library_id),
                "the common scan entry includes external roots"
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(Emt::LibraryScrapeStatsProgress(message)) = context.rx.recv().await {
                        if message.snapshot.root_library_id == added.library_id && !message.snapshot.is_busy {
                            break;
                        }
                    }
                }
            })
            .await
            .unwrap();
            // A second real add uses the same saved connection, not a copied credential profile.
            let second_scope = match kind {
                ExternalSourceKind::WebDav => {
                    service.dav_nested.store(true, std::sync::atomic::Ordering::SeqCst);
                    ExternalLibraryScope::WebDav { path: "/music/".into() }
                }
                ExternalSourceKind::Navidrome => ExternalLibraryScope::Navidrome { music_folder_id: None },
            };
            let second = context
                .handler
                .add_external_library(AddExternalLibraryInvoke {
                    name: "Retained range".into(),
                    source_id: source.id.clone(),
                    scope: second_scope,
                    auto_update: false,
                })
                .await
                .unwrap();
            let second_operation = second.update.unwrap().operation_id;
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(Emt::CatalogUpdateChanged(view)) = context.rx.recv().await {
                        if view.operation_id == second_operation && view.phase == CatalogUpdatePhase::Finished {
                            assert_eq!(view.counts.failed, 0);
                            break;
                        }
                    }
                }
            })
            .await
            .unwrap();
            let second_native = if kind == ExternalSourceKind::WebDav {
                "/music/native-one.wav"
            } else {
                native
            };
            let retained_instance = context
                .handler
                .db
                .external_instance_for_native(&second.library_id, second_native)
                .unwrap()
                .unwrap();
            assert!(matches!(
                context
                    .handler
                    .remove_library(RemoveLibraryInvoke {
                        id: added.library_id.clone(),
                    })
                    .await
                    .unwrap(),
                RemoveLibraryReturn::Removed
            ));
            assert!(
                context
                    .handler
                    .db
                    .external_source_config(&added.library_id)
                    .unwrap()
                    .is_none()
            );
            assert!(context.handler.db.external_resource(instance).unwrap().is_none());
            assert!(
                context
                    .handler
                    .db
                    .saved_external_sources()
                    .unwrap()
                    .iter()
                    .any(|saved| saved.id == source.id)
            );
            assert!(
                context
                    .handler
                    .db
                    .external_source_config(&second.library_id)
                    .unwrap()
                    .is_some()
            );
            assert!(
                context
                    .handler
                    .db
                    .external_resource(retained_instance)
                    .unwrap()
                    .is_some()
            );

            assert!(context.handler.db.get_music_file_detail(&music).unwrap().is_some());
            if kind == ExternalSourceKind::WebDav {
                assert!(
                    !context._dir.path().join(".tmp").exists(),
                    "metadata reads do not solidify audio"
                );
            }
            context.cleanup().await;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootScanTrigger {
    AddedContent,
    RescanAll,
    LegacyRescan,
    StartupRecovery,
    AutoWatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RootScanStartOutcome {
    Started(lianyin_share::structs::invoke::LibraryScanSubmission),
    Busy,
}

const REMOTE_ALL_SUBTREE_MATERIALIZE_LIMIT: u32 = u32::MAX;

#[cfg(test)]
#[cfg(test)]
fn remove_library_subtree(db: &crate::db::AppDb, library_id: &str) -> Result<()> {
    db.delete_library_tree(library_id).map(|_| ())
}

fn root_scan_trigger_resets_failed_scrape(trigger: RootScanTrigger) -> bool {
    matches!(trigger, RootScanTrigger::RescanAll | RootScanTrigger::LegacyRescan)
}

fn is_scannable_root(library: &Library) -> bool {
    library.parent_id.is_none()
        && (library.private.external.is_some()
            || (library.private.source.is_none() && !library.meta.path.starts_with("remote://")))
}

fn build_local_root_scan_snapshot(
    root_library_id: String,
    total_count: u64,
    direct_count: u64,
    completed_count: u64,
    failed_count: u64,
    is_busy: bool,
) -> RootLibraryScrapeStatsSnapshot {
    RootLibraryScrapeStatsSnapshot {
        root_library_id,
        total_count,
        direct_count,
        completed_count,
        failed_count,
        is_busy,
        can_manual_scan: !is_busy,
    }
}

fn partition_root_scan_targets(
    root_ids: impl IntoIterator<Item = String>,
    busy_root_ids: HashSet<String>,
) -> RescanAllLibrariesReturn {
    let mut accepted_root_ids = Vec::new();
    let mut skipped_busy_root_ids = Vec::new();

    for root_id in root_ids {
        if busy_root_ids.contains(&root_id) {
            skipped_busy_root_ids.push(root_id);
        } else {
            accepted_root_ids.push(root_id);
        }
    }

    RescanAllLibrariesReturn {
        accepted_root_ids,
        skipped_busy_root_ids,
        submissions: Vec::new(),
    }
}

impl Handler {
    fn start_root_scan_cycle(&self, root_library_id: &str, trigger: RootScanTrigger) -> Result<RootScanStartOutcome> {
        self.start_root_scan_cycle_scoped(root_library_id, trigger, None)
    }

    fn start_root_scan_cycle_scoped(
        &self,
        root_library_id: &str,
        trigger: RootScanTrigger,
        paths: Option<scan::ScanHints>,
    ) -> Result<RootScanStartOutcome> {
        let library = self
            .db
            .get_list_library(Some(vec![root_library_id.to_owned()]), &ParentFilter::Root)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Root library not found: {root_library_id}"))?;
        anyhow::ensure!(is_scannable_root(&library), "Library does not have a scannable source");
        if library.private.external.is_some() {
            let target =
                lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(root_library_id.to_owned());
            if self
                .favorite_sync_runtime
                .latest_catalog_view(&target)?
                .is_some_and(|view| {
                    matches!(
                        view.phase,
                        lianyin_share::structs::catalog_metadata::CatalogUpdatePhase::Fetching
                            | lianyin_share::structs::catalog_metadata::CatalogUpdatePhase::Reviewing
                    )
                })
            {
                return Ok(RootScanStartOutcome::Busy);
            }
            let view = self.start_external_catalog_update(root_library_id, Uuid::now_v7().to_string(), false, None)?;
            return Ok(RootScanStartOutcome::Started(
                lianyin_share::structs::invoke::LibraryScanSubmission::CatalogUpdate {
                    operation_id: view.operation_id,
                },
            ));
        }
        let mut scans = self
            .scrape_scheduler
            .root_scans
            .lock()
            .expect("root scan registry poisoned");
        anyhow::ensure!(
            !self.scrape_scheduler.scan_shutdown().is_cancelled(),
            "Library runtime is stopping"
        );
        while let Some(result) = scans.try_join_next() {
            if let Err(error) = result {
                warn!(%error, "Root scan did not settle");
            }
        }
        let (reserved, existing_activity) = if paths.is_some() {
            self.scrape_scheduler.reserve_local_recheck(root_library_id)?
        } else {
            (self.db.try_mark_root_observation_started(root_library_id, false)?, None)
        };
        if !reserved {
            return Ok(RootScanStartOutcome::Busy);
        }

        if root_scan_trigger_resets_failed_scrape(trigger) {
            let changed_music_ids = match self.db.reset_failed_scrape_status_in_root(root_library_id) {
                Ok(changed_music_ids) => changed_music_ids,
                Err(error) => {
                    let _ = self.db.update_library(root_library_id.to_string(), |mut library| {
                        library.private.is_scanning = false;
                        Ok(library)
                    });
                    return Err(error);
                }
            };

            if !changed_music_ids.is_empty() {
                if let Err(error) = self.db.update_library(root_library_id.to_string(), |mut library| {
                    library.private.scrape_ready = false;
                    Ok(library)
                }) {
                    warn!(root_library_id, error = %error, "Failed to clear scrape_ready after failed->pending reset");
                }
                self.scrape_scheduler.notify_new_pending();
            }
        }

        let activity_id =
            existing_activity.unwrap_or_else(|| self.scrape_scheduler.begin_accepted_scan(root_library_id));
        let receipt = lianyin_share::structs::invoke::LibraryScanSubmission::Local {
            activity_id: activity_id.clone(),
        };
        let handler = self.clone();
        let root_library_id = root_library_id.to_string();
        scans.spawn(async move {
            let _ = handler
                .emit_sender
                .try_emit(lianyin_share::structs::emit::Emt::RootScanActivityChanged(
                    root_library_id.clone(),
                ));
            let result = handler.scan_library_scoped(root_library_id, activity_id, paths).await;
            if let Err(error) = result {
                error!(error = %error, "Library root scan failed");
            }
        });

        Ok(RootScanStartOutcome::Started(receipt))
    }

    fn build_root_scan_snapshot(&self, root_library: &Library) -> Result<RootLibraryScrapeStatsSnapshot> {
        if root_library.private.external.is_some() {
            return self.external_scan_snapshot(root_library);
        }
        let stats = self.db.get_root_scrape_stats(&root_library.meta.id)?;
        let is_busy = root_library.private.is_scanning || stats.unfinished_count > 0;
        let mut snapshot = build_local_root_scan_snapshot(
            root_library.meta.id.clone(),
            stats.total_count,
            stats.direct_count,
            stats.completed_count,
            stats.failed_count,
            is_busy,
        );
        snapshot.can_manual_scan &= is_scannable_root(root_library);
        Ok(snapshot)
    }

    /// 获取指定音乐库列表
    ///
    /// # 参数
    ///
    /// - `params.ids` - 可选的音乐库 ID 列表，为空时返回所有音乐库
    ///
    /// # 返回值
    ///
    /// 返回匹配的音乐库列表
    pub async fn get_library(&self, params: GetLibraryInvoke) -> Result<GetLibraryReturn> {
        let mut library = self.db.get_current_list_library(params.ids, &params.parent_filter)?;
        self.attach_external_scan_status(&mut library)?;
        Ok(library)
    }

    pub async fn get_library_page(
        &self,
        params: lianyin_share::structs::invoke::GetLibraryPageInvoke,
    ) -> Result<lianyin_share::structs::invoke::GetLibraryPageReturn> {
        let mut page = self.db.get_current_library_page(&params)?;
        self.attach_external_scan_status(&mut page.items)?;
        Ok(page)
    }

    fn attach_external_scan_status(&self, libraries: &mut [Library]) -> Result<()> {
        for root in libraries
            .iter_mut()
            .filter(|library| library.parent_id.is_none() && library.private.external.is_some())
        {
            root.private.is_scanning = self.external_scan_snapshot(root)?.is_busy;
        }
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(library_id = %params.library_id))]
    pub async fn set_library_scan_policy(
        &self,
        params: lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke,
    ) -> Result<lianyin_share::structs::invoke::SetLibraryScanPolicyReturn> {
        let policy = self.db.set_library_scan_policy(&params)?;
        self.scrape_scheduler.notify_new_pending();
        self.scrape_scheduler.notify_library_watchers();
        self.emit_sender
            .catalog_scope_changed(lianyin_share::structs::emit::CatalogScopeChangedMsg {
                library_id: Some(params.library_id),
                ..Default::default()
            })
            .await;
        Ok(policy)
    }

    pub async fn get_local_root_library_scan_snapshots(&self) -> Result<GetLocalRootLibraryScanSnapshotsReturn> {
        let root_libraries = self.db.get_list_library(None, &ParentFilter::Root)?;
        let mut snapshots = Vec::with_capacity(root_libraries.len());
        for root_library in &root_libraries {
            snapshots.push(self.build_root_scan_snapshot(root_library)?);
        }
        Ok(snapshots)
    }

    pub async fn get_root_scan_status(
        &self,
        params: lianyin_share::structs::invoke::GetRootScanStatusInvoke,
    ) -> Result<lianyin_share::structs::invoke::GetRootScanStatusReturn> {
        let root = self
            .db
            .get_list_library(Some(vec![params.library_id.clone()]), &ParentFilter::Any)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Root library not found: {}", params.library_id))?;
        if root.parent_id.is_some() || root.private.external.is_some() || root.private.source.is_some() {
            return Err(anyhow!(
                "Local root scan status requires a local root; use catalog update status for a source library"
            ));
        }
        Ok(lianyin_share::structs::library::RootScanStatus {
            snapshot: self.build_root_scan_snapshot(&root)?,
            activity: self.scrape_scheduler.root_activity(&root.meta.id),
        })
    }

    #[tracing::instrument(skip_all)]
    pub async fn stop_root_scan(&self, params: StopRootScanInvoke) -> Result<StopRootScanReturn> {
        use lianyin_share::structs::library::{RootScanStopRejection, RootScanStopReturn};
        let Some(root) = self
            .db
            .get_list_library(Some(vec![params.library_id.clone()]), &ParentFilter::Any)?
            .into_iter()
            .next()
        else {
            return Ok(RootScanStopReturn::Rejected(RootScanStopRejection::RootNotFound));
        };
        if root.parent_id.is_some() || root.private.external.is_some() || root.private.source.is_some() {
            return Ok(RootScanStopReturn::Rejected(RootScanStopRejection::NotLocalRoot));
        }
        let result = {
            let _write = self
                .scrape_scheduler
                .root_scans
                .lock()
                .expect("root scan registry poisoned");
            self.scrape_scheduler
                .stop_root_enumeration(&root.meta.id, &params.activity_id)
        };
        if matches!(result, RootScanStopReturn::Stopping(_)) {
            self.scrape_scheduler.notify_library_watchers();
            let _ = self
                .emit_sender
                .try_emit(lianyin_share::structs::emit::Emt::RootScanActivityChanged(root.meta.id));
        }
        Ok(result)
    }

    pub async fn get_local_root_library_scan_page(
        &self,
        params: lianyin_share::structs::invoke::GetLocalRootLibraryScanPageInvoke,
    ) -> Result<lianyin_share::structs::invoke::GetLocalRootLibraryScanPageReturn> {
        let page = self.db.get_root_library_page(params.cursor, params.limit)?;
        let items = page
            .items
            .iter()
            .map(|root| self.build_root_scan_snapshot(root))
            .collect::<Result<Vec<_>>>()?;
        Ok(lianyin_share::structs::invoke::GetLocalRootLibraryScanPageReturn {
            items,
            has_more: page.has_more,
            next_cursor: page.next_cursor,
        })
    }

    pub(crate) fn start_startup_recovery_scan(&self, root_library_id: &str) -> Result<bool> {
        Ok(matches!(
            self.start_root_scan_cycle(root_library_id, RootScanTrigger::StartupRecovery)?,
            RootScanStartOutcome::Started(_)
        ))
    }

    pub async fn rescan_all_libraries(&self, _params: RescanAllLibrariesInvoke) -> Result<RescanAllLibrariesReturn> {
        let root_libraries = self.db.get_list_library(None, &ParentFilter::Root)?;
        let ordered_root_ids: Vec<String> = root_libraries
            .into_iter()
            .filter(is_scannable_root)
            .map(|library| library.meta.id)
            .collect();
        let mut busy_root_ids = HashSet::new();

        let mut submissions = Vec::new();
        for root_library_id in &ordered_root_ids {
            match self.start_root_scan_cycle(root_library_id, RootScanTrigger::RescanAll)? {
                RootScanStartOutcome::Started(scan) => {
                    submissions.push(lianyin_share::structs::invoke::RootScanSubmission {
                        library_id: root_library_id.clone(),
                        scan,
                    })
                }
                RootScanStartOutcome::Busy => {
                    busy_root_ids.insert(root_library_id.clone());
                }
            }
        }

        let mut result = partition_root_scan_targets(ordered_root_ids, busy_root_ids);
        result.submissions = submissions;
        Ok(result)
    }

    /// 添加新的音乐库
    ///
    /// # 参数
    ///
    /// - `params.folder_path` - 要添加的文件夹路径
    ///
    /// # 流程
    ///
    /// 1. 验证路径存在
    /// 2. 检查是否已存在相同路径的音乐库
    /// 3. 创建音乐库记录
    /// 4. 异步启动扫描任务
    ///
    /// # 错误
    ///
    /// - 路径不存在时返回错误
    /// - 已存在相同路径的音乐库时返回错误
    pub async fn add_library(&self, params: AddLibraryInvoke) -> Result<AddLibraryReturn> {
        let folder_path = params.folder_path;
        debug!(folder_path, "Received add_library request");

        let db = self.db.clone();
        let path = folder_path.clone();
        let valid = tokio::task::spawn_blocking(move || library_path::validate_library_root(&path, &db))
            .await?
            .inspect_err(|error| {
                warn!(stage = "validate_root", error = %error.root_cause(), "Add library failed");
            })?;
        let library_id = Uuid::now_v7().to_string();
        let mut library = Library::new(library_id.clone(), &valid.canonical)?;
        library.private.scan_policy.network_mount = params.network_mount;

        self.db
            .update_library(library_id.clone(), |_| Ok(library.clone()))
            .map_err(|e| {
                debug!(error = %e, "Error adding library folder");
                anyhow!("Error adding library folder: {}", e)
            })?;
        debug!(folder_path, "Library folder added successfully");
        self.scrape_scheduler.notify_library_watchers();

        let (initial_scan, scan) = self.scan_added_content(&library_id, None);
        Ok(AddLibraryReturn {
            msg: "Library folder added successfully".to_string(),
            library_id,
            initial_scan,
            scan,
        })
    }

    fn scan_added_content(
        &self,
        library_id: &str,
        paths: Option<scan::ScanHints>,
    ) -> (
        LibraryInitialScan,
        Option<lianyin_share::structs::invoke::LibraryScanSubmission>,
    ) {
        match self.start_root_scan_cycle_scoped(library_id, RootScanTrigger::AddedContent, paths) {
            Ok(RootScanStartOutcome::Started(scan)) => (LibraryInitialScan::Started, Some(scan)),
            Ok(RootScanStartOutcome::Busy) => (LibraryInitialScan::AlreadyRunning, None),
            Err(error) => {
                error!(library_id, %error, "Failed to schedule discovery after adding content");
                (LibraryInitialScan::StartFailed, None)
            }
        }
    }

    /// 移除音乐库
    ///
    /// # 参数
    ///
    /// - `params.id` - 要移除的音乐库 ID
    /// 仅退出库关系，保留目录资料和全部用户列表引用。
    ///
    /// SQLite 提交是成功点；共享删除通知为 best-effort，
    /// 失败不会把已提交的 `Removed` 改写为 Invoke error。
    ///
    /// # 错误
    ///
    pub async fn remove_library(&self, params: RemoveLibraryInvoke) -> Result<RemoveLibraryReturn> {
        use crate::db::RemoveLibraryStoreOutcome;
        let library_id = params.id.clone();
        debug!(library_id, "Received remove_library request");
        let target = lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(params.id.clone());
        let (outcome, views) = self.favorite_sync_runtime.retire_catalog_target(&target, || {
            let _write = self
                .scrape_scheduler
                .root_scans
                .lock()
                .expect("root scan registry poisoned");
            let outcome = self.db.remove_library_subtree_tx(&params.id)?;
            if let RemoveLibraryStoreOutcome::Removed(commit) = &outcome {
                for id in &commit.deleted_library_ids {
                    self.scrape_scheduler.forget_root_activity(id);
                }
            }
            let removed = matches!(outcome, RemoveLibraryStoreOutcome::Removed(_));
            Ok((outcome, removed))
        })?;
        for view in views {
            let _ = self
                .emit_sender
                .try_emit(lianyin_share::structs::emit::Emt::CatalogUpdateChanged(view));
        }
        match outcome {
            RemoveLibraryStoreOutcome::NotFound => Ok(RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound)),
            RemoveLibraryStoreOutcome::RootBusy => Ok(RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy)),
            RemoveLibraryStoreOutcome::Removed(commit) => {
                self.scrape_scheduler.notify_library_watchers();
                self.scrape_scheduler.notify_new_pending();
                if let Err(error) = self.db.remove_external_configuration(&library_id) {
                    tracing::warn!(%error,"removed external configuration cleanup failed");
                }
                self.publish_removed_libraries(commit).await;
                Ok(RemoveLibraryReturn::Removed)
            }
        }
    }

    pub(super) async fn publish_removed_libraries(&self, commit: crate::db::RemoveLibraryCommit) {
        // Publish the committed local effect before any slow peer notification.
        self.emit_sender
            .catalog_scope_changed(lianyin_share::structs::emit::CatalogScopeChangedMsg {
                removed_library_ids: commit.deleted_library_ids,
                ..Default::default()
            })
            .await;
        // SQLite has already removed the local relationship. Upstream network
        // delivery is a best-effort effect, independent of downstream notices.
        if let Some(endpoint) = self.endpoint() {
            for upstream in commit.upstream_subscriptions {
                let endpoint = endpoint.clone();
                tokio::spawn(async move {
                    if let Err(error) = endpoint
                        .request_api()
                        .unsubscribe_content(
                            &upstream.endpoint_id,
                            lianyin_share::structs::sharing::SharedContentType::Library,
                            &upstream.library_id,
                        )
                        .await
                    {
                        tracing::debug!(%error, "removed library upstream unsubscribe unavailable");
                    }
                });
            }
        }
        for removed in commit.subscriber_notifications {
            self.notify_committed_subscribers(
                removed.subscriber_endpoint_ids,
                lianyin_share::structs::sharing::SharingNotification {
                    content_type: lianyin_share::structs::sharing::SharedContentType::Library,
                    content_id: removed.library_id,
                    action: lianyin_share::structs::sharing::SharingAction::Deleted,
                    updated_at: chrono::Utc::now(),
                    updated_data: None,
                },
            )
            .await;
        }
    }

    /// 重新扫描音乐库（增量模式）
    ///
    /// 触发对已有音乐库的增量扫描：跳过未修改的文件，处理新增/修改的文件，
    /// 缺失文件仅更新资源观察，不删除已采用目录资料。
    #[tracing::instrument(skip_all, fields(library_id = %params.id))]
    pub async fn rescan_library(
        &self,
        params: RescanLibraryInvoke,
    ) -> Result<lianyin_share::structs::invoke::RescanLibraryReturn> {
        let library_id = params.id;

        match self.start_root_scan_cycle(&library_id, RootScanTrigger::LegacyRescan)? {
            RootScanStartOutcome::Started(receipt) => Ok(receipt),
            RootScanStartOutcome::Busy => Err(anyhow!("Library is already being scanned or scraped")),
        }
    }

    fn local_library_source(
        &self,
        params: &PlayLibraryInvoke,
    ) -> Result<(SourceType, serde_json::Value, String, Vec<CatalogTrackRef>)> {
        anyhow::ensure!(
            params.remote_context.is_none(),
            "远程音乐库播放请求缺少 complete descriptor"
        );
        let library = self
            .db
            .get_current_list_library(Some(vec![params.library_id.clone()]), &ParentFilter::Any)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Library with ID {} not found", params.library_id))?;
        let ids = if !params.music_ids.is_empty() {
            params.music_ids.iter().cloned().map(Into::into).collect()
        } else {
            self.db.resolve_complete_source_tracks(
                &lianyin_share::structs::invoke::CompleteSourceDescriptor::Library {
                    library_id: params.library_id.clone(),
                    include_children: params.include_children,
                    play_scope: LibraryPlayScope::Directory,
                    sort: SourceSortDescriptor {
                        field: Default::default(),
                        order: Default::default(),
                    },
                    visible_music_ids_hint: Vec::new(),
                },
            )?
        };
        anyhow::ensure!(!ids.is_empty(), "No music found in library {}", params.library_id);
        Ok((
            SourceType::Library,
            serde_json::json!({
                "library_id": params.library_id,
                "include_children": params.include_children,
                "play_scope": "directory",
            }),
            queue_name_for_library_scope(&library.meta.name, LibraryPlayScope::Directory),
            ids,
        ))
    }

    /// Complete source capture after remote admission; the GUI binding is irrelevant.
    pub(super) async fn collect_library_selection_content(
        &self,
        params: &PlayLibraryInvoke,
    ) -> Result<(
        String,
        ZoneQueueSubmission,
        usize,
        lianyin_share::structs::zone_control::ZoneQueueSource,
    )> {
        use lianyin_share::structs::zone_control::ZoneQueueSource;
        let (source_type, source_filter, name, music_ids) = if let Some(descriptor) = &params.source_descriptor {
            self.collect_complete_source_music(descriptor).await?
        } else {
            self.local_library_source(params)?
        };
        let source = ZoneQueueSource::from_scope(
            self.local_endpoint_id().parse()?,
            source_type,
            source_filter,
            crate::handler::playlist::SourceQueueReusePolicy::SameMembers,
        )?;
        Ok((name, self.prepare_zone_tracks(music_ids)?, 0, source))
    }

    pub(crate) async fn prepare_play_library(&self, params: PlayLibraryInvoke) -> Result<()> {
        debug!(library_id = %params.library_id, include_children = params.include_children, remote = ?params.remote_context, "Received play_library request");
        let current_zone_id = self
            .require_control_authority_for_playback_action(&params.guard.target.zone_id, "play")
            .await?;
        let (music_list, publication_permit) = if let Some(descriptor) = &params.source_descriptor {
            self.materialize_complete_source_queue(&current_zone_id, descriptor)
                .await?
        } else {
            let (source_type, source_filter, name, music_ids) = self.local_library_source(&params)?;
            self.reuse_or_create_source_queue(
                &current_zone_id,
                name,
                source_type,
                source_filter,
                &self.prepare_zone_tracks(music_ids)?,
                SourceQueueReusePolicy::SameMembers,
            )
            .await?
        };
        anyhow::ensure!(
            !self.get_or_materialize_queue_snapshot_ids(&music_list)?.is_empty(),
            "No music found in library {}",
            params.library_id
        );
        let queue_id = music_list.id.clone();

        debug!(
            zone_id = %current_zone_id,
            "Loading MusicList to zone"
        );

        self.queue_working_order_runtime
            .set_workspace_current_queue_for_selection(
                current_zone_id.clone(),
                music_list.id.clone(),
                self.music_player_controller.selection_guard(),
            )
            .await?;
        self.persist_zone_workspace_state(current_zone_id.as_str()).await?;
        let queue_entries = self
            .ordered_entries_for_view(
                &music_list.id,
                lianyin_share::structs::playlist_order::ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            )
            .await?;
        let start_music_id = queue_entries.first().map(|entry| entry.music.id.clone());
        let start_play_cursor =
            queue_entries
                .first()
                .map(|entry| lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                    entry_id: entry.entry_id.clone(),
                });
        self.load_queue_playlist_order_into_zone(
            current_zone_id.as_str(),
            music_list,
            &queue_entries,
            start_music_id,
            start_play_cursor,
            publication_permit,
        )
        .await?;
        self.play_with_operation_gate(current_zone_id.clone(), PreciseGrantEntryPoint::LibraryPlay)
            .await?;

        let mut publication_permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue_id)
            .await;
        self.best_effort_publish_queue_order_projection(&current_zone_id, &queue_id, &mut publication_permit)
            .await;

        debug!(%queue_id, "Library playback started on zone");
        Ok(())
    }

    pub(super) async fn fetch_remote_library_tracks(
        &self,
        endpoint_id: &str,
        library_id: &str,
        include_children: bool,
        sort: &SourceSortDescriptor,
    ) -> Result<Vec<CatalogTrackRef>> {
        super::sharing::remote_library_read::ensure_supported_remote_library_sort(sort)?;
        self.check_permission(endpoint_id, Permissions::LIB_READ_META)?;
        self.check_permission(endpoint_id, Permissions::LIB_READ_DETAIL)?;

        let mut scoped_library_ids = vec![library_id.to_string()];
        if include_children {
            let api = self.endpoint_or_err()?.request_api();
            let mut pending = VecDeque::from([library_id.to_string()]);
            while let Some(parent_id) = pending.pop_front() {
                let child_libraries = api
                    .get_catalog_library_children(
                        endpoint_id,
                        parent_id,
                        crate::endpoint_server::RequestKind::UserDirectedRead,
                    )
                    .await?;
                for child in child_libraries {
                    if child.stats.children_count != 0 {
                        pending.push_back(child.meta.id.clone());
                    }
                    scoped_library_ids.push(child.meta.id);
                }
            }
        }

        let mut ordered_music_refs = Vec::new();
        let mut seen = HashSet::new();
        for scoped_library_id in scoped_library_ids {
            let page_music_refs = self
                .fetch_remote_library_music_ids(endpoint_id, &scoped_library_id, sort, include_children)
                .await?;
            for music_ref in page_music_refs {
                if seen.insert(music_ref.position.ok_or_else(|| music_ref.track.music_id.clone())) {
                    ordered_music_refs.push(music_ref);
                }
            }
        }

        use lianyin_share::structs::music_list::{SortField, SortOrder};
        if include_children && sort.field == SortField::DateAdded {
            ordered_music_refs.sort_by(|left, right| left.remote_id.cmp(&right.remote_id));
            if sort.order == SortOrder::Desc {
                ordered_music_refs.reverse();
            }
        }
        let tracks = ordered_music_refs.into_iter().map(|m| m.track).collect::<Vec<_>>();
        if include_children
            && matches!(
                sort.field,
                SortField::Title
                    | SortField::Artist
                    | SortField::Album
                    | SortField::Year
                    | SortField::Duration
                    | SortField::Genre
                    | SortField::ArtistLetter
            )
        {
            return self.db.order_catalog_tracks(&tracks, &sort.field, &sort.order);
        }
        Ok(tracks)
    }

    async fn fetch_remote_library_music_ids(
        &self,
        endpoint_id: &str,
        library_id: &str,
        sort: &SourceSortDescriptor,
        single_batch: bool,
    ) -> Result<Vec<ResolvedRemoteMusicRef>> {
        let request_limit = if single_batch {
            REMOTE_ALL_SUBTREE_MATERIALIZE_LIMIT
        } else {
            200
        };
        if single_batch {
            info!(
                endpoint_id = %endpoint_id,
                library_id = %library_id,
                limit = request_limit,
                sort_field = ?sort.field,
                sort_order = ?sort.order,
                "remote allsubtree materialization requesting single library music batch"
            );
        }
        let mut cursor = None;
        let mut ordered_music_refs = Vec::new();

        loop {
            let page = self
                .endpoint_or_err()?
                .request_api()
                .get_library_musics(
                    endpoint_id,
                    GetLibraryMusicsQuery {
                        personal: false,
                        library_id: library_id.to_string(),
                        cursor: cursor.clone(),
                        limit: request_limit,
                        sort_by: sort.field,
                        sort_order: sort.order,
                        has_file: false,
                        include_total: cursor.is_none(),
                    },
                )
                .await?;

            if single_batch {
                info!(
                    endpoint_id = %endpoint_id,
                    library_id = %library_id,
                    count = page.items.len(),
                    total = page.total,
                    has_more = page.has_more,
                    returned_next_cursor = page.next_cursor.is_some(),
                    "remote allsubtree materialization received library music batch"
                );
            }

            if !page.items.is_empty() {
                let localized = super::remote_music::localize_page(&self.db, endpoint_id, &page.items)?;
                anyhow::ensure!(
                    localized.local_music_ids.len() == page.items.len(),
                    "remote page localization returned an incomplete ordered mapping"
                );
                for row in self.db.project_catalog_response(page.items, &localized.admitted)? {
                    ordered_music_refs.push(ResolvedRemoteMusicRef {
                        track: CatalogTrackRef {
                            music_id: localized.local_music_ids[row.slot].clone(),
                            member_id: row.meta.selection.map(|s| s.member_id),
                        },
                        position: row.position,
                        remote_id: row.meta.id,
                    });
                }
                if !localized.updated_metas.is_empty() {
                    self.scrape_scheduler
                        .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                            metas: localized.updated_metas,
                            redirects: localized.identity_redirects,
                            ..Default::default()
                        })
                        .await;
                }
            }

            if !page.has_more {
                break;
            }

            if single_batch {
                warn!(
                    endpoint_id = %endpoint_id,
                    library_id = %library_id,
                    limit = request_limit,
                    returned_next_cursor = page.next_cursor.is_some(),
                    "remote allsubtree materialization still paginated after max-limit request; continuing with cursor"
                );
            }

            cursor = page.next_cursor;
        }

        if single_batch {
            info!(
                endpoint_id = %endpoint_id,
                library_id = %library_id,
                resolved_count = ordered_music_refs.len(),
                "remote allsubtree materialization resolved library music ids"
            );
        }

        Ok(ordered_music_refs)
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::player_state::ZoneControlAuthorityState;

    use super::Handler;

    #[test]
    fn play_library_requires_same_authority_as_playback_actions() {
        let authority = ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-authority".to_string()),
        };

        assert_eq!(
            Handler::resolve_playback_action_authority(
                &authority,
                "zone-requested",
                "play",
                crate::test_harness::zone_target("").host_endpoint_id
            )
            .unwrap(),
            "zone-authority"
        );

        let frozen = ZoneControlAuthorityState::Frozen { last_target: None };
        let error = Handler::resolve_playback_action_authority(
            &frozen,
            "zone-requested",
            "play",
            crate::test_harness::zone_target("").host_endpoint_id,
        )
        .unwrap_err();
        assert!(error.to_string().contains("without a last zone"));
    }
}
