//! Native notifications are hints. The original root reservation, scanner and
//! metadata queue remain the owners of committed content and progress.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use lianyin_share::structs::{
    emit::{EmitSenderTrait, WarningMsg},
    invoke::ParentFilter,
};
use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{AccessKind, AccessMode, CreateKind, RemoveKind},
};
use tokio::{
    sync::{Notify, Semaphore, mpsc},
    task::{JoinHandle, JoinSet},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

use super::{Handler, RootScanStartOutcome, RootScanTrigger, scan::ScanHints};

const COALESCE: Duration = Duration::from_millis(300);
const EVENT_CAPACITY: usize = 256;

#[derive(Default)]
struct Registration {
    overflow: AtomicBool,
    cancelled: CancellationToken,
}

type WatchEvent = (String, Arc<Registration>, notify::Result<Event>);
type InstalledWatch = (String, Arc<Registration>, notify::Result<RecommendedWatcher>);

struct PendingScan {
    // None waits for the original root's idle hint, without a polling loop.
    due: Option<Instant>,
    // None requests a full observation after topology changes or lost hints.
    paths: Option<ScanHints>,
}

struct WatchedRoot {
    path: PathBuf,
    registration: Arc<Registration>,
    watcher: Option<RecommendedWatcher>,
    pending: Option<PendingScan>,
    observed_stop: Option<String>,
    defer_install_recheck: bool,
    warned: bool,
}

fn stopped_scan(handler: &Handler, id: &str) -> Option<String> {
    use lianyin_share::structs::library::RootScanPhase;
    handler
        .scrape_scheduler
        .root_activity(id)
        .filter(|activity| activity.scan_stopped || activity.phase == RootScanPhase::Stopping)
        .map(|activity| activity.activity_id)
}

impl Drop for WatchedRoot {
    fn drop(&mut self) {
        self.registration.cancelled.cancel();
    }
}

impl WatchedRoot {
    fn defer_stopped_recheck(&mut self, handler: &Handler, id: &str) {
        if let Some(stop) = stopped_scan(handler, id)
            && self.observed_stop.as_ref() != Some(&stop)
        {
            self.observed_stop = Some(stop);
            self.pending = None;
            self.defer_install_recheck = self.watcher.is_none();
        }
    }

    fn install(&mut self, watcher: RecommendedWatcher) {
        self.watcher = Some(watcher);
        if !std::mem::take(&mut self.defer_install_recheck) {
            self.request(None);
        }
    }

    fn request(&mut self, path: Option<(&Path, bool)>) {
        let pending = self.pending.get_or_insert_with(|| PendingScan {
            due: Some(Instant::now() + COALESCE),
            paths: Some(ScanHints::default()),
        });
        // A fixed short window also makes progress during a long file copy.
        pending.due.get_or_insert_with(|| Instant::now() + COALESCE);
        match (&mut pending.paths, path) {
            (Some(paths), Some((path, subtree)))
                if paths.files.len() + paths.subtrees.len() < EVENT_CAPACITY
                    || paths.files.contains(path)
                    || paths.subtrees.contains(path) =>
            {
                if subtree {
                    paths.subtrees.insert(path.to_owned());
                } else {
                    paths.files.insert(path.to_owned());
                }
            }
            (_, _) => pending.paths = None,
        }
    }
}

impl Handler {
    pub(crate) fn start_library_watch(self: &Arc<Self>, shutdown: CancellationToken) -> JoinHandle<()> {
        let handler = self.clone();
        tokio::spawn(run(
            handler,
            shutdown,
            #[cfg(test)]
            None,
        ))
    }
}

async fn warning(handler: &Handler) {
    handler
        .emit_sender
        .warning(WarningMsg {
            i18n_key: "library-watch-error".into(),
            args: HashMap::new(),
        })
        .await;
}

async fn warn_root(handler: &Handler, id: &str, root: &mut WatchedRoot) {
    if !root.warned {
        root.warned = true;
        tracing::warn!(root_library_id = id, "目录自动监听暂不可用；保留手动重扫");
        warning(handler).await;
    }
}

fn reconcile(
    handler: &Handler,
    roots: &mut HashMap<String, WatchedRoot>,
    known_roots: &mut HashSet<String>,
    installs: &mut JoinSet<Option<InstalledWatch>>,
    events: &mpsc::Sender<WatchEvent>,
    overflow: &Arc<Notify>,
    #[cfg(test)] before_install: &Option<InstallHook>,
) -> anyhow::Result<()> {
    let current = handler.db.get_list_library(None, &ParentFilter::Root)?;
    let current_ids = current.iter().map(|root| root.meta.id.clone()).collect();
    let desired = current
        .into_iter()
        .filter(|root| {
            root.private.enabled && root.private.scan_policy.watch_supported && root.private.scan_policy.auto_watch
        })
        .map(|root| (root.meta.id, PathBuf::from(root.meta.path)))
        .collect::<HashMap<_, _>>();
    roots.retain(|id, root| desired.get(id) == Some(&root.path));
    for (id, path) in desired {
        roots.entry(id.clone()).or_insert_with(|| {
            let registration = Arc::new(Registration::default());
            installs.spawn(install_watch(
                id.clone(),
                path.clone(),
                registration.clone(),
                events.clone(),
                overflow.clone(),
                #[cfg(test)]
                before_install.clone(),
            ));
            let observed_stop = stopped_scan(handler, &id);
            WatchedRoot {
                path,
                registration,
                watcher: None,
                pending: None,
                defer_install_recheck: !known_roots.contains(&id) && observed_stop.is_some(),
                observed_stop,
                warned: false,
            }
        });
    }
    *known_roots = current_ids;
    Ok(())
}

fn relevant_path(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        !relative
            .components()
            .any(|part| part.as_os_str().to_str().is_some_and(|s| s.starts_with('.')))
    })
}

fn record_event(root: &mut WatchedRoot, event: &Event) -> bool {
    if event.need_rescan() || event.paths.is_empty() || event.paths.contains(&root.path) {
        return true;
    }
    let folder = matches!(
        event.kind,
        EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
    );
    let file = matches!(
        event.kind,
        EventKind::Create(CreateKind::File) | EventKind::Remove(RemoveKind::File)
    );
    for path in &event.paths {
        if !relevant_path(path, &root.path) {
            continue;
        }
        let known_file = lianyin_media::is_audio_file(path)
            || path.extension().and_then(|s| s.to_str()).is_some_and(|extension| {
                lianyin_media::lyrics::is_lyrics_extension(extension)
                    || matches!(extension.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp")
            });
        if folder || known_file || !file {
            root.request(Some((path, folder || !known_file)));
        }
    }
    false
}

async fn dispatch_pending(handler: &Handler, roots: &mut HashMap<String, WatchedRoot>) -> bool {
    let mut refresh = false;
    for (id, root) in roots {
        root.defer_stopped_recheck(handler, id);
        if root.watcher.is_none()
            || !root
                .pending
                .as_ref()
                .is_some_and(|p| p.due.is_some_and(|due| due <= Instant::now()))
        {
            continue;
        }
        // Recheck committed configuration immediately before reservation.
        let current = handler.db.get_list_library(Some(vec![id.clone()]), &ParentFilter::Root);
        let allowed = match current {
            Ok(rows) => rows.into_iter().any(|r| {
                r.private.enabled && r.private.scan_policy.auto_watch && r.private.scan_policy.watch_supported
            }),
            Err(error) => {
                tracing::warn!(%error, root_library_id=id, "复查监听策略失败；保留复查意图");
                if let Some(pending) = &mut root.pending {
                    pending.due = None;
                }
                continue;
            }
        };
        if !allowed {
            root.pending = None;
            refresh = true;
            continue;
        }
        let paths = root.pending.as_ref().and_then(|pending| pending.paths.clone());
        match handler.start_root_scan_cycle_scoped(id, RootScanTrigger::AutoWatch, paths) {
            Ok(RootScanStartOutcome::Started(_)) => root.pending = None,
            Ok(RootScanStartOutcome::Busy) => {
                if let Some(pending) = &mut root.pending {
                    pending.due = None;
                }
            }
            Err(error) => {
                tracing::warn!(%error, root_library_id=id, "自动复查启动失败");
                root.pending = None;
                warn_root(&handler, id, root).await;
            }
        }
    }
    refresh
}

fn wake_pending(roots: &mut HashMap<String, WatchedRoot>) {
    for root in roots.values_mut() {
        if let Some(pending) = &mut root.pending {
            pending.due.get_or_insert(Instant::now());
        }
    }
}

fn native_watcher(
    mut forward: impl FnMut(notify::Result<Event>) + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    notify::recommended_watcher(move |event: notify::Result<Event>| {
        if event.as_ref().is_ok_and(|event| {
            !event.need_rescan()
                && matches!(event.kind, EventKind::Access(kind) if kind != AccessKind::Close(AccessMode::Write))
        }) {
            return;
        }
        forward(event);
    })
}

#[cfg(test)]
type InstallHook = Arc<dyn Fn(&Path) + Send + Sync>;

async fn install_watch(
    id: String,
    path: PathBuf,
    registration: Arc<Registration>,
    events: mpsc::Sender<WatchEvent>,
    overflow: Arc<Notify>,
    #[cfg(test)] before_install: Option<InstallHook>,
) -> Option<InstalledWatch> {
    // Recursive registration can block notify's own event loop. Each root
    // has its own native backend; registration slots limit actual blocking work.
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let slots = SLOTS.get_or_init(|| Arc::new(Semaphore::new(2))).clone();
    let permit = tokio::select! {
        biased;
        _ = registration.cancelled.cancelled() => return None,
        permit = slots.acquire_owned() => permit.ok()?,
    };
    let root = id.clone();
    let signal = registration.clone();
    let installed = blocking::unblock(move || {
        let _permit = permit;
        #[cfg(test)]
        if let Some(hook) = before_install {
            hook(&path);
        }
        let mut watcher = native_watcher(move |event| {
            if let Err(mpsc::error::TrySendError::Full(_)) = events.try_send((root.clone(), signal.clone(), event)) {
                signal.overflow.store(true, Ordering::Release);
                overflow.notify_one();
            }
        })?;
        watcher.watch(&path, RecursiveMode::Recursive)?;
        Ok(watcher)
    });
    let result = tokio::select! {
        biased;
        _ = registration.cancelled.cancelled() => return None,
        result = installed => result,
    };
    Some((id, registration, result))
}

#[tracing::instrument(skip_all)]
async fn run(handler: Arc<Handler>, shutdown: CancellationToken, #[cfg(test)] before_install: Option<InstallHook>) {
    if shutdown.is_cancelled() {
        return;
    }
    let (tx, mut events) = mpsc::channel(EVENT_CAPACITY);
    let overflow = Arc::new(Notify::new());
    let mut installs = JoinSet::new();
    let mut roots = HashMap::<String, WatchedRoot>::new();
    let mut refresh = true;
    // Keep root identity across disabling or rebuilding its native watch. A
    // new root already stopped by the user defers its first install catch-up.
    let mut known_roots = HashSet::new();
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        if refresh {
            if let Err(error) = reconcile(
                &handler,
                &mut roots,
                &mut known_roots,
                &mut installs,
                &tx,
                &overflow,
                #[cfg(test)]
                &before_install,
            ) {
                tracing::warn!(%error, "读取自动监听根策略失败；保留已有监听");
            }
            refresh = false;
        }
        refresh |= dispatch_pending(&handler, &mut roots).await;
        if refresh {
            continue;
        }
        let deadline = roots
            .values()
            .filter_map(|root| root.watcher.as_ref().and(root.pending.as_ref()?.due))
            .min();
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = overflow.notified() => {
                for (id, root) in roots.iter_mut().filter(|(_, root)| root.registration.overflow.swap(false, Ordering::AcqRel)) {
                    root.defer_stopped_recheck(&handler, id);
                    root.request(None);
                }
            }
            _ = handler.scrape_scheduler.library_watch_notify.notified() => {
                refresh = true;
                wake_pending(&mut roots);
            }
            Some(installed) = installs.join_next(), if !installs.is_empty() => {
                if let Ok(Some((id, signal, result))) = installed
                    && let Some(root) = roots.get_mut(&id)
                    && Arc::ptr_eq(&root.registration, &signal)
                {
                    root.defer_stopped_recheck(&handler, &id);
                    match result {
                        Ok(watcher) => root.install(watcher),
                        Err(error) => {
                            tracing::warn!(root_library_id=id, error_kind=?error.kind, "安装目录监听失败");
                            warn_root(&handler, &id, root).await;
                        }
                    }
                }
            }
            Some((id, signal, event)) = events.recv() => {
                if let Some(root) = roots.get_mut(&id)
                    && root.watcher.is_some()
                    && Arc::ptr_eq(&root.registration, &signal)
                {
                    root.defer_stopped_recheck(&handler, &id);
                    let rebuild = match event {
                        Ok(event) => record_event(root, &event),
                        Err(error) => {
                            tracing::warn!(root_library_id=id, error_kind=?error.kind, "目录监听提示丢失；重建后对账");
                            warn_root(&handler, &id, root).await;
                            true
                        }
                    };
                    if rebuild {
                        roots.remove(&id);
                        refresh = true;
                    }
                }
            }
            _ = async {
                match deadline {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    // The runtime owns this task; dropping the native watcher releases every
    // remaining OS handle. Already accepted scans keep their original owner.
}

#[cfg(test)]
mod tests;
