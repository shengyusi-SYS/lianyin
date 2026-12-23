use iroh::SecretKey;
use lianyin_share::structs::{
    music::{Music, MusicId, ScrapeStatus},
    resource::{FileContentKey, ResourceFileVersion},
};

use super::SqliteStore;

#[test]
fn remove_library_releases_the_metadata_claim_to_another_copy() {
    use lianyin_share::structs::library::Library;

    let (dir, store, mut music, version) = fixture();
    music.meta.id = MusicId::new();
    let mut observations = Vec::new();
    for root in ["removed", "remaining"] {
        let path = dir.path().join(root);
        store
            .create_library(&Library::new(root.into(), &path).unwrap())
            .unwrap();
        music.private.local_path = lianyin_share::normalize_path(&path.join("track.flac"));
        music.private.library_id = Some(root.into());
        observations.push(store.observe_local_resource(&music, version).unwrap());
    }
    let old = store
        .claim_resource_metadata_for_refresh(observations[0])
        .unwrap()
        .unwrap();
    store.remove_library_subtree_tx("removed").unwrap();
    let current = store
        .claim_resource_metadata_for_refresh(observations[1])
        .unwrap()
        .unwrap();
    assert_eq!(current.music_id, old.music_id);
    assert!(!store.finish_resource_metadata(&old, false).unwrap());
    assert!(store.finish_resource_metadata(&current, true).unwrap());
}

fn fixture() -> (tempfile::TempDir, SqliteStore, Music, ResourceFileVersion) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Adopted".into();
    music.private.local_path = lianyin_share::normalize_path(&dir.path().join("track.flac"));
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    store.observe_local_resource(&music, version).unwrap();
    (dir, store, music, version)
}

#[test]
fn catalog_resource_metadata_restart_settles_a_claim_whose_only_file_became_missing() {
    let (dir, store, music, version) = fixture();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    store.mark_local_resource_missing(task.observation).unwrap();
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::InProgress
    );
    assert!(
        !store.is_scrape_queue_empty().unwrap(),
        "an active missing-file claim must settle before queue completion"
    );
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    assert_eq!(store.reset_in_progress_scrape().unwrap(), 1);
    let recovered = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(recovered.meta.title, "Adopted");
    assert!(matches!(recovered.private.scrape_status, ScrapeStatus::Failed(_)));
    assert!(store.is_scrape_queue_empty().unwrap());
    store.observe_local_resource(&music, version).unwrap();
    store
        .request_scrape_priority(std::slice::from_ref(&music.meta.id))
        .unwrap();
    let returned = store
        .claim_next_resource_metadata()
        .unwrap()
        .expect("a returning file must remain retryable");
    // The synthetic fixture has no file: deletion removes its last resource
    // row while the reader remains owned, then restart must settle the status.
    store.delete_music_resource_file(returned.observation).unwrap();
    assert!(!store.is_scrape_queue_empty().unwrap());
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    assert_eq!(store.reset_in_progress_scrape().unwrap(), 1);
    assert!(store.is_scrape_queue_empty().unwrap());
    assert!(matches!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::Failed(_)
    ));
}

#[test]
fn catalog_resource_metadata_missing_unclaimed_file_finishes_the_pending_attempt() {
    let (_dir, store, music, version) = fixture();
    let observation = store.observe_local_resource(&music, version).unwrap();
    assert!(store.mark_local_resource_missing(observation).unwrap().is_some());
    let retained = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(retained.meta.title, "Adopted");
    assert!(matches!(retained.private.scrape_status, ScrapeStatus::Failed(_)));
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
    assert!(store.is_scrape_queue_empty().unwrap());
}

#[test]
fn catalog_resource_metadata_catalog_only_records_do_not_keep_the_work_queue_busy() {
    let (_dir, store, mut music, _) = fixture();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    store.finish_resource_metadata(&task, false).unwrap();
    music.meta.id = MusicId::new();
    music.private.local_path.clear();
    store.update_music(music).unwrap();
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
    assert!(
        store.is_scrape_queue_empty().unwrap(),
        "catalog-only metadata is not a local file extraction task"
    );
}

#[test]
fn catalog_resource_metadata_progress_follows_current_resource_library_without_undoing_rebind() {
    use lianyin_share::structs::{invoke::ParentFilter, library::Library};
    let (dir, store, mut music, version) = fixture();
    for id in ["root-a", "root-b"] {
        let path = dir.path().join(id);
        std::fs::create_dir(&path).unwrap();
        store.create_library(&Library::new(id.into(), &path).unwrap()).unwrap();
    }
    music.private.library_id = Some("root-a".into());
    store.observe_local_resource(&music, version).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    music.private.library_id = Some("root-b".into());
    store.observe_local_resource(&music, version).unwrap();
    let prepared = store.prepare_resource_metadata(&task, version).unwrap().unwrap();
    assert_eq!(prepared.library_id.as_deref(), Some("root-b"));
    assert_eq!(
        store.get_root_library_id_for_music(music.meta.id.as_str()).unwrap(),
        Some("root-b".into())
    );
    let old_scope = store.get_root_scrape_stats("root-a").unwrap();
    let current_scope = store.get_root_scrape_stats("root-b").unwrap();
    assert_eq!(old_scope.total_count, 0);
    assert_eq!(
        (
            current_scope.total_count,
            current_scope.direct_count,
            current_scope.unfinished_count
        ),
        (1, 1, 1)
    );
    store.recompute_scrape_ready_all().unwrap();
    let libraries = store.get_list_library(None, &ParentFilter::Root).unwrap();
    assert!(
        libraries
            .iter()
            .find(|lib| lib.meta.id == "root-a")
            .unwrap()
            .private
            .scrape_ready
    );
    assert!(
        !libraries
            .iter()
            .find(|lib| lib.meta.id == "root-b")
            .unwrap()
            .private
            .scrape_ready
    );
}

#[test]
fn catalog_resource_metadata_root_busy_tracks_its_reader_through_missing_and_requeue() {
    // T1: production SQLite claims and root queries; no physical media read.
    use lianyin_share::structs::{invoke::ParentFilter, library::Library};

    let (dir, store, mut music, version) = fixture();
    for id in ["root-a", "root-b"] {
        let path = dir.path().join(id);
        std::fs::create_dir(&path).unwrap();
        store.create_library(&Library::new(id.into(), &path).unwrap()).unwrap();
    }
    music.private.library_id = Some("root-a".into());
    let a = store.observe_local_resource(&music, version).unwrap();
    let mut copy = music.clone();
    copy.private.library_id = Some("root-b".into());
    copy.private.local_path = lianyin_share::normalize_path(&dir.path().join("root-b/track.flac"));
    let b = store.observe_local_resource(&copy, version).unwrap();
    store.mark_local_resource_missing(a).unwrap();

    // Explicit refresh and background extraction must own the same relation.
    let task = store.claim_resource_metadata_for_refresh(b).unwrap().unwrap();
    assert_eq!(store.get_root_scrape_stats("root-a").unwrap().unfinished_count, 0);
    assert!(!store.root_has_unfinished_scrape("root-a").unwrap());
    assert_eq!(store.list_busy_root_library_ids().unwrap(), vec!["root-b"]);
    store.recompute_scrape_ready_all().unwrap();
    let libraries = store.get_list_library(None, &ParentFilter::Root).unwrap();
    assert!(
        libraries
            .iter()
            .find(|lib| lib.meta.id == "root-a")
            .unwrap()
            .private
            .scrape_ready
    );
    assert!(
        !libraries
            .iter()
            .find(|lib| lib.meta.id == "root-b")
            .unwrap()
            .private
            .scrape_ready
    );
    assert!(store.try_mark_root_scan_started("root-a").unwrap());
    assert_eq!(store.reset_stale_scanning_libraries().unwrap(), 1);

    // Invalidating B's own file cannot release its reader before it returns.
    store.mark_local_resource_missing(b).unwrap();
    let stats = store.get_root_scrape_stats("root-b").unwrap();
    assert_eq!((stats.total_count, stats.unfinished_count), (0, 1));
    assert!(store.root_has_unfinished_scrape("root-b").unwrap());
    assert!(!store.try_mark_root_scan_started("root-b").unwrap());
    assert!(!store.is_scrape_queue_empty().unwrap());
    assert!(!store.finish_resource_metadata(&task, false).unwrap());
    assert!(store.is_scrape_queue_empty().unwrap());
    assert!(store.list_busy_root_library_ids().unwrap().is_empty());

    let a = store.observe_local_resource(&music, version).unwrap();
    store
        .request_scrape_priority(std::slice::from_ref(&music.meta.id))
        .unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_eq!(task.observation, a);
    store
        .requeue_music_metadata_for_scan(&music.meta.id, Some("root-a"))
        .unwrap();
    assert_eq!(store.get_root_scrape_stats("root-a").unwrap().unfinished_count, 1);
    assert_eq!(store.get_root_scrape_stats("root-b").unwrap().unfinished_count, 0);
    assert_eq!(store.list_busy_root_library_ids().unwrap(), vec!["root-a"]);
    assert!(!store.finish_resource_metadata(&task, false).unwrap());
    let next = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_ne!(next.observation, task.observation);
    // A repeated old callback cannot release the newly claimed observation.
    assert!(!store.finish_resource_metadata(&task, false).unwrap());
    assert_eq!(store.list_busy_root_library_ids().unwrap(), vec!["root-a"]);
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::InProgress
    );
    assert!(store.finish_resource_metadata(&next, true).unwrap());
    assert!(store.is_scrape_queue_empty().unwrap());
    let refresh = store
        .claim_resource_metadata_for_refresh(next.observation)
        .unwrap()
        .unwrap();
    assert!(!store.finish_resource_metadata(&next, false).unwrap());
    assert!(
        !store.is_scrape_queue_empty().unwrap(),
        "same-version refresh has a new reader owner"
    );
    assert!(store.finish_resource_metadata(&refresh, true).unwrap());
    store.recompute_scrape_ready_all().unwrap();
    assert!(
        store
            .get_list_library(None, &ParentFilter::Root)
            .unwrap()
            .iter()
            .all(|lib| lib.private.scrape_ready)
    );
}

#[test]
fn catalog_resource_metadata_claim_stays_owned_until_lyrics_finish() {
    let (_dir, store, mut music, version) = fixture();
    let mut copy = music.clone();
    copy.private.local_path.push_str(".copy");
    store.observe_local_resource(&copy, version).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
    music.meta.title = "Incoming".into();
    music.private.scrape_status = ScrapeStatus::Completed;
    assert!(store.commit_resource_metadata(&task, &music).unwrap().is_some());
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::InProgress,
        "a second refresh must not race the first task's lyrics"
    );
    assert!(
        store
            .claim_resource_metadata_for_refresh(task.observation)
            .unwrap()
            .is_none()
    );
    // A different online instance changes while the original claim still
    // owns the catalog. Its pending work must survive this successful finish.
    let mut changed_music = if task.local_path == music.private.local_path {
        copy
    } else {
        music.clone()
    };
    let changed_version = ResourceFileVersion {
        size: 1,
        modified_ns: Some(200),
    };
    let changed = store.observe_local_resource(&changed_music, changed_version).unwrap();
    assert_ne!(changed.instance_id, task.observation.instance_id);
    assert_eq!(store.commit_resource_lyrics(&task, None).unwrap(), Some(false));
    assert!(store.finish_resource_metadata(&task, true).unwrap());
    let saved = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(saved.meta.title, "Incoming");
    assert_eq!(saved.private.scrape_status, ScrapeStatus::Pending);
    let next = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_eq!(next.observation, changed);
    let next = store
        .prepare_resource_metadata(&next, changed_version)
        .unwrap()
        .unwrap();
    changed_music.meta.id = next.music_id.clone();
    let next = store.commit_resource_metadata(&next, &changed_music).unwrap().unwrap();
    assert!(store.finish_resource_metadata(&next, true).unwrap());
    assert_eq!(
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT continuity_pending FROM music_resource_instance WHERE id=?1",
                [changed.instance_id],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn catalog_resource_metadata_old_tags_are_discarded_and_new_observation_is_requeued() {
    let (_dir, store, mut music, mut version) = fixture();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    version.modified_ns = Some(101);
    let current = store.observe_local_resource(&music, version).unwrap();
    music.meta.title = "Stale tags".into();
    music.private.scrape_status = ScrapeStatus::Completed;
    assert!(!store.commit_resource_metadata(&task, &music).unwrap().is_some());
    assert_eq!(
        store.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        "Adopted"
    );
    let next = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_eq!(next.observation, current);
}

#[test]
fn catalog_resource_metadata_old_failure_does_not_fail_the_new_observation() {
    let (_dir, store, music, mut version) = fixture();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    version.modified_ns = Some(101);
    let current = store.observe_local_resource(&music, version).unwrap();
    assert!(!store.finish_resource_metadata(&task, false).unwrap());
    let next = store
        .claim_next_resource_metadata()
        .unwrap()
        .expect("new version must still be retryable");
    assert_eq!(next.observation, current);
}

#[test]
fn catalog_resource_metadata_old_empty_lyrics_cannot_delete_retained_lyrics() {
    let (_dir, store, music, mut version) = fixture();
    store.conn.lock().unwrap().execute("INSERT INTO music_lyrics(music_id, source, raw_text, parse_status) VALUES (?1, 'sidecar_lrc', 'retained lyrics', 'ok')", [&music.meta.id]).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    version.modified_ns = Some(101);
    store.observe_local_resource(&music, version).unwrap();
    assert_eq!(store.commit_resource_lyrics(&task, None).unwrap(), None);
    assert_eq!(
        store.get_music_lyrics_row(&music.meta.id).unwrap().unwrap().raw_text,
        "retained lyrics"
    );
}

#[test]
fn resource_continuity_metadata_prepare_keeps_claim_until_source_evidence_arrives() {
    let (_dir, store, music, mut version) = fixture();
    let observation = store.observe_local_resource(&music, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(observation, &key).unwrap();
    store
        .update_music_scrape_status(music.meta.id.as_str(), &ScrapeStatus::Completed)
        .unwrap();
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    version.modified_ns = Some(101);
    let task = store.prepare_resource_metadata(&task, version).unwrap().unwrap();
    assert_eq!(task.music_id, music.meta.id);
    assert_eq!(task.observation.file_version, version);
    assert!(
        store
            .claim_resource_metadata_for_refresh(task.observation)
            .unwrap()
            .is_none()
    );
    let old = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(old.meta.title, "Adopted");
    assert_eq!(old.private.scrape_status, ScrapeStatus::InProgress);
}

#[test]
fn catalog_resource_metadata_write_failure_can_finish_without_losing_prior_tags() {
    let (_dir, store, mut music, _) = fixture();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    store.conn.lock().unwrap().execute_batch("CREATE TEMP TRIGGER fail_tag_commit BEFORE UPDATE OF title ON music WHEN NEW.title = 'Incoming' BEGIN SELECT RAISE(FAIL, 'tag write failed'); END;").unwrap();
    music.meta.title = "Incoming".into();
    assert!(store.commit_resource_metadata(&task, &music).is_err());
    assert!(store.finish_resource_metadata(&task, false).unwrap());
    let retained = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(retained.meta.title, "Adopted");
    assert!(matches!(retained.private.scrape_status, ScrapeStatus::Failed(_)));
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
}

#[test]
fn catalog_resource_metadata_late_lyrics_do_not_replace_an_exact_merge_targets_adopted_lyrics() {
    let (_dir, store, mut incoming, version) = fixture();
    let mut target = incoming.clone();
    target.meta.id = MusicId::new();
    target.private.local_path = format!("{}.other", incoming.private.local_path);
    target.private.scrape_status = ScrapeStatus::Completed;
    let target_observation = store.observe_local_resource(&target, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(target_observation, &key).unwrap();
    store.conn.lock().unwrap().execute("INSERT INTO music_lyrics(music_id, source, raw_text, parse_status) VALUES (?1, 'sidecar_lrc', 'adopted target lyrics', 'ok')", [&target.meta.id]).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    store.confirm_resource_content(task.observation, &key).unwrap();
    incoming.meta.title = "Incoming tags".into();
    assert!(store.commit_resource_metadata(&task, &incoming).unwrap().is_some());
    assert_eq!(store.commit_resource_lyrics(&task, None).unwrap(), Some(false));
    assert!(store.finish_resource_metadata(&task, true).unwrap());
    assert_eq!(
        store.get_music_lyrics_row(&target.meta.id).unwrap().unwrap().raw_text,
        "adopted target lyrics"
    );
}
