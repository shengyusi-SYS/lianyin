//! Real SQLite, worker handoff and final readiness notifications. The gate only
//! arranges when an external producer commits; it replaces no business owner.

use super::*;
use futures_util::FutureExt;
use lianyin_share::structs::{emit::Emt, library::Library, music::ScrapeStatus};
use std::fs;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[test]
fn local_recheck_invalidates_an_idle_sample_without_replacing_the_manual_receipt() {
    use lianyin_share::structs::library::RootScanPhase;
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let root = Library::new("root".into(), dir.path()).unwrap();
    db.create_library(&root).unwrap();
    let (tx, _) = unbounded_channel();
    let scheduler = ScrapeScheduler::disabled_for_tests(db, Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
    let id = scheduler.begin_accepted_scan("root");
    scheduler.finish_scan("root", &id, true, None);
    let sampled = scheduler.root_activity_tracker.token("root");
    let idle = RootLibraryScrapeStatsSnapshot {
        root_library_id: "root".into(),
        can_manual_scan: true,
        ..Default::default()
    };
    assert_eq!(
        scheduler.reserve_local_recheck("root").unwrap(),
        (true, Some(id.clone()))
    );
    assert_eq!(scheduler.root_activity_tracker.settle(sampled.as_ref(), &idle), None);
    let receipt = scheduler.root_activity("root").unwrap();
    assert_eq!(receipt.activity_id, id);
    assert_eq!(receipt.phase, RootScanPhase::Scraping);
    assert!(receipt.scan_stopped);
}

// T2: a worker may finish and publish after DB admission but before the producer
// registers its requeue. Arrange that interleaving at the DB completion boundary;
// actual queue/worker extraction is covered by the adjacent worker journeys.
#[tokio::test]
async fn cli_release_local_scan_requeue_after_worker_completion_settles_without_another_wake() {
    use lianyin_share::structs::library::{RootScanOrigin, RootScanPhase};
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let root = Library::new("Late requeue receipt".into(), dir.path()).unwrap();
    db.create_library(&root).unwrap();
    let path = dir.path().join("ready.wav");
    fs::write(&path, super::tests::minimal_wav_payload()).unwrap();
    let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
    music.private.library_id = Some(root.meta.id.clone());
    music.private.scrape_status = ScrapeStatus::Failed("previous extraction failed".into());
    let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
    db.observe_local_resources(&[(music.clone(), version)]).unwrap();
    let (tx, _rx) = unbounded_channel();
    let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
    let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit);
    let old = scheduler.begin_accepted_scan(&root.meta.id);
    scheduler.finish_scan(&root.meta.id, &old, false, None);
    scheduler.emit_root_stats_progress(&root.meta.id).await.unwrap();
    assert_eq!(
        scheduler.root_activity(&root.meta.id).unwrap().phase,
        RootScanPhase::Finished
    );

    let admitted = db.request_scrape_priority(&[music.meta.id.clone()]).unwrap();
    assert!(!admitted.is_empty());
    let work = db.claim_next_resource_metadata().unwrap().unwrap();
    assert!(db.finish_resource_metadata(&work, true).unwrap());
    scheduler.root_activity_tracker.mark_progressed(&root.meta.id);
    scheduler.emit_root_stats_progress(&root.meta.id).await.unwrap();
    scheduler.note_local_requeue_for_music_ids(&admitted).await;

    let current = scheduler.root_activity(&root.meta.id).unwrap();
    assert_ne!(current.activity_id, old);
    assert_eq!(current.origin, RootScanOrigin::LocalRequeue);
    assert_eq!(
        current.phase,
        RootScanPhase::Finished,
        "no further worker progress is available"
    );
    assert_eq!(current.result.unwrap().completed_count, 1);
}

async fn next_ready(rx: &mut UnboundedReceiver<Emt>) -> Vec<Library> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Emt::LibScrapeReadyChanged(libraries) = rx.recv().await.expect("worker channel closed") {
                return libraries;
            }
        }
    })
    .await
    .expect("worker must publish committed readiness")
}

async fn no_ready_after_wake_burst(scheduler: &ScrapeScheduler, rx: &mut UnboundedReceiver<Emt>) {
    let gate = Arc::new(hash_work::HashIdleGate::default());
    *scheduler.metadata_idle_gate.lock().unwrap() = Some(gate.clone());
    for _ in 0..100 {
        scheduler.notify_new_pending();
    }
    tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
        .await
        .expect("real worker must finish checking this wake burst");
    while let Ok(message) = rx.try_recv() {
        assert!(
            !matches!(message, Emt::LibScrapeReadyChanged(_)),
            "a wake hint without a readiness transition must not republish every library"
        );
    }
    gate.resume.notify_one();
}

#[tokio::test]
async fn catalog_idle_readiness_ignores_scan_batch_and_hash_only_wake_bursts() {
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let root = Library::new("Idle hints".into(), dir.path()).unwrap();
    db.create_library(&root).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
    let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
    let worker = tokio::spawn(worker_loop(0, scheduler.clone(), db.clone(), emit));
    assert!(next_ready(&mut rx).await[0].private.scrape_ready);

    db.update_library(root.meta.id.clone(), |mut library| {
        library.private.is_scanning = true;
        library.private.scrape_ready = false;
        Ok(library)
    })
    .unwrap();
    let activity_id = scheduler.begin_accepted_scan(&root.meta.id);
    // Phase 1 commits can wake an already empty metadata queue repeatedly.
    no_ready_after_wake_burst(&scheduler, &mut rx).await;

    db.update_library(root.meta.id.clone(), |mut library| {
        library.private.is_scanning = false;
        Ok(library)
    })
    .unwrap();
    scheduler.finish_scan(&root.meta.id, &activity_id, false, None);
    scheduler.emit_root_stats_progress(&root.meta.id).await.unwrap();
    assert!(next_ready(&mut rx).await[0].private.scrape_ready);
    assert!(matches!(
        rx.recv().await,
        Some(Emt::LibraryScrapeStatsProgress(LibraryScrapeStatsProgressMsg {
            is_complete: true,
            ..
        }))
    ));

    // Hash-only hints after the root is ready must not repeat the global sweep.
    no_ready_after_wake_burst(&scheduler, &mut rx).await;
    scheduler.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn catalog_idle_readiness_new_extraction_settles_without_waiting_for_another_scan() {
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let root = Library::new("Extraction".into(), dir.path()).unwrap();
    let other_dir = dir.path().join("other");
    fs::create_dir(&other_dir).unwrap();
    let other = Library::new("Still scanning".into(), &other_dir).unwrap();
    db.create_library(&root).unwrap();
    db.create_library(&other).unwrap();
    let (tx, mut rx) = unbounded_channel();
    let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
    let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
    let worker = tokio::spawn(worker_loop(0, scheduler.clone(), db.clone(), emit));
    next_ready(&mut rx).await;

    let path = dir.path().join("ready.wav");
    fs::write(&path, super::tests::minimal_wav_payload()).unwrap();
    let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
    music.private.library_id = Some(root.meta.id.clone());
    music.private.scrape_status = ScrapeStatus::Completed;
    db.batch_insert_music(vec![music.clone()]).unwrap();

    // A separate root stays in discovery while this root gets new extraction
    // work after the initial recovery sweep has already completed.
    db.update_library(other.meta.id.clone(), |mut library| {
        library.private.is_scanning = true;
        library.private.scrape_ready = false;
        Ok(library)
    })
    .unwrap();
    scheduler.begin_accepted_scan(&other.meta.id);
    db.update_library(root.meta.id.clone(), |mut library| {
        library.private.scrape_ready = false;
        Ok(library)
    })
    .unwrap();
    db.requeue_music_metadata_for_scan(&music.meta.id, Some(&root.meta.id))
        .unwrap();
    scheduler.notify_new_pending();
    let ready = next_ready(&mut rx).await;
    assert!(
        ready
            .iter()
            .find(|library| library.meta.id == root.meta.id)
            .unwrap()
            .private
            .scrape_ready
    );
    let other = ready.iter().find(|library| library.meta.id == other.meta.id).unwrap();
    assert!(other.private.is_scanning);
    assert!(!other.private.scrape_ready);
    assert_eq!(
        db.get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::Completed
    );
    scheduler.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn catalog_idle_readiness_failed_worker_and_scan_settlement_retry_without_new_work() {
    for queued_metadata in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let root = Library::new("Retry settlement".into(), dir.path()).unwrap();
        db.create_library(&root).unwrap();
        let (tx, mut rx) = unbounded_channel();
        let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
        let worker = tokio::spawn(worker_loop(0, scheduler.clone(), db.clone(), emit));
        next_ready(&mut rx).await;
        assert!(scheduler.library_watch_notify.notified().now_or_never().is_some());

        let path = dir.path().join("retry.wav");
        fs::write(&path, super::tests::minimal_wav_payload()).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.private.library_id = Some(root.meta.id.clone());
        music.private.scrape_status = ScrapeStatus::Completed;
        db.batch_insert_music(vec![music.clone()]).unwrap();
        db.update_library(root.meta.id.clone(), |mut library| {
            library.private.scrape_ready = false;
            Ok(library)
        })
        .unwrap();
        let activity_id = scheduler.begin_accepted_scan(&root.meta.id);
        scheduler.finish_scan(&root.meta.id, &activity_id, false, None);

        // Modify only this test's own SQLite fixture. The real transaction fails;
        // no worker, persistence owner or published result is replaced. AppDb has
        // no equivalent injection hook at the readiness transaction boundary.
        let fixture = rusqlite::Connection::open(dir.path().join("lianyin.db")).unwrap();
        fixture
            .execute_batch(
                "CREATE TRIGGER fail_ready_settlement BEFORE UPDATE OF scrape_ready ON library
                 WHEN NEW.scrape_ready = 1
                 BEGIN SELECT RAISE(FAIL, 'test ready settlement failure'); END;",
            )
            .unwrap();
        let gate = Arc::new(hash_work::HashIdleGate::default());
        *scheduler.metadata_idle_gate.lock().unwrap() = Some(gate.clone());
        if queued_metadata {
            db.requeue_music_metadata_for_scan(&music.meta.id, Some(&root.meta.id))
                .unwrap();
            scheduler.notify_new_pending();
        } else {
            // The same production entry is called by zero-change scan completion;
            // its committed root facts have no metadata task to wake a retry owner.
            scheduler.emit_root_stats_progress(&root.meta.id).await.unwrap_err();
        }
        tokio::time::timeout(Duration::from_secs(5), gate.reached.notified())
            .await
            .unwrap();
        assert_eq!(
            db.get_music_file_detail(&music.meta.id)
                .unwrap()
                .unwrap()
                .private
                .scrape_status,
            ScrapeStatus::Completed
        );
        assert!(
            !db.get_list_library(None, &ParentFilter::Root).unwrap()[0]
                .private
                .scrape_ready
        );
        let watcher = scheduler.library_watch_notify.notified();
        tokio::pin!(watcher);
        watcher.as_mut().enable();
        fixture.execute_batch("DROP TRIGGER fail_ready_settlement;").unwrap();
        gate.resume.notify_one();

        assert!(next_ready(&mut rx).await[0].private.scrape_ready);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rx.recv().await.unwrap() {
                    Emt::LibraryScrapeStatsProgress(progress) if progress.is_complete => {
                        assert!(!progress.snapshot.is_busy);
                        break;
                    }
                    Emt::LibScrapeReadyChanged(_) => {
                        panic!("recovery duplicated ready; queued_metadata={queued_metadata}");
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), watcher).await.unwrap();
        assert!(
            db.get_list_library(None, &ParentFilter::Root).unwrap()[0]
                .private
                .scrape_ready
        );
        while let Ok(message) = rx.try_recv() {
            assert!(
                !matches!(message, Emt::LibScrapeReadyChanged(_)),
                "recovery duplicated ready; queued_metadata={queued_metadata}"
            );
        }
        scheduler.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
    }
}
