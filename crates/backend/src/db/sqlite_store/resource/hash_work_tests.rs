// The first four T1 tests verify SQLite claims/persistence; the following T2
// tests verify the real scheduler's file-to-Emit handoff and idle cancellation.
use iroh::SecretKey;
use lianyin_share::structs::{
    music::{Music, MusicId, ScrapeStatus},
    resource::{FileContentKey, ResourceContentConfirmation, ResourceFileVersion},
};

use super::{ResourceHashTask, SqliteStore};

fn assert_hash_row(store: &SqliteStore, task: &ResourceHashTask, status: &str, key: Option<&FileContentKey>) {
    // Direct SQL is confined to this DB test to verify durable work/observation state.
    let row: (String, Option<String>, i64, i64, Option<i64>) = store.conn.lock().unwrap().query_row(
        "SELECT hash_state, content_digest, observation_revision, observed_size, modified_ns FROM music_resource_instance WHERE id = ?1", [task.observation.instance_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap();
    assert_eq!(
        row,
        (
            status.into(),
            key.map(|key| key.digest().to_owned()),
            task.observation.revision as i64,
            task.observation.file_version.size as i64,
            task.observation.file_version.modified_ns.map(|ns| ns as i64)
        )
    );
}

fn fixture() -> (tempfile::TempDir, SqliteStore, Music, ResourceFileVersion) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Adopted".into();
    music.private.scrape_status = ScrapeStatus::Failed("tags unavailable".into());
    music.private.local_path = lianyin_share::normalize_path(&dir.path().join("file.bin"));
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    store.observe_local_resource(&music, version).unwrap();
    (dir, store, music, version)
}

fn empty_key() -> FileContentKey {
    // Official BLAKE3 empty-input vector; independent of the implementation under test.
    FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap()
}

#[test]
fn catalog_resource_hash_work_is_independent_of_failed_tags_and_reuses_persisted_keys() {
    let (dir, store, music, _) = fixture();
    let task = store
        .claim_next_resource_hash()
        .unwrap()
        .expect("failed tags must not block identity");
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert!(matches!(
        store.confirm_resource_content(task.observation, &empty_key()).unwrap(),
        ResourceContentConfirmation::Confirmed { .. }
    ));
    assert_hash_row(&store, &task, "completed", Some(&empty_key()));
    assert_eq!(
        store.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        "Adopted"
    );
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert_hash_row(&store, &task, "completed", Some(&empty_key()));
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
fn catalog_resource_hash_old_settlement_cannot_replace_new_work_or_a_confirmed_key() {
    let (_dir, store, music, mut version) = fixture();
    let old = store.claim_next_resource_hash().unwrap().unwrap();
    version.modified_ns = Some(101);
    store.observe_local_resource(&music, version).unwrap();
    let current = store.claim_next_resource_hash().unwrap().unwrap();
    assert!(!store.fail_resource_hash(&old).unwrap());
    assert_hash_row(&store, &current, "in_progress", None);
    assert!(store.prepare_resource_hash(&old, version).unwrap().is_none());
    assert!(matches!(
        store
            .confirm_resource_content(current.observation, &empty_key())
            .unwrap(),
        ResourceContentConfirmation::Confirmed { .. }
    ));
    assert!(!store.requeue_resource_hash(&old).unwrap());
    assert!(
        !store.fail_resource_hash(&current).unwrap(),
        "a completed key must not regress"
    );
    assert_hash_row(&store, &current, "completed", Some(&empty_key()));
    assert!(store.claim_next_resource_hash().unwrap().is_none());
}

#[test]
fn catalog_resource_hash_prepare_fills_legacy_precision_without_restarting_completed_metadata() {
    let (dir, store, mut music, version) = fixture();
    let first = store.claim_next_resource_hash().unwrap().unwrap();
    store.fail_resource_hash(&first).unwrap();
    music.meta.id = MusicId::new();
    music.private.local_path = lianyin_share::normalize_path(&dir.path().join("legacy.bin"));
    music.private.scrape_status = ScrapeStatus::Completed;
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let task = store.claim_next_resource_hash().unwrap().unwrap();
    assert_eq!(task.observation.file_version.modified_ns, None);
    let prepared = store
        .prepare_resource_hash(&task, version)
        .unwrap()
        .expect("legacy observations gain exact precision before reading");
    assert_eq!(prepared.observation.instance_id, task.observation.instance_id);
    assert_eq!(prepared.observation.file_version, version);
    assert!(prepared.observation.revision > task.observation.revision);
    assert_hash_row(&store, &prepared, "in_progress", None);
    assert!(matches!(
        store
            .confirm_resource_content(prepared.observation, &empty_key())
            .unwrap(),
        ResourceContentConfirmation::Confirmed { .. }
    ));
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::Completed
    );
}

#[test]
fn catalog_resource_hash_failure_retries_only_on_rescan_and_unfinished_work_recovers_after_reopen() {
    let (dir, store, music, version) = fixture();
    let task = store.claim_next_resource_hash().unwrap().unwrap();
    let scan = || store.observe_local_resources_iter([(&music, version, Some(task.observation))]);
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
    assert_eq!(scan().unwrap(), vec![task.observation]);
    assert!(
        store.claim_next_resource_metadata().unwrap().is_some(),
        "a new observation retries failed tags even without a version change"
    );
    assert!(store.fail_resource_hash(&task).unwrap());
    assert_hash_row(&store, &task, "failed", None);
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert_eq!(scan().unwrap(), vec![task.observation]);
    assert!(store.claim_next_resource_hash().unwrap().is_some());
    assert!(
        scan().unwrap().is_empty(),
        "an unchanged scan leaves the active retry alone"
    );
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    assert_eq!(store.reset_in_progress_resource_hashes().unwrap(), 1);
    assert!(store.claim_next_resource_hash().unwrap().is_some());
}

async fn cancel_and_join_workers(
    shutdown: &tokio_util::sync::CancellationToken,
    mut handles: Vec<tokio::task::JoinHandle<()>>,
) {
    shutdown.cancel();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        futures_util::future::join_all(handles.iter_mut()),
    )
    .await;
    match result {
        Ok(results) => assert!(results.into_iter().all(|result| result.is_ok()), "worker panicked"),
        Err(_) => {
            for handle in &handles {
                handle.abort();
            }
            let _ = futures_util::future::join_all(handles).await;
            panic!("workers did not stop after cancellation");
        }
    }
}

#[tokio::test]
async fn catalog_resource_hash_worker_persists_exact_key_and_emits_without_successful_metadata() {
    // T2: the real scheduler must carry a file through BLAKE3, SQLite and Emit.
    // T1 claim/confirmation calls alone cannot prove that production handoff.
    // No APP_DB, audio or network; the scheduler's global callback is only a
    // process-local Weak and is never consumed by this isolated nextest test.
    use crate::{db::AppDb, emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use lianyin_share::structs::emit::Emt;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let path = dir.path().join("empty.bin");
    std::fs::write(&path, []).unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Adopted despite unavailable tags".into();
    music.private.local_path = lianyin_share::normalize_path(&path);
    music.private.scrape_status = ScrapeStatus::Failed("unsupported tag format".into());
    let canonical_path = dir.path().join("already-confirmed.bin");
    std::fs::write(&canonical_path, []).unwrap();
    let mut canonical = music.clone();
    canonical.meta.id = MusicId::new();
    canonical.meta.title = "Previously adopted canonical title".into();
    canonical.private.local_path = lianyin_share::normalize_path(&canonical_path);
    let canonical_version =
        lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&canonical_path).unwrap()).unwrap();
    let canonical_observation = db
        .observe_local_resources(&[(canonical.clone(), canonical_version)])
        .unwrap()[0];
    db.confirm_resource_content(canonical_observation, &empty_key())
        .unwrap();
    let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
    assert_eq!(
        db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        music.meta.title
    );
    let task = ResourceHashTask {
        library_id: music.private.library_id.clone(),
        local_path: music.private.local_path.clone(),
        observation,
    };
    assert_hash_row(&db.sqlite, &task, "pending", None);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let scheduler = ScrapeScheduler::new(db.clone(), Arc::new(EmitSender { emt_tx: tx }), shutdown.clone(), None);
    scheduler.prepare().await.unwrap();
    let handles = scheduler.start_workers();
    let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            if let Emt::MusicMetadataUpdated(update) = event
                && update.affects(&canonical.meta.id)
            {
                return update;
            }
        }
        panic!("scheduler closed without a hash confirmation event");
    })
    .await;
    cancel_and_join_workers(&shutdown, handles).await;
    let update = event.expect("full-file identity must not wait for successful tags");
    assert_eq!(
        update.redirects,
        vec![lianyin_share::structs::resource::MusicIdentityRedirect {
            previous_id: music.meta.id.clone(),
            effective_id: canonical.meta.id.clone(),
        }]
    );
    let metas = update.metas;
    assert_eq!(
        metas.len(),
        1,
        "identity notification must carry effective metadata, not stale raw rows"
    );
    assert!(
        metas
            .iter()
            .any(|meta| meta.id == canonical.meta.id && meta.title == canonical.meta.title)
    );
    assert_eq!(
        db.resolve_music_identity(&music.meta.id).unwrap(),
        Some(canonical.meta.id.clone())
    );
    assert_eq!(
        db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        music.meta.title
    );
    assert_hash_row(&db.sqlite, &task, "completed", Some(&empty_key()));
    assert!(matches!(
        db.get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::Failed(_)
    ));
    assert!(db.claim_next_resource_hash().unwrap().is_none());
}

#[tokio::test]
async fn catalog_resource_hash_and_metadata_workers_stop_while_idle() {
    // T2: after an actual readiness event, cancellation must join all started
    // workers. This checks idle ownership, not interruption of a blocked OS read.
    use crate::{db::AppDb, emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use lianyin_share::structs::emit::Emt;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let scheduler = ScrapeScheduler::new(db, Arc::new(EmitSender { emt_tx: tx }), shutdown.clone(), None);
    scheduler.prepare().await.unwrap();
    let handles = scheduler.start_workers();
    let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, Emt::LibScrapeReadyChanged(_)) {
                return;
            }
        }
        panic!("scheduler closed before idle readiness");
    })
    .await;
    cancel_and_join_workers(&shutdown, handles).await;
    event.expect("scheduler must become idle before cancellation");
}
