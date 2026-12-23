//! # DB 驱动刮削调度模块
//!
//! Worker 从 DB 原子领取具体资源观察的任务，
//! 仅用 1 个 Notify 唤醒任务，不维护内存工作队列。
//! 已提交资料另外发布有界失效提示，供短期共享读取关注使用。

#[cfg(test)]
use lianyin_share::structs::resource::ResourceFileVersion;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::time::Instant;

use futures_util::future::join_all;
use tokio::sync::{Notify, Semaphore, broadcast};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, info, warn};

use lianyin_share::structs::{
    emit::{EmitSenderTrait, Emt, LibraryScrapeStatsProgressMsg, MusicMetadataUpdatedMsg, WarningMsg},
    invoke::{ParentFilter, RefreshMusicMetadataInvoke, RefreshMusicMetadataReturn, RequestScrapeInvoke},
    library::{RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanStopReturn},
    music::{Music, MusicId, MusicMeta, ScrapeStatus},
    resource::{ResourceContentConfirmation, ResourceObservation},
};

use crate::db::AppDb;
use crate::emit_sender::EmitSenderArc;
use crate::local_read_limits::{LocalReadLimits, SourceReadPermit};

use super::Handler;

mod hash_work;
#[cfg(test)]
mod idle_readiness_tests;
mod metadata_work;
mod positions;
use metadata_work::{metadata_event_metas, scrape_claimed_resource, scrape_claimed_resource_with_source};

#[derive(Clone)]
struct FinalizeScrapeSchedulerHandle {
    scheduler: Weak<ScrapeScheduler>,
    runtime_handle: tokio::runtime::Handle,
}

static FINALIZE_SCRAPE_SCHEDULER: LazyLock<Mutex<Option<FinalizeScrapeSchedulerHandle>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
#[track_caller]
fn assert_persisted_metadata(actual: &MusicMeta, persisted: &MusicMeta) {
    // Resource companions are transport observations, not adopted catalog columns.
    // Their delivery is covered by the external source move journey.
    let mut adopted = actual.clone();
    adopted.resource_facts.clear();
    adopted.resource_scope_updates.clear();
    assert_eq!(&adopted, persisted);
}

#[cfg(test)]
async fn read_local_resource_version(path: String) -> anyhow::Result<ResourceFileVersion> {
    blocking::unblock(move || {
        Ok::<_, anyhow::Error>(lianyin_media::file_identity::resource_file_version(
            &std::fs::metadata(path)?,
        )?)
    })
    .await
}

fn metadata_worker_count(available: usize) -> usize {
    (available / 2).clamp(3, 4)
}

fn prepare_scraped_music_for_commit(mut music: Music, music_id: MusicId, published_path: &Path) -> Music {
    music.meta.id = music_id;
    if music.meta.file_name.is_empty() {
        music.meta.file_name = published_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    music.private.local_path = lianyin_share::normalize_path(published_path);
    music.private.scrape_status = ScrapeStatus::Completed;
    music
}

mod root_activity;
pub(crate) use lianyin_share::structs::library::RootScanOrigin;
pub(crate) use root_activity::{RootActivityErrorKind, RootScanActivityTracker};

/// DB 驱动刮削调度器
///
/// Worker 由原 Notify 唤醒并直接查 DB；额外监听 hint 只交接根空闲，不复制任务。
pub struct ScrapeScheduler {
    shutdown: CancellationToken,
    notify: Arc<Notify>,
    pub(super) library_watch_notify: Notify,
    pub(super) root_scans: Mutex<tokio::task::JoinSet<()>>,
    playback_observations: TaskTracker,
    metadata_reads: Mutex<HashSet<Option<String>>>,
    metadata_slots: Arc<Semaphore>,
    metadata_source_reads: LocalReadLimits,
    hash_source_reads: LocalReadLimits,
    hash_reads: Mutex<HashSet<Option<String>>>,
    db: AppDb,
    emit_sender: EmitSenderArc,
    music_player: Option<crate::music_player::MusicPlayerController>,
    // Transient post-commit hints for exact shared readers. The DB remains the
    // source of metadata; slow consumers refresh their current interest set.
    metadata_updates: broadcast::Sender<Arc<BTreeSet<MusicId>>>,
    root_activity_tracker: RootScanActivityTracker,
    /// Recovery after persisted work drains, re-armed only by settlement errors.
    /// Normal readiness transitions belong to root progress, not wake hints.
    startup_readiness_handled: AtomicBool,
    #[cfg(test)]
    hash_idle_gate: Mutex<Option<Arc<hash_work::HashIdleGate>>>,
    #[cfg(test)]
    metadata_idle_gate: Mutex<Option<Arc<hash_work::HashIdleGate>>>,
    #[cfg(test)]
    lyrics_read_gate: Mutex<Option<Arc<hash_work::HashIdleGate>>>,
}

// A claim can lose its DB version while its OS reader is still blocked.
struct DirectoryRead<'a> {
    reading: &'a Mutex<HashSet<Option<String>>>,
    library_id: Option<String>,
    source: Arc<SourceReadPermit>,
    notify: &'a Notify,
}

impl Drop for DirectoryRead<'_> {
    fn drop(&mut self) {
        self.reading
            .lock()
            .expect("scrape readers poisoned")
            .remove(&self.library_id);
        self.notify.notify_waiters();
    }
}

impl ScrapeScheduler {
    pub(crate) fn register_local_read_root(&self, path: &str) {
        self.metadata_source_reads.register_roots([path.to_owned()]);
        self.hash_source_reads.register_roots([path.to_owned()]);
    }

    fn claim_from_free_directory<'a, T>(
        &'a self,
        reading: &'a Mutex<HashSet<Option<String>>>,
        sources: &LocalReadLimits,
        claim: impl FnOnce(&str, &str) -> anyhow::Result<Option<T>>,
        scope: impl FnOnce(&T) -> Option<String>,
        path: impl FnOnce(&T) -> &str,
    ) -> anyhow::Result<Option<(T, DirectoryRead<'a>)>> {
        let mut active = reading.lock().expect("scrape readers poisoned");
        let directories = serde_json::to_string(&*active)?;
        let Some((task, source)) = sources.claim(|sources| claim(&directories, sources), path)? else {
            return Ok(None);
        };
        let library_id = scope(&task);
        active.insert(library_id.clone());
        Ok(Some((
            task,
            DirectoryRead {
                reading,
                library_id,
                source: Arc::new(source),
                notify: &self.notify,
            },
        )))
    }

    #[cfg(test)]
    pub(crate) fn disabled_for_tests(db: AppDb, emit_sender: EmitSenderArc) -> Arc<Self> {
        Self::new(db, emit_sender, CancellationToken::new(), None)
    }

    /// Construction has no background work; startup owns when workers begin.
    pub(crate) fn new(
        db: AppDb,
        emit_sender: EmitSenderArc,
        shutdown: CancellationToken,
        music_player: Option<crate::music_player::MusicPlayerController>,
    ) -> Arc<Self> {
        let workers = metadata_worker_count(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
        let notify = Arc::new(Notify::new());
        Arc::new(Self {
            shutdown,
            notify: notify.clone(),
            metadata_source_reads: LocalReadLimits::with_notify(2, notify.clone()),
            hash_source_reads: LocalReadLimits::with_notify(1, notify),
            library_watch_notify: Notify::new(),
            root_scans: Mutex::new(tokio::task::JoinSet::new()),
            playback_observations: TaskTracker::new(),
            metadata_reads: Mutex::default(),
            metadata_slots: Arc::new(Semaphore::new(workers)),
            hash_reads: Mutex::default(),
            db,
            emit_sender,
            music_player,
            metadata_updates: broadcast::channel(64).0,
            root_activity_tracker: RootScanActivityTracker::default(),
            startup_readiness_handled: AtomicBool::new(false),
            #[cfg(test)]
            hash_idle_gate: Mutex::new(None),
            #[cfg(test)]
            metadata_idle_gate: Mutex::new(None),
            #[cfg(test)]
            lyrics_read_gate: Mutex::new(None),
        })
    }

    pub(crate) fn observe_metadata_updates(&self) -> broadcast::Receiver<Arc<BTreeSet<MusicId>>> {
        self.metadata_updates.subscribe()
    }

    /// One post-commit display publication path for extraction, admission and
    /// complete acquisition. Re-read current identity; never replay raw rows.
    /// Refresh committed metadata for backend consumers, then project it to UI.
    /// False means shutdown, a failed reread or a failed player handoff; an
    /// absent UI does not invalidate committed work or stop a headless worker.
    pub(crate) async fn publish_metadata_updated(&self, update: impl Into<MusicMetadataUpdatedMsg>) -> bool {
        let mut update = update.into();
        if update.is_empty() {
            return true;
        }
        if self.shutdown.is_cancelled() {
            return false;
        }
        let ids: BTreeSet<_> = update
            .metas
            .iter()
            .map(|meta| meta.id.clone())
            .chain(update.redirects.iter().map(|route| route.effective_id.clone()))
            .collect();
        match self.db.get_music_metadata_updates(&ids.into_iter().collect::<Vec<_>>()) {
            Ok(metas) => {
                update.metas = metas
                    .into_iter()
                    .map(|meta| (meta.id.clone(), meta))
                    .collect::<std::collections::BTreeMap<_, _>>()
                    .into_values()
                    .collect();
            }
            Err(error) => {
                warn!(%error, "读取已提交资料的当前展示失败");
                return false;
            }
        }
        self.db.advance_metadata_publication_revision();
        if self.metadata_updates.receiver_count() != 0 {
            let affected = update
                .metas
                .iter()
                .map(|meta| meta.id.clone())
                .chain(
                    update
                        .redirects
                        .iter()
                        .flat_map(|route| [route.previous_id.clone(), route.effective_id.clone()]),
                )
                .collect();
            // This channel retains identities only, never whole metadata pages.
            // It is independent of GUI presence and playback publication.
            let _ = self.metadata_updates.send(Arc::new(affected));
        }
        let mut complete = true;
        if let Some(player) = &self.music_player
            && let Err(error) = player.notify_music_metadata_updated(update.clone()).await
        {
            warn!(%error, "通知播放资料刷新失败；已提交身份仍保留");
            complete = false;
        }
        if self.emit_sender.try_emit(Emt::MusicMetadataUpdated(update)).is_err() {
            debug!("metadata UI consumer is absent; committed metadata remains available");
        }
        complete
    }

    /// Resource binding/readiness changes also affect file-based root progress.
    /// Tag workers already aggregate their own dirty roots; this covers the independent resource path.
    pub(crate) async fn publish_resource_updated(&self, update: impl Into<MusicMetadataUpdatedMsg>) -> bool {
        let update = update.into();
        if self.shutdown.is_cancelled() {
            return false;
        }
        if update.is_empty() {
            return true;
        }
        let mut roots = BTreeSet::new();
        for id in update.metas.iter().map(|meta| &meta.id).chain(
            update
                .redirects
                .iter()
                .flat_map(|route| [&route.previous_id, &route.effective_id]),
        ) {
            match self.db.get_root_library_ids_for_music(id.as_str()) {
                Ok(ids) => roots.extend(ids),
                Err(error) => warn!(music_id = %id, %error, "定位资源变化所属根库失败"),
            }
        }
        let delivered = self.publish_metadata_updated(update).await;
        for root in roots {
            if let Err(error) = self.emit_root_stats_progress(&root).await {
                warn!(root_library_id = %root, %error, "发布资源变化后的根库统计失败");
            }
        }
        delivered
    }

    /// A committed observation supplies its actual owners, including retained raw references.
    pub(crate) async fn publish_resource_ids(&self, ids: impl IntoIterator<Item = MusicId>) {
        if self.shutdown.is_cancelled() {
            return;
        }
        let mut metas = Vec::new();
        for id in ids.into_iter().collect::<BTreeSet<_>>() {
            match self.db.get_music_file_detail(&id) {
                Ok(Some(music)) => metas.push(music.meta),
                Ok(None) => {}
                Err(error) => warn!(music_id = %id, %error, "读取已提交资源变化的资料失败"),
            }
        }
        self.publish_resource_updated(metas).await;
    }

    /// Recover persisted claims before accepting new operations. Work itself
    /// starts only after the activation owner has published complete readiness.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn prepare(self: &Arc<Self>) -> anyhow::Result<()> {
        let db = self.db.clone();
        let roots = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let metadata = db.reset_in_progress_scrape()?;
            let hashes = db.reset_in_progress_resource_hashes()?;
            let libraries = db.reset_stale_scanning_libraries()?;
            let roots = db.list_busy_root_library_ids()?;
            if metadata + hashes + libraries > 0 {
                info!(metadata, hashes, libraries, "Recovered catalog work claims");
            }
            Ok(roots)
        })
        .await??;
        for root in self.db.get_list_library(None, &ParentFilter::Root)? {
            if root.private.external.is_none() && root.private.source.is_none() {
                self.register_local_read_root(&root.meta.path);
            }
        }
        self.root_activity_tracker.bootstrap_recovery_cycles(roots);
        let runtime_handle = tokio::runtime::Handle::try_current()?;
        *FINALIZE_SCRAPE_SCHEDULER
            .lock()
            .map_err(|_| anyhow::anyhow!("finalize scrape scheduler handle poisoned"))? =
            Some(FinalizeScrapeSchedulerHandle {
                scheduler: Arc::downgrade(self),
                runtime_handle,
            });
        Ok(())
    }

    /// The runtime owns all handles; prepare must finish before exposing work.
    #[tracing::instrument(skip_all)]
    pub(crate) fn start_workers(self: &Arc<Self>) -> Vec<tokio::task::JoinHandle<()>> {
        if self.shutdown.is_cancelled() {
            return Vec::new();
        }
        let sched = self;
        let db = &self.db;
        let worker_count = metadata_worker_count(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));

        // 启动 Worker Pool
        let mut handles = Vec::with_capacity(worker_count + 3);
        for i in 0..worker_count {
            let sched = sched.clone();
            let db = db.clone();
            let emit = self.emit_sender.clone();
            handles.push(tokio::spawn(worker_loop(i, sched, db, emit)));
        }
        for _ in 0..2 {
            handles.push(tokio::spawn(hash_work::run(self.clone())));
        }

        handles.push(tokio::spawn(positions::run(self.clone())));
        info!(worker_count, "ScrapeScheduler 启动");

        // 首次唤醒（处理历史 pending）
        sched.notify.notify_waiters();

        handles
    }

    pub(crate) fn scan_shutdown(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    pub(crate) async fn drain_root_scans(&self) {
        let mut scans = std::mem::take(&mut *self.root_scans.lock().expect("root scan registry poisoned"));
        while let Some(result) = scans.join_next().await {
            if let Err(error) = result {
                warn!(%error, "Root scan did not settle during shutdown");
            }
        }
    }

    /// Wait for the catalog writes already dispatched by playback actors.
    /// New observations skip writes after the scheduler's stop signal.
    pub(crate) async fn drain_playback_observations(&self) {
        self.playback_observations.close();
        self.playback_observations.wait().await;
    }

    /// 前端 RequestScrape：事务性覆盖标记 high_priority
    pub fn begin_accepted_scan(&self, root_library_id: &str) -> String {
        self.root_activity_tracker
            .begin_cycle(root_library_id, RootScanOrigin::AcceptedScan)
    }

    pub(crate) fn reserve_local_recheck(&self, root_library_id: &str) -> anyhow::Result<(bool, Option<String>)> {
        self.root_activity_tracker.reserve_local_recheck(root_library_id, || {
            self.db.try_mark_root_observation_started(root_library_id, true)
        })
    }

    pub fn finish_scan(&self, root_library_id: &str, activity_id: &str, stopped: bool, failure: Option<String>) {
        self.root_activity_tracker
            .finish_scan(root_library_id, activity_id, stopped, failure);
    }

    pub(crate) fn enumeration_cancellation(&self, root: &str, activity_id: &str) -> Option<CancellationToken> {
        self.root_activity_tracker.enumeration_cancellation(root, activity_id)
    }

    pub(crate) fn stop_root_enumeration(&self, root: &str, activity_id: &str) -> RootScanStopReturn {
        self.root_activity_tracker.stop_enumeration(root, activity_id)
    }

    pub(crate) fn root_activity(&self, root_library_id: &str) -> Option<RootScanActivity> {
        self.root_activity_tracker.snapshot(root_library_id)
    }

    pub(crate) fn forget_root_activity(&self, root_library_id: &str) {
        self.root_activity_tracker.forget(root_library_id);
    }

    pub async fn request_scrape(&self, music_ids: &[MusicId]) {
        if self.shutdown.is_cancelled() {
            return;
        }
        match self.db.request_scrape_priority(music_ids) {
            Ok(changed_music_ids) => {
                if changed_music_ids.is_empty() {
                    return;
                }
                self.note_local_requeue_for_music_ids(&changed_music_ids).await;
                self.notify_new_pending();
            }
            Err(error) => {
                warn!(error = %error, "request_scrape_priority 失败");
                let requested_music_ids = music_ids.iter().map(ToString::to_string).collect::<Vec<_>>();
                self.warn_for_music_ids(
                    &requested_music_ids,
                    RootActivityErrorKind::LocalRequeueFailed,
                    format!("request_scrape_priority failed: {error}"),
                )
                .await;
            }
        }
    }

    pub async fn note_local_requeue_for_music_ids(&self, music_ids: &[String]) {
        let mut root_library_ids = HashSet::new();

        for music_id in music_ids {
            match self.db.get_root_library_ids_for_music(music_id) {
                Ok(ids) => {
                    root_library_ids.extend(ids);
                }
                Err(error) => {
                    warn!(music_id, error = %error, "解析本地 requeue 所属根库失败");
                }
            }
        }

        if root_library_ids.is_empty() {
            return;
        }

        for root_library_id in &root_library_ids {
            self.root_activity_tracker
                .begin_cycle(root_library_id, RootScanOrigin::LocalRequeue);
        }
        // Admission precedes this registration. An already-running worker may
        // have finished and published before we arrived, leaving no next wake.
        // Register every root before awaiting; busy roots remain worker-owned.
        for root_library_id in root_library_ids {
            if let Err(error) = self.emit_root_stats_progress(&root_library_id).await {
                warn!(error = %error, "本地 requeue 进度交接失败，已交给空闲恢复");
            }
        }
    }

    /// One listener; notify_one retains an idle/configuration hint across awaits.
    pub(crate) fn notify_library_watchers(&self) {
        self.library_watch_notify.notify_one();
    }

    /// Post-commit hint for both queues. A hash-only hint, or a scan batch that
    /// queued no extraction, does not invalidate every library's readiness.
    pub fn notify_new_pending(&self) {
        if self.shutdown.is_cancelled() {
            return;
        }
        self.notify.notify_waiters();
    }

    pub(crate) async fn emit_root_warning_once(
        &self,
        root_library_id: &str,
        error_kind: RootActivityErrorKind,
        reason: impl Into<String>,
    ) {
        if !self
            .root_activity_tracker
            .should_emit_warning(root_library_id, error_kind)
        {
            return;
        }

        self.emit_sender
            .warning(WarningMsg {
                i18n_key: "library-scrape-error".to_string(),
                args: HashMap::from([("reason".to_string(), reason.into())]),
            })
            .await;
    }

    pub(crate) async fn warn_for_music_ids(
        &self,
        music_ids: &[String],
        error_kind: RootActivityErrorKind,
        reason: impl Into<String>,
    ) {
        let reason = reason.into();
        let mut root_library_ids = HashSet::new();
        for music_id in music_ids {
            match self.db.get_root_library_ids_for_music(music_id) {
                Ok(ids) => {
                    root_library_ids.extend(ids);
                }
                Err(error) => {
                    warn!(music_id, error = %error, "根据 music_id 定位根库失败");
                }
            }
        }

        for root_library_id in root_library_ids {
            self.emit_root_warning_once(&root_library_id, error_kind, reason.clone())
                .await;
        }
    }

    pub(crate) async fn emit_root_stats_progress(&self, root_library_id: &str) -> anyhow::Result<()> {
        let result = self.try_emit_root_stats_progress(root_library_id).await;
        if result.is_err() {
            // Direct scan completion can fail without any metadata task. Hand
            // its settlement back to the same idle recovery owner as workers.
            self.startup_readiness_handled.store(false, Ordering::Release);
            self.notify_new_pending();
        }
        result
    }

    async fn try_emit_root_stats_progress(&self, root_library_id: &str) -> anyhow::Result<()> {
        let token = self.root_activity_tracker.token(root_library_id);
        let Some(root_library) = self
            .db
            .get_list_library(Some(vec![root_library_id.to_string()]), &ParentFilter::Any)?
            .into_iter()
            .next()
        else {
            // Removal can finish before an already committed task publishes.
            self.root_activity_tracker.forget(root_library_id);
            return Ok(());
        };
        let stats = self.db.get_root_scrape_stats(root_library_id)?;
        let is_busy = root_library.private.is_scanning || stats.unfinished_count > 0;
        if root_library.private.scrape_ready == is_busy {
            // Settle an actual readiness transition from the committed root
            // facts. During Phase 1, short gaps between metadata batches keep
            // the root busy; they must not repeatedly settle the whole catalog.
            self.db.recompute_scrape_ready_all()?;
            let roots = self.db.get_list_library(None, &ParentFilter::Root)?;
            self.emit_sender.lib_scrape_ready_changed(roots).await;
        }
        if !is_busy {
            // The listener re-enters the original reservation. This must not
            // depend on a cycle-completion token or a live frontend channel.
            self.notify_library_watchers();
        }
        let snapshot = RootLibraryScrapeStatsSnapshot {
            root_library_id: root_library_id.to_string(),
            total_count: stats.total_count,
            direct_count: stats.direct_count,
            completed_count: stats.completed_count,
            failed_count: stats.failed_count,
            is_busy,
            can_manual_scan: !is_busy,
        };
        let Some(is_complete) = self.root_activity_tracker.settle(token.as_ref(), &snapshot) else {
            return Ok(());
        };

        if self
            .emit_sender
            .try_emit(Emt::LibraryScrapeStatsProgress(LibraryScrapeStatsProgressMsg {
                snapshot,
                is_complete,
            }))
            .is_err()
        {
            // A closed UI is not a failed readiness settlement. Retrying it
            // would rearm the idle worker forever without any backend work.
            debug!("root scrape progress UI consumer is absent");
        }

        Ok(())
    }
}

/// Receipt remains durable until current metadata is read and the backend/player
/// handoff succeeds. UI delivery is a projection, not a receipt acknowledgement.
pub(crate) fn notify_resource_publication_committed(
    confirmation: ResourceContentConfirmation,
    receipt: std::path::PathBuf,
) {
    let Some(global) = FINALIZE_SCRAPE_SCHEDULER
        .lock()
        .expect("resource scheduler handle poisoned")
        .clone()
    else {
        return;
    };
    let Some(scheduler) = global.scheduler.upgrade() else {
        return;
    };
    if scheduler.shutdown.is_cancelled() {
        return;
    }
    scheduler.notify_new_pending();
    let ResourceContentConfirmation::Confirmed { music_id, redirects } = confirmation else {
        return;
    };
    let ids: BTreeSet<_> = std::iter::once(music_id)
        .chain(redirects.iter().map(|redirect| redirect.effective_id.clone()))
        .collect();
    let metas = match scheduler
        .db
        .get_music_metadata_updates(&ids.into_iter().collect::<Vec<_>>())
    {
        Ok(metas) => metas,
        Err(error) => {
            warn!(%error, "complete-copy notification read failed; retain delivery receipt");
            return;
        }
    };
    let update = MusicMetadataUpdatedMsg {
        metas,
        redirects,
        ..Default::default()
    };
    global.runtime_handle.spawn(async move {
        if scheduler.publish_resource_updated(update).await {
            if let Err(error) = tokio::fs::remove_file(receipt).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    warn!(%error, "complete-copy delivery receipt cleanup failed");
                }
            }
        }
    });
}

pub(crate) fn notify_resource_published(confirmation: ResourceContentConfirmation) {
    let Some(global) = FINALIZE_SCRAPE_SCHEDULER
        .lock()
        .expect("resource scheduler handle poisoned")
        .clone()
    else {
        return;
    };
    let Some(scheduler) = global.scheduler.upgrade() else {
        return;
    };
    if scheduler.shutdown.is_cancelled() {
        return;
    }
    // The complete stream has already committed its identity. Publish that
    // result instead of asking the background reader to hash the same file again.
    // A catalog-only record may now also have its first readable tag resource.
    scheduler.notify_new_pending();
    let update = hash_work::content_confirmation_update(&scheduler.db, confirmation);
    if !update.is_empty() {
        global.runtime_handle.spawn(async move {
            scheduler.publish_resource_updated(update).await;
        });
    }
}

/// Same-runtime completion hint. Only the existing hash owner may read the file.
pub(crate) fn schedule_completed_local_file(observation: ResourceObservation, duration_ms: u32) {
    let Some(global) = FINALIZE_SCRAPE_SCHEDULER
        .lock()
        .expect("resource scheduler handle poisoned")
        .clone()
    else {
        return;
    };
    let Some(scheduler) = global.scheduler.upgrade() else {
        return;
    };
    scheduler.playback_observations.clone().spawn_on(
        async move {
            if scheduler.shutdown.is_cancelled() {
                return;
            }
            let db = scheduler.db.clone();
            match tokio::task::spawn_blocking(move || {
                let duration_updated = db.fill_resource_playback_duration(observation, duration_ms)?;
                let hash_requested = db.request_completed_resource_hash(observation)?;
                Ok::<_, anyhow::Error>((hash_requested, duration_updated))
            })
            .await
            {
                Ok(Ok((hash_requested, duration_updated))) => {
                    if hash_requested {
                        scheduler.notify_new_pending();
                    }
                    scheduler.publish_resource_ids(duration_updated).await;
                }
                Ok(Err(error)) => warn!(error = %error, "登记播放后文件摘要失败"),
                Err(error) => warn!(error = %error, "播放后文件摘要登记任务失败"),
            }
        },
        &global.runtime_handle,
    );
}

#[tracing::instrument(skip_all, fields(worker_id))]
async fn worker_loop(worker_id: usize, sched: Arc<ScrapeScheduler>, db: AppDb, emit_sender: EmitSenderArc) {
    info!(worker_id, "Scrape Worker 启动");
    let mut batch_buffer: Vec<MusicMeta> = Vec::new();
    let mut dirty_root_ids: HashSet<String> = HashSet::new();
    let mut last_emit = Instant::now();

    while !sched.shutdown.is_cancelled() {
        // Register before checking the persistent queue. A producer that
        // commits between the check and await must wake this exact waiter.
        let notified = sched.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let (task, reader) = match sched.claim_from_free_directory(
            &sched.metadata_reads,
            &sched.metadata_source_reads,
            |reading, sources| db.claim_resource_metadata_outside_sources(reading, sources),
            |task| task.library_id.clone(),
            |task| &task.local_path,
        ) {
            Ok(Some(claimed)) => claimed,
            Ok(None) => {
                // 先 flush 积压
                flush_batch(&mut batch_buffer, &mut last_emit, &sched).await;
                flush_dirty_roots(&mut dirty_root_ids, &sched).await;
                if sched.shutdown.is_cancelled() {
                    break;
                }

                // Recover old readiness once. Subsequent work settles its own
                // roots through emit_root_stats_progress; a notification alone
                // is not another global queue-to-idle transition.
                let mut retry_idle = false;
                if sched
                    .startup_readiness_handled
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    let ready = (|| -> anyhow::Result<_> {
                        if !db.is_scrape_queue_empty()? {
                            return Ok(None);
                        }
                        db.recompute_scrape_ready_all()?;
                        Ok(Some(db.get_list_library(None, &ParentFilter::Root)?))
                    })();
                    match ready {
                        Ok(Some(libs)) => {
                            emit_sender.lib_scrape_ready_changed(libs.clone()).await;
                            // Also finish the existing progress/watcher handoff
                            // if a prior direct caller failed before publishing.
                            for library in libs {
                                if let Err(error) = sched.try_emit_root_stats_progress(&library.meta.id).await {
                                    sched.startup_readiness_handled.store(false, Ordering::Release);
                                    warn!(%error, "恢复根库刮削统计失败，稍后重试");
                                    retry_idle = true;
                                }
                            }
                            debug!("空闲恢复已结算曲库就绪状态");
                        }
                        Ok(None) => sched.startup_readiness_handled.store(false, Ordering::Release),
                        Err(error) => {
                            sched.startup_readiness_handled.store(false, Ordering::Release);
                            warn!(%error, "更新曲库就绪汇总失败，稍后重试");
                            retry_idle = true;
                        }
                    }
                }

                #[cfg(test)]
                {
                    let gate = sched.metadata_idle_gate.lock().unwrap().take();
                    if let Some(gate) = gate {
                        gate.reached.notify_one();
                        tokio::select! {
                            biased;
                            _ = sched.shutdown.cancelled() => break,
                            _ = gate.resume.notified() => {},
                        }
                    }
                }
                // Persistent producers notify only after commit.
                tokio::select! {
                    biased;
                    _ = sched.shutdown.cancelled() => break,
                    _ = &mut notified => {},
                    _ = tokio::time::sleep(Duration::from_secs(1)), if retry_idle => {},
                }
                continue;
            }
            Err(e) => {
                error!(worker_id, error = %e, "DB 领取任务失败");
                tokio::select! {
                    biased;
                    _ = sched.shutdown.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                }
                continue;
            }
        };

        let mid = task.music_id.to_string();
        let mut root_library_ids = match db.get_root_library_ids_for_music(&mid) {
            Ok(root_library_ids) => root_library_ids,
            Err(error) => {
                warn!(music_id = %mid, error = %error, "定位刮削任务所属根库失败");
                Vec::new()
            }
        };
        let (committed, mut metadata) = tokio::sync::oneshot::channel();
        let work =
            scrape_claimed_resource_with_source(&sched, task, reader.source.clone(), move |current, previous| {
                let _ = committed.send((current.clone(), previous.clone()));
            });
        tokio::pin!(work);
        let mut awaiting_metadata = true;
        let mut result = None;
        while awaiting_metadata || result.is_none() {
            tokio::select! {
                biased;
                _ = sched.shutdown.cancelled() => return,
                published = &mut metadata, if awaiting_metadata => {
                    awaiting_metadata = false;
                    if let Ok((current, previous)) = published {
                        match db.get_music_file_detail(&current).and_then(|music| {
                            music.map_or(Ok(Vec::new()), |music| metadata_event_metas(&db, &music, &previous))
                        }) {
                            Ok(metas) => batch_buffer.extend(metas),
                            Err(error) => warn!(music_id = %mid, %error, "读取已提交的资料通知失败"),
                        }
                    }
                }
                _ = tokio::time::sleep_until(last_emit + Duration::from_millis(200)),
                    if !batch_buffer.is_empty() || !dirty_root_ids.is_empty() => {
                    flush_batch(&mut batch_buffer, &mut last_emit, &sched).await;
                    flush_dirty_roots(&mut dirty_root_ids, &sched).await;
                    last_emit = Instant::now();
                }
                completed = &mut work, if result.is_none() => result = Some(completed),
            }
        }
        drop(reader);
        match result.expect("metadata work has settled") {
            Ok(Some(committed)) => {
                if let Ok(current_roots) = db.get_root_library_ids_for_music(committed.music.meta.id.as_str()) {
                    root_library_ids.extend(current_roots);
                }
                if committed.lyrics_changed {
                    batch_buffer.push(committed.music.meta.clone());
                }
                if let Some(error) = committed.lyrics_error {
                    warn!(music_id = %mid, error = %error, "标签已提交，歌词处理失败");
                }
            }
            Ok(None) => sched.notify_new_pending(),
            Err(error) => {
                warn!(worker_id, music_id = %mid, error = %error, "元数据任务失败，已结算领取");
                for root_id in &root_library_ids {
                    sched
                        .emit_root_warning_once(
                            root_id,
                            RootActivityErrorKind::RootProgressPipelineFailed,
                            format!("resource metadata failed: {error}"),
                        )
                        .await;
                }
            }
        }

        for root_library_id in root_library_ids {
            sched.root_activity_tracker.mark_progressed(&root_library_id);
            dirty_root_ids.insert(root_library_id);
        }

        // Emit 聚合：50 条或 200ms flush
        if batch_buffer.len() >= 50 || last_emit.elapsed() >= Duration::from_millis(200) {
            flush_batch(&mut batch_buffer, &mut last_emit, &sched).await;
            flush_dirty_roots(&mut dirty_root_ids, &sched).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use lianyin_share::structs::music::MusicId;

    #[test]
    fn catalog_resource_metadata_worker_count_is_bounded_and_never_zero() {
        for (available, expected) in [(0, 3), (1, 3), (2, 3), (4, 3), (8, 4), (128, 4)] {
            assert_eq!(super::metadata_worker_count(available), expected);
        }
    }

    pub(super) fn minimal_wav_payload() -> Vec<u8> {
        vec![
            b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0, 0, 0, 1, 0, 1,
            0, 0x44, 0xAC, 0, 0, 0x88, 0x58, 0x01, 0, 2, 0, 16, 0, b'd', b'a', b't', b'a', 0, 0, 0, 0,
        ]
    }

    // T2: an actual claimed extraction observes loss, settles it, then publishes retained catalog identity.
    #[tokio::test]
    async fn catalog_resource_metadata_missing_observation_publishes_without_deleting_references() {
        use super::*;
        use lianyin_share::structs::{
            emit::Emt,
            library::Library,
            music_list::{ListKind, MusicList, SourceType},
        };
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let root_path = dir.path().join("root");
        fs::create_dir(&root_path).unwrap();
        let root = Library::new("missing-extraction".into(), &root_path).unwrap();
        db.create_library(&root).unwrap();
        let path = root_path.join("pending.wav");
        fs::write(&path, minimal_wav_payload()).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.title = "Retained manual title".into();
        music.private.library_id = Some(root.meta.id.clone());
        db.batch_insert_music(vec![music.clone()]).unwrap();
        let list = MusicList {
            id: "retained-missing".into(),
            kind: ListKind::Collection,
            source_type: SourceType::Explicit,
            is_visible: true,
            ..Default::default()
        };
        let members = vec![music.meta.id.clone(), music.meta.id.clone()];
        db.create_music_list_tx(&list, &members).unwrap();
        let entries = db.get_list_entry_ids(&list.id).unwrap();
        let task = db
            .claim_next_resource_metadata()
            .unwrap()
            .expect("claim the concrete resource");
        fs::remove_file(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit);
        assert!(scrape_claimed_resource(&scheduler, task, |_, _| {}).await.is_err());
        assert_eq!(
            db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
            "Retained manual title"
        );
        assert!(db.resolve_music_resources(&music.meta.id).unwrap().is_empty());
        assert_eq!(db.get_list_music_ids(&list.id).unwrap(), members);
        assert_eq!(db.get_list_entry_ids(&list.id).unwrap(), entries);
        assert!(db.claim_next_resource_metadata().unwrap().is_none());
        let mut notified = false;
        let mut stats = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                Emt::MusicMetadataUpdated(update) => {
                    notified |= update.metas.iter().any(|meta| meta.id == music.meta.id)
                }
                Emt::LibraryScrapeStatsProgress(_) => stats = true,
                _ => {}
            }
        }
        assert!(notified, "missing observation wakes existing metadata consumers");
        assert!(stats, "resource progress follows the same committed observation");
    }

    #[tokio::test]
    async fn catalog_resource_worker_metadata_write_failure_settles_claim_and_retains_prior_tags() {
        // T2: DB commit tests alone cannot prove the real worker settles its
        // failed claim and suppresses a success event. No output or network.
        use super::*;
        use lianyin_share::structs::emit::Emt;
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let path = dir.path().join("pending.wav");
        fs::write(&path, minimal_wav_payload()).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.title = "Adopted title".into();
        music.meta.artist = "Prior artist".into();
        db.batch_insert_music(vec![music.clone()]).unwrap();
        let prior = db.get_music_file_detail(&music.meta.id).unwrap().unwrap();
        db.drop_sqlite_table_for_test("catalog_object_member").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit: EmitSenderArc = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
        let worker = tokio::spawn(worker_loop(0, scheduler, db.clone(), emit));
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let current = db.get_music_file_detail(&music.meta.id).unwrap().unwrap();
                if matches!(current.private.scrape_status, ScrapeStatus::Failed(_)) {
                    return current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        worker.abort();
        let _ = worker.await;
        let failed = result.expect("worker must settle a real DB write failure");
        assert_eq!(failed.meta, prior.meta);
        assert!(db.is_scrape_queue_empty().unwrap());
        assert!(db.claim_next_resource_metadata().unwrap().is_none());
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).all(|event| !matches!(event, Emt::MusicMetadataUpdated(_))));
    }

    #[tokio::test]
    async fn music_file_name_worker_emits_persisted_source_name() {
        // T2: the worker must emit the committed DB value, not the parser cache-path value.
        use super::*;
        use lianyin_share::structs::emit::Emt;
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let path = dir.path().join("cache-hash.wav");
        fs::write(&path, minimal_wav_payload()).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.file_name = "source.wav".into();
        let mut canonical = lianyin_media::scrape_music_metadata(&path).unwrap();
        canonical.meta.id = MusicId::new();
        canonical.meta.file_name = "canonical.wav".into();
        let canonical_path = dir.path().join("canonical.wav");
        fs::write(&canonical_path, minimal_wav_payload()).unwrap();
        canonical.private.local_path = lianyin_share::normalize_path(&canonical_path);
        let canonical_id = canonical.meta.id.clone();
        db.batch_insert_music(vec![canonical, music.clone()]).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit: EmitSenderArc = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit.clone());
        let worker = tokio::spawn(worker_loop(0, scheduler, db.clone(), emit));
        let event = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(event) = rx.recv().await {
                if let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas, ..
                }) = event
                {
                    return metas;
                }
            }
            panic!("worker event channel closed before metadata arrived");
        })
        .await;
        worker.abort();
        let _ = worker.await;
        let metas = event.unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, music.meta.id);
        assert_eq!(metas[0].file_name, "source.wav");
        assert_persisted_metadata(
            &metas[0],
            &db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta,
        );
        assert_eq!(
            metas[0].title, music.meta.title,
            "independently adopted title survives empty file tags"
        );
        assert_eq!(
            db.get_music_file_detail(&music.meta.id)
                .unwrap()
                .unwrap()
                .private
                .canonical_id,
            None,
            "equal metadata does not prove equal file content"
        );
        assert_eq!(
            db.get_music_file_detail(&canonical_id).unwrap().unwrap().meta.file_name,
            "canonical.wav"
        );
        let blank = prepare_scraped_music_for_commit(Music::default(), MusicId::new(), Path::new(""));
        assert!(blank.meta.file_name.is_empty());
        let named = prepare_scraped_music_for_commit(
            Music {
                meta: MusicMeta {
                    file_name: "source.wav".into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            MusicId::new(),
            &path,
        );
        assert_eq!(named.meta.file_name, "source.wav");
    }

    #[test]
    fn scrape_metadata_commit_keeps_published_path_stable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let published_path = temp_dir.path().join("hash-scrape.aac");
        fs::write(&published_path, minimal_wav_payload()).unwrap();
        let music_id = MusicId::new();
        let scraped = lianyin_media::scrape_music_metadata(Path::new(&published_path)).unwrap();
        assert_eq!(scraped.detail.format, "wav");

        let prepared = super::prepare_scraped_music_for_commit(scraped, music_id, &published_path);

        assert_eq!(
            prepared.private.local_path,
            lianyin_share::normalize_path(&published_path)
        );
        assert!(published_path.exists());
        assert!(!published_path.with_extension("wav").exists());
    }
}

async fn flush_batch(buffer: &mut Vec<MusicMeta>, last_emit: &mut Instant, scheduler: &ScrapeScheduler) {
    if !buffer.is_empty() {
        debug!(count = buffer.len(), "flush 刮削结果到前端");
        scheduler.publish_metadata_updated(std::mem::take(buffer)).await;
        *last_emit = Instant::now();
    }
}

async fn flush_dirty_roots(dirty_root_ids: &mut HashSet<String>, sched: &Arc<ScrapeScheduler>) {
    if dirty_root_ids.is_empty() {
        return;
    }

    let root_library_ids = dirty_root_ids.drain().collect::<Vec<_>>();
    for root_library_id in root_library_ids {
        if let Err(error) = sched.emit_root_stats_progress(&root_library_id).await {
            warn!(root_library_id, error = %error, "发送根库刮削统计失败");
            sched
                .emit_root_warning_once(
                    &root_library_id,
                    RootActivityErrorKind::RootStatsSnapshotFailed,
                    format!("emit_root_stats_progress failed: {error}"),
                )
                .await;
        }
    }
}

// ============================================================================
// Handler Invoke 方法
// ============================================================================

// 新 request_scrape 不再从 DB 查询 Music 再过滤 Completed，
// 因为 request_scrape_priority() 的 SQL WHERE 已包含 IN ('pending', 'failed')，
// 自动跳过 completed/in_progress 记录。不存在的 ID 也安全忽略。

impl Handler {
    pub async fn refresh_music_metadata(
        &self,
        params: RefreshMusicMetadataInvoke,
    ) -> anyhow::Result<RefreshMusicMetadataReturn> {
        let refreshed = refresh_music_file(&self.db, &self.scrape_scheduler, params.observation, |metas| {
            self.scrape_scheduler.publish_metadata_updated(metas)
        })
        .await?;
        let detail = self
            .db
            .get_music_resource_detail_for(
                &lianyin_share::structs::invoke::MusicFileDetailTarget::Resource(params.observation.instance_id),
                params.original_id.as_ref(),
            )?
            .ok_or_else(|| anyhow::anyhow!("Refreshed file resource disappeared: {}", refreshed.music.meta.id))?;
        Ok(RefreshMusicMetadataReturn {
            detail,
            warnings: refreshed.warnings,
        })
    }

    /// 请求优先刮削指定音乐的元数据
    ///
    /// 当 `endpoint_id` 为 `Some` 时，表示请求的是远端音乐，
    /// 异步转发到远端 `scrape_and_return`，拉回元数据后 dedup 入本地 DB。
    #[tracing::instrument(skip_all, fields(count = params.music_ids.len(), endpoint_id = ?params.endpoint_id))]
    pub async fn request_scrape(&self, params: RequestScrapeInvoke) -> anyhow::Result<()> {
        if params.music_ids.len() > 100 {
            anyhow::bail!("request_scrape: too many music_ids ({})", params.music_ids.len());
        }

        match params.endpoint_id {
            None => {
                // 本地音乐：标记优先级并唤醒 Worker
                self.scrape_scheduler.request_scrape(&params.music_ids).await;
            }
            Some(endpoint_id) => {
                // 远端音乐：异步转发刮削请求并拉回结果
                let es = self.endpoint_or_err()?;
                let scheduler = self.scrape_scheduler.clone();
                let db = self.db.clone();
                // Metadata refresh fetches each identity once; list slots are
                // preserved by the catalog/list consumers, not repeated RPCs.
                let music_ids = super::remote_music::unique_music_ids_preserving_order(&params.music_ids);
                tokio::spawn(async move {
                    // 分批调用 scrape_and_return（远端限制每批 ≤ 5）
                    for chunk in music_ids.chunks(5) {
                        let chunk_ids = chunk.to_vec();
                        let responses = match es
                            .request_api()
                            .scrape_and_return(&endpoint_id, chunk_ids.clone())
                            .await
                        {
                            Ok(response) => vec![(chunk_ids, response)],
                            Err(batch_error) => {
                                debug!(endpoint_id, error = %batch_error, "远端批量资料请求失败，降级为单条重试");
                                join_all(chunk_ids.into_iter().map(|music_id| {
                                    let es = es.clone();
                                    let endpoint_id = endpoint_id.clone();
                                    async move {
                                        match es.request_api().scrape_and_return(&endpoint_id, vec![music_id.clone()]).await {
                                            Ok(response) => Some((vec![music_id], response)),
                                            Err(error) => {
                                                debug!(endpoint_id, music_id = %music_id, error = %error, "远端单条资料请求失败");
                                                None
                                            }
                                        }
                                    }
                                })).await.into_iter().flatten().collect()
                            }
                        };
                        for (requested_ids, response) in responses {
                            match super::remote_music::localize_summaries(
                                &db,
                                &endpoint_id,
                                &requested_ids,
                                &response.items,
                            ) {
                                Ok(localized) if !localized.updated_metas.is_empty() => {
                                    scheduler
                                        .publish_metadata_updated(
                                            lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                                                metas: localized.updated_metas,
                                                redirects: localized.identity_redirects,
                                                ..Default::default()
                                            },
                                        )
                                        .await;
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    warn!(endpoint_id, error = %error, "远端资料收录失败")
                                }
                            }
                        }
                    }
                });
            }
        }

        Ok(())
    }
}

#[derive(Debug)]
struct RefreshedMusicFile {
    music: Music,
    warnings: Vec<lianyin_share::structs::invoke::MusicMetadataRefreshWarning>,
}

async fn refresh_music_file<F, Fut>(
    db: &AppDb,
    scheduler: &ScrapeScheduler,
    observation: ResourceObservation,
    emit_metadata: F,
) -> anyhow::Result<RefreshedMusicFile>
where
    F: FnOnce(Vec<MusicMeta>) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    use lianyin_share::structs::invoke::MusicMetadataRefreshWarning as Warning;
    anyhow::ensure!(!scheduler.shutdown.is_cancelled(), "Metadata runtime is shutting down");
    let Some(task) = db.claim_resource_metadata_for_refresh(observation)? else {
        anyhow::bail!("Music has no available local resource or is already being refreshed");
    };
    let mut warnings = Vec::new();
    let mut root_ids = match db.get_root_library_ids_for_music(task.music_id.as_str()) {
        Ok(ids) => ids,
        Err(error) => {
            warn!(error = %error, "刷新资料时读取根库进度目标失败");
            warnings.push(Warning::ProgressNotificationUnavailable);
            Vec::new()
        }
    };
    scheduler
        .note_local_requeue_for_music_ids(&[task.music_id.to_string()])
        .await;
    let work = async {
        let (committed, metadata) = tokio::sync::oneshot::channel();
        let extract = scrape_claimed_resource(scheduler, task, move |current, previous| {
            let _ = committed.send((current.clone(), previous.clone()));
        });
        let publish = async {
            let Ok((current, previous)) = metadata.await else {
                return true;
            };
            let result = db.get_music_file_detail(&current);
            let (metas, complete) = match result {
                Ok(Some(music)) => match metadata_event_metas(db, &music, &previous) {
                    Ok(metas) => (metas, true),
                    Err(error) => {
                        warn!(%error, "资料已提交，读取通知投影不完整");
                        (vec![music.meta], false)
                    }
                },
                Ok(None) => return false,
                Err(error) => {
                    warn!(%error, "读取已提交的资料通知失败");
                    return false;
                }
            };
            emit_metadata(metas).await && complete
        };
        let (result, published) = tokio::join!(extract, publish);
        match result {
            Ok(Some(committed)) => {
                match db.get_root_library_ids_for_music(committed.music.meta.id.as_str()) {
                    Ok(ids) => root_ids.extend(ids),
                    Err(error) => {
                        warn!(error = %error, "资料已提交，读取根库进度目标失败");
                        warnings.push(Warning::ProgressNotificationUnavailable);
                    }
                }
                let lyrics_published = !committed.lyrics_changed
                    || scheduler
                        .publish_metadata_updated(vec![committed.music.meta.clone()])
                        .await;
                if !published || !lyrics_published {
                    warnings.push(Warning::MetadataNotificationUnavailable);
                }
                if let Some(error) = committed.lyrics_error {
                    warn!(error = %error, "资料已提交，歌词处理失败");
                    warnings.push(Warning::LyricsUnavailable);
                }
                Ok(RefreshedMusicFile {
                    music: committed.music,
                    warnings,
                })
            }
            Ok(None) => {
                scheduler.notify_new_pending();
                Err(anyhow::anyhow!(
                    "Resource changed while refreshing; latest observation was requeued"
                ))
            }
            Err(error) => Err(error),
        }
    };
    let mut result: anyhow::Result<RefreshedMusicFile> = tokio::select! {
        biased;
        _ = scheduler.shutdown.cancelled() => return Err(anyhow::anyhow!("Metadata runtime is shutting down")),
        result = work => result,
    };
    root_ids.sort();
    root_ids.dedup();
    for root_id in root_ids {
        scheduler.root_activity_tracker.mark_progressed(&root_id);
        if let Err(error) = scheduler.emit_root_stats_progress(&root_id).await {
            warn!(error = %error, "资料刷新后的进度通知失败");
            if let Ok(refreshed) = &mut result {
                refreshed.warnings.push(Warning::ProgressNotificationUnavailable);
            }
        }
    }
    if let Ok(refreshed) = &mut result {
        refreshed.warnings.dedup();
    }
    // Explicit extraction also settles persistent claims; sleeping workers
    // must observe its final readiness even when no new metadata was queued.
    scheduler.notify_new_pending();
    result
}

#[cfg(test)]
pub(crate) mod metadata_refresh_tests {
    use super::*;
    use lianyin_share::structs::{emit::Emt, library::Library};
    use tokio::sync::mpsc::unbounded_channel;

    fn admit_managed_file(db: &AppDb, music: &Music) {
        let version =
            lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&music.private.local_path).unwrap())
                .unwrap();
        db.observe_local_resources(&[(music.clone(), version)]).unwrap();
    }

    async fn refresh_music_file_by_id<F, Fut>(
        db: &AppDb,
        scheduler: &ScrapeScheduler,
        music_id: &MusicId,
        emit: F,
    ) -> anyhow::Result<Music>
    where
        F: FnOnce(Vec<MusicMeta>) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let detail = db
            .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
                music_id.clone(),
            ))?
            .ok_or_else(|| anyhow::anyhow!("test file catalog missing"))?;
        let observation = detail
            .selected_file()
            .ok_or_else(|| anyhow::anyhow!("test file selection missing"))?
            .observation;
        refresh_music_file(db, scheduler, observation, emit)
            .await
            .map(|refreshed| refreshed.music)
    }

    pub(crate) fn refresh_flac_fixture(title: &str, lyrics: &str, picture: &[u8]) -> Vec<u8> {
        fn block(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
            out.push(kind);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
            out.extend_from_slice(data);
        }
        let mut out = b"fLaC".to_vec();
        let mut stream = vec![0; 34];
        stream[..4].copy_from_slice(&[0x10, 0, 0x10, 0]);
        let info = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100;
        stream[10..18].copy_from_slice(&info.to_be_bytes());
        block(&mut out, 0, &stream);
        let tags: Vec<String> = [("TITLE", title), ("LYRICS", lyrics)]
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        let mut comments = 0u32.to_le_bytes().to_vec();
        comments.extend_from_slice(&(tags.len() as u32).to_le_bytes());
        for tag in tags {
            comments.extend_from_slice(&(tag.len() as u32).to_le_bytes());
            comments.extend_from_slice(tag.as_bytes());
        }
        block(&mut out, if picture.is_empty() { 0x84 } else { 4 }, &comments);
        if !picture.is_empty() {
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend_from_slice(&9u32.to_be_bytes());
            data.extend_from_slice(b"image/png");
            for value in [0u32, 1, 1, 32, 0, picture.len() as u32] {
                data.extend_from_slice(&value.to_be_bytes());
            }
            data.extend_from_slice(picture);
            block(&mut out, 0x86, &data);
        }
        // One stereo constant-silence frame, 4096 samples at 44.1 kHz / 16 bit.
        let mut frame = vec![0xff, 0xf8, 0xc9, 0x18, 0];
        let mut crc8 = 0u8;
        for byte in &frame {
            crc8 ^= byte;
            for _ in 0..8 {
                crc8 = if crc8 & 0x80 != 0 { (crc8 << 1) ^ 7 } else { crc8 << 1 };
            }
        }
        frame.push(crc8);
        frame.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut crc16 = 0u16;
        for byte in &frame {
            crc16 ^= (*byte as u16) << 8;
            for _ in 0..8 {
                crc16 = if crc16 & 0x8000 != 0 {
                    (crc16 << 1) ^ 0x8005
                } else {
                    crc16 << 1
                };
            }
        }
        frame.extend_from_slice(&crc16.to_be_bytes());
        out.extend_from_slice(&frame);
        out
    }

    #[tokio::test]
    async fn catalog_resource_explicit_refresh_follows_changed_file_and_notifies_retained_catalog() {
        // T2: real file extraction/rebinding and publication must agree with file management.
        use lianyin_share::structs::{invoke::MusicFileDetailTarget, resource::FileContentKey};
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let path = dir.path().join("changed.flac");
        let bytes = refresh_flac_fixture("Original", "", &[]);
        std::fs::write(&path, &bytes).unwrap();
        let mut music = lianyin_media::scrape_music_metadata(&path).unwrap();
        music.meta.id = MusicId::new();
        music.private.scrape_status = ScrapeStatus::Completed;
        let version = read_local_resource_version(music.private.local_path.clone())
            .await
            .unwrap();
        let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
        let key = FileContentKey::from_blake3_hex(&blake3::hash(&bytes).to_hex().to_string()).unwrap();
        db.confirm_resource_content(observation, &key).unwrap();
        // A second permanent physical copy makes replacement independent of saved references.
        let copy_path = dir.path().join("retained-copy.flac");
        std::fs::write(&copy_path, &bytes).unwrap();
        let mut copy = music.clone();
        copy.private.local_path = lianyin_share::normalize_path(&copy_path);
        let copy_version = read_local_resource_version(copy.private.local_path.clone())
            .await
            .unwrap();
        let copy_observation = db.observe_local_resources(&[(copy, copy_version)]).unwrap()[0];
        db.confirm_resource_content(copy_observation, &key).unwrap();
        let list = lianyin_share::structs::music_list::MusicList {
            id: "retained-file".into(),
            ..Default::default()
        };
        db.create_music_list(&list).unwrap();
        db.list_music_append(&list.id, &[music.meta.id.clone(), music.meta.id.clone()])
            .unwrap();
        let entries = db.get_list_entry_ids(&list.id).unwrap();
        std::fs::write(&path, refresh_flac_fixture("A longer replacement title", "", &[])).unwrap();
        let (tx, mut rx) = unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db.clone(), Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        let updated = refresh_music_file(&db, &scheduler, observation, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap()
        .music;
        assert_ne!(updated.meta.id, music.meta.id);
        assert_eq!(
            db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
            "Original"
        );
        assert_eq!(db.get_list_music_ids(&list.id).unwrap(), vec![music.meta.id.clone(); 2]);
        assert_eq!(db.get_list_entry_ids(&list.id).unwrap(), entries);
        let detail = db
            .get_music_resource_detail(&MusicFileDetailTarget::Resource(observation.instance_id))
            .unwrap()
            .unwrap();
        assert_eq!(detail.music.meta.id, updated.meta.id);
        assert_eq!(
            detail.selected_file().unwrap().observation.instance_id,
            observation.instance_id
        );
        let notice = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|event| match event {
                Emt::MusicMetadataUpdated(notice) => Some(notice),
                _ => None,
            })
            .unwrap();
        assert!(notice.metas.iter().any(|meta| meta.id == music.meta.id));
        assert!(notice.metas.iter().any(|meta| meta.id == updated.meta.id));
    }

    #[tokio::test]
    async fn music_file_name_manual_refresh_emits_persisted_source_name() {
        // T2: exercise the production refresh and Emit sender after committing synthetic media.
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let path = dir.path().join("cache-hash.flac");
        std::fs::write(&path, refresh_flac_fixture("", "", &[])).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.file_name = "source.flac".into();
        music.private.scrape_status = ScrapeStatus::Completed;
        admit_managed_file(&db, &music);
        let (tx, mut rx) = unbounded_channel();
        let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit);
        refresh_music_file_by_id(&db, &scheduler, &music.meta.id, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        let metas = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|e| match e {
                Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: m, ..
                }) => Some(m),
                _ => None,
            })
            .unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].file_name, "source.flac");
        assert_eq!(
            metas[0].title, "",
            "successful empty file tags must not promote the filename fallback into a real title"
        );
        assert_persisted_metadata(
            &metas[0],
            &db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta,
        );
    }

    #[tokio::test]
    async fn music_metadata_refresh_reparses_completed_file_and_emits_after_commit() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let root = dir.path().join("music");
        std::fs::create_dir(&root).unwrap();
        db.create_library(&Library::new("refresh-root".into(), &root).unwrap())
            .unwrap();
        let path = root.join("New.flac");
        std::fs::write(&path, refresh_flac_fixture("New", "[00:00.00]new line", &[])).unwrap();
        let mut music = lianyin_media::get_basic_music_info(&path).unwrap();
        music.meta.title = "Old".into();
        music.private.library_id = Some("refresh-root".into());
        music.private.play_count = 7;
        music.private.scrape_status = ScrapeStatus::Completed;
        admit_managed_file(&db, &music);
        let list = lianyin_share::structs::music_list::MusicList {
            id: "refresh-list".into(),
            name: "Refresh".into(),
            ..Default::default()
        };
        db.create_music_list(&list).unwrap();
        db.list_music_append(&list.id, std::slice::from_ref(&music.meta.id))
            .unwrap();
        let (tx, mut rx) = unbounded_channel();
        let emit = Arc::new(crate::emit_sender::EmitSender { emt_tx: tx });
        let scheduler = ScrapeScheduler::disabled_for_tests(db.clone(), emit);
        let test_observation = db
            .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
                music.meta.id.clone(),
            ))
            .unwrap()
            .unwrap()
            .selected_file()
            .unwrap()
            .observation;
        let gate = Arc::new(hash_work::HashIdleGate::default());
        *scheduler.lyrics_read_gate.lock().unwrap() = Some(gate.clone());
        let refresh = refresh_music_file_by_id(&db, &scheduler, &music.meta.id, |metas| {
            scheduler.publish_metadata_updated(metas)
        });
        let early_notice = async {
            gate.reached.notified().await;
            loop {
                if let Some(Emt::MusicMetadataUpdated(update)) = rx.recv().await {
                    assert_eq!(update.metas[0].title, "New");
                    assert!(
                        db.resolve_music_lyrics_row(&music.meta.id)
                            .unwrap()
                            .unwrap()
                            .1
                            .is_none()
                    );
                    break;
                }
            }
            gate.resume.notify_one();
        };
        let (updated, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(refresh, early_notice) })
            .await
            .expect("committed tags must publish while lyrics are waiting");
        let updated = updated.unwrap();
        assert_eq!(updated.meta.id, music.meta.id);
        assert_ne!(updated.meta.title, "Old");
        assert_eq!(updated.detail.sample_rate, 44100);
        assert_eq!(updated.private.play_count, 7);
        assert_eq!(db.get_list_music_ids(&list.id).unwrap(), vec![music.meta.id.clone()]);
        let mut metadata_seen = false;
        let mut complete_seen = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) => {
                    assert_eq!(metas[0].id, music.meta.id);
                    assert_persisted_metadata(
                        &metas[0],
                        &db.get_list_music(vec![music.meta.id.clone()]).unwrap()[0].meta,
                    );
                    let (_, row) = db.resolve_music_lyrics_row(&music.meta.id).unwrap().unwrap();
                    assert!(row.unwrap().raw_text.contains("new line"));
                    metadata_seen = true;
                }
                Emt::LibraryScrapeStatsProgress(msg) if msg.is_complete => complete_seen = true,
                _ => {}
            }
        }
        assert!(metadata_seen);
        assert!(complete_seen);
        std::fs::remove_file(path).unwrap();
        assert!(
            refresh_music_file_by_id(&db, &scheduler, &music.meta.id, |metas| {
                scheduler.publish_metadata_updated(metas)
            })
            .await
            .is_err()
        );
        let failed = db.get_list_music(vec![music.meta.id.clone()]).unwrap().remove(0);
        assert_eq!(failed.meta, updated.meta);
        assert_eq!(failed.private.scrape_status, ScrapeStatus::Completed);
        assert!(
            db.claim_resource_metadata_for_refresh(test_observation)
                .unwrap()
                .is_none()
        );
        assert!(db.is_scrape_queue_empty().unwrap());
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|event| matches!(event, Emt::LibraryScrapeStatsProgress(msg) if msg.is_complete))
        );
    }
    #[tokio::test]
    async fn music_metadata_refresh_independent_file_and_lyrics_failure_notify_committed_data() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        db.create_library(&Library::new("independent-root".into(), dir.path()).unwrap())
            .unwrap();
        let path = dir.path().join("alias.flac");
        std::fs::write(&path, refresh_flac_fixture("Same", "[00:00.00]first", &[])).unwrap();
        let mut main = lianyin_media::scrape_music_metadata(&path).unwrap();
        main.meta.id = MusicId::new();
        main.private.local_path = lianyin_share::normalize_path(&dir.path().join("main.flac"));
        let mut alias = main.clone();
        alias.meta.id = MusicId::new();
        alias.private.local_path = lianyin_share::normalize_path(&path);
        alias.private.play_count = 9;
        alias.private.play_progress = 123;
        alias.private.library_id = Some("independent-root".into());
        db.batch_insert_music(vec![main.clone()]).unwrap();
        admit_managed_file(&db, &alias);
        let (tx, mut rx) = unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db.clone(), Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        let updated = refresh_music_file_by_id(&db, &scheduler, &alias.meta.id, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        assert_eq!(updated.meta.id, alias.meta.id);
        assert_eq!(updated.private.local_path, alias.private.local_path);
        assert_eq!(updated.private.play_count, 9);
        assert_eq!(updated.private.play_progress, 123);
        assert_eq!(
            db.get_list_music(vec![alias.meta.id.clone()]).unwrap()[0].meta.id,
            alias.meta.id
        );
        let event = std::iter::from_fn(|| rx.try_recv().ok())
            .find(|event| matches!(event, Emt::MusicMetadataUpdated(_)))
            .unwrap();
        let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) = event
        else {
            panic!("expected metadata event")
        };
        assert_eq!(
            metas.iter().map(|meta| &meta.id).collect::<Vec<_>>(),
            vec![&alias.meta.id]
        );
        let (_, lyrics) = db.resolve_music_lyrics_row(&alias.meta.id).unwrap().unwrap();
        assert!(lyrics.unwrap().raw_text.contains("first"));
        while rx.try_recv().is_ok() {}

        // Change equal-length tags while restoring mtime: manual refresh must still parse.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let old_size = std::fs::metadata(&path).unwrap().len();
        std::fs::write(&path, refresh_flac_fixture("Else", "[00:00.00]later", &[])).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), old_size);
        // Inject an actual SQLite lyrics-write failure, leaving metadata writes available.
        db.set_lyrics_insert_failure_for_test(true).unwrap();
        let observation = db
            .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
                alias.meta.id.clone(),
            ))
            .unwrap()
            .unwrap()
            .selected_file()
            .unwrap()
            .observation;
        let refreshed = refresh_music_file(&db, &scheduler, observation, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        assert_eq!(
            refreshed.warnings,
            vec![lianyin_share::structs::invoke::MusicMetadataRefreshWarning::LyricsUnavailable]
        );
        let failed = db.get_music_file_detail(&alias.meta.id).unwrap().unwrap();
        assert_eq!(failed.meta.title, "Else");
        assert_eq!(failed.private.scrape_status, ScrapeStatus::Completed);
        let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) =
            std::iter::from_fn(|| rx.try_recv().ok())
                .find(|event| matches!(event, Emt::MusicMetadataUpdated(_)))
                .unwrap()
        else {
            panic!("expected metadata event after lyrics failure")
        };
        assert_persisted_metadata(&metas[0], &failed.meta);
        db.set_lyrics_insert_failure_for_test(false).unwrap();
        std::fs::write(&path, refresh_flac_fixture("", "", &[])).unwrap();
        refresh_music_file_by_id(&db, &scheduler, &alias.meta.id, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        assert!(
            db.resolve_music_lyrics_row(&alias.meta.id)
                .unwrap()
                .unwrap()
                .1
                .is_none()
        );
        // A detached UI does not own metadata/progress delivery or require an
        // idle retry. The committed detail remains successful and queryable.
        drop(rx);
        let observation = db
            .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
                alias.meta.id.clone(),
            ))
            .unwrap()
            .unwrap()
            .selected_file()
            .unwrap()
            .observation;
        let refreshed = refresh_music_file(&db, &scheduler, observation, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        assert!(refreshed.warnings.is_empty(), "{:?}", refreshed.warnings);
        assert_eq!(
            refreshed.music,
            db.get_music_file_detail(&alias.meta.id).unwrap().unwrap()
        );
    }
    #[tokio::test]
    async fn music_metadata_refresh_keeps_other_catalogs_and_remote_references_without_content_proof() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let path = dir.path().join("B.flac");
        std::fs::write(&path, refresh_flac_fixture("New B", "[00:00.00]B updated", &[])).unwrap();
        let mut remote = lianyin_media::scrape_music_metadata(&path).unwrap();
        remote.meta.id = MusicId::new();
        remote.private.local_path.clear();
        remote.private.origin = lianyin_share::structs::sharing::MusicOrigin::Remote { endpoints: vec![] };
        let mut main = remote.clone();
        main.meta.id = MusicId::new();
        main.meta.hash = "old-main-hash".into();
        main.meta.title = "Old A".into();
        main.private.origin = lianyin_share::structs::sharing::MusicOrigin::Local;
        main.private.local_path = lianyin_share::normalize_path(&dir.path().join("A.flac"));
        let mut alias = main.clone();
        alias.meta.id = MusicId::new();
        alias.private.local_path = lianyin_share::normalize_path(&path);
        alias.private.play_count = 9;
        alias.private.play_progress = 123;
        db.batch_insert_music(vec![main.clone(), remote.clone()]).unwrap();
        admit_managed_file(&db, &alias);
        let retained_remote = db.get_music_file_detail(&remote.meta.id).unwrap().unwrap();
        let original = lianyin_media::ParsedLyrics::from_text(
            lianyin_share::structs::lyrics::LyricsSource::Embedded,
            "[00:00.00]A original",
        );
        db.replace_resolved_music_lyrics(
            &main.meta.id,
            Some(crate::lyrics_scrape::build_music_lyrics_row(
                main.meta.id.clone(),
                original,
            )),
        )
        .unwrap();
        let old_lyrics = db
            .resolve_music_lyrics_row(&main.meta.id)
            .unwrap()
            .unwrap()
            .1
            .unwrap()
            .raw_text;
        let list = lianyin_share::structs::music_list::MusicList {
            id: "remote-reference".into(),
            name: "Reference".into(),
            ..Default::default()
        };
        db.create_music_list(&list).unwrap();
        db.list_music_append(&list.id, std::slice::from_ref(&remote.meta.id))
            .unwrap();
        let (tx, _rx) = unbounded_channel();
        let scheduler =
            ScrapeScheduler::disabled_for_tests(db.clone(), Arc::new(crate::emit_sender::EmitSender { emt_tx: tx }));
        let updated = refresh_music_file_by_id(&db, &scheduler, &alias.meta.id, |metas| {
            scheduler.publish_metadata_updated(metas)
        })
        .await
        .unwrap();
        assert_eq!(updated.meta.id, alias.meta.id);
        assert_eq!(updated.private.canonical_id, None);
        assert_eq!(updated.private.play_count, 9);
        assert_eq!(updated.private.play_progress, 123);
        assert_eq!(
            db.get_list_music(vec![alias.meta.id.clone()]).unwrap()[0].meta.id,
            alias.meta.id
        );
        assert_eq!(
            db.get_music_file_detail(&remote.meta.id).unwrap(),
            Some(retained_remote)
        );
        assert_eq!(db.get_list_music_ids(&list.id).unwrap(), vec![remote.meta.id.clone()]);
        let (resolved, lyrics) = db.resolve_music_lyrics_row(&alias.meta.id).unwrap().unwrap();
        assert_eq!(resolved, alias.meta.id);
        assert!(lyrics.unwrap().raw_text.contains("B updated"));
        assert_eq!(
            db.resolve_music_lyrics_row(&main.meta.id)
                .unwrap()
                .unwrap()
                .1
                .unwrap()
                .raw_text,
            old_lyrics
        );
    }
}
