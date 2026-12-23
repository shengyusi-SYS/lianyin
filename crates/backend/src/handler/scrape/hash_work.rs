//! Bounded full-file readers, independent of tag/lyrics readiness.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use lianyin_media::file_identity::{FileIdentityCheck, FileIdentityError, hash_file_for_observation_with_cancel};
use lianyin_share::structs::resource::{ResourceContentConfirmation, ResourceFileVersion};
use tracing::warn;

use crate::db::{AppDb, ResourceHashTask};
use crate::local_read_limits::SourceReadPermit;
use lianyin_share::structs::emit::MusicMetadataUpdatedMsg;

use super::ScrapeScheduler;

pub(super) fn content_confirmation_update(
    db: &AppDb,
    confirmation: ResourceContentConfirmation,
) -> MusicMetadataUpdatedMsg {
    let ResourceContentConfirmation::Confirmed { music_id, redirects } = confirmation else {
        return MusicMetadataUpdatedMsg::default();
    };
    let ids: BTreeSet<_> = std::iter::once(music_id)
        .chain(redirects.iter().map(|redirect| redirect.effective_id.clone()))
        .collect();
    let mut metas = Vec::new();
    for id in ids {
        match db.get_music_file_detail(&id) {
            Ok(Some(music)) => metas.push(music.meta),
            Ok(None) => {}
            Err(error) => warn!(music_id = %id, error = %error, "读取摘要确认后的资料通知失败"),
        }
    }
    MusicMetadataUpdatedMsg {
        metas,
        redirects,
        ..Default::default()
    }
}

async fn settle_failure(scheduler: &ScrapeScheduler, task: &ResourceHashTask, error: &anyhow::Error) {
    if scheduler.shutdown.is_cancelled() {
        return;
    }
    let mut missing_owner = None;
    if error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        })
    }) {
        match scheduler.db.mark_local_resource_missing(task.observation) {
            Ok(owner) => missing_owner = owner,
            Err(error) => {
                warn!(instance_id = %task.observation.instance_id, error = %error, "记录摘要资源缺失失败")
            }
        }
    }
    if let Err(error) = scheduler.db.fail_resource_hash(task) {
        warn!(instance_id = %task.observation.instance_id, error = %error, "结算文件摘要失败，重启恢复仍会重置领取");
    }
    scheduler.publish_resource_ids(missing_owner).await;
}

#[cfg(test)]
async fn hash_claimed_resource(
    scheduler: &ScrapeScheduler,
    claim: ResourceHashTask,
) -> Result<Option<ResourceContentConfirmation>> {
    let source = Arc::new(scheduler.hash_source_reads.acquire(Path::new(&claim.local_path)).await);
    hash_claimed_resource_with_source(scheduler, claim, source).await
}

async fn hash_claimed_resource_with_source(
    scheduler: &ScrapeScheduler,
    claim: ResourceHashTask,
    source: Arc<SourceReadPermit>,
) -> Result<Option<ResourceContentConfirmation>> {
    let version = match read_version(claim.local_path.clone(), source.clone()).await {
        Ok(version) => version,
        Err(error) => {
            settle_failure(scheduler, &claim, &error).await;
            return Err(error);
        }
    };
    if scheduler.shutdown.is_cancelled() {
        return Ok(None);
    }
    let task = match prepare_hash_task(scheduler, &claim, version) {
        Ok(Some(task)) => task,
        Ok(None) => return Ok(None),
        Err(error) => {
            settle_failure(scheduler, &claim, &error).await;
            return Err(error);
        }
    };
    let path = task.local_path.clone();
    let expected = task.observation.file_version;
    let shutdown = scheduler.shutdown.clone();
    // Await this one reader rather than detaching a blocking hash on cancel.
    // A blocked OS read can still outlive the runtime's bounded join timeout;
    // it owns no DB and checks cancellation before returning a complete key.
    let hash_source = source.clone();
    let result = blocking::unblock(move || {
        let _source = hash_source;
        hash_file_for_observation_with_cancel(Path::new(&path), expected, || shutdown.is_cancelled())
    })
    .await
    .map_err(anyhow::Error::from);
    if scheduler.shutdown.is_cancelled() {
        return Ok(None);
    }
    let result = async {
        match result? {
            FileIdentityCheck::Verified { content_key, .. } => scheduler
                .db
                .confirm_resource_content(task.observation, &content_key)
                .map(Some),
            FileIdentityCheck::Changed => {
                requeue_changed_hash_with_source(scheduler, &task, source).await?;
                Ok(None)
            }
        }
    }
    .await;
    if let Err(error) = &result {
        if !matches!(
            error.downcast_ref::<FileIdentityError>(),
            Some(FileIdentityError::Cancelled)
        ) {
            settle_failure(scheduler, &task, error).await;
        }
    }
    result
}

fn prepare_hash_task(
    scheduler: &ScrapeScheduler,
    task: &ResourceHashTask,
    version: ResourceFileVersion,
) -> Result<Option<ResourceHashTask>> {
    let current = scheduler.db.prepare_resource_hash(task, version)?;
    // None can mean a new observation was committed but basic mode revoked
    // its hash eligibility. Its metadata still needs the original worker.
    if current
        .as_ref()
        .is_none_or(|current| current.observation != task.observation)
    {
        scheduler.notify_new_pending();
    }
    Ok(current)
}

async fn read_version(path: String, source: Arc<SourceReadPermit>) -> Result<ResourceFileVersion> {
    blocking::unblock(move || {
        let _source = source;
        Ok(lianyin_media::file_identity::resource_file_version(
            &std::fs::metadata(path)?,
        )?)
    })
    .await
}

#[cfg(test)]
async fn requeue_changed_hash(scheduler: &ScrapeScheduler, task: &ResourceHashTask) -> Result<()> {
    let source = Arc::new(scheduler.hash_source_reads.acquire(Path::new(&task.local_path)).await);
    requeue_changed_hash_with_source(scheduler, task, source).await
}

async fn requeue_changed_hash_with_source(
    scheduler: &ScrapeScheduler,
    task: &ResourceHashTask,
    source: Arc<SourceReadPermit>,
) -> Result<()> {
    let version = read_version(task.local_path.clone(), source).await?;
    if !scheduler.shutdown.is_cancelled()
        && let Some(current) = prepare_hash_task(scheduler, task, version)?
    {
        scheduler.db.requeue_resource_hash(&current)?;
    }
    Ok(())
}

/// A one-shot test rendezvous at the real empty-queue/await handoff.
#[cfg(test)]
#[derive(Default)]
pub(super) struct HashIdleGate {
    pub(super) reached: tokio::sync::Notify,
    pub(super) resume: tokio::sync::Notify,
}

pub(super) async fn run(scheduler: Arc<ScrapeScheduler>) {
    let mut buffer = MusicMetadataUpdatedMsg::default();
    let mut last_emit = Instant::now();
    while !scheduler.shutdown.is_cancelled() {
        let notified = scheduler.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let (task, reader) = match scheduler.claim_from_free_directory(
            &scheduler.hash_reads,
            &scheduler.hash_source_reads,
            |reading, sources| scheduler.db.claim_resource_hash_outside_sources(reading, sources),
            |task| task.library_id.clone(),
            |task| &task.local_path,
        ) {
            Ok(Some(claimed)) => claimed,
            Ok(None) => {
                flush_identity_batch(&mut buffer, &mut last_emit, &scheduler).await;
                #[cfg(test)]
                {
                    let gate = scheduler.hash_idle_gate.lock().unwrap().take();
                    if let Some(gate) = gate {
                        gate.reached.notify_one();
                        tokio::select! {
                            _ = scheduler.shutdown.cancelled() => break,
                            _ = gate.resume.notified() => {},
                        }
                    }
                }
                tokio::select! {
                    biased;
                    _ = scheduler.shutdown.cancelled() => break,
                    _ = &mut notified => {},
                }
                continue;
            }
            Err(error) => {
                warn!(error = %error, "领取文件摘要任务失败");
                tokio::select! {
                    biased;
                    _ = scheduler.shutdown.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                }
                continue;
            }
        };
        let work = hash_claimed_resource_with_source(&scheduler, task, reader.source.clone());
        tokio::pin!(work);
        let result = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(last_emit + Duration::from_millis(200))), if !buffer.is_empty() => {
                flush_identity_batch(&mut buffer, &mut last_emit, &scheduler).await;
                work.await
            }
            result = &mut work => result,
        };
        match result {
            Ok(Some(confirmation)) => buffer.append(content_confirmation_update(&scheduler.db, confirmation)),
            Ok(_) => {}
            Err(error) => warn!(error = %error, "文件摘要任务失败"),
        }
        drop(reader);
        if scheduler.shutdown.is_cancelled() {
            break;
        }
        if buffer.metas.len() >= 50 || last_emit.elapsed() >= Duration::from_millis(200) {
            flush_identity_batch(&mut buffer, &mut last_emit, &scheduler).await;
        }
    }
}

async fn flush_identity_batch(
    buffer: &mut MusicMetadataUpdatedMsg,
    last_emit: &mut Instant,
    scheduler: &ScrapeScheduler,
) {
    if !buffer.is_empty() {
        scheduler.publish_resource_updated(std::mem::take(buffer)).await;
        *last_emit = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{
        emit::{Emt, LibraryScrapeStatsProgressMsg},
        library::Library,
        music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
        resource::FileContentKey,
    };

    // T2-heavy: real migrated AppDb -> eligibility -> Notify -> worker ->
    // publication -> foreground read. Only synthetic media; see the inventory.
    #[tokio::test]
    async fn t2_heavy_startup_catalog_capacity() {
        let started = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let files = dir.path().join("files");
        std::fs::create_dir(&files).unwrap();
        db.create_library(&Library::new("capacity".into(), &files).unwrap())
            .unwrap();
        db.set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: "capacity".to_string(),
            basic_mode: Some(true),
            auto_watch: Some(false),
            ..Default::default()
        })
        .unwrap();
        let path = files.join("empty.bin");
        std::fs::write(&path, []).unwrap();
        let music = Music {
            meta: MusicMeta {
                id: MusicId::new(),
                title: "Capacity target".into(),
                ..Default::default()
            },
            private: MusicPrivate {
                local_path: lianyin_share::normalize_path(&path),
                library_id: Some("capacity".into()),
                scrape_status: ScrapeStatus::Completed,
                ..Default::default()
            },
            ..Default::default()
        };
        let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
        // Fixture seeding only: the private synthetic DB already ran all real
        // migrations. Claims, policy, commit and reads below go through AppDb.
        let conn = rusqlite::Connection::open(dir.path().join("lianyin.db")).unwrap();
        conn.execute_batch("BEGIN;
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<499999)
            INSERT INTO music(id,title,library_id,local_path,scrape_status)
            SELECT printf('%08x-0000-4000-8000-%012x',i,i),'Deferred','capacity','/synthetic/deferred/'||i,'completed' FROM n;
            INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observed_size)
            SELECT id,id,local_path,library_id,0 FROM music WHERE local_path LIKE '/synthetic/deferred/%';
            COMMIT;").unwrap();
        let prepared = started.elapsed();
        // Same dataset/environment control: replay the original empty lookup
        // and its verified generic index, without changing claims or data.
        use rusqlite::OptionalExtension;
        let old_started = Instant::now();
        let mut old_lookup = conn
            .prepare(
                "SELECT id FROM music_resource_instance INDEXED BY idx_resource_hash_work
            WHERE hash_state='pending' AND content_digest IS NULL AND music_id IS NOT NULL
            AND source_retired=0 AND availability IN ('unknown','available')
            AND (COALESCE(hash_requested_revision=observation_revision,0) OR NOT COALESCE(
                (SELECT basic_mode FROM library_scan_policy s WHERE s.library_id=music_resource_instance.library_id),0))
            ORDER BY id LIMIT 1",
            )
            .unwrap();
        assert!(
            old_lookup
                .query_row([], |row| row.get::<_, String>(0))
                .optional()
                .unwrap()
                .is_none()
        );
        let old_steps = old_lookup.get_status(rusqlite::StatementStatus::VmStep);
        let old_time = old_started.elapsed();
        drop(old_lookup);
        let empty_check = Instant::now();
        assert!(
            db.claim_next_resource_hash().unwrap().is_none(),
            "basic-mode resources are deferred"
        );
        let empty_check_time = empty_check.elapsed();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db.clone(), Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        scheduler.prepare().await.unwrap();
        let gate = Arc::new(HashIdleGate::default());
        *scheduler.hash_idle_gate.lock().unwrap() = Some(gate.clone());
        let worker = tokio::spawn(run(scheduler.clone()));
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            gate.reached.notified().await;
            // The real worker has checked empty and released SQLite's lock,
            // but has not yet awaited its registered work notification.
            let foreground = Instant::now();
            assert_eq!(
                db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
                "Capacity target"
            );
            let foreground_time = foreground.elapsed();
            assert!(db.request_completed_resource_hash(observation).unwrap());
            assert!(db.request_completed_resource_hash(observation).unwrap());
            scheduler.notify_new_pending();
            gate.resume.notify_one();
            loop {
                match rx.recv().await.unwrap() {
                    Emt::MusicMetadataUpdated(update) if update.metas.iter().any(|meta| meta.id == music.meta.id) => {
                        break;
                    }
                    _ => {}
                }
            }
            let counts: (i64, i64, i64) = conn
                .query_row(
                    "SELECT count(*),sum(content_digest IS NOT NULL),sum(hash_state='pending' AND hash_requested_revision IS NULL AND availability='unknown') FROM music_resource_instance",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(counts, (500000, 1, 499999), "all other basic-mode observations remain deferred and unchanged");
            let key: String = conn
                .query_row(
                    "SELECT content_digest FROM music_resource_instance WHERE id=?1",
                    [observation.instance_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(key, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
            assert!(db.claim_next_resource_hash().unwrap().is_none());
            assert!(!db.request_completed_resource_hash(observation).unwrap());
            println!(
                "capacity=500000 prepare_ms={} old_empty_ms={} old_vm_steps={} new_empty_us={} foreground_read_us={} journey_ms={}",
                prepared.as_millis(),
                old_time.as_millis(),
                old_steps,
                empty_check_time.as_micros(),
                foreground_time.as_micros(),
                started.elapsed().as_millis()
            );
        })
        .await;
        scheduler.shutdown.cancel();
        worker.await.unwrap();
        result.expect("capacity journey must publish the one eligible file without polling");
    }

    #[tokio::test]
    async fn startup_catalog_prepare_failure_stays_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        db.drop_sqlite_table_for_test("music").unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db, Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        assert!(scheduler.prepare().await.is_err());
    }

    #[tokio::test]
    async fn startup_hash_reobservation_wakes_metadata() {
        // Both producers use real file observations and AppDb commits. The
        // second case enters at the filesystem reader's Changed result; the
        // full-file hashing algorithm is outside this notification regression.
        for after_read in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = AppDb::new_for_test(dir.path()).unwrap();
            let root = dir.path().join("files");
            std::fs::create_dir(&root).unwrap();
            db.create_library(&Library::new("root".into(), &root).unwrap()).unwrap();
            db.set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
                library_id: "root".to_string(),
                basic_mode: Some(true),
                auto_watch: Some(false),
                ..Default::default()
            })
            .unwrap();
            let path = root.join("sample.wav");
            std::fs::write(
                &path,
                [
                    b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0, 0, 0,
                    1, 0, 1, 0, 0x44, 0xAC, 0, 0, 0x88, 0x58, 0x01, 0, 2, 0, 16, 0, b'd', b'a', b't', b'a', 0, 0, 0, 0,
                ],
            )
            .unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(100)))
                .unwrap();
            let version = lianyin_media::file_identity::resource_file_version(&file.metadata().unwrap()).unwrap();
            let music = Music {
                meta: MusicMeta {
                    id: MusicId::new(),
                    title: "Before scan".into(),
                    ..Default::default()
                },
                private: MusicPrivate {
                    local_path: lianyin_share::normalize_path(&path),
                    library_id: Some("root".into()),
                    scrape_status: ScrapeStatus::Completed,
                    ..Default::default()
                },
                ..Default::default()
            };
            let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
            assert!(db.claim_next_resource_metadata().unwrap().is_none());
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
            let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
            scheduler.prepare().await.unwrap();
            let worker = tokio::spawn(super::super::worker_loop(0, scheduler.clone(), db.clone(), emit));
            let outcome = tokio::time::timeout(Duration::from_secs(5), async {
                // This notification is emitted after the real empty check,
                // with the next work waiter already registered. No sleeps.
                while !matches!(rx.recv().await, Some(Emt::LibScrapeReadyChanged(_))) {}
                assert!(db.request_completed_resource_hash(observation).unwrap());
                let claim = db.claim_next_resource_hash().unwrap().unwrap();
                if after_read {
                    assert!(db.prepare_resource_hash(&claim, version).unwrap().is_some());
                }
                file.set_times(
                    std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(200)),
                )
                .unwrap();
                if after_read {
                    requeue_changed_hash(&scheduler, &claim).await.unwrap();
                } else {
                    assert!(hash_claimed_resource(&scheduler, claim).await.unwrap().is_none());
                }
                loop {
                    if let Some(Emt::MusicMetadataUpdated(update)) = rx.recv().await
                        && update.metas.iter().any(|meta| meta.id == music.meta.id)
                    {
                        break;
                    }
                }
                let current = db.get_music_file_detail(&music.meta.id).unwrap().unwrap();
                assert_eq!(current.private.scrape_status, ScrapeStatus::Completed);
                assert_eq!(current.meta.id, music.meta.id);
                assert!(current.meta.content_key.is_none());
                assert!(!db.request_completed_resource_hash(observation).unwrap());
                assert!(db.claim_next_resource_hash().unwrap().is_none());
            })
            .await;
            scheduler.shutdown.cancel();
            worker.await.unwrap();
            outcome.expect("reobservation must wake metadata without a watcher or another notification");
        }
    }

    #[tokio::test]
    async fn catalog_resource_hash_worker_refreshes_root_file_stats_and_missing_resource_consumers() {
        // T2: a hash-only worker changes actual resource bindings/readiness without the tag worker's stats flush.
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let root = dir.path().join("files");
        std::fs::create_dir(&root).unwrap();
        db.create_library(&Library::new("root".into(), &root).unwrap()).unwrap();
        let observe = |name: &str, status: ScrapeStatus| {
            let path = root.join(name);
            std::fs::write(&path, b"synthetic exact file bytes").unwrap();
            let music = Music {
                meta: MusicMeta {
                    id: MusicId::new(),
                    title: name.into(),
                    ..Default::default()
                },
                private: MusicPrivate {
                    local_path: lianyin_share::normalize_path(&path),
                    library_id: Some("root".into()),
                    scrape_status: status,
                    ..Default::default()
                },
                ..Default::default()
            };
            let version =
                lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
            let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
            (music, observation, path)
        };
        let (canonical, observation, _) = observe("a.bin", ScrapeStatus::Completed);
        let key =
            FileContentKey::from_blake3_hex(blake3::hash(b"synthetic exact file bytes").to_hex().as_str()).unwrap();
        db.confirm_resource_content(observation, &key).unwrap();
        let (duplicate, _, _) = observe("b.bin", ScrapeStatus::Pending);
        // A redirect can leave the per-file extraction owner in a different root from the effective catalog.
        let other_root = dir.path().join("other-files");
        std::fs::create_dir(&other_root).unwrap();
        db.create_library(&Library::new("root-other".into(), &other_root).unwrap())
            .unwrap();
        let other_path = other_root.join("c.bin");
        std::fs::write(&other_path, b"synthetic exact file bytes").unwrap();
        let mut other = duplicate.clone();
        other.meta.id = MusicId::new();
        other.private.local_path = lianyin_share::normalize_path(&other_path);
        other.private.library_id = Some("root-other".into());
        let other_version =
            lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&other_path).unwrap()).unwrap();
        let other_id = other.meta.id.clone();
        db.observe_local_resources(&[(other, other_version)]).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db.clone(), Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        let worker = tokio::spawn(run(scheduler.clone()));
        let outcome = tokio::time::timeout(Duration::from_secs(3), async {
            let mut saw_identity = false;
            let mut saw_other_identity = false;
            let mut first = None::<LibraryScrapeStatsProgressMsg>;
            let mut other = None::<LibraryScrapeStatsProgressMsg>;
            while !saw_identity
                || !saw_other_identity
                || first.as_ref().is_none_or(|p| p.snapshot.total_count != 1)
                || other.as_ref().is_none_or(|p| p.snapshot.total_count != 1)
            {
                match rx.recv().await.expect("live worker emitter") {
                    Emt::MusicMetadataUpdated(update) => {
                        saw_identity |= update.redirects.iter().any(|route| {
                            route.previous_id == duplicate.meta.id && route.effective_id == canonical.meta.id
                        });
                        saw_other_identity |= update
                            .redirects
                            .iter()
                            .any(|route| route.previous_id == other_id && route.effective_id == canonical.meta.id);
                    }
                    Emt::LibraryScrapeStatsProgress(progress) if progress.snapshot.root_library_id == "root" => {
                        first = Some(progress)
                    }
                    Emt::LibraryScrapeStatsProgress(progress) if progress.snapshot.root_library_id == "root-other" => {
                        other = Some(progress)
                    }
                    _ => {}
                }
            }
            let first = first.unwrap();
            let other = other.unwrap();
            assert!(saw_identity);
            assert_eq!(
                other.snapshot.total_count, 1,
                "the previous identity's resource root must also refresh"
            );
            assert_eq!(other.snapshot.completed_count, 1);
            assert!(other.snapshot.is_busy);
            assert_eq!(first.snapshot.root_library_id, "root");
            assert_eq!(
                first.snapshot.total_count, 1,
                "current catalog counts the confirmed identity once, independently of file work"
            );
            assert_eq!(
                first.snapshot.completed_count, 1,
                "adopted catalog metadata is already complete"
            );
            assert!(first.snapshot.is_busy && !first.snapshot.can_manual_scan);
            assert_eq!(db.get_root_scrape_stats("root").unwrap().unfinished_count, 1);
            assert_eq!(db.get_root_scrape_stats("root-other").unwrap().unfinished_count, 1);
            // Persist a previously observed file that is already absent before the worker can claim it.
            // Creating and deleting it after admission would race the live hash worker.
            let missing = Music {
                meta: MusicMeta {
                    id: MusicId::new(),
                    title: "missing.bin".into(),
                    ..Default::default()
                },
                private: MusicPrivate {
                    local_path: lianyin_share::normalize_path(&root.join("missing.bin")),
                    library_id: Some("root".into()),
                    scrape_status: ScrapeStatus::Pending,
                    ..Default::default()
                },
                ..Default::default()
            };
            db.observe_local_resources(&[(missing.clone(), observation.file_version)])
                .unwrap();
            scheduler.notify_new_pending();
            let mut saw_missing = false;
            loop {
                match rx.recv().await.expect("live worker emitter") {
                    Emt::MusicMetadataUpdated(update) => {
                        saw_missing |= update.metas.iter().any(|meta| meta.id == missing.meta.id)
                    }
                    Emt::LibraryScrapeStatsProgress(progress)
                        if saw_missing && progress.snapshot.root_library_id == "root" =>
                    {
                        assert!(saw_missing, "resource status changes must invalidate mounted consumers");
                        assert_eq!(progress.snapshot.completed_count, 1);
                        assert_eq!(
                            progress.snapshot.total_count, 1,
                            "missing files leave current source content"
                        );
                        assert_eq!(progress.snapshot.failed_count, 0);
                        assert!(
                            matches!(
                                db.get_music_file_detail(&missing.meta.id)
                                    .unwrap()
                                    .unwrap()
                                    .private
                                    .scrape_status,
                                ScrapeStatus::Failed(_)
                            ),
                            "the missing catalog is retained with its settled failure"
                        );
                        assert!(
                            !progress.snapshot.can_manual_scan,
                            "the duplicate still has independent pending extraction"
                        );
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await;
        scheduler.shutdown.cancel();
        worker.await.unwrap();
        assert_eq!(
            db.resolve_music_identity(&duplicate.meta.id).unwrap(),
            Some(canonical.meta.id)
        );
        outcome.expect("resource changes must publish current file stats and metadata invalidations");
    }
}
