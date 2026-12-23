//! T2: production scan/update -> scoped DB refs -> auxiliary media/HTTP -> files/Emit.
//! A helper-only test would miss the unchanged Completed scan and external task handoffs.
//! All audio/artwork is synthetic; actors are device-free, HTTP binds loopback port 0.
use crate::{
    db::AppDb,
    device_access::DeviceAccessCoordinator,
    emit_sender::EmitSender,
    external_source::tests::ProtocolFixture,
    handler::{
        Handler, NetworkRuntimeCell, QueueWorkingOrderRuntime, RemoteLibraryReadRuntime,
        cover_download::CoverDownloadManager, new_lyrics_auth_epoch_runtime, relay::RemoteStreamRelayStore,
        scrape::ScrapeScheduler,
    },
    music_player::HermeticPlaybackFixture,
    pending_requests::PendingRequestStore,
};
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView},
    emit::Emt,
    external_source::ExternalSourceKind,
    invoke::{EnsureCoversInvoke, RescanLibraryInvoke, StartCatalogUpdateInvoke},
    library::Library,
    music::{MusicId, ScrapeStatus},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

struct Context {
    handler: Handler,
    events: UnboundedReceiver<Emt>,
    playback: HermeticPlaybackFixture,
    dir: tempfile::TempDir,
}

fn cover_profile() -> tempfile::TempDir {
    // Nextest runs each test in a separate process. Select one profile before
    // any path access; several Contexts in that test share its lifetime.
    let profile = tempfile::tempdir().unwrap();
    lianyin_share::initialize_data_dir(Some(profile.path().to_owned())).unwrap();
    profile
}

impl Context {
    async fn new(profile: &Path) -> Self {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            lianyin_share::covers_dir().starts_with(dunce::canonicalize(profile).unwrap()),
            "cover paths must resolve inside this test's profile before any work starts"
        );
        let db = AppDb::new_for_test(&dir.path().join("data")).unwrap();
        let (tx, events) = unbounded_channel();
        let emit = Arc::new(EmitSender { emt_tx: tx });
        let playback = HermeticPlaybackFixture::spawn().await.unwrap();
        let handler = Handler::new(
            db.clone(),
            None,
            NetworkRuntimeCell::disabled(),
            "scan-artwork-fixture".into(),
            0,
            emit.clone(),
            playback.controller(),
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            ScrapeScheduler::disabled_for_tests(db, emit.clone()),
            Arc::new(CoverDownloadManager::new(emit)),
            RemoteLibraryReadRuntime::default(),
            new_lyrics_auth_epoch_runtime(),
        );
        Self {
            handler,
            events,
            playback,
            dir,
        }
    }

    fn drain(&mut self) {
        while self.events.try_recv().is_ok() {}
    }

    async fn obtained_cover(&mut self, id: &MusicId) -> CoverArtifact {
        self.handler
            .ensure_covers(EnsureCoversInvoke {
                music_ids: vec![id.clone()],
                manual: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let hash = self
            .handler
            .db
            .get_music_file_detail(id)
            .unwrap()
            .unwrap()
            .meta
            .cover_hash;
        assert!(!hash.is_empty());
        let artifact = CoverArtifact::new(hash);
        assert!(artifact.path.is_file());
        self.drain();
        artifact
    }

    async fn update(&mut self, root: &str) -> CatalogUpdateView {
        let started = self
            .handler
            .start_catalog_update(StartCatalogUpdateInvoke {
                target: CatalogUpdateTarget::Library(root.to_owned()),
                request_id: uuid::Uuid::now_v7().to_string(),
            })
            .await
            .unwrap();
        self.wait_update(&started.operation_id).await
    }

    async fn wait_update(&mut self, operation_id: &str) -> CatalogUpdateView {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Emt::CatalogUpdateChanged(view) = self.events.recv().await.unwrap()
                    && view.operation_id == operation_id
                    && matches!(view.phase, CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted)
                {
                    return view;
                }
            }
        })
        .await
        .expect("external update must settle before artwork acquisition")
    }

    async fn repaired(&mut self, hash: &str) -> bool {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Emt::RemoteCoversDownloaded(result) = self.events.recv().await.unwrap()
                    && result.settled_hashes.iter().any(|settled| settled == hash)
                {
                    return result.cover_hashes.iter().any(|obtained| obtained == hash);
                }
            }
        })
        .await
        .expect("scan artwork attempt must notify its consumers")
    }

    async fn close(self) {
        self.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
        self.playback.shutdown().await.unwrap();
    }
}

struct CoverArtifact {
    hash: String,
    path: PathBuf,
}
impl CoverArtifact {
    fn new(hash: String) -> Self {
        let root = lianyin_share::covers_dir();
        let path = root.join(&hash[..3]).join(format!("{hash}.webp"));
        Self { hash, path }
    }
}
impl Drop for CoverArtifact {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// Generated 1x1 RGB PNGs: PNG chunks + zlib.compress([0,r,g,b]); no real media.
const LOCAL_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83,
    222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 80, 13, 58, 8, 0, 1, 216, 1, 57, 245, 8, 91, 151, 0, 0, 0, 0, 73,
    69, 78, 68, 174, 66, 96, 130,
];
const NAVIDROME_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83,
    222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 216, 31, 34, 15, 0, 3, 8, 1, 51, 152, 122, 57, 34, 0, 0, 0, 0, 73,
    69, 78, 68, 174, 66, 96, 130,
];
const WEBDAV_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83,
    222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 48, 221, 95, 0, 0, 2, 145, 1, 101, 149, 136, 73, 126, 0, 0, 0, 0,
    73, 69, 78, 68, 174, 66, 96, 130,
];
const DISABLED_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83,
    222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 240, 215, 90, 11, 0, 1, 242, 1, 39, 68, 134, 115, 177, 0, 0, 0, 0,
    73, 69, 78, 68, 174, 66, 96, 130,
];

fn flac(png: &[u8]) -> Vec<u8> {
    crate::handler::scrape::metadata_refresh_tests::refresh_flac_fixture("Embedded title", "", png)
}

#[tokio::test]
async fn webdav_scan_cover_reuses_existing_ranges() {
    let profile = cover_profile();
    let fixture = ProtocolFixture::with_bytes(ExternalSourceKind::WebDav, flac(WEBDAV_PNG)).await;
    let mut compare = Vec::new();
    for automatic in [false, true] {
        let mut ctx = Context::new(profile.path()).await;
        let resource = fixture.admit(&ctx.handler.db, "same-read").await;
        ctx.handler
            .db
            .update_backend_settings(|settings| {
                settings.automatic_auxiliary_fetch = automatic;
                Ok(())
            })
            .unwrap();
        fixture.ranges.lock().unwrap().clear();
        fixture.requests.lock().unwrap().clear();
        assert_eq!(ctx.update("same-read").await.counts.failed, 0);
        let stored = ctx
            .handler
            .db
            .get_music_file_detail(&resource.music_id)
            .unwrap()
            .unwrap()
            .meta
            .cover_hash;
        if automatic {
            let hash = if stored.is_empty() {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        if let Emt::MusicMetadataUpdated(event) = ctx.events.recv().await.unwrap()
                            && event.covers_only
                            && let Some(meta) = event.metas.iter().find(|meta| meta.id == resource.music_id)
                        {
                            break meta.cover_hash.clone();
                        }
                    }
                })
                .await
                .unwrap()
            } else {
                stored
            };
            let expected = lianyin_media::metadata::convert_cover_to_webp(WEBDAV_PNG).unwrap();
            assert_eq!(lianyin_share::load_cover_from_disk(&hash).unwrap(), expected);
        } else {
            assert!(stored.is_empty());
        }
        ctx.close().await;
        compare.push((
            fixture.ranges.lock().unwrap().clone(),
            fixture.requests.lock().unwrap().clone(),
        ));
    }
    assert!(!compare[0].0.is_empty());
    assert_eq!(
        compare[0], compare[1],
        "staging a cover must not add or widen WebDAV reads"
    );
}

#[tokio::test]
async fn scan_repairs_missing_completed_artwork_without_metadata_requeue_and_retries_failed_source() {
    let profile = cover_profile();
    let mut ctx = Context::new(profile.path()).await;
    let root_path = ctx.dir.path().join("music");
    let child_path = root_path.join("disc");
    fs::create_dir_all(&child_path).unwrap();
    let root = Library::new("artwork-root".into(), &root_path).unwrap();
    let mut child = Library::new("artwork-child".into(), &child_path).unwrap();
    child.parent_id = Some(root.meta.id.clone());
    ctx.handler.db.create_library(&root).unwrap();
    ctx.handler.db.create_library(&child).unwrap();
    let path = child_path.join("track.flac");
    let original = flac(LOCAL_PNG);
    fs::write(&path, &original).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
    let mut track = lianyin_media::get_basic_music_info(&path).unwrap();
    track.private.library_id = Some(child.meta.id);
    ctx.handler
        .db
        .observe_local_resources(&[(track.clone(), version)])
        .unwrap();
    let artifact = ctx.obtained_cover(&track.meta.id).await;
    track = ctx.handler.db.get_music_file_detail(&track.meta.id).unwrap().unwrap();
    track.meta.title = "User adopted title".into();
    ctx.handler.db.update_music(track.clone()).unwrap();
    ctx.handler
        .db
        .update_music_scrape_status(track.meta.id.as_str(), &ScrapeStatus::Completed)
        .unwrap();
    ctx.handler
        .db
        .update_backend_settings(|settings| {
            settings.automatic_auxiliary_fetch = false;
            Ok(())
        })
        .unwrap();
    let before = ctx
        .handler
        .db
        .find_music_scan_entry_by_local_path(&path)
        .unwrap()
        .unwrap();
    let cover_modified = fs::metadata(&artifact.path).unwrap().modified().unwrap();
    ctx.handler
        .scan_library(
            root.meta.id.clone(),
            ctx.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id),
        )
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(&artifact.path).unwrap().modified().unwrap(),
        cover_modified
    );
    while let Ok(event) = ctx.events.try_recv() {
        assert!(!matches!(event, Emt::RemoteCoversDownloaded(_)));
    }

    let sibling_path = root_path.join("other-disc");
    fs::create_dir(&sibling_path).unwrap();
    let mut sibling = Library::new("unaffected-artwork".into(), &sibling_path).unwrap();
    sibling.parent_id = Some(root.meta.id.clone());
    ctx.handler.db.create_library(&sibling).unwrap();
    let sibling_audio = sibling_path.join("other.flac");
    fs::write(&sibling_audio, flac(WEBDAV_PNG)).unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&sibling_audio).unwrap()).unwrap();
    let mut sibling_track = lianyin_media::get_basic_music_info(&sibling_audio).unwrap();
    sibling_track.private.library_id = Some(sibling.meta.id);
    ctx.handler
        .db
        .observe_local_resources(&[(sibling_track.clone(), version)])
        .unwrap();
    let sibling_cover = ctx.obtained_cover(&sibling_track.meta.id).await;
    ctx.handler
        .db
        .update_music_scrape_status(sibling_track.meta.id.as_str(), &ScrapeStatus::Completed)
        .unwrap();

    fs::remove_file(&artifact.path).unwrap();
    fs::remove_file(&sibling_cover.path).unwrap();
    ctx.handler
        .scan_library_scoped(
            root.meta.id.clone(),
            ctx.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id),
            Some([path.clone()].into_iter().collect()),
        )
        .await
        .unwrap();
    assert!(ctx.repaired(&artifact.hash).await);
    assert!(artifact.path.is_file());
    assert!(!sibling_cover.path.exists(), "an unrelated directory was not repaired");

    fs::remove_file(&artifact.path).unwrap();
    ctx.handler
        .rescan_library(RescanLibraryInvoke {
            id: root.meta.id.clone(),
        })
        .await
        .unwrap();
    assert!(ctx.repaired(&artifact.hash).await);
    assert!(lianyin_share::load_cover_from_disk(&artifact.hash).is_some());
    let retained = ctx.handler.db.get_music_file_detail(&track.meta.id).unwrap().unwrap();
    assert_eq!(retained.meta.title, "User adopted title");
    assert_eq!(retained.meta.cover_hash, artifact.hash);
    assert_eq!(retained.meta.content_key, track.meta.content_key);
    assert_eq!(retained.private.scrape_status, ScrapeStatus::Completed);
    assert_eq!(
        ctx.handler
            .db
            .find_music_scan_entry_by_local_path(&path)
            .unwrap()
            .unwrap()
            .observation,
        before.observation
    );

    // Same observed audio version, now unreadable by the media parser. Inventory
    // must retain references rather than treat auxiliary failure as metadata loss.
    fs::write(&path, vec![0; original.len()]).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    fs::remove_file(&artifact.path).unwrap();
    ctx.drain();
    ctx.handler
        .scan_library(
            root.meta.id.clone(),
            ctx.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id),
        )
        .await
        .unwrap();
    assert!(!ctx.repaired(&artifact.hash).await);
    assert!(!artifact.path.exists());
    assert!(
        sibling_cover.path.is_file(),
        "an entire-root rescan repairs other directories"
    );
    assert_eq!(
        ctx.handler
            .db
            .get_music_file_detail(&track.meta.id)
            .unwrap()
            .unwrap()
            .meta,
        retained.meta
    );
    fs::write(&path, original).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    ctx.handler
        .scan_library(
            root.meta.id.clone(),
            ctx.handler.scrape_scheduler.begin_accepted_scan(&root.meta.id),
        )
        .await
        .unwrap();
    assert!(ctx.repaired(&artifact.hash).await);
    ctx.close().await;
}

#[tokio::test]
async fn external_updates_repair_known_artwork_after_settlement_and_retry_without_changing_adoption() {
    let profile = cover_profile();
    for (kind, png) in [
        (ExternalSourceKind::Navidrome, NAVIDROME_PNG),
        (ExternalSourceKind::WebDav, WEBDAV_PNG),
    ] {
        let mut ctx = Context::new(profile.path()).await;
        let fixture = ProtocolFixture::with_artwork(kind, flac(png), png.to_vec()).await;
        let resource = fixture.admit(&ctx.handler.db, "external-artwork").await;
        assert_eq!(ctx.update("external-artwork").await.counts.failed, 0);
        let artifact = ctx.obtained_cover(&resource.music_id).await;
        let cover_modified = fs::metadata(&artifact.path).unwrap().modified().unwrap();
        let requests_before = fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("getCoverArt"))
            .count();
        assert_eq!(ctx.update("external-artwork").await.counts.failed, 0);
        // Joining the operation owner guarantees even the post-settlement check
        // has finished. Further repair attempts below use a fresh live context.
        ctx.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
        assert_eq!(
            fs::metadata(&artifact.path).unwrap().modified().unwrap(),
            cover_modified
        );
        assert_eq!(
            fixture
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, path, _)| path.contains("getCoverArt"))
                .count(),
            requests_before
        );
        let expected_hash = artifact.hash.clone();
        drop(artifact);
        ctx.close().await;

        let mut ctx = Context::new(profile.path()).await;
        let resource = fixture.admit(&ctx.handler.db, "external-artwork").await;
        fixture.listed_tracks.store(2, Ordering::SeqCst);
        assert_eq!(ctx.update("external-artwork").await.counts.failed, 0);
        let ids = ctx.handler.db.get_library_music_ids("external-artwork").unwrap();
        assert_eq!(ids.len(), 2);
        ctx.handler
            .ensure_covers(EnsureCoversInvoke {
                music_ids: ids,
                manual: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let artifact = ctx.obtained_cover(&resource.music_id).await;
        assert_eq!(expected_hash, artifact.hash);
        let before = ctx
            .handler
            .db
            .get_music_file_detail(&resource.music_id)
            .unwrap()
            .unwrap()
            .meta;
        fs::remove_file(&artifact.path).unwrap();
        fixture.partial.store(true, Ordering::SeqCst);
        ctx.update("external-artwork").await;
        assert!(!ctx.repaired(&artifact.hash).await);
        assert!(!artifact.path.exists());
        assert_eq!(
            ctx.handler
                .db
                .get_music_file_detail(&resource.music_id)
                .unwrap()
                .unwrap()
                .meta,
            before
        );
        fixture.partial.store(false, Ordering::SeqCst);
        let requests_before = fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("getCoverArt"))
            .count();
        assert_eq!(ctx.update("external-artwork").await.counts.failed, 0);
        assert!(ctx.repaired(&artifact.hash).await);
        if kind == ExternalSourceKind::Navidrome {
            assert_eq!(
                fixture
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, path, _)| path.contains("getCoverArt"))
                    .count(),
                requests_before + 1,
                "shared artwork needs one successful download"
            );
        }
        assert!(lianyin_share::load_cover_from_disk(&artifact.hash).is_some());
        assert_eq!(
            ctx.handler
                .db
                .get_music_file_detail(&resource.music_id)
                .unwrap()
                .unwrap()
                .meta,
            before
        );
        drop(artifact);
        ctx.close().await;
    }
}

#[tokio::test]
async fn external_update_keeps_unknown_and_disabled_artwork_on_demand() {
    let profile = cover_profile();
    let mut ctx = Context::new(profile.path()).await;
    let fixture = ProtocolFixture::new(ExternalSourceKind::Navidrome).await;
    let resource = fixture.admit(&ctx.handler.db, "on-demand-artwork").await;
    assert_eq!(ctx.update("on-demand-artwork").await.counts.failed, 0);
    ctx.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    assert!(
        ctx.handler
            .db
            .get_music_file_detail(&resource.music_id)
            .unwrap()
            .unwrap()
            .meta
            .cover_hash
            .is_empty()
    );
    assert!(
        fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, path, _)| !path.contains("getCoverArt") && !path.contains("download"))
    );
    ctx.close().await;

    let mut ctx = Context::new(profile.path()).await;
    let fixture =
        ProtocolFixture::with_artwork(ExternalSourceKind::Navidrome, flac(DISABLED_PNG), DISABLED_PNG.to_vec()).await;
    let resource = fixture.admit(&ctx.handler.db, "disabled-artwork").await;
    let artifact = ctx.obtained_cover(&resource.music_id).await;
    fs::remove_file(&artifact.path).unwrap();
    ctx.handler
        .db
        .update_backend_settings(|settings| {
            settings.automatic_auxiliary_fetch = false;
            Ok(())
        })
        .unwrap();
    let count = fixture.requests.lock().unwrap().len();
    assert_eq!(ctx.update("disabled-artwork").await.counts.failed, 0);
    ctx.handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    assert!(!artifact.path.exists());
    assert_eq!(
        ctx.handler
            .db
            .get_music_file_detail(&resource.music_id)
            .unwrap()
            .unwrap()
            .meta
            .cover_hash,
        artifact.hash
    );
    assert!(
        fixture.requests.lock().unwrap()[count..]
            .iter()
            .all(|(_, path, _)| !path.contains("getCoverArt") && !path.contains("download"))
    );
    ctx.close().await;
}

#[tokio::test]
async fn webdav_catalog_update_retry_preserves_members_until_the_root_is_observed_completely() {
    let profile = cover_profile();
    let mut ctx = Context::new(profile.path()).await;
    let fixture = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    fixture.admit(&ctx.handler.db, "retry-library").await;
    fixture.listed_tracks.store(2, Ordering::SeqCst);
    let initial = ctx.update("retry-library").await;
    assert!(initial.enumeration_complete && initial.counts.failed == 0);
    let ids = ctx.handler.db.get_library_music_ids("retry-library").unwrap();
    assert_eq!(ids.len(), 2);
    let queue = lianyin_share::structs::music_list::MusicList {
        id: "saved-queue".into(),
        ..Default::default()
    };
    ctx.handler.db.create_music_list(&queue).unwrap();
    ctx.handler.db.list_music_append(&queue.id, &ids).unwrap();
    let entries = ctx.handler.db.get_list_entry_ids(&queue.id).unwrap();
    // The root response sees one file and includes a failed child href.
    fixture.listed_tracks.store(1, Ordering::SeqCst);
    fixture.partial.store(true, Ordering::SeqCst);
    let partial = ctx.update("retry-library").await;
    assert!(!partial.enumeration_complete && partial.counts.failed > 0);
    assert_eq!(ctx.handler.db.get_library_music_ids("retry-library").unwrap(), ids);
    fixture.partial.store(false, Ordering::SeqCst);
    let retry = ctx
        .handler
        .retry_catalog_update(lianyin_share::structs::invoke::RetryCatalogUpdateInvoke {
            operation_id: partial.operation_id,
            request_id: "repair-enumeration".into(),
        })
        .await
        .unwrap();
    let done = ctx.wait_update(&retry.operation_id).await;
    assert!(!done.enumeration_complete && done.counts.failed == 0, "{done:?}");
    assert_eq!(ctx.handler.db.get_library_music_ids("retry-library").unwrap(), ids);
    let complete = ctx.update("retry-library").await;
    assert!(complete.enumeration_complete && complete.counts.failed == 0);
    assert_eq!(ctx.handler.db.get_library_music_ids("retry-library").unwrap().len(), 1);
    assert_eq!(ctx.handler.db.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(ctx.handler.db.get_list_music(ids).unwrap().len(), 2);
    ctx.close().await;
}
