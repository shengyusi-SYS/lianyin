//! Directory observations run without storage or publication authority. One scan
//! owner consumes bounded pages and commits them before waiting for more I/O.
use super::super::{ScanChanges, ScanHints, valid_hint};
use super::{ExistingMusicScanAction, ScanOutcome, existing_music_scan_action};
use crate::db::{
    AppDb, LocalResourceMoveProbe, LocalResourceMoveSnapshot, MissingScanDepth, MusicScanPage,
    ObservedLocalResourceMove, ScanPathGuard,
};
use crate::local_read_limits::{LocalReadSource, SourceReadPermit, continuity_reads, directory_reads};
use anyhow::{Result, anyhow};
use lianyin_media::DirectoryCoverAsset;
use lianyin_share::structs::{
    library::Library,
    music::{Music, MusicId},
    resource::{ResourceFileVersion, ResourceInstanceId, ResourceMoveKey, ResourceObservation, ResourceSourceBasis},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use walkdir::WalkDir;

const GLOBAL_READERS: usize = 4;
const PAGE_SIZE: usize = 64;

fn directory_slots() -> Arc<Semaphore> {
    // A cancelled, parked OS read retains its real allowance until it returns.
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(GLOBAL_READERS))).clone()
}

fn file_slots() -> Arc<Semaphore> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(GLOBAL_READERS))).clone()
}

#[derive(Clone)]
struct DirectoryFact {
    path: PathBuf,
    library_id: String,
    parent: Option<Arc<ObservedAncestor>>,
    recursive: bool,
}

struct ObservedAncestor {
    canonical: PathBuf,
    parent: Option<Arc<Self>>,
}

#[derive(Default)]
struct DirectoryFrontier {
    // These are the paths and parent observations already discovered. Only the
    // small active window below turns them into readers or comparison state.
    discovered: HashMap<LocalReadSource, VecDeque<DirectoryFact>>,
    ready: VecDeque<LocalReadSource>,
}

impl DirectoryFrontier {
    fn record(&mut self, fact: DirectoryFact) {
        let source = directory_reads().source(&fact.path);
        self.discovered
            .entry(source.clone())
            .or_insert_with(|| {
                self.ready.push_back(source);
                VecDeque::new()
            })
            .push_back(fact);
    }

    fn next(&mut self) -> Option<(DirectoryFact, SourceReadPermit)> {
        for _ in 0..self.ready.len() {
            let source = self.ready.pop_front()?;
            if let Some(permit) = directory_reads().try_acquire_source(&source) {
                let facts = self.discovered.get_mut(&source).expect("ready source has observations");
                let fact = facts.pop_front().expect("ready source has a directory");
                if facts.is_empty() {
                    self.discovered.remove(&source);
                } else {
                    self.ready.push_back(source);
                }
                return Some((fact, permit));
            }
            self.ready.push_back(source);
        }
        None
    }
}

type MissingCandidate = (String, ResourceObservation);

#[derive(Default)]
struct MissingReads {
    ready: VecDeque<(LocalReadSource, Vec<MissingCandidate>)>,
}

impl MissingReads {
    fn from_candidates(candidates: Vec<MissingCandidate>) -> Self {
        let mut by_source = HashMap::<_, Vec<_>>::new();
        for candidate in candidates {
            let source = directory_reads().source(Path::new(&candidate.0));
            by_source.entry(source).or_default().push(candidate);
        }
        Self {
            ready: by_source.into_iter().collect(),
        }
    }

    fn next(&mut self) -> Option<(Vec<MissingCandidate>, SourceReadPermit)> {
        for _ in 0..self.ready.len() {
            let (source, mut candidates) = self.ready.pop_front()?;
            if let Some(permit) = directory_reads().try_acquire_source(&source) {
                let tail = candidates.len().saturating_sub(PAGE_SIZE);
                let page = candidates.split_off(tail);
                if !candidates.is_empty() {
                    self.ready.push_back((source, candidates));
                }
                return Some((page, permit));
            }
            self.ready.push_back((source, candidates));
        }
        None
    }
}

struct DirectoryState {
    directory: DirectoryFact,
    ancestry: Option<Arc<ObservedAncestor>>,
    observed: HashMap<String, Option<MusicId>>,
    sidecars: HashSet<String>,
}

enum Entry {
    Audio(PathBuf, ResourceFileVersion),
    Directory(PathBuf),
    Sidecar(PathBuf),
    Skipped(PathBuf),
}

enum Observation {
    Compare {
        paths: Vec<String>,
        reply: oneshot::Sender<MusicScanPage>,
    },
    Page {
        directory: PathBuf,
        canonical: PathBuf,
        entries: Vec<Entry>,
        comparison: MusicScanPage,
    },
    DirectoryDone {
        directory: PathBuf,
        covers: Vec<PathBuf>,
        complete: bool,
    },
    Parsed {
        music: Music,
        version: ResourceFileVersion,
        parsed: Result<Music>,
        guard: ScanPathGuard,
    },
    MovePending(MoveRead),
    Move {
        music: Music,
        version: ResourceFileVersion,
        observed: Result<ObservedLocalResourceMove>,
        guard: ScanPathGuard,
        resolution: MoveResolution,
    },
    Cover {
        library_id: String,
        asset: Result<Option<DirectoryCoverAsset>>,
    },
    Missing(Vec<(String, ResourceObservation)>),
}

enum Read {
    Directory(DirectoryFact),
    File(String, FileFact),
    Missing(Vec<(String, ResourceObservation)>),
}

enum FileFact {
    Candidate(PathBuf, ResourceFileVersion, ScanPathGuard),
    Move(MoveRead),
    Cover(Vec<PathBuf>),
}

struct MoveRead {
    music: Music,
    version: ResourceFileVersion,
    probe: LocalResourceMoveProbe,
    guard: ScanPathGuard,
    resolution: MoveResolution,
}

impl MoveRead {
    fn new(
        music: Music,
        version: ResourceFileVersion,
        observation: LocalResourceMoveSnapshot,
        guard: ScanPathGuard,
        resolution: MoveResolution,
    ) -> Result<Self> {
        let probe = observation.probe(&music, !matches!(resolution, MoveResolution::KeepSeparate))?;
        Ok(Self {
            music,
            version,
            probe,
            guard,
            resolution,
        })
    }

    fn path(&self) -> &Path {
        self.probe
            .old_path()
            .unwrap_or_else(|| Path::new(&self.music.private.local_path))
    }
}

#[derive(Clone, Copy)]
enum MoveResolution {
    Probe,
    Adopt(ResourceInstanceId),
    KeepSeparate,
}

struct MoveProposal {
    sources: Vec<ResourceInstanceId>,
    music: Music,
    version: ResourceFileVersion,
    observation: LocalResourceMoveSnapshot,
    guard: ScanPathGuard,
}

impl FileFact {
    fn source_path(&self) -> Option<&Path> {
        match self {
            Self::Candidate(path, ..) => Some(path),
            Self::Move(work) => Some(work.path()),
            Self::Cover(paths) => paths.first().map(PathBuf::as_path),
        }
    }
}

#[derive(Default)]
struct FileReads {
    // A directory stays in pending while its current read is in flight.
    // Only idle directories appear in ready, once per directory.
    pending: HashMap<String, VecDeque<FileFact>>,
    ready: VecDeque<String>,
}

impl FileReads {
    fn record(&mut self, library_id: &str, fact: FileFact) {
        let entries = self.pending.entry(library_id.to_owned()).or_insert_with(|| {
            self.ready.push_back(library_id.to_owned());
            VecDeque::new()
        });
        if matches!(fact, FileFact::Move(_)) {
            // Finish this file's proof before parsing another from the directory.
            entries.push_front(fact);
        } else {
            entries.push_back(fact);
        }
    }

    fn record_move(&mut self, work: MoveRead) -> Result<()> {
        let library_id = work
            .music
            .private
            .library_id
            .clone()
            .ok_or_else(|| anyhow!("move candidate lost its directory"))?;
        self.record(&library_id, FileFact::Move(work));
        Ok(())
    }

    fn next(&mut self, root: &Path) -> Option<(String, FileFact, SourceReadPermit)> {
        for _ in 0..self.ready.len() {
            let library_id = self.ready.pop_front()?;
            let facts = self
                .pending
                .get_mut(&library_id)
                .expect("ready directory has observations");
            let path = facts.front().and_then(FileFact::source_path).unwrap_or(root);
            if let Some(permit) = continuity_reads().try_acquire(path) {
                let fact = facts.pop_front().expect("ready directory has an observation");
                return Some((library_id, fact, permit));
            }
            self.ready.push_back(library_id);
        }
        None
    }

    fn finish(&mut self, library_id: String) {
        if self.pending[&library_id].is_empty() {
            self.pending.remove(&library_id);
        } else {
            self.ready.push_back(library_id);
        }
    }
}

type MoveIndex = HashMap<ResourceMoveKey, Vec<ResourceInstanceId>>;
#[cfg(test)]
pub(super) enum ReadBoundary<'a> {
    BeforeDirectory(&'a Path),
    BeforeCandidate(&'a Path),
    BeforeMoveSource(&'a Path),
    AfterMoveObservation(&'a Path),
}

#[cfg(test)]
type ReadHook = Arc<dyn Fn(ReadBoundary<'_>) + Send + Sync>;

type ScanWrites = std::sync::Mutex<tokio::task::JoinSet<()>>;

#[derive(Debug, thiserror::Error)]
#[error("scan observation stopped")]
struct ObservationStopped;

// Reuse the scan registry boundary for bounded DB commits and retirement. No
// filesystem reads or asynchronous notifications run inside it.
fn write_observation<T>(
    registry: Option<&ScanWrites>,
    cancellation: &CancellationToken,
    write: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let _guard = registry.map(|scans| scans.lock().expect("root scan registry poisoned"));
    anyhow::ensure!(!cancellation.is_cancelled(), ObservationStopped);
    write()
}

pub(in crate::handler::library::scan) async fn scan_files_scoped(
    db: AppDb,
    root: Library,
    paths: Option<ScanHints>,
    cancellation: CancellationToken,
    registry: Option<&ScanWrites>,
    on_commit: impl Fn() + Send + 'static,
) -> (Result<ScanOutcome>, ScanChanges) {
    let mut changed = ScanChanges::default();
    let result = run_scan(
        &db,
        &root,
        paths,
        &cancellation,
        registry,
        on_commit,
        &mut changed,
        #[cfg(test)]
        None,
    )
    .await;
    let result = match result {
        Err(error) if error.is::<ObservationStopped>() => Ok(ScanOutcome::Stopped),
        result => result,
    };
    (result, changed)
}

async fn read_scan_root(path: PathBuf) -> Result<PathBuf> {
    let source = directory_reads().acquire(&path).await;
    let permit = directory_slots().acquire_owned().await?;
    blocking::unblock(move || {
        let _source = source;
        let _permit = permit;
        if !std::fs::metadata(&path)?.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "library root is not a directory",
            ));
        }
        crate::library_path::canonicalize_library_path(&path)
    })
    .await
    .map_err(anyhow::Error::from)
}

pub(super) async fn run_scan(
    db: &AppDb,
    root: &Library,
    paths: Option<ScanHints>,
    cancellation: &CancellationToken,
    registry: Option<&ScanWrites>,
    on_commit: impl Fn() + Send,
    changed: &mut ScanChanges,
    #[cfg(test)] read_hook: Option<ReadHook>,
) -> Result<ScanOutcome> {
    if cancellation.is_cancelled() {
        return Ok(ScanOutcome::Stopped);
    }
    let root_path = PathBuf::from(&root.meta.path);
    directory_reads().register_roots(std::iter::once(root.meta.path.clone()));
    continuity_reads().register_roots(std::iter::once(root.meta.path.clone()));
    if let Some(paths) = &paths
        && paths.subtrees.is_empty()
        && paths.files.iter().all(|path| is_sidecar(path))
    {
        let mut touched = false;
        for path in paths.files.iter().filter(|path| valid_hint(&root_path, path)) {
            for (id, library) in db.find_audio_for_sidecar(path)? {
                if cancellation.is_cancelled() {
                    return Ok(ScanOutcome::Stopped);
                }
                write_observation(registry, cancellation, || {
                    db.requeue_music_metadata_for_scan(&id, library.as_deref())
                })?;
                touched = true;
            }
        }
        if touched {
            on_commit();
        }
        return Ok(ScanOutcome::Completed(0));
    }
    let canonical_root = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Ok(ScanOutcome::Stopped),
        result = read_scan_root(root_path.clone()) => result?,
    };
    let full = paths.is_none();
    let mut hints = paths.unwrap_or_default();
    hints.subtrees.retain(|path| valid_hint(&root_path, path));
    let mut frontier = DirectoryFrontier::default();
    let selected = selected_directories(&root_path, full, &hints);
    for directory in selected {
        let library_id = write_observation(registry, cancellation, || {
            ensure_directory_library(db, root, &directory, &mut changed.changed_libraries)
        })?;
        frontier.record(DirectoryFact {
            path: directory,
            library_id,
            parent: None,
            recursive: full,
        });
    }
    let root_prefix = format!("{}/", lianyin_share::normalize_path(&root_path).trim_end_matches('/'));
    // The lyrics table is keyed by music ID. Read its old sidecars once, rather
    // than traversing it again for each directory in a full scan.
    let mut sidecars_by_parent: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let sidecars = if full {
        db.sidecar_lyrics_paths_under(&root_prefix)?
    } else {
        let mut sidecars: HashSet<_> = hints
            .files
            .iter()
            .filter(|path| is_sidecar(path))
            .map(|path| lianyin_share::normalize_path(path))
            .collect();
        for subtree in outer_subtrees(&hints.subtrees) {
            let prefix = format!("{}/", lianyin_share::normalize_path(subtree).trim_end_matches('/'));
            sidecars.extend(db.sidecar_lyrics_paths_under(&prefix)?);
        }
        sidecars
    };
    for path in sidecars {
        if let Some(parent) = Path::new(&path).parent() {
            sidecars_by_parent.entry(parent.to_owned()).or_default().insert(path);
        }
    }
    let (sender, mut receiver) = mpsc::channel(8);
    let mut readers = JoinSet::new();
    let mut active_directories = 0;
    let mut active_files = 0;
    let mut file_reads = FileReads::default();
    let mut directories = HashMap::<PathBuf, DirectoryState>::new();
    let mut covered = HashSet::new();
    let mut incomplete = HashSet::<PathBuf>::new();
    let mut missing = Vec::new();
    let mut missing_reads = MissingReads::default();
    let mut moves = None::<MoveIndex>;
    let mut proposed_moves = Vec::<MoveProposal>::new();
    let mut unresolved_candidates = false;
    let mut count = 0;
    let mut errors = 0;
    let mut reconciled = false;

    loop {
        if cancellation.is_cancelled() {
            return Ok(ScanOutcome::Stopped);
        }
        let directory_available = directory_reads().notified();
        let file_available = continuity_reads().notified();
        tokio::pin!(directory_available, file_available);
        directory_available.as_mut().enable();
        file_available.as_mut().enable();
        loop {
            let (library_id, read, slots, source) = if active_directories < GLOBAL_READERS
                && let Some((fact, source)) = frontier.next()
            {
                active_directories += 1;
                (None, Read::Directory(fact), directory_slots(), source)
            } else if active_files < GLOBAL_READERS
                && let Some((library_id, fact, source)) = file_reads.next(&root_path)
            {
                active_files += 1;
                let read = Read::File(library_id.clone(), fact);
                (Some(library_id), read, file_slots(), source)
            } else if active_directories < GLOBAL_READERS
                && let Some((page, source)) = missing_reads.next()
            {
                active_directories += 1;
                (None, Read::Missing(page), directory_slots(), source)
            } else {
                break;
            };
            if let Read::Directory(directory) = &read {
                let sidecars = sidecars_by_parent
                    .remove(Path::new(&lianyin_share::normalize_path(&directory.path)))
                    .unwrap_or_default();
                directories.insert(
                    directory.path.clone(),
                    DirectoryState {
                        directory: directory.clone(),
                        ancestry: None,
                        observed: HashMap::new(),
                        sidecars,
                    },
                );
            }
            let sender = sender.clone();
            let root = canonical_root.clone();
            let cancellation = cancellation.clone();
            #[cfg(test)]
            let read_hook = read_hook.clone();
            readers.spawn(async move {
                let observation = async move {
                    let permit = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return Ok::<_, anyhow::Error>(None),
                        permit = slots.acquire_owned() => permit?,
                    };
                    Ok(blocking::unblock(move || {
                        // Filesystem-only work can finish after host shutdown.
                        // The runtime owns the receiver and all DB/Emit work.
                        let _permit = permit;
                        let _source = source;
                        perform_read(
                            read,
                            &root,
                            &cancellation,
                            sender,
                            #[cfg(test)]
                            read_hook,
                        )
                    })
                    .await)
                };
                (library_id, observation.await)
            });
        }
        // Drain final pages as well as job handles before concluding coverage.
        if readers.is_empty() && frontier.ready.is_empty() && file_reads.pending.is_empty() && receiver.is_empty() {
            if !proposed_moves.is_empty() {
                // Inspect all plausible destinations before any can claim the
                // historical reference. Other committed content stays usable.
                let mut claims = HashMap::new();
                for source in proposed_moves.iter().flat_map(|proposal| &proposal.sources) {
                    *claims.entry(*source).or_insert(0) += 1;
                }
                for proposal in proposed_moves.drain(..) {
                    let resolution = match proposal.sources.as_slice() {
                        [source] if !unresolved_candidates && claims[source] == 1 => MoveResolution::Adopt(*source),
                        _ => MoveResolution::KeepSeparate,
                    };
                    file_reads.record_move(MoveRead::new(
                        proposal.music,
                        proposal.version,
                        proposal.observation,
                        proposal.guard,
                        resolution,
                    )?)?;
                }
                continue;
            }
            if reconciled {
                if missing_reads.ready.is_empty() {
                    break;
                }
            } else {
                reconciled = true;
                if full && !covered.is_empty() {
                    // Only unvisited parents below confirmed coverage can add
                    // missing candidates. Direct files were handled on completion.
                    missing.extend(
                        db.missing_scan_candidates(&root_path, MissingScanDepth::Nested, |path| {
                            path.parent().is_some_and(|parent| !covered.contains(parent))
                                && !incomplete
                                    .iter()
                                    .chain(directories.keys())
                                    .any(|directory| path.starts_with(directory))
                                && path.ancestors().any(|ancestor| covered.contains(ancestor))
                        })?,
                    );
                } else if !full {
                    for subtree in outer_subtrees(&hints.subtrees) {
                        // A missing child is authoritative only after its parent
                        // finished. A child we did see handles its own direct rows.
                        if subtree.parent().is_some_and(|parent| covered.contains(parent)) {
                            missing.extend(db.missing_scan_candidates(
                                subtree,
                                MissingScanDepth::Recursive,
                                |path| {
                                    path.parent().is_some_and(|parent| !covered.contains(parent))
                                        && !incomplete.iter().any(|directory| path.starts_with(directory))
                                        && !directories.keys().any(|directory| path.starts_with(directory))
                                },
                            )?);
                        }
                    }
                }
                let candidates = std::mem::take(&mut missing);
                if !candidates.is_empty() {
                    // Negative observations need the same reachable root as the directory scan.
                    let confirmed = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return Ok(ScanOutcome::Stopped),
                        result = read_scan_root(root_path.clone()) => result.is_ok_and(|current| current == canonical_root),
                    };
                    if confirmed {
                        missing_reads = MissingReads::from_candidates(candidates);
                    }
                }
                continue;
            }
        }
        let observation = tokio::select! {
            _ = cancellation.cancelled() => return Ok(ScanOutcome::Stopped),
            _ = &mut directory_available => continue,
            _ = &mut file_available => continue,
            joined = readers.join_next(), if !readers.is_empty() => {
                let (library_id, result) = joined.expect("a nonempty reader set has a result")?;
                if let Some(library_id) = library_id {
                    active_files -= 1;
                    file_reads.finish(library_id);
                } else {
                    active_directories -= 1;
                }
                match result {
                    Ok(Some(observation)) => observation,
                    Ok(None) => continue,
                    Err(error) => { errors += 1; warn!(%error, "扫描观察任务失败"); continue; }
                }
            }
            observation = receiver.recv() => {
                let Some(observation) = observation else { break; };
                observation
            }
        };
        if cancellation.is_cancelled() {
            return Ok(ScanOutcome::Stopped);
        }
        match observation {
            Observation::Compare { paths, reply } => {
                let _ = reply.send(db.get_music_scan_page(&paths)?);
            }
            Observation::Page {
                directory,
                canonical,
                entries,
                mut comparison,
            } => {
                let state = directories
                    .get_mut(&directory)
                    .ok_or_else(|| anyhow!("directory observation lost its owner"))?;
                let mut batch = Vec::new();
                for entry in entries {
                    if cancellation.is_cancelled() {
                        return Ok(ScanOutcome::Stopped);
                    }
                    match entry {
                        Entry::Audio(path, version) => {
                            let normalized = lianyin_share::normalize_path(&path);
                            let existing = comparison.existing.remove(&normalized);
                            if let Some(existing) = existing {
                                let id = existing.music_id.parse::<MusicId>()?;
                                let action = if existing.observation.file_version.modified_ns.is_some()
                                    && existing.observation.file_version != version
                                {
                                    ExistingMusicScanAction::RefreshMetadata
                                } else {
                                    existing_music_scan_action(
                                        existing.last_modified,
                                        version.modified_ns.unwrap_or_default() / 1_000_000_000,
                                        existing.size,
                                        version.size,
                                        existing.library_id.as_deref(),
                                        Some(&state.directory.library_id),
                                    )
                                };
                                let mut music = Music::default();
                                music.meta.id = id.clone();
                                music.meta.size = version.size;
                                music.private.local_path = normalized.clone();
                                music.private.library_id = Some(state.directory.library_id.clone());
                                state.observed.insert(normalized, Some(id));
                                batch.push((music, version, Some(existing.observation), None));
                                if action == ExistingMusicScanAction::RefreshMetadata {
                                    count += 1;
                                }
                            } else if let Some(guard) = comparison.new_paths.remove(&normalized) {
                                state.observed.insert(normalized, None);
                                if moves.is_none() {
                                    let mut index = MoveIndex::new();
                                    for (instance, basis) in db.local_move_source_bases(&root_prefix)? {
                                        for key in basis.move_keys() {
                                            index.entry(key).or_default().push(instance);
                                        }
                                    }
                                    moves = Some(index);
                                }
                                if moves.as_ref().is_some_and(|index| !index.is_empty()) {
                                    file_reads
                                        .record(&state.directory.library_id, FileFact::Candidate(path, version, guard));
                                } else {
                                    let mut music =
                                        lianyin_media::metadata::get_basic_music_info_from_version(&path, version);
                                    music.private.library_id = Some(state.directory.library_id.clone());
                                    batch.push((music, version, None, Some(guard)));
                                    count += 1;
                                }
                            }
                        }
                        Entry::Directory(path) => {
                            // Parent scope is committed before a child is eligible to run.
                            let library_id = write_observation(registry, cancellation, || {
                                ensure_child_library(
                                    db,
                                    &path,
                                    &state.directory.library_id,
                                    &mut changed.changed_libraries,
                                )
                            })?;
                            if state.directory.recursive || hints.subtrees.contains(&path) {
                                let parent = state.ancestry.get_or_insert_with(|| {
                                    Arc::new(ObservedAncestor {
                                        canonical: canonical.clone(),
                                        parent: state.directory.parent.clone(),
                                    })
                                });
                                frontier.record(DirectoryFact {
                                    path,
                                    library_id,
                                    parent: Some(parent.clone()),
                                    recursive: true,
                                });
                            }
                        }
                        Entry::Sidecar(path) => {
                            if state.directory.recursive {
                                state.sidecars.insert(lianyin_share::normalize_path(&path));
                            }
                        }
                        Entry::Skipped(path) => {
                            state.observed.insert(lianyin_share::normalize_path(&path), None);
                        }
                    }
                }
                if !batch.is_empty() {
                    changed
                        .changed_libraries
                        .extend(write_observation(registry, cancellation, || {
                            super::commit_scan_batch(db, &batch, &on_commit)
                        })?);
                }
            }
            Observation::DirectoryDone {
                directory,
                covers,
                complete,
            } => {
                let state = directories
                    .remove(&directory)
                    .ok_or_else(|| anyhow!("directory completion lost its owner"))?;
                for (path, id) in &state.observed {
                    if let Some(id) = id
                        && lianyin_media::lyrics::SIDECAR_LYRICS.iter().any(|(extension, _)| {
                            state.sidecars.contains(&lianyin_share::normalize_path(
                                &Path::new(path).with_extension(extension),
                            ))
                        })
                    {
                        if cancellation.is_cancelled() {
                            return Ok(ScanOutcome::Stopped);
                        }
                        write_observation(registry, cancellation, || {
                            db.requeue_music_metadata_for_scan(id, Some(&state.directory.library_id))
                        })?;
                        on_commit();
                    }
                }
                if complete {
                    missing.extend(
                        db.missing_scan_candidates(&directory, MissingScanDepth::Direct, |path| {
                            !hidden_name(path) && !state.observed.contains_key(path.to_str().unwrap_or_default())
                        })?,
                    );
                    covered.insert(directory);
                    file_reads.record(&state.directory.library_id, FileFact::Cover(covers));
                } else {
                    incomplete.insert(directory);
                    errors += 1;
                }
            }
            Observation::Parsed {
                music,
                version,
                parsed,
                guard,
            } => match parsed {
                Ok(mut parsed) => {
                    parsed.private.local_path = music.private.local_path.clone();
                    parsed.private.library_id = music.private.library_id.clone();
                    let candidates: HashSet<_> = ResourceSourceBasis::from_music(&parsed)
                        .move_keys()
                        .iter()
                        .filter_map(|key| moves.as_ref().and_then(|index| index.get(key)))
                        .flatten()
                        .copied()
                        .collect();
                    if candidates.is_empty() {
                        let committed = write_observation(registry, cancellation, || {
                            db.observe_scan_resource(&music, version, &guard)
                        })?;
                        changed.changed_libraries.extend(committed.changed_libraries);
                        if committed.observed {
                            on_commit();
                            count += 1;
                        }
                    } else {
                        let snapshot =
                            db.prepare_local_resource_move(&root_prefix, &candidates.into_iter().collect::<Vec<_>>())?;
                        file_reads.record_move(MoveRead::new(
                            parsed,
                            version,
                            snapshot,
                            guard,
                            MoveResolution::Probe,
                        )?)?;
                    }
                }
                Err(error) => {
                    unresolved_candidates = true;
                    errors += 1;
                    warn!(%error, "移动候选资料读取失败，保留重试");
                }
            },
            Observation::MovePending(work) => file_reads.record_move(work)?,
            Observation::Move {
                music,
                version,
                observed,
                guard,
                resolution,
            } => match observed {
                Ok(observed) => {
                    if !observed.is_current() {
                        unresolved_candidates |= matches!(resolution, MoveResolution::Probe);
                        errors += 1;
                        continue;
                    }
                    if matches!(resolution, MoveResolution::Probe) {
                        let sources = observed.matching_sources(&music)?;
                        if !sources.is_empty() {
                            proposed_moves.push(MoveProposal {
                                sources,
                                music,
                                version,
                                observation: observed.into_snapshot(),
                                guard,
                            });
                            continue;
                        }
                    }
                    let restored = if let MoveResolution::Adopt(source) = resolution {
                        write_observation(registry, cancellation, || {
                            db.restore_observed_local_resource_move(observed, source, &music, version, &guard)
                        })?
                    } else {
                        None
                    };
                    if let Some((id, old_path, libraries)) = restored {
                        changed.changed_libraries.extend(libraries);
                        changed.depart(id, &old_path);
                    } else {
                        let mut basic = lianyin_media::metadata::get_basic_music_info_from_version(
                            Path::new(&music.private.local_path),
                            version,
                        );
                        basic.private.library_id = music.private.library_id;
                        let committed = write_observation(registry, cancellation, || {
                            db.observe_scan_resource(&basic, version, &guard)
                        })?;
                        changed.changed_libraries.extend(committed.changed_libraries);
                        if !committed.observed {
                            continue;
                        }
                    }
                    on_commit();
                    count += 1;
                }
                Err(error) => {
                    unresolved_candidates |= matches!(resolution, MoveResolution::Probe);
                    errors += 1;
                    warn!(%error, "移动候选观察失败，保留重试");
                }
            },
            Observation::Cover { library_id, asset } => match asset {
                Ok(asset) => {
                    let hash = if let Some(asset) = asset {
                        lianyin_share::cover::cover_files()?.publish(&asset.cover_hash, &asset.webp_bytes)?;
                        asset.cover_hash
                    } else {
                        String::new()
                    };
                    if write_observation(registry, cancellation, || {
                        db.set_observed_library_cover(&library_id, &hash)
                    })? {
                        on_commit();
                    }
                }
                Err(error) => warn!(%error, "目录封面读取失败，保留原封面"),
            },
            Observation::Missing(observations) => {
                for (path, observation) in observations {
                    if cancellation.is_cancelled() {
                        return Ok(ScanOutcome::Stopped);
                    }
                    let (id, libraries) =
                        write_observation(registry, cancellation, || db.mark_scan_resource_missing(observation))?;
                    changed.changed_libraries.extend(libraries);
                    if let Some(id) = id {
                        changed.depart(id, &path);
                        on_commit();
                    }
                }
            }
        }
    }
    if errors > 0 {
        return Err(anyhow!(
            "文件扫描未完整结束（{errors} 项观测失败），已提交资料已保留，可重新扫描"
        ));
    }
    Ok(ScanOutcome::Completed(count))
}

fn selected_directories(root: &Path, full: bool, hints: &ScanHints) -> BTreeSet<PathBuf> {
    if full {
        return [root.to_path_buf()].into_iter().collect();
    }
    hints
        .files
        .iter()
        .chain(&hints.subtrees)
        .filter(|path| valid_hint(root, path))
        .filter_map(|path| path.parent())
        .filter(|parent| !parent.ancestors().any(|path| hints.subtrees.contains(path)))
        .map(Path::to_path_buf)
        .collect()
}

fn outer_subtrees(subtrees: &HashSet<PathBuf>) -> impl Iterator<Item = &PathBuf> {
    subtrees
        .iter()
        .filter(|path| !path.ancestors().skip(1).any(|ancestor| subtrees.contains(ancestor)))
}

fn ensure_directory_library(
    db: &AppDb,
    root: &Library,
    directory: &Path,
    changed: &mut BTreeSet<String>,
) -> Result<String> {
    let mut current = PathBuf::from(&root.meta.path);
    let mut parent = root.meta.id.clone();
    for component in directory.strip_prefix(&current)?.components() {
        current.push(component);
        parent = ensure_child_library(db, &current, &parent, changed)?;
    }
    Ok(parent)
}

fn ensure_child_library(db: &AppDb, path: &Path, parent: &str, changed: &mut BTreeSet<String>) -> Result<String> {
    if let Some(existing) = db.find_library_by_path(path)? {
        if existing.parent_id.as_deref() != Some(parent) {
            db.update_library(existing.meta.id.clone(), |mut library| {
                library.parent_id = Some(parent.into());
                Ok(library)
            })?;
            changed.insert(parent.to_owned());
            changed.extend(existing.parent_id);
        }
        return Ok(existing.meta.id);
    }
    let id = uuid::Uuid::now_v7().to_string();
    let mut library = Library::new(id.clone(), path)?;
    library.parent_id = Some(parent.into());
    db.update_library(id.clone(), |_| Ok(library.clone()))?;
    changed.insert(parent.to_owned());
    changed.insert(id.clone());
    Ok(id)
}

fn hidden_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}
fn is_sidecar(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(lianyin_media::lyrics::is_lyrics_extension)
}

fn perform_read(
    read: Read,
    canonical_root: &Path,
    cancellation: &CancellationToken,
    sender: mpsc::Sender<Observation>,
    #[cfg(test)] read_hook: Option<ReadHook>,
) -> Option<Observation> {
    if cancellation.is_cancelled() {
        return None;
    }
    #[cfg(test)]
    if let (Read::File(_, FileFact::Candidate(path, ..)), Some(hook)) = (&read, &read_hook) {
        hook(ReadBoundary::BeforeCandidate(path));
    }
    let observation = match read {
        Read::Directory(directory) => {
            #[cfg(test)]
            if let Some(hook) = &read_hook {
                hook(ReadBoundary::BeforeDirectory(&directory.path));
            }
            read_directory(directory, canonical_root, cancellation, &sender);
            return None;
        }
        Read::File(library_id, FileFact::Candidate(path, version, guard)) => {
            let mut music = lianyin_media::metadata::get_basic_music_info_from_version(&path, version);
            music.private.library_id = Some(library_id);
            let parsed = lianyin_media::metadata::scrape_local_move_metadata(&path);
            Observation::Parsed {
                music,
                version,
                parsed,
                guard,
            }
        }
        Read::File(_, FileFact::Move(mut work)) => {
            #[cfg(test)]
            if let (Some(path), Some(hook)) = (work.probe.old_path(), &read_hook) {
                hook(ReadBoundary::BeforeMoveSource(path));
            }
            if work.probe.observe_old() {
                return Some(Observation::MovePending(work));
            }
            let MoveRead {
                music,
                version,
                probe,
                guard,
                resolution,
            } = work;
            let observed = probe.finish(&music, version);
            #[cfg(test)]
            if !matches!(resolution, MoveResolution::Probe)
                && let Some(hook) = &read_hook
            {
                hook(ReadBoundary::AfterMoveObservation(Path::new(&music.private.local_path)));
            }
            Observation::Move {
                music,
                version,
                observed,
                guard,
                resolution,
            }
        }
        Read::File(library_id, FileFact::Cover(paths)) => Observation::Cover {
            library_id,
            asset: lianyin_media::directory_cover::discover_directory_cover_from_paths(paths),
        },
        Read::Missing(entries) => {
            let mut observations = Vec::new();
            for (path, observation) in entries {
                if cancellation.is_cancelled() {
                    return None;
                }
                let missing = match std::fs::metadata(&path) {
                    Ok(metadata) => !metadata.is_file(),
                    Err(error) => matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ),
                };
                if missing {
                    observations.push((path, observation));
                }
            }
            Observation::Missing(observations)
        }
    };
    Some(observation)
}

fn read_directory(
    directory: DirectoryFact,
    canonical_root: &Path,
    cancellation: &CancellationToken,
    sender: &mpsc::Sender<Observation>,
) {
    let mut covers = Vec::new();
    let mut complete = true;
    let result = (|| -> Result<()> {
        if !std::fs::metadata(&directory.path)?.is_dir() {
            return Err(anyhow!("扫描目录已不可用"));
        }
        let canonical = crate::library_path::canonicalize_library_path(&directory.path)?;
        let ancestors = std::iter::successors(directory.parent.as_deref(), |ancestor| ancestor.parent.as_deref());
        if !canonical.starts_with(canonical_root)
            || ancestors.into_iter().any(|ancestor| ancestor.canonical == canonical)
        {
            return Err(anyhow!("目录路径离开扫描范围或形成符号链接循环"));
        }
        let publish_page = |mut entries: Vec<Entry>, audio: Vec<PathBuf>, complete: &mut bool| {
            let comparison = if audio.is_empty() {
                MusicScanPage::default()
            } else {
                // The storage owner snapshots versions before this page reads
                // file attributes. Removal after that point invalidates its write.
                let (reply, comparison) = oneshot::channel();
                let paths = audio.iter().map(|path| lianyin_share::normalize_path(path)).collect();
                if sender.blocking_send(Observation::Compare { paths, reply }).is_err() {
                    return false;
                }
                let Ok(existing) = comparison.blocking_recv() else {
                    return false;
                };
                for path in audio {
                    if cancellation.is_cancelled() {
                        return false;
                    }
                    match std::fs::metadata(&path) {
                        Ok(metadata) if metadata.is_file() => {
                            match lianyin_media::file_identity::resource_file_version(&metadata) {
                                Ok(version) => entries.push(Entry::Audio(path, version)),
                                Err(error) => {
                                    *complete = false;
                                    warn!(%error, "扫描文件观察读取失败");
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            *complete = false;
                            warn!(%error, "扫描文件观察读取失败");
                        }
                    }
                }
                existing
            };
            sender
                .blocking_send(Observation::Page {
                    directory: directory.path.clone(),
                    canonical: canonical.clone(),
                    entries,
                    comparison,
                })
                .is_ok()
        };
        let mut page = Vec::new();
        let mut audio = Vec::new();
        let mut first_page = true;
        let mut last_page = Instant::now();
        let entries = WalkDir::new(&directory.path)
            .min_depth(1)
            .max_depth(1)
            .follow_links(true)
            .into_iter();
        for entry in entries {
            if cancellation.is_cancelled() {
                return Ok(());
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    complete = false;
                    warn!(error_kind = ?error.io_error().map(std::io::Error::kind), "扫描目录枚举失败");
                    continue;
                }
            };
            let path = entry.path().to_path_buf();
            if hidden_name(&path) {
                continue;
            }
            if entry.path_is_symlink()
                && !crate::library_path::canonicalize_library_path(&path)
                    .is_ok_and(|path| path.starts_with(canonical_root))
            {
                page.push(Entry::Skipped(path));
            } else if entry.file_type().is_dir() {
                page.push(Entry::Directory(path));
            } else if entry.file_type().is_file() {
                if lianyin_media::is_audio_file(&path) {
                    audio.push(path);
                } else if is_sidecar(&path) {
                    page.push(Entry::Sidecar(path));
                } else if lianyin_media::directory_cover::is_directory_cover_candidate(&path) {
                    covers.push(path);
                }
            }
            let has_directory = matches!(page.last(), Some(Entry::Directory(_)));
            if !(page.is_empty() && audio.is_empty())
                && (first_page
                    || has_directory
                    || page.len() + audio.len() >= PAGE_SIZE
                    || last_page.elapsed() >= Duration::from_millis(40))
            {
                if !publish_page(std::mem::take(&mut page), std::mem::take(&mut audio), &mut complete) {
                    return Ok(());
                }
                first_page = false;
                last_page = Instant::now();
            }
        }
        if !(page.is_empty() && audio.is_empty()) && !cancellation.is_cancelled() {
            publish_page(page, audio, &mut complete);
        }
        complete &=
            crate::library_path::canonicalize_library_path(&directory.path).is_ok_and(|current| current == canonical);
        Ok(())
    })();
    if let Err(error) = result {
        complete = false;
        warn!(%error, "扫描目录观察失败");
    }
    if !cancellation.is_cancelled() {
        let _ = sender.blocking_send(Observation::DirectoryDone {
            directory: directory.path,
            covers,
            complete,
        });
    }
}
