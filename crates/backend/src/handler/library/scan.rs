mod discovery;

// Native profile selection isolates cover files on each supported desktop host.
#[cfg(all(test, any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod cover_repair_tests;

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;
use tokio::time::{Duration, Instant};

use crate::{
    handler::Handler,
    handler::scrape::{RootActivityErrorKind, ScrapeScheduler},
};
use anyhow::{Result, anyhow};
use discovery::ScanOutcome;
use lianyin_share::structs::{
    emit::{CatalogScopeChangedMsg, EmitSenderTrait},
    invoke::ParentFilter,
    library::{LibraryScanProcess, LibraryScanScope},
    music::MusicId,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};

#[derive(Clone, Default)]
pub(super) struct ScanHints {
    pub(super) files: HashSet<PathBuf>,
    pub(super) subtrees: HashSet<PathBuf>,
}

#[derive(Default)]
pub(super) struct ScanChanges {
    pub(super) music_ids: BTreeSet<MusicId>,
    pub(super) changed_libraries: BTreeSet<String>,
    departed_directories: BTreeSet<String>,
}

impl ScanChanges {
    fn depart(&mut self, id: MusicId, path: &str) {
        self.music_ids.insert(id);
        if let Some(parent) = Path::new(path).parent() {
            self.departed_directories.insert(lianyin_share::normalize_path(parent));
        }
    }
}

pub(super) fn valid_hint(root: &Path, path: &Path) -> bool {
    path != root
        && path.strip_prefix(root).is_ok_and(|relative| {
            !relative.components().any(|component| {
                matches!(component, std::path::Component::ParentDir)
                    || component.as_os_str().to_str().is_some_and(|name| name.starts_with('.'))
            })
        })
}

fn affected_scan_scope(root: &str, hints: Option<&ScanHints>) -> LibraryScanScope {
    let mut scope = LibraryScanScope {
        root_path: root.to_owned(),
        ..Default::default()
    };
    let Some(hints) = hints else {
        scope.subtrees.push(root.to_owned());
        return scope;
    };
    let root = Path::new(root);
    let subtrees: HashSet<_> = hints.subtrees.iter().filter(|path| valid_hint(root, path)).collect();
    let directories: BTreeSet<_> = hints
        .files
        .iter()
        .chain(subtrees.iter().copied())
        .filter(|path| valid_hint(root, path))
        .filter_map(|path| path.parent())
        .filter(|directory| !subtrees.iter().any(|path| directory.starts_with(path)))
        .map(lianyin_share::normalize_path)
        .collect();
    let subtrees: BTreeSet<_> = subtrees
        .iter()
        .filter(|path| {
            !path
                .ancestors()
                .skip(1)
                .any(|ancestor| hints.subtrees.contains(ancestor))
        })
        .map(|path| lianyin_share::normalize_path(path))
        .collect();
    scope.direct_directories = directories.into_iter().collect();
    scope.subtrees = subtrees.into_iter().collect();
    scope
}

#[cfg(test)]
impl FromIterator<PathBuf> for ScanHints {
    fn from_iter<T: IntoIterator<Item = PathBuf>>(iter: T) -> Self {
        Self {
            files: iter.into_iter().collect(),
            ..Default::default()
        }
    }
}

async fn emit_immediate_root_completion_ready_if_idle(
    db: &crate::db::AppDb,
    emit_sender: &crate::emit_sender::EmitSenderArc,
    root_library_id: &str,
) -> Result<bool> {
    if db.root_has_unfinished_scrape(root_library_id)? {
        return Ok(false);
    }

    db.recompute_scrape_ready_all()?;
    let roots = db.get_list_library(None, &ParentFilter::Root)?;
    emit_sender.lib_scrape_ready_changed(roots).await;
    Ok(true)
}

impl Handler {
    /// Phase 1 只观测、收录和重新入队；缺失定位不授予删除目录资料的权力。
    /// 在阻塞任务中扫描，成功和失败都将已提交任务交给后台刮削并结束扫描周期。
    #[cfg(test)]
    #[tracing::instrument(skip_all, fields(root_library_id = %root_library_id))]
    pub(super) async fn scan_library(&self, root_library_id: String, activity_id: String) -> Result<()> {
        self.scan_library_scoped(root_library_id, activity_id, None).await
    }

    pub(super) async fn scan_library_scoped(
        &self,
        root_library_id: String,
        activity_id: String,
        paths: Option<ScanHints>,
    ) -> Result<()> {
        debug!("Scanning library");
        let shutdown = self.scrape_scheduler.scan_shutdown();
        let Some(cancellation) = self
            .scrape_scheduler
            .enumeration_cancellation(&root_library_id, &activity_id)
        else {
            return Ok(());
        };
        let full_scan = paths.is_none();
        let (result, changes, scan_scope) = self
            .scan_library_inner(root_library_id.clone(), paths, cancellation.clone(), shutdown.clone())
            .await;
        let changed_libraries = changes.changed_libraries.clone();
        let result = finish_scan_cycle(
            &self.db,
            &self.emit_sender,
            &self.scrape_scheduler,
            &root_library_id,
            &activity_id,
            result,
            changes,
            scan_scope.clone(),
        )
        .await;
        self.publish_library_member_changes(changed_libraries).await;
        // The original scan task owns repair, after catalog/ready publication.
        // Artwork cannot hold the library's scan/list/playback state open.
        if let Some(scan_scope) = scan_scope.as_ref().filter(|_| !cancellation.is_cancelled()) {
            let repair_scope = (!full_scan).then_some(scan_scope);
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {},
                _ = cancellation.cancelled() => {},
                repair = self.repair_library_cover_files(&root_library_id, false, Some(&cancellation), repair_scope) => {
                    if let Err(error) = repair {
                        warn!(%error, "library artwork repair unavailable; next scan can retry");
                    }
                }
            }
        }
        result
    }

    async fn scan_library_inner(
        &self,
        root_library_id: String,
        paths: Option<ScanHints>,
        cancellation: CancellationToken,
        shutdown: CancellationToken,
    ) -> (Result<ScanOutcome>, ScanChanges, Option<LibraryScanScope>) {
        let root_library = self
            .db
            .get_list_library(Some(vec![root_library_id.clone()]), &ParentFilter::Any)
            .and_then(|libraries| {
                libraries
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("Library with ID {} not found", root_library_id))
            });
        let root_library = match root_library {
            Ok(root) => root,
            Err(error) => return (Err(error), ScanChanges::default(), None),
        };
        let scan_scope = affected_scan_scope(&root_library.meta.path, paths.as_ref());
        self.scrape_scheduler.register_local_read_root(&root_library.meta.path);
        let commits = Arc::new(Notify::new());
        let scheduler = self.scrape_scheduler.clone();
        let committed = commits.clone();
        let scan = discovery::scan_files_scoped(
            self.db.clone(),
            root_library,
            paths,
            cancellation.clone(),
            Some(&self.scrape_scheduler.root_scans),
            move || {
                scheduler.notify_new_pending();
                committed.notify_one();
            },
        );
        tokio::pin!(scan);
        let mut next_notice = Instant::now();
        let mut pending = false;
        loop {
            tokio::select! {
                (result, changes) = &mut scan => return (result, changes, Some(scan_scope)),
                _ = shutdown.cancelled(), if !cancellation.is_cancelled() => cancellation.cancel(),
                _ = commits.notified() => pending = true,
                _ = tokio::time::sleep_until(next_notice), if pending => {
                    pending = false;
                    next_notice = Instant::now() + Duration::from_millis(250);
                    if let Ok(rows) = self.db.get_list_library(Some(vec![root_library_id.clone()]), &ParentFilter::Any)
                        && let Some(library) = rows.into_iter().next()
                    {
                        self.emit_sender.lib_scan_process(vec![LibraryScanProcess {
                            library_id: root_library_id.clone(),
                            folder_count: library.stats.children_count,
                            music_count: library.stats.music_count,
                            total_size: library.stats.total_size,
                            is_scanning: true,
                            scan_scope: Some(scan_scope.clone()),
                        }]).await;
                    }
                }
            }
        }
    }
}

// Phase 1 has ended even when observation or a later batch failed. Already committed
// Pending rows still belong to the scraper; its own completion must remain observable.
async fn finish_scan_cycle(
    db: &crate::db::AppDb,
    emit: &crate::emit_sender::EmitSenderArc,
    scheduler: &ScrapeScheduler,
    root_library_id: &str,
    activity_id: &str,
    scan_result: Result<ScanOutcome>,
    changes: ScanChanges,
    mut scan_scope: Option<LibraryScanScope>,
) -> Result<()> {
    let cleanup = {
        let _write = scheduler.root_scans.lock().expect("root scan registry poisoned");
        if scheduler
            .root_activity(root_library_id)
            .is_none_or(|activity| activity.activity_id != activity_id)
        {
            return Ok(());
        }
        let cleanup = db.finish_root_observation(root_library_id);
        let failure = scan_result
            .as_ref()
            .err()
            .or_else(|| cleanup.as_ref().err())
            .map(ToString::to_string);
        let stopped = matches!(&scan_result, Ok(ScanOutcome::Stopped));
        scheduler.finish_scan(root_library_id, activity_id, stopped, failure);
        cleanup
    };
    if let Err(error) = &cleanup {
        warn!(root_library_id, %error, "扫描状态收尾写入失败");
    }
    let _ = emit.try_emit(lianyin_share::structs::emit::Emt::RootScanActivityChanged(
        root_library_id.to_owned(),
    ));
    if let Ok(Some(library)) = &cleanup {
        emit.lib_scan_process(vec![LibraryScanProcess {
            library_id: library.meta.id.clone(),
            folder_count: library.stats.children_count,
            music_count: library.stats.music_count,
            total_size: library.stats.total_size,
            is_scanning: false,
            scan_scope: None,
        }])
        .await;
    }

    scheduler.notify_new_pending();
    scheduler.notify_library_watchers();
    scheduler.publish_resource_ids(changes.music_ids).await;
    if let Some(scope) = &mut scan_scope {
        scope.departed_directories.extend(changes.departed_directories);
    }
    // A restored unchanged file may enqueue no scraper work. Refresh from the
    // committed scope, including child libraries, on either scan outcome.
    emit.catalog_scope_changed(CatalogScopeChangedMsg {
        library_id: Some(root_library_id.to_owned()),
        scan_scope,
        ..Default::default()
    })
    .await;
    let result = scan_result.and(cleanup.map(|_| ()));
    if let Err(error) = &result {
        error!(root_library_id, %error, "Library scan failed");
        scheduler
            .emit_root_warning_once(
                root_library_id,
                RootActivityErrorKind::Phase1RootScanFailed,
                error.to_string(),
            )
            .await;
    }
    if let Err(error) = emit_immediate_root_completion_ready_if_idle(db, emit, root_library_id).await {
        warn!(root_library_id, %error, "Phase 1 收尾刷新 scrape_ready 失败");
    }
    if let Err(error) = scheduler.emit_root_stats_progress(root_library_id).await {
        warn!(root_library_id, %error, "Phase 1 收尾统计发送失败");
    }
    result
}

#[cfg(test)]
mod zero_change_completion_tests {
    use std::fs;
    use std::sync::Arc;

    use tokio::sync::mpsc::unbounded_channel;

    use crate::emit_sender::EmitSender;
    use lianyin_share::structs::{emit::Emt, library::Library};

    #[tokio::test]
    async fn zero_change_rescan_still_emits_ready_refresh_when_root_is_idle() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(temp_dir.path()).unwrap();
        let root_path = temp_dir.path().join("root");
        fs::create_dir_all(&root_path).unwrap();

        let root = Library::new("root".to_string(), &root_path).unwrap();
        db.create_library(&root).unwrap();

        let (tx, mut rx) = unbounded_channel::<Emt>();
        let emit_sender = Arc::new(EmitSender { emt_tx: tx });

        let emitted = super::emit_immediate_root_completion_ready_if_idle(&db, &emit_sender, &root.meta.id)
            .await
            .unwrap();

        assert!(emitted);

        let msg = rx.recv().await.expect("expected emit message");
        match msg {
            Emt::LibScrapeReadyChanged(libs) => {
                assert_eq!(libs.len(), 1);
                assert_eq!(libs[0].meta.id, root.meta.id);
            }
            other => panic!("unexpected emit: {other:?}"),
        }
    }
    // T2: real AppDb + scan completion owner + Emit. Phase 2 completion is injected
    // at its DB boundary; this verifies the handoff, not worker extraction or audio.
    #[tokio::test]
    async fn failed_scan_closes_phase_one_and_allows_committed_pending_work_to_finish() {
        use lianyin_share::structs::music::ScrapeStatus;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(dir.path()).unwrap();
        let root_path = dir.path().join("root");
        fs::create_dir(&root_path).unwrap();
        let root = Library::new("failed-scan".into(), &root_path).unwrap();
        db.create_library(&root).unwrap();
        assert!(db.try_mark_root_scan_started(&root.meta.id).unwrap());
        let track_path = root_path.join("pending.mp3");
        fs::write(&track_path, b"phase-one-only").unwrap();
        let mut track = lianyin_media::get_basic_music_info(&track_path).unwrap();
        track.private.library_id = Some(root.meta.id.clone());
        db.batch_insert_music(vec![track.clone()]).unwrap();
        let missing_path = root_path.join("disappeared.mp3");
        fs::write(&missing_path, b"missing-observation").unwrap();
        let mut missing = lianyin_media::get_basic_music_info(&missing_path).unwrap();
        missing.private.library_id = Some(root.meta.id.clone());
        db.batch_insert_music(vec![missing.clone()]).unwrap();
        let observation = db
            .find_music_scan_entry_by_local_path(&missing_path)
            .unwrap()
            .unwrap()
            .observation;
        fs::remove_file(&missing_path).unwrap();
        let missing_id = db.mark_local_resource_missing(observation).unwrap().unwrap();
        let (tx, mut rx) = unbounded_channel::<Emt>();
        let emit = Arc::new(EmitSender { emt_tx: tx });
        let scheduler = super::ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
        let activity_id = scheduler.begin_accepted_scan(&root.meta.id);

        let result = super::finish_scan_cycle(
            &db,
            &emit,
            &scheduler,
            &root.meta.id,
            &activity_id,
            Err(anyhow::anyhow!("synthetic coverage failure")),
            super::ScanChanges {
                music_ids: [missing_id.clone()].into_iter().collect(),
                changed_libraries: Default::default(),
                departed_directories: [root.meta.path.clone()].into_iter().collect(),
            },
            Some(super::affected_scan_scope(&root.meta.path, None)),
        )
        .await;
        assert!(result.is_err());
        let activity = scheduler.root_activity(&root.meta.id).unwrap();
        assert_eq!(activity.scan_failure.as_deref(), Some("synthetic coverage failure"));
        assert!(activity.result.is_none(), "committed metadata is still pending");
        let root_after = db
            .get_list_library(
                Some(vec![root.meta.id.clone()]),
                &lianyin_share::structs::invoke::ParentFilter::Any,
            )
            .unwrap()
            .remove(0);
        assert!(!root_after.private.is_scanning);
        let mut scope_notified = false;
        let mut metadata_notified = false;
        let mut scan_stopped = false;
        let mut warned = false;
        let mut pending_handed_off = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                Emt::CatalogScopeChanged(msg) => {
                    scope_notified |= msg.library_id.as_deref() == Some(root.meta.id.as_str())
                        && msg.scan_scope.is_some_and(|scope| scope.invalidates(&root.meta.path));
                }
                Emt::MusicMetadataUpdated(update) => {
                    metadata_notified |= update.metas.iter().any(|meta| meta.id == missing_id);
                }

                Emt::LibScanProcess(states) => {
                    scan_stopped |= states
                        .iter()
                        .any(|state| state.library_id == root.meta.id && !state.is_scanning)
                }
                Emt::Warning(warning) => {
                    warned |= warning.i18n_key == "library-scrape-error"
                        && warning.args.get("reason").map(String::as_str) == Some("synthetic coverage failure");
                }
                Emt::LibraryScrapeStatsProgress(progress) => {
                    pending_handed_off |= progress.snapshot.root_library_id == root.meta.id
                        && !progress.is_complete
                        && progress.snapshot.is_busy
                        && progress.snapshot.total_count == 1
                        && progress.snapshot.failed_count == 0;
                }
                _ => {}
            }
        }
        assert!(
            metadata_notified,
            "committed missing observation survives the scan error"
        );
        assert!(scope_notified && scan_stopped && warned && pending_handed_off);
        assert_eq!(
            db.get_music_file_detail(&track.meta.id)
                .unwrap()
                .unwrap()
                .private
                .scrape_status,
            ScrapeStatus::Pending
        );

        db.update_music_scrape_status(&track.meta.id.to_string(), &ScrapeStatus::Completed)
            .unwrap();
        scheduler.emit_root_stats_progress(&root.meta.id).await.unwrap();
        // A real ready transition is published before its final progress.
        match rx.try_recv().unwrap() {
            Emt::LibScrapeReadyChanged(libraries) => {
                assert!(
                    libraries
                        .iter()
                        .any(|library| library.meta.id == root.meta.id && library.private.scrape_ready)
                );
            }
            other => panic!("expected committed readiness before final progress: {other:?}"),
        }
        match rx.try_recv().unwrap() {
            Emt::LibraryScrapeStatsProgress(progress) => {
                assert_eq!(progress.snapshot.root_library_id, root.meta.id);
                assert!(
                    progress.is_complete,
                    "failed Phase 1 must not strand the accepted activity cycle"
                );
                assert!(progress.snapshot.can_manual_scan);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        let activity = scheduler.root_activity(&root.meta.id).unwrap();
        assert_eq!(activity.activity_id, activity_id);
        assert_eq!(activity.scan_failure.as_deref(), Some("synthetic coverage failure"));
        assert_eq!(activity.phase, lianyin_share::structs::library::RootScanPhase::Finished);
        assert_eq!(
            activity.result.unwrap().failed_count,
            0,
            "root content is settled, but enumeration failed"
        );
    }
}
