//! Runtime ownership of the publication worker, including shutdown and retry.
//! File operations and receipt recovery stay on blocking workers.
use super::{
    AppDb, CacheWriter, FileContentKey, ResourceObservation, RetentionPolicy, Verification, VerificationResult,
    promotion, protected_parts, receipts_exist, recover_pending_with_reporting,
};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::warn;

use crate::resource_publication::retention::HostRetention;
use lianyin_share::structs::{
    library::{LibraryRetention, LibraryScanPolicy},
    settings::BackendSettings,
};

enum PublicationJob {
    Checkpoint(Box<dyn FnOnce() + Send>),
    Publish(CacheWriter),
    Promote(promotion::Request),
}

#[derive(Default)]
struct PublicationChannel {
    jobs: parking_lot::Mutex<Option<mpsc::UnboundedSender<PublicationJob>>>,
    policy: parking_lot::RwLock<HostRetention>,
    refresh: parking_lot::Mutex<()>,
    writes: TaskTracker,
}

#[derive(Default, Clone)]
pub(crate) struct PublicationSender(Arc<PublicationChannel>);

impl PublicationSender {
    pub(crate) fn pending_writes(&self) -> TaskTracker {
        self.0.writes.clone()
    }

    pub(crate) fn refresh_policy(&self, db: &AppDb) {
        // Serialize independent root and settings updates without blocking
        // presentation on I/O. Keep the last valid snapshot if a read fails.
        let _refresh = self.0.refresh.lock();
        match HostRetention::read(db) {
            Ok(next) => *self.0.policy.write() = next,
            Err(error) => warn!(%error, "keeping previous playback retention settings"),
        }
    }

    // Serialize writes with lifecycle refreshes. Apply the committed values
    // without another fallible read, and never hold the playback lock over I/O.
    pub(crate) fn commit_settings(
        &self,
        write: impl FnOnce() -> anyhow::Result<BackendSettings>,
    ) -> anyhow::Result<(BackendSettings, LibraryRetention)> {
        let _refresh = self.0.refresh.lock();
        let settings = write()?;
        let mut policy = self.0.policy.write();
        policy.network.inherited = settings.audio_retention;
        policy.saving.skip_lossy_upscales = settings.skip_lossy_upscales;
        Ok((settings, policy.network))
    }

    pub(crate) fn commit_root(
        &self,
        id: &str,
        write: impl FnOnce() -> anyhow::Result<(LibraryScanPolicy, crate::db::RootRetention)>,
    ) -> anyhow::Result<LibraryScanPolicy> {
        let _refresh = self.0.refresh.lock();
        let (mut scan, root) = write()?;
        let mut policy = self.0.policy.write();
        policy.roots.insert(id.to_owned(), root);
        scan.retention = policy.library(Some(id));
        Ok(scan)
    }

    pub(crate) fn library_retention(&self, root: Option<&str>) -> LibraryRetention {
        self.0.policy.read().library(root)
    }

    pub(crate) fn policy_for(&self, root: Option<&str>) -> Option<RetentionPolicy> {
        self.0.policy.read().decision(root)
    }

    #[cfg(test)]
    pub(crate) fn retention(&self) -> RetentionPolicy {
        self.policy_for(None).expect("fixture permits retention")
    }

    pub(crate) fn replay(
        &self,
        db: &AppDb,
        selected: ResourceObservation,
        key: &FileContentKey,
        policy: &RetentionPolicy,
    ) {
        let verified = std::sync::OnceLock::from(Verification::Verified(key.clone()));
        self.promote(db.clone(), Arc::new(verified), Some(selected), policy.clone());
    }

    pub(in crate::resource_publication) fn promote(
        &self,
        db: AppDb,
        key: VerificationResult,
        selected: Option<ResourceObservation>,
        policy: RetentionPolicy,
    ) {
        if policy.target.is_some() {
            self.submit(PublicationJob::Promote(promotion::Request {
                db,
                key,
                selected,
                policy,
            }));
        }
    }

    pub(in crate::resource_publication) fn enqueue(&self, writer: CacheWriter) {
        self.submit(PublicationJob::Publish(writer));
    }

    pub(crate) fn checkpoint(&self, flush: impl FnOnce() + Send + 'static) {
        self.submit(PublicationJob::Checkpoint(Box::new(flush)));
    }

    fn submit(&self, job: PublicationJob) {
        let sender = self.0.jobs.lock().clone();
        let rejected = if let Some(sender) = sender {
            match sender.send(job) {
                Ok(()) => return,
                Err(error) => error.0,
            }
        } else {
            job
        };
        match rejected {
            PublicationJob::Promote(_) => warn!("promotion unavailable, keeping the original cache"),
            PublicationJob::Checkpoint(flush) => flush(),
            PublicationJob::Publish(mut writer) => {
                if let Some(file) = writer.temp_file.take() {
                    CacheWriter::preserve_temp(file);
                }
                warn!(acquisition_id = ?writer.acquisition_id, "complete-copy owner unavailable during reader handoff");
            }
        }
    }
}

/// Receiver and join responsibility belong to ActivatedRuntime, never AppDb.
pub(crate) struct PublicationWork {
    receiver: Option<mpsc::UnboundedReceiver<PublicationJob>>,
    sender: PublicationSender,
    task: Option<tokio::task::JoinHandle<()>>,
    shutdown: CancellationToken,
}
impl PublicationWork {
    pub(crate) fn new(db: &AppDb) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        let handle = db.complete_copy_sender().clone();
        handle.refresh_policy(db);
        handle.0.writes.reopen();
        *handle.0.jobs.lock() = Some(sender);
        Self {
            receiver: Some(receiver),
            sender: handle,
            task: None,
            shutdown: CancellationToken::new(),
        }
    }
    pub(crate) fn start(&mut self, db: AppDb) {
        if let Some(receiver) = self.receiver.take() {
            self.task = Some(tokio::spawn(run(receiver, db, self.shutdown.clone())));
        }
    }
    /// Called only after playback has joined its reader/source work.
    pub(crate) async fn shutdown(&mut self) {
        // Dropping an HTTP reader can detach its last blocking write. Keep
        // publication open until those accepted bytes have been handed off.
        self.sender.0.writes.close();
        self.sender.0.writes.wait().await;
        self.sender.0.jobs.lock().take();
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            if let Err(error) = task.await {
                warn!(%error, "complete-copy owner join failed");
            }
        }
        if let Some(mut receiver) = self.receiver.take() {
            while let Ok(writer) = receiver.try_recv() {
                publish_background(writer).await;
            }
        }
    }
    #[cfg(test)]
    pub(crate) async fn drain(&mut self) {
        let receiver = self.receiver.as_mut().expect("test harness owns unstarted receiver");
        while let Ok(writer) = receiver.try_recv() {
            publish_background(writer).await;
        }
    }
}
async fn run(mut receiver: mpsc::UnboundedReceiver<PublicationJob>, db: AppDb, shutdown: CancellationToken) {
    let mut pending = recover_background(db.clone(), true).await;
    let mut retry_delay = 5u64;
    let mut retained = Vec::new();
    let cleanup_db = db.clone();
    match tokio::task::spawn_blocking(move || {
        let protected = protected_parts(&cleanup_db)?;
        cleanup_db.cleanup_incomplete_audio_parts(&protected)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(%error, "incomplete acquisition startup cleanup failed"),
        Err(error) => warn!(%error, "incomplete acquisition startup cleanup join failed"),
    }
    loop {
        let writer = tokio::select! {
            biased;
            writer = receiver.recv() => writer,
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(std::time::Duration::from_secs(retry_delay)), if pending => {
                let retrying = std::mem::take(&mut retained);
                for writer in retrying {
                    if let Some(writer) = publish_background(writer).await { retained.push(writer); }
                }
                pending = recover_background(db.clone(), false).await || !retained.is_empty();
                retry_delay = (retry_delay * 2).min(300);
                continue;
            }
        };
        let Some(writer) = writer else { break };
        if let Some(writer) = publish_background(writer).await {
            retained.push(writer);
        }
        pending = receipts_exist(&db) || !retained.is_empty();
    }
    receiver.close();
    while let Some(writer) = receiver.recv().await {
        retained.push(writer);
    }
    for writer in retained {
        if publish_background(writer).await.is_some() {
            warn!("complete-copy receipt remains unwritable at shutdown; complete file retained");
        }
    }
}
async fn publish_background(job: PublicationJob) -> Option<PublicationJob> {
    match tokio::task::spawn_blocking(move || {
        let mut writer = match job {
            PublicationJob::Promote(request) => {
                if let Err(error) = request.run() {
                    warn!(%error, "automatic saving failed, keeping the original cache");
                }
                return None;
            }
            PublicationJob::Publish(writer) => writer,
            PublicationJob::Checkpoint(flush) => {
                flush();
                return None;
            }
        };
        writer.try_finalize();
        // A receipt now owns retries, or keep the actual file until persistence
        // recovers. Never turn a failed receipt write into an unowned part.
        writer.temp_file.is_some().then_some(PublicationJob::Publish(writer))
    })
    .await
    {
        Ok(writer) => writer,
        Err(error) => {
            warn!(%error, "complete-copy worker join failed");
            None
        }
    }
}
async fn recover_background(db: AppDb, report_failure: bool) -> bool {
    match tokio::task::spawn_blocking(move || recover_pending_with_reporting(&db, report_failure)).await {
        Ok(pending) => pending,
        Err(error) => {
            warn!(%error, "complete-copy recovery join failed");
            true
        }
    }
}
