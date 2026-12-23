use lianyin_share::structs::{
    library::Library,
    music::{Music, MusicMeta, MusicPrivate, ScrapeStatus},
    sharing::MusicOrigin,
};
use std::fs;

#[tokio::test]
async fn catalog_resource_scan_hash_convergence_reuses_persisted_identity() {
    // T2: scan-produced observations must reach the real scheduler and converge
    // without delaying explicit reads or replacing sequence entries. Decoder
    // output and saved-descriptor reopen are covered by the local-read tests.
    use crate::{db::AppDb, emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use lianyin_share::structs::{
        music::MusicId,
        music_list::{MusicList, SortField, SortOrder},
        player_state::QueuePlaybackState,
    };
    use std::{sync::Arc, time::Duration};

    let ScanFixture { _dir: dir, db, root } = ScanFixture::new();
    let paths = ["first.wav", "second.wav"].map(|name| std::path::Path::new(&root.meta.path).join(name));
    // One mono PCM sample; both positions contain the same complete file.
    let wav = b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x44\xac\x00\x00\x88\x58\x01\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00";
    fs::write(&paths[0], wav).unwrap();
    fs::copy(&paths[0], &paths[1]).unwrap();
    assert_eq!(
        super::scan_files(&db, &root, "scan-worker-fixture", &mut Default::default())
            .await
            .unwrap(),
        2
    );
    let mut ids = Vec::<MusicId>::new();
    for path in &paths {
        let entry = db.find_music_scan_entry_by_local_path(path).unwrap().unwrap();
        let id = entry.music_id.parse().unwrap();
        let source = crate::music_player::local_resource::resolve_local_source(db.clone(), id, Default::default())
            .await
            .unwrap()
            .expect("scanned file must open before background hashing");
        let crate::music_player::types::LoadSource::LocalFile {
            resource: Some(identity),
            ..
        } = source
        else {
            panic!("scan must create an explicit local resource");
        };
        assert_eq!(identity.instance_id, entry.observation.instance_id);
        assert!(identity.content_key.is_none());
        ids.push(identity.requested_music_id);
    }
    assert_ne!(ids[0], ids[1]);
    let page = || db.query_library_musics(&root.meta.id, None, 10, &SortField::Title, &SortOrder::Asc, true, true);
    assert_eq!(page().unwrap().total, 2, "both unhashed files are already listed");
    let queue = MusicList {
        id: "scan-worker-queue".into(),
        ..Default::default()
    };
    db.create_music_list(&queue).unwrap();
    let original_ids = vec![ids[0].clone(), ids[1].clone(), ids[0].clone()];
    db.list_music_append(&queue.id, &original_ids).unwrap();
    let entries = db.get_list_entry_ids(&queue.id).unwrap();
    let cursor = QueuePlaybackState {
        queue_id: queue.id.clone(),
        current_entry_id: Some(entries[1].clone()),
        last_entry_id: Some(entries[2].clone()),
        ..Default::default()
    };
    db.upsert_queue_playback_state(&cursor).unwrap();

    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let scheduler = ScrapeScheduler::new(db.clone(), Arc::new(EmitSender { emt_tx: tx }), shutdown.clone(), None);
    scheduler.prepare().await.unwrap();
    let mut workers = scheduler.start_workers();
    let completed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let candidates = db.resolve_music_resources(&ids[0])?;
            let effective = db.resolve_music_identity(&ids[0])?;
            if let Some(key) = candidates.first().and_then(|candidate| candidate.content_key.clone())
                && candidates.len() == 2
                && candidates
                    .iter()
                    .all(|candidate| candidate.content_key.as_ref() == Some(&key))
                && effective.is_some()
                && effective == db.resolve_music_identity(&ids[1])?
                && db.is_scrape_queue_empty()?
            {
                return Ok::<_, anyhow::Error>((effective.unwrap(), key));
            }
            // Metadata events can arrive before hash confirmation. They only
            // wake this check; durable resource/identity state proves readiness.
            tokio::select! {
                event = events.recv() => {
                    event.ok_or_else(|| anyhow::anyhow!("scheduler closed before convergence"))?;
                }
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
    })
    .await;
    shutdown.cancel();
    let joined = tokio::time::timeout(
        Duration::from_secs(3),
        futures_util::future::join_all(workers.iter_mut()),
    )
    .await;
    if joined.is_err() {
        for worker in &workers {
            worker.abort();
        }
        let _ = futures_util::future::join_all(workers).await;
        panic!("scan workers must stop before reopening the database");
    }
    assert!(joined.unwrap().into_iter().all(|result| result.is_ok()));
    let (effective, key) = completed
        .expect("scan observations must reach the background worker")
        .unwrap();
    assert_eq!(page().unwrap().total, 1);
    assert_eq!(db.get_list_music_ids(&queue.id).unwrap(), original_ids);
    assert_eq!(db.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(db.get_queue_playback_state(&queue.id).unwrap(), Some(cursor.clone()));
    drop(scheduler);
    drop(db);

    let reopened = AppDb::new_for_test(dir.path()).unwrap();
    for id in &ids {
        assert_eq!(reopened.resolve_music_identity(id).unwrap(), Some(effective.clone()));
        let candidates = reopened.resolve_music_resources(id).unwrap();
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.content_key.as_ref() == Some(&key))
        );
    }
    assert_eq!(reopened.get_list_music_ids(&queue.id).unwrap(), original_ids);
    assert_eq!(reopened.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(reopened.get_queue_playback_state(&queue.id).unwrap(), Some(cursor));
    assert!(reopened.claim_next_resource_hash().unwrap().is_none());
}

#[tokio::test]
async fn catalog_resource_scan_tracks_precise_versions_without_overwriting_adopted_metadata() {
    use std::time::{Duration, UNIX_EPOCH};
    let fixture = ScanFixture::new();
    let track = fixture.track(&fixture.root, "precise.mp3");
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&track.private.local_path)
        .unwrap();
    file.set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::new(42, 100_000_000)))
        .unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let path = std::path::Path::new(&track.private.local_path);
    let first = fixture.db.find_music_scan_entry_by_local_path(path).unwrap().unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(path).unwrap()).unwrap();
    assert_eq!(
        first.observation.file_version, version,
        "discovery must commit the actual nanosecond observation"
    );
    assert_eq!(
        super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(path)
            .unwrap()
            .unwrap()
            .observation,
        first.observation
    );

    file.set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::new(42, 900_000_000)))
        .unwrap();
    let updated_version = lianyin_media::file_identity::resource_file_version(&fs::metadata(path).unwrap()).unwrap();
    assert_ne!(
        updated_version, version,
        "fixture filesystem must preserve subsecond timestamps"
    );
    assert_eq!(
        updated_version.modified_ns.unwrap() / 1_000_000_000,
        version.modified_ns.unwrap() / 1_000_000_000
    );
    assert_eq!(
        super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
            .await
            .unwrap(),
        1,
        "same-second changes must be observed"
    );
    let changed = fixture.db.find_music_scan_entry_by_local_path(path).unwrap().unwrap();
    assert_eq!(changed.observation.instance_id, first.observation.instance_id);
    assert!(changed.observation.revision > first.observation.revision);
    let retained = fixture.db.get_music_file_detail(&track.meta.id).unwrap().unwrap();
    assert_eq!(retained.meta.title, "Preserved title");
    assert_eq!(retained.private.scrape_status, ScrapeStatus::Pending);
}

#[tokio::test]
async fn catalog_resource_scan_confirmed_missing_copy_invalidates_old_work_and_keeps_references() {
    use lianyin_share::structs::resource::{FileContentKey, ResourceContentConfirmation};
    let fixture = ScanFixture::new();
    let path = std::path::Path::new(&fixture.root.meta.path).join("empty.mp3");
    fs::write(&path, []).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let entry = fixture.db.find_music_scan_entry_by_local_path(&path).unwrap().unwrap();
    let id = entry.music_id.parse().unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    assert!(matches!(
        fixture.db.confirm_resource_content(entry.observation, &key).unwrap(),
        ResourceContentConfirmation::Confirmed { .. }
    ));
    let retained = fixture.db.get_music_file_detail(&id).unwrap().unwrap();
    assert_eq!(retained.meta.content_key.as_ref(), Some(&key));
    fs::remove_file(&path).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    assert_eq!(
        fixture.db.confirm_resource_content(entry.observation, &key).unwrap(),
        ResourceContentConfirmation::StaleObservation,
        "a missing physical copy cannot install an old worker result"
    );
    let after = fixture.db.get_music_file_detail(&id).unwrap().unwrap();
    assert_eq!(after.meta, retained.meta);
    assert_eq!(after.private.play_count, retained.private.play_count);
    assert!(matches!(after.private.scrape_status, ScrapeStatus::Failed(_)));
    assert!(fixture.db.is_scrape_queue_empty().unwrap());
    use lianyin_share::structs::music_list::{SortField, SortOrder};
    let current = || {
        fixture
            .db
            .query_library_musics(
                &fixture.root.meta.id,
                None,
                10,
                &SortField::Title,
                &SortOrder::Asc,
                false,
                true,
            )
            .unwrap()
    };
    assert_eq!(current().total, 0, "confirmed missing is not current library content");
    fs::write(&path, []).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    assert_eq!(current().total, 1, "actual rescan restores the same retained entry");
    assert_eq!(current().items[0].id, id);
}

#[test]
fn music_rescan_size_change_refreshes_metadata() {
    assert_eq!(
        super::existing_music_scan_action(42, 42, 100, 101, Some("library-a"), Some("library-a")),
        super::ExistingMusicScanAction::RefreshMetadata
    );
}

#[test]
fn unchanged_scan_entries_only_rebind_when_library_changes() {
    assert_eq!(
        super::existing_music_scan_action(42, 42, 100, 100, Some("library-a"), Some("library-a")),
        super::ExistingMusicScanAction::Skip
    );
    assert_eq!(
        super::existing_music_scan_action(42, 42, 100, 100, None, Some("library-a")),
        super::ExistingMusicScanAction::RebindAndSkip
    );
    assert_eq!(
        super::existing_music_scan_action(41, 42, 100, 100, None, Some("library-a")),
        super::ExistingMusicScanAction::RefreshMetadata
    );
}

#[tokio::test]
async fn t66_scan_reuses_finalize_promoted_record_when_reading_page() {
    let temp_dir = tempfile::tempdir().unwrap();
    let db = crate::db::AppDb::new_for_test(temp_dir.path()).unwrap();
    let root_path = temp_dir.path().join("root");
    fs::create_dir_all(&root_path).unwrap();

    let root = Library::new("root".to_string(), &root_path).unwrap();
    db.create_library(&root).unwrap();

    let file_path = root_path.join("hash-root.wav");
    fs::write(&file_path, b"wav").unwrap();

    let music = Music {
        meta: MusicMeta {
            id: lianyin_share::structs::music::MusicId::new(),
            hash: "hash-root".to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: lianyin_share::normalize_path(&file_path),
            library_id: Some(root.meta.id.clone()),
            origin: MusicOrigin::Local,
            scrape_status: ScrapeStatus::Pending,
            ..Default::default()
        },
        ..Default::default()
    };
    let music_id = music.meta.id.to_string();
    db.batch_insert_music(vec![music]).unwrap();

    let (result, _) = super::scan_files_scoped(
        db.clone(),
        root.clone(),
        None,
        tokio_util::sync::CancellationToken::new(),
        None,
        || {},
    )
    .await;
    result.unwrap();
    let resolved = db.find_music_scan_entry_by_local_path(&file_path).unwrap().unwrap();
    assert_eq!(db.get_all_music_ids().unwrap().len(), 1);

    assert_eq!(resolved.music_id, music_id);
    assert_eq!(resolved.library_id.as_deref(), Some(root.meta.id.as_str()));
}
// T2: the filesystem-to-AppDb handoff must preserve persisted sequence references.
// Neither a filesystem-only test nor a DB-only test can catch scan reconciliation deleting them.
struct ScanFixture {
    _dir: tempfile::TempDir,
    db: crate::db::AppDb,
    root: Library,
}

impl ScanFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(dir.path()).unwrap();
        let root_path = dir.path().join("root");
        fs::create_dir(&root_path).unwrap();
        let root = Library::new("scan-root".into(), &root_path).unwrap();
        db.create_library(&root).unwrap();
        Self { _dir: dir, db, root }
    }

    fn track(&self, library: &Library, name: &str) -> Music {
        let path = std::path::Path::new(&library.meta.path).join(name);
        fs::write(&path, b"phase-one-only").unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.title = "Preserved title".into();
        music.meta.origin_type = "Local".into();
        music.private.library_id = Some(library.meta.id.clone());
        music.private.scrape_status = ScrapeStatus::Completed;
        self.db.batch_insert_music(vec![music.clone()]).unwrap();
        music
    }
}

#[tokio::test]
async fn scoped_scan_reconciles_moved_subtree_without_walking_siblings() {
    use crate::handler::library::scan::ScanHints;
    use std::path::{Path, PathBuf};
    use tokio_util::sync::CancellationToken;

    let fixture = ScanFixture::new();
    let root = Path::new(&fixture.root.meta.path);
    let old = root.join("before");
    let new = root.join("after");
    let sibling = root.join("untouched");
    fs::create_dir_all(old.join("nested")).unwrap();
    fs::create_dir(&sibling).unwrap();
    fs::write(old.join("direct.wav"), b"initial one").unwrap();
    fs::write(old.join("nested/child.wav"), b"initial two").unwrap();
    let scan = |paths| {
        super::scan_files_scoped(
            fixture.db.clone(),
            fixture.root.clone(),
            paths,
            CancellationToken::new(),
            None,
            || {},
        )
    };
    scan(None).await.0.unwrap();
    let old_ids = fixture
        .db
        .get_library_music_ids_recursive(&fixture.root.meta.id)
        .unwrap();

    fs::rename(&old, &new).unwrap();
    fs::write(sibling.join("unobserved.wav"), b"unrelated").unwrap();
    let hints = ScanHints {
        subtrees: [old.clone(), new.clone(), new.join("nested")].into_iter().collect(),
        ..Default::default()
    };
    scan(Some(hints)).await.0.unwrap();
    let current = fixture
        .db
        .get_library_music_ids_recursive(&fixture.root.meta.id)
        .unwrap();
    assert_eq!(current.len(), 2);
    assert!(current.iter().all(|id| !old_ids.contains(id)));
    for old in old_ids {
        assert!(fixture.db.get_music_file_detail(&old).unwrap().is_some());
    }
    let observed = [new.join("direct.wav"), new.join("nested/child.wav")];
    assert!(
        observed
            .iter()
            .all(|path| fixture.db.find_music_scan_entry_by_local_path(path).unwrap().is_some())
    );
    assert!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(&PathBuf::from(sibling.join("unobserved.wav")))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn scan_missing_files_preserves_catalog_subtree_and_queue_references() {
    use lianyin_share::structs::{
        invoke::ParentFilter,
        music_list::{ListKind, MusicList},
        player_state::QueuePlaybackState,
    };
    let fixture = ScanFixture::new();
    let child_path = std::path::Path::new(&fixture.root.meta.path).join("album");
    fs::create_dir(&child_path).unwrap();
    let mut child = Library::new("scan-child".into(), &child_path).unwrap();
    child.parent_id = Some(fixture.root.meta.id.clone());
    fixture.db.create_library(&child).unwrap();
    let root_track = fixture.track(&fixture.root, "root.mp3");
    let child_track = fixture.track(&child, "child.mp3");
    let queue = MusicList {
        id: "scan-queue".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    fixture.db.create_music_list(&queue).unwrap();
    let expected_music = vec![
        root_track.meta.id.clone(),
        child_track.meta.id.clone(),
        root_track.meta.id.clone(),
    ];
    fixture.db.list_music_append(&queue.id, &expected_music).unwrap();
    let expected_entries = fixture.db.get_list_entry_ids(&queue.id).unwrap();
    let state = QueuePlaybackState {
        queue_id: queue.id.clone(),
        current_entry_id: Some(expected_entries[0].clone()),
        last_entry_id: Some(expected_entries[2].clone()),
        ..Default::default()
    };
    fixture.db.upsert_queue_playback_state(&state).unwrap();

    fs::remove_file(&root_track.private.local_path).unwrap();
    fs::remove_dir_all(&child_path).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();

    for track in [root_track, child_track] {
        let retained = fixture
            .db
            .get_music_file_detail(&track.meta.id)
            .unwrap()
            .expect("scan must retain adopted catalog data when a resource disappears");
        assert_eq!(retained, track);
    }
    assert_eq!(
        fixture
            .db
            .get_list_library(Some(vec![child.meta.id]), &ParentFilter::Any)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fixture.db.get_list_music_ids(&queue.id).unwrap(), expected_music);
    assert_eq!(fixture.db.get_list_entry_ids(&queue.id).unwrap(), expected_entries);
    assert_eq!(fixture.db.get_queue_playback_state(&queue.id).unwrap(), Some(state));
    let page = fixture
        .db
        .query_library_musics(
            "",
            None,
            10,
            &lianyin_share::structs::music_list::SortField::Title,
            &lianyin_share::structs::music_list::SortOrder::Asc,
            true,
            true,
        )
        .unwrap();
    assert_eq!(page.items.len(), 0, "confirmed missing locators leave the local filter");
    let catalog = fixture
        .db
        .query_library_musics(
            "",
            None,
            10,
            &lianyin_share::structs::music_list::SortField::Title,
            &lianyin_share::structs::music_list::SortOrder::Asc,
            false,
            true,
        )
        .unwrap();
    assert_eq!(catalog.total, 2, "adopted metadata remains in the full index");
}

// Baseline guard: an unavailable root already returned early; recovery must keep
// the same identity and reuse incremental requeue rather than introduce a new row.
#[tokio::test]
async fn scan_unavailable_root_and_restored_file_keep_original_identity() {
    let fixture = ScanFixture::new();
    let track = fixture.track(&fixture.root, "restored.mp3");
    fs::remove_dir_all(&fixture.root.meta.path).unwrap();
    assert!(
        super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
            .await
            .is_err()
    );
    assert!(fixture.db.get_music_file_detail(&track.meta.id).unwrap().is_some());
    assert_eq!(
        fixture.db.get_library_music_ids(&fixture.root.meta.id).unwrap(),
        vec![track.meta.id.clone()],
        "an unavailable configured root is not a confirmed empty source"
    );

    fs::create_dir(&fixture.root.meta.path).unwrap();
    fs::write(&track.private.local_path, b"changed-size-for-rescan").unwrap();
    assert_eq!(
        super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
            .await
            .unwrap(),
        1
    );
    let restored = fixture.db.get_music_file_detail(&track.meta.id).unwrap().unwrap();
    assert_eq!(fixture.db.get_all_music_ids().unwrap(), vec![track.meta.id]);
    assert_eq!(restored.meta.title, "Preserved title");
    assert_eq!(restored.private.library_id, Some(fixture.root.meta.id));
    assert_eq!(restored.private.scrape_status, ScrapeStatus::Pending);
}

#[tokio::test]
async fn incomplete_directory_preserves_old_data_and_commits_searchable_discoveries() {
    let fixture = ScanFixture::new();
    let failed_path = std::path::Path::new(&fixture.root.meta.path).join("unavailable");
    fs::create_dir(&failed_path).unwrap();
    let mut failed_library = Library::new("unavailable".into(), &failed_path).unwrap();
    failed_library.parent_id = Some(fixture.root.meta.id.clone());
    fixture.db.create_library(&failed_library).unwrap();
    let old = fixture.track(&failed_library, "retained.mp3");
    fs::remove_dir_all(&failed_path).unwrap();
    let new_path = std::path::Path::new(&fixture.root.meta.path).join("newtoken.mp3");
    fs::write(&new_path, b"phase-one-only").unwrap();
    let (result, changed) = super::scan_files_scoped(
        fixture.db.clone(),
        fixture.root.clone(),
        Some([new_path, failed_path.join("retained.mp3")].into_iter().collect()),
        tokio_util::sync::CancellationToken::new(),
        None,
        || {},
    )
    .await;
    assert!(result.is_err());
    assert!(
        changed.music_ids.is_empty(),
        "an unread directory cannot establish missing coverage"
    );
    assert_eq!(fixture.db.get_music_file_detail(&old.meta.id).unwrap(), Some(old));
    assert_eq!(fixture.db.search_musics("newtoken", 0, 10).unwrap().items.len(), 1);
    assert_eq!(fixture.db.get_all_music_ids().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_scan_batch_keeps_prior_commits_searchable_and_rolls_back_later_batch() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let fixture = ScanFixture::new();
    for index in 0..101 {
        let path = std::path::Path::new(&fixture.root.meta.path).join(format!("batchtoken{index:03}.mp3"));
        fs::write(path, b"phase-one-only").unwrap();
    }
    let injected = Arc::new(AtomicBool::new(false));
    let callback_db = fixture.db.clone();
    let (result, _) = super::scan_files_scoped(
        fixture.db.clone(),
        fixture.root.clone(),
        None,
        tokio_util::sync::CancellationToken::new(),
        None,
        move || {
            if !injected.swap(true, Ordering::Relaxed) {
                callback_db.drop_sqlite_table_for_test("catalog_object_member").unwrap();
            }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fixture.db.get_all_music_ids().unwrap().len(), 1);
    assert_eq!(fixture.db.search_musics("batchtoken", 0, 10).unwrap().items.len(), 1);
    assert_eq!(fixture.db.get_pending_scrape_music(200).unwrap().len(), 1);
}

// T2: actual discovery batches, scan settlement and metadata workers. The only
// injected boundary is the first real committed page receiving the stop request.
#[tokio::test]
async fn cli_release_local_scan_stop_preserves_commits_and_drains_workers() {
    use crate::{emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use std::{sync::Arc, time::Duration};
    use tokio_util::sync::CancellationToken;
    let fixture = ScanFixture::new();
    // Hand-constructed mono PCM samples; no user or third-party media.
    let wav = b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x44\xac\x00\x00\x88\x58\x01\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00";
    for index in 0..105u16 {
        let path = std::path::Path::new(&fixture.root.meta.path).join(format!("stop{index:03}.wav"));
        let mut bytes = wav.to_vec();
        bytes[44..46].copy_from_slice(&index.to_le_bytes());
        fs::write(path, bytes).unwrap();
    }
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let emit = Arc::new(EmitSender { emt_tx: tx });
    let scheduler = ScrapeScheduler::new(fixture.db.clone(), emit.clone(), shutdown.clone(), None);
    scheduler.prepare().await.unwrap();
    assert!(fixture.db.try_mark_root_scan_started(&fixture.root.meta.id).unwrap());
    let id = scheduler.begin_accepted_scan(&fixture.root.meta.id);
    let cancellation = scheduler.enumeration_cancellation(&fixture.root.meta.id, &id).unwrap();
    let callback_scheduler = scheduler.clone();
    let callback_root = fixture.root.meta.id.clone();
    let callback_id = id.clone();
    let (result, changed) = super::scan_files_scoped(
        fixture.db.clone(),
        fixture.root.clone(),
        None,
        cancellation,
        None,
        move || {
            callback_scheduler.notify_new_pending();
            assert!(matches!(
                callback_scheduler.stop_root_enumeration(&callback_root, &callback_id),
                lianyin_share::structs::library::RootScanStopReturn::Stopping(_)
            ));
        },
    )
    .await;
    assert_eq!(result.as_ref().unwrap(), &super::ScanOutcome::Stopped);
    assert_eq!(
        fixture.db.get_all_music_ids().unwrap().len(),
        1,
        "stop drops the uncommitted tail"
    );
    assert_eq!(fixture.db.get_pending_scrape_music(200).unwrap().len(), 1);
    super::super::finish_scan_cycle(
        &fixture.db,
        &emit,
        &scheduler,
        &fixture.root.meta.id,
        &id,
        result,
        changed,
        Some(super::super::affected_scan_scope(&fixture.root.meta.path, None)),
    )
    .await
    .unwrap();
    assert!(
        scheduler.root_activity(&fixture.root.meta.id).unwrap().result.is_none(),
        "stop does not settle before the committed queue drains"
    );
    let mut workers = scheduler.start_workers();
    let finished = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(result) = scheduler
                .root_activity(&fixture.root.meta.id)
                .and_then(|view| view.result)
            {
                return result;
            }
            events.recv().await.expect("scheduler must publish completion");
        }
    })
    .await;
    shutdown.cancel();
    let joined = tokio::time::timeout(
        Duration::from_secs(3),
        futures_util::future::join_all(workers.iter_mut()),
    )
    .await;
    if joined.is_err() {
        for worker in &workers {
            worker.abort();
        }
        let _ = futures_util::future::join_all(workers).await;
        panic!("test workers must drain on shutdown");
    }
    assert!(joined.unwrap().into_iter().all(|result| result.is_ok()));
    let result = finished.expect("committed metadata work must finish after enumeration stops");
    assert_eq!(result.completed_count, 1);
    assert_eq!(result.failed_count, 0);
    assert!(!result.is_busy);
    let activity = scheduler.root_activity(&fixture.root.meta.id).unwrap();
    assert!(activity.scan_stopped);
    assert!(activity.scan_failure.is_none());
}

fn tagged_wav() -> Vec<u8> {
    let mut bytes =
        b"RIFF\x00\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x44\xac\x00\x00\x88\x58\x01\x00\x02\x00\x10\x00"
            .to_vec();
    let mut info = b"INFO".to_vec();
    for (tag, text) in [
        (b"INAM", b"Stable song\0".as_slice()),
        (b"IART", b"Artist\0".as_slice()),
        (b"IPRD", b"Album\0".as_slice()),
    ] {
        info.extend_from_slice(tag);
        info.extend_from_slice(&(text.len() as u32).to_le_bytes());
        info.extend_from_slice(text);
        if text.len() % 2 != 0 {
            info.push(0);
        }
    }
    bytes.extend_from_slice(b"LIST");
    bytes.extend_from_slice(&(info.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&info);
    // The streaming RIFF parser reads INFO before it reaches the audio data chunk.
    bytes.extend_from_slice(b"data\x02\x00\x00\x00\x00\x00");
    let size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    bytes
}

#[tokio::test]
async fn resource_continuity_scan_restores_unique_missing_tagged_file_but_registers_coexisting_copy() {
    let fixture = ScanFixture::new();
    let old = std::path::Path::new(&fixture.root.meta.path).join("old.wav");
    let new = std::path::Path::new(&fixture.root.meta.path).join("renamed.wav");
    fs::write(&old, tagged_wav()).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let entry = fixture.db.find_music_scan_entry_by_local_path(&old).unwrap().unwrap();
    let mut parsed = lianyin_media::scrape_music_metadata(&old).unwrap();
    assert_eq!(parsed.meta.title, "Stable song");
    assert_eq!(parsed.meta.artist, "Artist");
    let task = fixture.db.claim_next_resource_metadata().unwrap().unwrap();
    parsed.meta.id = task.music_id.clone();
    let task = fixture.db.commit_resource_metadata(&task, &parsed).unwrap().unwrap();
    fixture.db.finish_resource_metadata(&task, true).unwrap();
    let music_id: lianyin_share::structs::music::MusicId = entry.music_id.parse().unwrap();
    let queue = lianyin_share::structs::music_list::MusicList {
        id: "move-queue".into(),
        kind: lianyin_share::structs::music_list::ListKind::Queue,
        ..Default::default()
    };
    fixture
        .db
        .create_music_list_tx(&queue, &[music_id.clone(), music_id.clone()])
        .unwrap();
    let entries = fixture.db.get_list_entry_ids(&queue.id).unwrap();
    fs::rename(&old, &new).unwrap();
    // A small spelling/case correction must not prevent a uniquely identified move.
    let mut changed_bytes = fs::read(&new).unwrap();
    let title = changed_bytes
        .windows(b"Stable song".len())
        .position(|bytes| bytes == b"Stable song")
        .unwrap();
    changed_bytes[title] = b's';
    fs::write(&new, changed_bytes).unwrap();
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_commits = commits.clone();
    let (result, _) = super::scan_files_scoped(
        fixture.db.clone(),
        fixture.root.clone(),
        None,
        tokio_util::sync::CancellationToken::new(),
        None,
        move || {
            callback_commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        },
    )
    .await;
    result.unwrap();
    assert!(
        commits.load(std::sync::atomic::Ordering::Relaxed) > 0,
        "a restored move must wake the existing scheduler before scan completion"
    );
    let moved = fixture.db.find_music_scan_entry_by_local_path(&new).unwrap().unwrap();
    assert_eq!(moved.music_id, entry.music_id);
    assert_eq!(moved.observation.instance_id, entry.observation.instance_id);
    assert!(moved.observation.revision > entry.observation.revision);
    assert!(
        fixture
            .db
            .mark_local_resource_missing(entry.observation)
            .unwrap()
            .is_none(),
        "the old path observation must not mark the new location missing"
    );
    let opened = crate::resource_reader::open_local_resource(&fixture.db, &music_id, &Default::default())
        .unwrap()
        .expect("the first completed rename scan must leave the new location readable");
    assert_eq!(opened.identity.instance_id, moved.observation.instance_id);
    drop(opened);
    let work = fixture
        .db
        .claim_next_resource_metadata()
        .unwrap()
        .expect("renamed source remains eligible for metadata work");
    assert_eq!(work.music_id, music_id);
    assert_eq!(work.observation.instance_id, moved.observation.instance_id);
    assert_eq!(work.local_path, new.to_string_lossy());
    assert_eq!(fixture.db.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(
        fixture.db.get_list_music_ids(&queue.id).unwrap(),
        [music_id.clone(), music_id]
    );
    fixture.db.finish_resource_metadata(&work, true).unwrap();

    fs::copy(&new, &old).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let copy = fixture.db.find_music_scan_entry_by_local_path(&old).unwrap().unwrap();
    assert_ne!(copy.observation.instance_id, moved.observation.instance_id);

    // A main-library clear after the replacement's last stat must invalidate
    // both the move and its fallback admission, while the Queue keeps its IDs.
    fs::remove_file(&old).unwrap();
    let removed = new.with_file_name("removed-before-commit.wav");
    fs::rename(&new, &removed).unwrap();
    fixture
        .db
        .update_library(fixture.root.meta.id.clone(), |mut library| {
            library.private.is_default = true;
            Ok(library)
        })
        .unwrap();
    let db = fixture.db.clone();
    let target = removed.clone();
    super::scoped::run_scan(
        &fixture.db,
        &fixture.root,
        Some([removed.clone()].into_iter().collect()),
        &tokio_util::sync::CancellationToken::new(),
        None,
        || {},
        &mut Default::default(),
        Some(std::sync::Arc::new(move |boundary| {
            if let super::scoped::ReadBoundary::AfterMoveObservation(path) = boundary
                && path == target
            {
                assert_eq!(db.clear_main_library_audio().unwrap().deleted_files, 1);
            }
        })),
    )
    .await
    .unwrap();
    assert!(!removed.exists(), "the scan must reach the real clear boundary");
    assert!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(&removed)
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.db.get_list_entry_ids(&queue.id).unwrap(), entries);
}

#[cfg(not(target_os = "android"))]
#[tokio::test]
async fn e10_auxiliary_directory_cover_failure_retains_reference_but_absence_clears() {
    // Nextest isolates this process; select the test's profile explicitly rather
    // than depending on a runner-provided XDG path or the user's default profile.
    let profile = tempfile::tempdir().unwrap();
    lianyin_share::initialize_data_dir(Some(profile.path().to_owned())).unwrap();
    assert!(lianyin_share::covers_dir().starts_with(dunce::canonicalize(profile.path()).unwrap()));
    let fixture = ScanFixture::new();
    let dir = std::path::Path::new(&fixture.root.meta.path);
    let path = dir.join("folder.png");
    let png: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0, 123, 64,
        232, 221, 0, 0, 0, 15, 73, 68, 65, 84, 120, 156, 99, 48, 44, 90, 242, 81, 209, 24, 0, 9, 63, 2, 141, 141, 18,
        10, 94, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    fs::write(&path, png).unwrap();
    let cover = || {
        fixture
            .db
            .get_list_library(Some(vec![fixture.root.meta.id.clone()]), &Default::default())
            .unwrap()
            .remove(0)
            .meta
            .cover_hash
    };
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let original = cover();
    assert!(!original.is_empty());
    fs::write(&path, b"broken image").unwrap();
    assert!(lianyin_media::discover_directory_cover(dir, "fixture").is_err());
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    assert_eq!(cover(), original);
    assert!(lianyin_share::load_cover_from_disk(&original).is_some());
    fs::remove_file(path).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    assert!(cover().is_empty());
}

// T2: the production scoped owner must reconcile a selected direct parent while
// leaving an unobserved sibling's availability and observation untouched.
#[tokio::test]
async fn scoped_scan_commits_hinted_parent_without_reconciling_sibling() {
    use std::{
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    let fixture = ScanFixture::new();
    let children: Vec<_> = ["affected", "sibling"]
        .into_iter()
        .map(|name| {
            let path = Path::new(&fixture.root.meta.path).join(name);
            fs::create_dir(&path).unwrap();
            let mut library = Library::new(name.into(), &path).unwrap();
            library.parent_id = Some(fixture.root.meta.id.clone());
            fixture.db.create_library(&library).unwrap();
            library
        })
        .collect();
    let removed = fixture.track(&children[0], "removed.mp3");
    let untouched = fixture.track(&children[1], "untouched.mp3");
    let untouched_path = Path::new(&untouched.private.local_path);
    let before = fixture
        .db
        .find_music_scan_entry_by_local_path(untouched_path)
        .unwrap()
        .unwrap();
    fs::remove_file(&removed.private.local_path).unwrap();
    fs::remove_file(untouched_path).unwrap();
    let added = Path::new(&children[0].meta.path).join("newly-visible.mp3");
    fs::write(&added, b"phase-one-only").unwrap();
    let published = Arc::new(AtomicBool::new(false));
    let callback_published = published.clone();
    let callback_db = fixture.db.clone();
    let callback_path = added.clone();
    let (result, changed) = super::scan_files_scoped(
        fixture.db.clone(),
        fixture.root.clone(),
        Some([added.clone()].into_iter().collect()),
        tokio_util::sync::CancellationToken::new(),
        None,
        move || {
            if callback_db
                .find_music_scan_entry_by_local_path(&callback_path)
                .unwrap()
                .is_some()
            {
                callback_published.store(true, Ordering::Relaxed);
            }
        },
    )
    .await;
    assert_eq!(result.unwrap(), super::ScanOutcome::Completed(1));
    assert!(
        published.load(Ordering::Relaxed),
        "the callback observes committed data"
    );
    assert_eq!(changed.music_ids, [removed.meta.id].into_iter().collect());
    assert_eq!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(untouched_path)
            .unwrap()
            .unwrap(),
        before
    );
    assert!(fixture.db.get_music_file_detail(&untouched.meta.id).unwrap().is_some());
    assert!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(&added)
            .unwrap()
            .is_some()
    );
}

// T2: hold only the filesystem boundary and observe the real scanner's DB commit.
#[tokio::test]
async fn slow_local_directory_does_not_hold_sibling_commit_or_cancellation() {
    use super::scoped::ReadBoundary;
    use std::{
        path::Path,
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    let fixture = ScanFixture::new();
    let root = Path::new(&fixture.root.meta.path);
    let slow = root.join("slow");
    let fast = root.join("fast");
    fs::create_dir(&slow).unwrap();
    fs::create_dir(&fast).unwrap();
    let fast_track = fast.join("visible.wav");
    fs::write(&fast_track, b"enough for directory observation").unwrap();
    let (release, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let entered = Arc::new(Notify::new());
    let committed = Arc::new(Notify::new());
    let cancel = CancellationToken::new();
    let (exited, host_exit) = tokio::sync::oneshot::channel();
    let scan = std::thread::spawn({
        let (db, library) = (fixture.db.clone(), fixture.root.clone());
        let (entered, committed, cancel) = (entered.clone(), committed.clone(), cancel.clone());
        let fast_track = fast_track.clone();
        move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let outcome = runtime.block_on(super::scoped::run_scan(
                &db,
                &library,
                None,
                &cancel,
                None,
                || {
                    if db.find_music_scan_entry_by_local_path(&fast_track).unwrap().is_some() {
                        committed.notify_one();
                    }
                },
                &mut Default::default(),
                Some(Arc::new(move |boundary| {
                    if let ReadBoundary::BeforeDirectory(dir) = boundary
                        && dir == slow
                    {
                        entered.notify_one();
                        let _ = wait.lock().unwrap().recv();
                    }
                })),
            ));
            drop(runtime);
            let _ = exited.send(outcome);
        }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        entered.notified().await;
        committed.notified().await;
    })
    .await
    .expect("the other directory commits while the slow reader is parked");
    cancel.cancel();
    let exited = tokio::time::timeout(Duration::from_secs(3), host_exit).await;
    drop(release);
    scan.join().unwrap();
    let outcome = exited
        .expect("the host runtime exits while the filesystem read is still parked")
        .unwrap()
        .unwrap();
    assert_eq!(outcome, super::ScanOutcome::Stopped);
    assert!(
        fixture
            .db
            .find_music_scan_entry_by_local_path(&fast_track)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn remove_library_while_directory_read_is_parked() {
    use super::scoped::ReadBoundary;
    use crate::handler::library::remove_library_tests::Context;
    use lianyin_share::structs::invoke::{RemoveLibraryInvoke, RemoveLibraryReturn};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use tokio::sync::Notify;

    // The real discovery owner and remove handler share the write boundary.
    // Only the filesystem read is held, before its observations can reach SQLite.
    let context = Context::new("parked-read").await;
    let files = tempfile::tempdir().unwrap();
    fs::write(files.path().join("keep.wav"), b"directory observation").unwrap();
    let handler = &context.handler;
    let root = Library::new(uuid::Uuid::now_v7().to_string(), files.path()).unwrap();
    handler.db.create_library(&root).unwrap();
    assert!(
        handler
            .db
            .try_mark_root_observation_started(&root.meta.id, false)
            .unwrap()
    );
    let activity = handler.scrape_scheduler.begin_accepted_scan(&root.meta.id);
    let (release, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let entered = Arc::new(Notify::new());
    let scan = tokio::spawn({
        let handler = handler.clone();
        let root = root.clone();
        let entered = entered.clone();
        let activity = activity.clone();
        async move {
            let cancellation = handler
                .scrape_scheduler
                .enumeration_cancellation(&root.meta.id, &activity)
                .unwrap();
            super::scoped::run_scan(
                &handler.db,
                &root,
                None,
                &cancellation,
                Some(&handler.scrape_scheduler.root_scans),
                || {},
                &mut Default::default(),
                Some(Arc::new(move |boundary| {
                    if matches!(boundary, ReadBoundary::BeforeDirectory(_)) {
                        entered.notify_one();
                        let _ = wait.lock().unwrap().recv();
                    }
                })),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let removed = tokio::time::timeout(
        Duration::from_secs(3),
        handler.remove_library(RemoveLibraryInvoke {
            id: root.meta.id.clone(),
        }),
    )
    .await;
    drop(release);
    assert_eq!(removed.unwrap().unwrap(), RemoveLibraryReturn::Removed);
    let replacement = Library::new(uuid::Uuid::now_v7().to_string(), files.path()).unwrap();
    handler.db.create_library(&replacement).unwrap();
    assert_eq!(scan.await.unwrap().unwrap(), super::ScanOutcome::Stopped);
    assert!(handler.db.finish_root_observation(&root.meta.id).unwrap().is_none());
    assert_eq!(
        handler.db.find_library_by_path(files.path()).unwrap().unwrap().meta.id,
        replacement.meta.id
    );
    assert!(files.path().join("keep.wav").is_file());
    context.cleanup().await;
}

// Two healthy directories can request evidence from the same slow source.
#[tokio::test]
async fn slow_local_candidate_reads_do_not_hold_independent_admission_or_cancellation() {
    use super::scoped::ReadBoundary;
    use crate::local_read_limits::continuity_reads;
    use std::{
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    let fixture = ScanFixture::new();
    let root = Path::new(&fixture.root.meta.path);
    let old_mount = root.join("old-source");
    let healthy_mount = root.join("healthy-source");
    let healthy_dir = healthy_mount.join("independent");
    let old = old_mount.join("old.wav");
    for directory in [&old_mount, &healthy_dir] {
        fs::create_dir_all(directory).unwrap();
    }
    continuity_reads().register_test_source(&old_mount, "slow-old-path");
    continuity_reads().register_test_source(&healthy_mount, "healthy-target-path");
    fs::write(&old, tagged_wav()).unwrap();
    super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
        .await
        .unwrap();
    let original = fixture.db.find_music_scan_entry_by_local_path(&old).unwrap().unwrap();
    let task = fixture.db.claim_next_resource_metadata().unwrap().unwrap();
    let mut parsed = lianyin_media::scrape_music_metadata(&old).unwrap();
    parsed.meta.id = task.music_id.clone();
    let task = fixture.db.commit_resource_metadata(&task, &parsed).unwrap().unwrap();
    fixture.db.finish_resource_metadata(&task, true).unwrap();
    let proposed = ["a", "b"].map(|directory| {
        let directory = healthy_mount.join(directory);
        fs::create_dir(&directory).unwrap();
        let path = directory.join("renamed.wav");
        fs::copy(&old, &path).unwrap();
        path
    });
    fs::remove_file(&old).unwrap();
    let independent = healthy_dir.join("unrelated.wav");
    fs::write(&independent, b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x44\xac\x00\x00\x88\x58\x01\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00").unwrap();

    let (release, wait_for_release) = mpsc::channel::<()>();
    let wait_for_release = Mutex::new(wait_for_release);
    let committed = Arc::new(Notify::new());
    let cancel = CancellationToken::new();
    let _cancel_on_exit = cancel.clone().drop_guard();
    let scan = tokio::spawn({
        let (db, library) = (fixture.db.clone(), fixture.root.clone());
        let (committed, cancel) = (committed.clone(), cancel.clone());
        let (proposed, independent, old, healthy_dir) =
            (proposed.clone(), independent.clone(), old.clone(), healthy_dir.clone());
        let hook_cancel = cancel.clone();
        async move {
            let parked = Notify::new();
            let started = AtomicUsize::new(0);
            let runtime = tokio::runtime::Handle::current();
            super::scoped::run_scan(
                &db,
                &library,
                Some(proposed.into_iter().chain([independent.clone()]).collect()),
                &cancel,
                None,
                || {
                    if db.find_music_scan_entry_by_local_path(&independent).unwrap().is_some() {
                        committed.notify_one();
                    }
                },
                &mut Default::default(),
                Some(Arc::new(move |boundary| match boundary {
                    ReadBoundary::BeforeDirectory(path) if path == healthy_dir => {
                        runtime.block_on(async {
                            tokio::select! {
                                _ = hook_cancel.cancelled() => {}
                                _ = parked.notified() => {}
                            }
                        });
                    }
                    ReadBoundary::BeforeMoveSource(path) if path == old => {
                        if started.fetch_add(1, Ordering::Relaxed) == 1 {
                            parked.notify_one();
                        }
                        let _ = wait_for_release.lock().unwrap().recv();
                    }
                    _ => {}
                })),
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(3), committed.notified())
        .await
        .expect("the healthy source must admit new content while both old-path reads are parked");
    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(3), scan)
        .await
        .expect("parked file reads must not hold the scan owner")
        .unwrap()
        .unwrap();
    drop(release);
    assert_eq!(outcome, super::ScanOutcome::Stopped);
    let inserted = fixture
        .db
        .find_music_scan_entry_by_local_path(&independent)
        .unwrap()
        .unwrap();
    assert_ne!(inserted.observation.instance_id, original.observation.instance_id);
    for path in proposed {
        assert!(fixture.db.find_music_scan_entry_by_local_path(&path).unwrap().is_none());
    }
}

#[tokio::test]
async fn two_new_paths_cannot_claim_one_missing_move_source() {
    for lose_first in [false, true] {
        let fixture = ScanFixture::new();
        let root = std::path::Path::new(&fixture.root.meta.path);
        let original_path = root.join("original.wav");
        fs::write(&original_path, tagged_wav()).unwrap();
        super::scan_files(&fixture.db, &fixture.root, "fixture", &mut Default::default())
            .await
            .unwrap();
        let original = fixture
            .db
            .find_music_scan_entry_by_local_path(&original_path)
            .unwrap()
            .unwrap();
        let task = fixture.db.claim_next_resource_metadata().unwrap().unwrap();
        let mut parsed = lianyin_media::scrape_music_metadata(&original_path).unwrap();
        parsed.meta.id = task.music_id.clone();
        let task = fixture.db.commit_resource_metadata(&task, &parsed).unwrap().unwrap();
        fixture.db.finish_resource_metadata(&task, true).unwrap();
        fs::remove_file(&original_path).unwrap();
        let paths = [root.join("one"), root.join("two")].map(|dir| {
            fs::create_dir(&dir).unwrap();
            let path = dir.join("recording.wav");
            fs::write(&path, tagged_wav()).unwrap();
            path
        });
        let interrupted = paths[0].clone();
        let result = super::scoped::run_scan(
            &fixture.db,
            &fixture.root,
            None,
            &tokio_util::sync::CancellationToken::new(),
            None,
            || {},
            &mut Default::default(),
            Some(std::sync::Arc::new(move |boundary| {
                if lose_first
                    && let super::scoped::ReadBoundary::BeforeCandidate(path) = boundary
                    && path == interrupted
                {
                    fs::rename(path, path.with_extension("moved-during-probe")).unwrap();
                }
            })),
        )
        .await;
        assert_eq!(result.is_err(), lose_first);
        let [a, b] = paths.map(|path| fixture.db.find_music_scan_entry_by_local_path(&path).unwrap());
        let b = b.unwrap();
        assert_ne!(b.music_id, original.music_id);
        if lose_first {
            assert!(a.is_none());
        } else {
            let a = a.unwrap();
            assert_ne!(a.music_id, original.music_id);
            assert_ne!(a.music_id, b.music_id);
        }
        assert_eq!(
            fixture
                .db
                .find_music_scan_entry_by_local_path(&original_path)
                .unwrap()
                .unwrap()
                .observation
                .instance_id,
            original.observation.instance_id
        );
    }
}
