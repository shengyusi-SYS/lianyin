//! T2: temporary folders, actual inotify, root scanner, metadata/hash workers,
//! SQLite queries and Emit. Playback actors use the existing hermetic fixture;
//! no devices, real media, credentials, external service or global cover files.
use super::*;
use crate::{
    db::AppDb,
    device_access::DeviceAccessCoordinator,
    emit_sender::EmitSender,
    handler::{
        NetworkRuntimeCell, QueueWorkingOrderRuntime, RemoteLibraryReadRuntime, cover_download::CoverDownloadManager,
        new_lyrics_auth_epoch_runtime, relay::RemoteStreamRelayStore, scrape::ScrapeScheduler,
    },
    music_player::HermeticPlaybackFixture,
    pending_requests::PendingRequestStore,
};
use lianyin_share::structs::{
    emit::Emt,
    invoke::{
        GetMusicLikeStateReturn, RemoveLibraryInvoke, RemoveLibraryReturn, RescanLibraryInvoke,
        SetLibraryScanPolicyInvoke, SetMusicLikedReturn,
    },
    library::Library,
    music::MusicId,
    music_list::{ListKind, MusicList, SortField, SortOrder},
};
use std::fs;

struct Context {
    dir: tempfile::TempDir,
    handler: Arc<Handler>,
    root: Library,
    rx: mpsc::UnboundedReceiver<Emt>,
    scopes: usize,
    shutdown: CancellationToken,
    workers: Vec<JoinHandle<()>>,
    playback: HermeticPlaybackFixture,
    watch: Option<(CancellationToken, JoinHandle<()>)>,
}

impl Context {
    async fn new() -> Self {
        Self::new_at("music").await
    }

    async fn new_at(relative: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(&dir.path().join("data")).unwrap();
        let path = dir.path().join(relative);
        fs::create_dir_all(&path).unwrap();
        let root = Library::new(uuid::Uuid::now_v7().to_string(), &path).unwrap();
        db.create_library(&root).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let emit = Arc::new(EmitSender { emt_tx: tx });
        let playback = HermeticPlaybackFixture::spawn().await.unwrap();
        let shutdown = CancellationToken::new();
        let scheduler = ScrapeScheduler::new(db.clone(), emit.clone(), shutdown.clone(), None);
        let handler = Arc::new(Handler::new(
            db,
            None,
            NetworkRuntimeCell::disabled(),
            "watch-test".into(),
            0,
            emit.clone(),
            playback.controller(),
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            scheduler.clone(),
            Arc::new(CoverDownloadManager::new(emit)),
            RemoteLibraryReadRuntime::default(),
            new_lyrics_auth_epoch_runtime(),
        ));
        scheduler.prepare().await.unwrap();
        let workers = scheduler.start_workers();
        Self {
            dir,
            handler,
            root,
            rx,
            scopes: 0,
            shutdown,
            workers,
            playback,
            watch: None,
        }
    }

    fn start(&mut self) {
        let token = CancellationToken::new();
        self.watch = Some((token.clone(), self.handler.start_library_watch(token)));
    }

    async fn stop_watch(&mut self) {
        if let Some((token, task)) = self.watch.take() {
            token.cancel();
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap();
        }
    }

    async fn wait(&mut self, description: &str, predicate: impl Fn(&AppDb) -> bool) {
        let before = self.scopes;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let idle = self
                    .handler
                    .db
                    .get_list_library(Some(vec![self.root.meta.id.clone()]), &ParentFilter::Root)
                    .unwrap()
                    .first()
                    .is_some_and(|library| !library.private.is_scanning)
                    && self
                        .handler
                        .db
                        .get_root_scrape_stats(&self.root.meta.id)
                        .unwrap()
                        .unfinished_count
                        == 0;
                if self.scopes > before && idle && predicate(&self.handler.db) {
                    break;
                }
                let event = self.rx.recv().await.expect("original Emit channel remains open");
                if let Emt::CatalogScopeChanged(scope) = event
                    && (scope.library_id.is_none() || scope.library_id.as_ref() == Some(&self.root.meta.id))
                {
                    self.scopes += 1;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("watch journey did not settle: {description}"));
    }

    fn ids(&self) -> Vec<MusicId> {
        current_ids(&self.handler.db, &self.root.meta.id)
    }

    async fn close(mut self) {
        self.stop_watch().await;
        self.shutdown.cancel();
        for worker in self.workers {
            tokio::time::timeout(Duration::from_secs(2), worker)
                .await
                .unwrap()
                .unwrap();
        }
        self.playback.shutdown().await.unwrap();
        // Retain the TempDir until every runtime handle has joined.
        drop(self.dir);
    }
}

fn current_ids(db: &AppDb, root: &str) -> Vec<MusicId> {
    let page = db
        .query_library_musics(root, None, 100, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    let ids = page.items.into_iter().map(|music| music.id).collect::<Vec<_>>();
    assert_eq!(page.total as usize, ids.len());
    assert_eq!(
        ids,
        db.query_ordered_music_ids_for_library_scope(root, true, &SortField::Title, &SortOrder::Asc, false)
            .unwrap()
    );
    ids
}

fn wav(path: &Path) {
    // The same small original supports stable identity through rename/restore.
    fs::write(path, b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x44\xac\x00\x00\x88\x58\x01\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00").unwrap();
}

// Actual native callbacks, blocking scan and async workers run concurrently,
// as in the activated backend; two threads avoid serializing that handoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_watch_native_changes_reach_current_scope_lyrics_and_restart_reconciliation() {
    let mut context = Context::new().await;
    let root = context.root.meta.id.clone();
    let policy = context
        .handler
        .db
        .get_list_library(Some(vec![root.clone()]), &ParentFilter::Root)
        .unwrap()
        .remove(0)
        .private
        .scan_policy;
    assert!(policy.auto_watch && policy.watch_supported && !policy.basic_mode);
    context.start();
    let initial = context
        .handler
        .start_root_scan_cycle(&root, RootScanTrigger::AddLibraryAuto)
        .unwrap();
    let RootScanStartOutcome::Started(lianyin_share::structs::invoke::LibraryScanSubmission::Local { activity_id }) =
        initial
    else {
        panic!("first scan must be accepted");
    };
    context
        .wait("initial watch installed before empty reconciliation", |db| {
            !db.get_list_library(Some(vec![root.clone()]), &ParentFilter::Root)
                .unwrap()[0]
                .private
                .is_scanning
        })
        .await;
    assert_eq!(
        context
            .handler
            .scrape_scheduler
            .root_activity(&root)
            .unwrap()
            .activity_id,
        activity_id
    );

    let first = PathBuf::from(&context.root.meta.path).join("first.wav");
    wav(&first);
    let second = first.with_file_name("second.wav");
    let mut second_bytes = fs::read(&first).unwrap();
    *second_bytes.last_mut().unwrap() = 1;
    fs::write(&second, second_bytes).unwrap();
    context
        .wait("native create to committed content key", |db| {
            let ids = current_ids(db, &root);
            ids.len() == 2
                && ids.iter().all(|id| {
                    db.resolve_music_resources(id)
                        .unwrap()
                        .iter()
                        .any(|r| r.content_key.is_some())
                })
        })
        .await;
    let id = context.ids().remove(0);
    let key = context
        .handler
        .db
        .resolve_music_resources(&id)
        .unwrap()
        .into_iter()
        .find_map(|r| r.content_key)
        .unwrap();
    let members = vec![id.clone(), context.ids().remove(1), id.clone()];
    let list = MusicList {
        id: uuid::Uuid::now_v7().to_string(),
        kind: ListKind::Collection,
        name: "retained references".into(),
        ..Default::default()
    };
    context.handler.db.create_music_list_tx(&list, &members).unwrap();
    let entries = context.handler.db.get_list_entry_ids(&list.id).unwrap();
    let SetMusicLikedReturn::Applied { state, .. } = context.handler.db.set_music_liked(&id, true).unwrap() else {
        panic!("the scanned track must be available for liking");
    };
    assert!(state.is_liked);
    // Renaming can leave several catalog members for the same file. Check
    // the member actually liked, as the player does, across removal and restore.
    let assert_still_liked = |db: &AppDb| {
        let current = db.selected_like_state(&id, state.selection.as_ref()).unwrap();
        assert!(
            matches!(&current, GetMusicLikeStateReturn::Available(s) if s.is_liked),
            "{state:?} -> {current:?}"
        );
    };
    let lyrics = first.with_extension("lrc");
    fs::write(&lyrics, "[00:00.00]first lyric").unwrap();
    context
        .wait("unchanged audio requeues sidecar via original worker", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("first lyric"))
        })
        .await;
    assert!(
        context
            .handler
            .db
            .resolve_music_resources(&id)
            .unwrap()
            .iter()
            .any(|r| r.content_key.as_ref() == Some(&key))
    );
    let enhanced = first.with_extension("elrc");
    fs::write(&enhanced, "[00:00.00]<00:00.00>晚<00:01.00>风").unwrap();
    context
        .wait("enhanced sidecar upgrades a line-only lyric", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("晚"))
        })
        .await;
    let ttml = first.with_extension("ttml");
    fs::write(&ttml, include_str!("../../../../../media/tests/fixtures/lyrics.ttml")).unwrap();
    context
        .wait("translated timed lyrics take priority", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.format == lianyin_share::structs::lyrics::LyricsFormat::Ttml)
        })
        .await;
    fs::remove_file(ttml).unwrap();
    fs::remove_file(enhanced).unwrap();
    context
        .wait("removing richer lyrics restores the remaining file", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("first lyric"))
        })
        .await;
    fs::remove_file(&lyrics).unwrap();
    context
        .wait("deleted sidecar removes its old product", |db| {
            db.get_music_lyrics_row(&id).unwrap().is_none()
        })
        .await;

    let moved = first.with_file_name("moved.wav");
    fs::remove_file(&second).unwrap();
    fs::rename(&first, &moved).unwrap();
    context
        .wait("native rename to current source", |db| {
            current_ids(db, &root).len() == 1
                && db.find_music_scan_entry_by_local_path(&moved).unwrap().is_some()
                && db.resolve_music_resources(&id).unwrap().iter().any(|r| {
                    matches!(&r.locator, lianyin_share::structs::resource::ResourceLocator::LocalFile { path } if Path::new(path) == moved.as_path())
                })
        })
        .await;
    fs::remove_file(&moved).unwrap();
    context
        .wait("delete exits current source but retains catalog", |db| {
            current_ids(db, &root).is_empty()
        })
        .await;
    assert!(context.handler.db.get_music_file_detail(&id).unwrap().is_some());
    assert_eq!(context.handler.db.get_root_scrape_stats(&root).unwrap().total_count, 0);
    assert_eq!(context.handler.db.get_list_music_ids(&list.id).unwrap(), members);
    assert_eq!(context.handler.db.get_list_entry_ids(&list.id).unwrap(), entries);
    assert_still_liked(&context.handler.db);
    wav(&moved);
    context
        .wait("restore original identity and actual source", |db| {
            current_ids(db, &root) == vec![id.clone()]
                && db.resolve_music_resources(&id).unwrap().iter().any(|r| {
                    r.content_key.as_ref() == Some(&key)
                        && matches!(&r.locator, lianyin_share::structs::resource::ResourceLocator::LocalFile { path } if Path::new(path) == moved.as_path())
                })
        })
        .await;
    assert_eq!(context.handler.db.get_list_music_ids(&list.id).unwrap(), members);
    assert_eq!(context.handler.db.get_list_entry_ids(&list.id).unwrap(), entries);
    assert_still_liked(&context.handler.db);

    // Settings are committed through the public handler, not a private flag.
    context
        .handler
        .set_library_scan_policy(SetLibraryScanPolicyInvoke {
            library_id: root.clone(),
            basic_mode: None,
            auto_watch: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    context.stop_watch().await;
    fs::remove_file(&moved).unwrap();
    // No runtime is installed. Enabling/restarting must reconcile offline work.
    context
        .handler
        .set_library_scan_policy(SetLibraryScanPolicyInvoke {
            library_id: root.clone(),
            basic_mode: None,
            auto_watch: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    context.start();
    context
        .wait("restarted watcher reconciles offline deletion", |db| {
            current_ids(db, &root).is_empty()
        })
        .await;
    assert!(matches!(
        context
            .handler
            .remove_library(RemoveLibraryInvoke { id: root.clone() })
            .await
            .unwrap(),
        RemoveLibraryReturn::Removed
    ));
    context.close().await;
}

async fn reconcile_watches(
    handler: &Handler,
    roots: &mut HashMap<String, WatchedRoot>,
    events: &mpsc::Sender<WatchEvent>,
) {
    let mut installs = JoinSet::new();
    let mut known_roots = roots.keys().cloned().collect();
    reconcile(
        handler,
        roots,
        &mut known_roots,
        &mut installs,
        events,
        &Arc::new(Notify::new()),
        &None,
    )
    .unwrap();
    while let Some(result) = installs.join_next().await {
        let (id, signal, watcher) = result.unwrap().unwrap();
        let root = roots.get_mut(&id).unwrap();
        assert!(Arc::ptr_eq(&root.registration, &signal));
        root.install(watcher.unwrap());
    }
}

#[tokio::test]
async fn stopped_before_first_watch_install_defers_only_that_initial_recheck() {
    use lianyin_share::structs::{invoke::StopRootScanInvoke, library::RootScanStopReturn};

    let context = Context::new().await;
    let handler = &context.handler;
    let root_id = &context.root.meta.id;
    let activity_id = handler.scrape_scheduler.begin_accepted_scan(root_id);
    assert!(matches!(
        handler
            .stop_root_scan(StopRootScanInvoke {
                library_id: root_id.clone(),
                activity_id,
            })
            .await
            .unwrap(),
        RootScanStopReturn::Stopping(_)
    ));

    let (events, _incoming) = mpsc::channel(EVENT_CAPACITY);
    let mut roots = HashMap::<String, WatchedRoot>::new();
    let mut known_roots = HashSet::new();
    let mut installs = JoinSet::new();
    let overflow = Arc::new(Notify::new());
    for auto_watch in [true, false, true] {
        handler
            .set_library_scan_policy(SetLibraryScanPolicyInvoke {
                library_id: root_id.clone(),
                basic_mode: None,
                auto_watch: Some(auto_watch),
                ..Default::default()
            })
            .await
            .unwrap();
        let first = !known_roots.contains(root_id);
        reconcile(
            handler,
            &mut roots,
            &mut known_roots,
            &mut installs,
            &events,
            &overflow,
            &None,
        )
        .unwrap();
        if auto_watch {
            let (_, _, watcher) = installs.join_next().await.unwrap().unwrap().unwrap();
            let watched = roots.get_mut(root_id).unwrap();
            watched.install(watcher.unwrap());
            assert_eq!(watched.pending.is_some(), !first);
            if first {
                watched.request(Some((&watched.path.join("changed.wav"), false)));
                assert!(
                    watched.pending.as_ref().unwrap().paths.is_some(),
                    "fresh event remains a local recheck"
                );
            }
        } else {
            assert!(roots.is_empty());
        }
    }
    drop(roots);
    context.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_watch_installed_root_updates_while_another_root_registers() {
    let mut context = Context::new().await;
    let existing = PathBuf::from(&context.root.meta.path);
    wav(&existing.join("initial.wav"));
    let slow = context.dir.path().join("slow");
    fs::create_dir(&slow).unwrap();
    let entered = Arc::new(Notify::new());
    let (release, hold) = std::sync::mpsc::channel();
    let hold = std::sync::Mutex::new(hold);
    let hook: InstallHook = Arc::new({
        let entered = entered.clone();
        let slow = slow.clone();
        move |path| {
            if path == slow {
                entered.notify_one();
                let _ = hold.lock().unwrap().recv();
            }
        }
    });
    let token = CancellationToken::new();
    context.watch = Some((
        token.clone(),
        tokio::spawn(run(context.handler.clone(), token, Some(hook))),
    ));
    let root = context.root.meta.id.clone();
    context
        .wait("existing native root reconciled", |db| {
            current_ids(db, &root).len() == 1
        })
        .await;
    context
        .handler
        .db
        .create_library(&Library::new("slow-root".into(), &slow).unwrap())
        .unwrap();
    context.handler.scrape_scheduler.library_watch_notify.notify_one();
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();

    let second = existing.join("during-other-install.wav");
    wav(&second);
    // Different bytes keep the old fixture's identity coalescing out of this journey.
    let mut bytes = fs::read(&second).unwrap();
    *bytes.last_mut().unwrap() = 1;
    fs::write(&second, bytes).unwrap();
    context
        .wait("existing root updates before the parked registration returns", |db| {
            current_ids(db, &root).len() == 2
        })
        .await;
    context.stop_watch().await;
    release.send(()).unwrap();
    context.close().await;
}

// Same native callback/worker concurrency as the complete runtime journey above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_watch_busy_retains_native_hint_and_idle_owner_reenters_original_scan() {
    let mut context = Context::new().await;
    let root = context.root.meta.id.clone();
    let (tx, mut rx) = mpsc::channel(EVENT_CAPACITY);
    let mut roots = HashMap::new();
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert!(context.handler.db.try_mark_root_scan_started(&root).unwrap());
    // The gate is intentionally held at its existing DB boundary; no worker
    // result or notification is fabricated. Drive the production coordinator.
    roots.get_mut(&root).unwrap().pending.as_mut().unwrap().due = Some(Instant::now());
    dispatch_pending(&context.handler, &mut roots).await;
    assert!(roots[&root].pending.as_ref().unwrap().due.is_none());
    let path = PathBuf::from(&context.root.meta.path).join("during-busy.wav");
    wav(&path);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (id, _, event) = rx.recv().await.unwrap();
            let event = event.unwrap();
            if id == root && event.paths.contains(&path) {
                record_event(roots.get_mut(&root).unwrap(), &event);
                break;
            }
        }
    })
    .await
    .expect("actual OS notification must arrive");
    let due = roots[&root].pending.as_ref().unwrap().due.unwrap();
    tokio::time::sleep_until(due).await;
    dispatch_pending(&context.handler, &mut roots).await;
    assert!(roots[&root].pending.as_ref().unwrap().due.is_none());
    assert!(context.ids().is_empty());
    context
        .handler
        .db
        .update_library(root.clone(), |mut library| {
            library.private.is_scanning = false;
            Ok(library)
        })
        .unwrap();
    context
        .handler
        .scrape_scheduler
        .emit_root_stats_progress(&root)
        .await
        .unwrap();
    context.handler.scrape_scheduler.library_watch_notify.notified().await;
    wake_pending(&mut roots);
    dispatch_pending(&context.handler, &mut roots).await;
    assert!(roots[&root].pending.is_none());
    context
        .wait("idle hint to actual original scan and final query", |db| {
            current_ids(db, &root).len() == 1
        })
        .await;
    context
        .handler
        .set_library_scan_policy(SetLibraryScanPolicyInvoke {
            library_id: root.clone(),
            basic_mode: None,
            auto_watch: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert!(roots.is_empty(), "off releases native registrations and pending hints");
    context
        .handler
        .set_library_scan_policy(SetLibraryScanPolicyInvoke {
            library_id: root.clone(),
            basic_mode: None,
            auto_watch: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert!(roots[&root].watcher.is_some() && roots[&root].pending.is_some());
    assert!(matches!(
        context
            .handler
            .remove_library(RemoveLibraryInvoke { id: root })
            .await
            .unwrap(),
        RemoveLibraryReturn::Removed
    ));
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert!(
        roots.is_empty(),
        "removal discards a not-yet-started automatic reconciliation"
    );
    context.close().await;
}

// Same native callback/worker concurrency as the complete runtime journey above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_watch_merged_sidecar_updates_and_offline_deletion_reach_effective_lyrics() {
    let mut context = Context::new().await;
    let root = context.root.meta.id.clone();
    let a = PathBuf::from(&context.root.meta.path).join("a.wav");
    wav(&a);
    context.start();
    context
        .wait("first source identity", |db| {
            current_ids(db, &root).first().is_some_and(|id| {
                db.resolve_music_resources(id)
                    .unwrap()
                    .iter()
                    .any(|r| r.content_key.is_some())
            })
        })
        .await;
    let id = context.ids().remove(0);
    let b = a.with_file_name("b.wav");
    let sidecar = b.with_extension("lrc");
    fs::write(&sidecar, "[00:00.00]from b").unwrap();
    fs::copy(&a, &b).unwrap();
    context
        .wait("second identical source adopts lyrics", |db| {
            current_ids(db, &root) == vec![id.clone()]
                && db.resolve_music_resources(&id).unwrap().len() == 2
                && db
                    .get_music_lyrics_row(&id)
                    .unwrap()
                    .is_some_and(|row| row.raw_text.contains("from b"))
        })
        .await;
    fs::write(&sidecar, "[00:00.00]updated b").unwrap();
    context
        .wait("adopted projection follows its own sidecar", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("updated b"))
        })
        .await;
    context.stop_watch().await;
    fs::remove_file(&sidecar).unwrap();
    context.start();
    context
        .wait("offline sidecar deletion clears effective product", |db| {
            db.get_music_lyrics_row(&id).unwrap().is_none()
        })
        .await;
    let independent = a.with_extension("lrc");
    fs::write(independent, "[00:00.00]independent a").unwrap();
    context
        .wait("independent target lyrics", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("independent a"))
        })
        .await;
    fs::write(&sidecar, "[00:00.00]another b").unwrap();
    context
        .wait("other source does not replace independent lyrics", |db| {
            db.get_music_lyrics_row(&id)
                .unwrap()
                .is_some_and(|row| row.raw_text.contains("independent a"))
        })
        .await;
    context.close().await;
}

// Native callback/scan/metadata work requires the same concurrent runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_watch_reparented_child_keeps_parent_recursive_notifications() {
    let mut context = Context::new_at("music/A").await;
    let child = context.root.clone();
    let path = PathBuf::from(&child.meta.path).join("track.wav");
    wav(&path);
    let (tx, mut events) = mpsc::channel(EVENT_CAPACITY);
    let mut roots = HashMap::new();
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    roots.get_mut(&child.meta.id).unwrap().pending.as_mut().unwrap().due = Some(Instant::now());
    dispatch_pending(&context.handler, &mut roots).await;
    context
        .wait("child source complete", |db| {
            current_ids(db, &child.meta.id).first().is_some_and(|id| {
                db.resolve_music_resources(id)
                    .unwrap()
                    .iter()
                    .any(|r| r.content_key.is_some())
            })
        })
        .await;
    let old_id = current_ids(&context.handler.db, &child.meta.id).remove(0);
    let old_key = context
        .handler
        .db
        .resolve_music_resources(&old_id)
        .unwrap()
        .into_iter()
        .find_map(|r| r.content_key)
        .unwrap();
    let parent = Library::new(
        uuid::Uuid::now_v7().to_string(),
        Path::new(&child.meta.path).parent().unwrap(),
    )
    .unwrap();
    // Inject only the add-commit / before-scan configuration boundary so both
    // recursive registrations deterministically exist before the real scanner
    // reparents the old root. No event, scan result or idle hint is fabricated.
    context.handler.db.create_library(&parent).unwrap();
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert!(roots[&child.meta.id].watcher.is_some() && roots[&parent.meta.id].watcher.is_some());
    context.root = parent.clone();
    context
        .handler
        .rescan_library(RescanLibraryInvoke {
            id: parent.meta.id.clone(),
        })
        .await
        .unwrap();
    context
        .wait("original scanner reparents child", |db| {
            db.find_library_by_path(Path::new(&child.meta.path))
                .unwrap()
                .unwrap()
                .parent_id
                .as_ref()
                == Some(&parent.meta.id)
        })
        .await;
    reconcile_watches(&context.handler, &mut roots, &tx).await;
    assert_eq!(roots.len(), 1);
    assert!(roots[&parent.meta.id].watcher.is_some());
    while events.try_recv().is_ok() {}
    let mut bytes = fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() = 1;
    fs::write(&path, bytes).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (id, _, event) = events.recv().await.unwrap();
            let event = event.unwrap();
            if id == parent.meta.id && event.paths.contains(&path) && matches!(event.kind, EventKind::Modify(_)) {
                break event;
            }
        }
    })
    .await
    .expect("retained parent must still observe existing child files");
    record_event(roots.get_mut(&parent.meta.id).unwrap(), &event);
    tokio::time::sleep_until(roots[&parent.meta.id].pending.as_ref().unwrap().due.unwrap()).await;
    dispatch_pending(&context.handler, &mut roots).await;
    context
        .wait("child change reaches current source after reparent", |db| {
            let ids = current_ids(db, &child.meta.id);
            ids.len() == 1
                && db
                    .resolve_music_resources(&ids[0])
                    .unwrap()
                    .iter()
                    .any(|r| r.content_key.as_ref().is_some_and(|key| key != &old_key))
        })
        .await;
    assert_eq!(
        context
            .handler
            .db
            .query_ordered_music_ids_for_library_scope(&parent.meta.id, true, &SortField::Title, &SortOrder::Asc, false)
            .unwrap(),
        current_ids(&context.handler.db, &child.meta.id)
    );
    context.close().await;
}
