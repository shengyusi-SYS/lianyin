//! Transient admission for actual local reads. No filesystem probe is performed
//! while claiming persisted work or deciding whether a source can run.

use std::{
    borrow::Cow,
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

pub(crate) type LocalReadSource = Arc<str>;

#[derive(Clone)]
struct SourcePrefix {
    path: String,
    source: LocalReadSource,
}

struct State {
    prefixes: HashMap<String, LocalReadSource>,
    slots: HashMap<LocalReadSource, Arc<Semaphore>>,
    waiting: HashMap<LocalReadSource, usize>,
}

/// A source may use fewer readers than the global stage allowance. Directory
/// and metadata stages allow two so a blocked directory leaves a sibling lane;
/// full-file hashes remain sequential per source.
pub(crate) struct LocalReadLimits {
    state: Mutex<State>,
    per_source: usize,
    released: Arc<Notify>,
}

pub(crate) struct SourceReadPermit {
    permit: Option<OwnedSemaphorePermit>,
    released: Arc<Notify>,
}

impl Drop for SourceReadPermit {
    fn drop(&mut self) {
        // Release before waking a claimant. A Tokio permit normally drops only
        // after this Drop implementation, which could otherwise lose the wake.
        drop(self.permit.take());
        self.released.notify_waiters();
    }
}

impl LocalReadLimits {
    pub(crate) fn new(per_source: usize) -> Self {
        Self::with_notify(per_source, Arc::new(Notify::new()))
    }

    pub(crate) fn with_notify(per_source: usize, released: Arc<Notify>) -> Self {
        let mut prefixes = platform_layout().clone();
        prefixes.insert(String::new(), "unknown".into());
        Self {
            state: Mutex::new(State {
                prefixes,
                slots: HashMap::new(),
                waiting: HashMap::new(),
            }),
            per_source,
            released,
        }
    }

    /// Root paths are already normalized by the library owner. Unknown hosts
    /// share one configured-root budget rather than one budget per directory.
    pub(crate) fn register_roots(&self, roots: impl IntoIterator<Item = String>) {
        let mut state = self.state.lock().expect("local read admission poisoned");
        for path in roots {
            let path = source_path(&path).into_owned();
            #[cfg(windows)]
            if let Some((prefix, source)) = unc_source(&path) {
                state.prefixes.entry(prefix).or_insert(source);
                continue;
            }
            if source_for(platform_layout(), &path).is_none() {
                state
                    .prefixes
                    .entry(path.clone())
                    .or_insert_with(|| format!("root:{path}").into());
            }
        }
    }

    pub(crate) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.released.notified()
    }

    #[cfg(test)]
    pub(crate) fn register_test_source(&self, path: &Path, key: &'static str) {
        let path = lianyin_share::normalize_path(path);
        self.state
            .lock()
            .unwrap()
            .prefixes
            .insert(source_path(&path).into_owned(), key.into());
    }

    pub(crate) fn source(&self, path: &Path) -> LocalReadSource {
        let state = self.state.lock().expect("local read admission poisoned");
        source_for(&state.prefixes, &source_path(&lianyin_share::normalize_path(path)))
            .cloned()
            .unwrap_or_else(|| "unknown".into())
    }

    pub(crate) fn try_acquire_source(&self, source: &LocalReadSource) -> Option<SourceReadPermit> {
        let mut state = self.state.lock().expect("local read admission poisoned");
        self.reserve_source(&mut state, source)
    }

    pub(crate) fn try_acquire(&self, path: &Path) -> Option<SourceReadPermit> {
        let mut state = self.state.lock().expect("local read admission poisoned");
        self.reserve(&mut state, &source_path(&lianyin_share::normalize_path(path)))
    }

    pub(crate) async fn acquire(&self, path: &Path) -> SourceReadPermit {
        let source = self.source(path);
        {
            let mut state = self.state.lock().expect("local read admission poisoned");
            *state.waiting.entry(source.clone()).or_default() += 1;
        }
        let waiter = WaitingRead {
            limits: self,
            source: source.clone(),
        };
        loop {
            let notified = self.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(permit) = self.try_acquire_source(&source) {
                drop(waiter);
                return permit;
            }
            notified.await;
        }
    }

    /// Serialize source admission with manual acquisition, not OS reads. The
    /// database receives the complete prefix map so an unrelated nested mount
    /// is not accidentally excluded with its busy parent mount.
    pub(crate) fn claim<T>(
        &self,
        claim: impl FnOnce(&str) -> Result<Option<T>>,
        path: impl FnOnce(&T) -> &str,
    ) -> Result<Option<(T, SourceReadPermit)>> {
        let mut state = self.state.lock().expect("local read admission poisoned");
        let prefixes = state
            .prefixes
            .iter()
            .map(|(path, source)| {
                let busy = state.waiting.contains_key(source)
                    || state
                        .slots
                        .get(source)
                        .is_some_and(|slots| slots.available_permits() == 0);
                (path, busy)
            })
            .collect::<HashMap<_, _>>();
        let serialized = if prefixes.values().any(|busy| *busy) {
            serde_json::to_string(&prefixes)?
        } else {
            "{}".to_owned()
        };
        let Some(task) = claim(&serialized)? else {
            return Ok(None);
        };
        let permit = self
            .reserve(&mut state, &source_path(path(&task)))
            .expect("claim excludes every full source under the same admission lock");
        Ok(Some((task, permit)))
    }

    fn reserve(&self, state: &mut State, path: &str) -> Option<SourceReadPermit> {
        let source = source_for(&state.prefixes, path)
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        self.reserve_source(state, &source)
    }

    fn reserve_source(&self, state: &mut State, source: &LocalReadSource) -> Option<SourceReadPermit> {
        let slots = state
            .slots
            .entry(source.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(self.per_source)))
            .clone();
        slots.try_acquire_owned().ok().map(|permit| SourceReadPermit {
            permit: Some(permit),
            released: self.released.clone(),
        })
    }
}

fn source_for<'a, T>(prefixes: &'a HashMap<String, T>, path: &str) -> Option<&'a T> {
    let mut path = path.trim_end_matches('/');
    while !path.is_empty() {
        if let Some(source) = prefixes.get(path) {
            return Some(source);
        }
        let Some((parent, _)) = path.rsplit_once('/') else {
            break;
        };
        path = parent;
    }
    if path.is_empty()
        && let Some(source) = prefixes.get("/")
    {
        return Some(source);
    }
    prefixes.get("")
}

/// SQLite reuses the decoded prefix snapshot for a statement. The same lookup
/// decides selection and permit acquisition without inspecting a mounted path.
pub(crate) fn install_source_filter(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function("local_source_busy", 2, FunctionFlags::SQLITE_DETERMINISTIC, |context| {
        let busy = context.get_or_create_aux(1, |value| {
            serde_json::from_slice::<HashMap<String, bool>>(value.as_bytes()?)
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))
        })?;
        let path = context.get_raw(0).as_str().map_err(rusqlite::Error::from)?;
        Ok(source_for(&busy, &source_path(path)).copied().unwrap_or(false))
    })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn platform_prefixes() -> Vec<SourcePrefix> {
    // procfs is kernel metadata: this never stats or opens the mounted source.
    // A runtime snapshot intentionally does not implement mount monitoring or
    // promise identification of physical disks below separate partitions.
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|text| parse_mountinfo(&text))
        .unwrap_or_default()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn parse_mountinfo(text: &str) -> Vec<SourcePrefix> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let _id = fields.next()?;
            let _parent = fields.next()?;
            let device = fields.next()?;
            let _root = fields.next()?;
            let mount = fields.next()?;
            let mut decoded = Vec::with_capacity(mount.len());
            let bytes = mount.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                if bytes[at] == b'\\'
                    && at + 3 < bytes.len()
                    && bytes[at + 1..at + 4].iter().all(|byte| (b'0'..=b'7').contains(byte))
                {
                    decoded.push((bytes[at + 1] - b'0') * 64 + (bytes[at + 2] - b'0') * 8 + bytes[at + 3] - b'0');
                    at += 4;
                } else {
                    decoded.push(bytes[at]);
                    at += 1;
                }
            }
            let path = String::from_utf8(decoded).ok()?;
            Some(SourcePrefix {
                path: if path == "/" {
                    path
                } else {
                    path.trim_end_matches('/').to_owned()
                },
                source: format!("device:{device}").into(),
            })
        })
        .collect()
}

#[cfg(windows)]
fn platform_prefixes() -> Vec<SourcePrefix> {
    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW},
    };
    // Drive letters also cover providers (e.g. WinFsp) outside Mount Manager.
    let mut prefixes = (b'a'..=b'z')
        .map(|letter| {
            let drive = format!("{}:", char::from(letter));
            SourcePrefix {
                path: drive.clone(),
                source: format!("drive:{drive}").into(),
            }
        })
        .collect::<Vec<_>>();
    struct VolumeSearch(HANDLE);
    impl Drop for VolumeSearch {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by FindFirstVolumeW and is owned here.
            unsafe {
                FindVolumeClose(self.0);
            }
        }
    }
    let mut name = vec![0_u16; 1024];
    // SAFETY: name is writable for exactly the supplied length.
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if handle == INVALID_HANDLE_VALUE {
        return prefixes;
    }
    let search = VolumeSearch(handle);
    loop {
        let end = name.iter().position(|value| *value == 0).unwrap_or(name.len());
        let source: LocalReadSource =
            format!("volume:{}", String::from_utf16_lossy(&name[..end]).to_ascii_lowercase()).into();
        let mut required = 0_u32;
        // SAFETY: name is a terminated volume name; the zero-capacity probe
        // only fills required and does not dereference its null output buffer.
        unsafe {
            GetVolumePathNamesForVolumeNameW(name.as_ptr(), std::ptr::null_mut(), 0, &mut required);
        }
        if required > 0 {
            let mut paths = vec![0_u16; required as usize];
            // SAFETY: name remains terminated; paths covers the supplied length.
            let ok =
                unsafe { GetVolumePathNamesForVolumeNameW(name.as_ptr(), paths.as_mut_ptr(), required, &mut required) };
            if ok != 0 {
                for path in paths.split(|value| *value == 0).filter(|path| !path.is_empty()) {
                    let path = lianyin_share::normalize_path_string(&String::from_utf16_lossy(path))
                        .trim_end_matches('/')
                        .to_ascii_lowercase();
                    if let Some(entry) = prefixes.iter_mut().find(|entry| entry.path == path) {
                        entry.source = source.clone();
                    } else {
                        prefixes.push(SourcePrefix {
                            path,
                            source: source.clone(),
                        });
                    }
                }
            }
        }
        // SAFETY: search owns a live enumeration and name covers its length.
        if unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    prefixes
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
fn platform_prefixes() -> Vec<SourcePrefix> {
    Vec::new()
}

fn source_path(path: &str) -> Cow<'_, str> {
    #[cfg(windows)]
    {
        Cow::Owned(path.to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        Cow::Borrowed(path)
    }
}

#[cfg(windows)]
fn unc_source(path: &str) -> Option<(String, LocalReadSource)> {
    let relative = path.strip_prefix("//")?;
    let mut parts = relative.split('/');
    let server = parts.next()?;
    let share = parts.next()?;
    if server.is_empty() || share.is_empty() {
        return None;
    }
    let prefix = format!("//{server}/{share}");
    Some((prefix.clone(), format!("unc:{prefix}").into()))
}

pub(crate) fn directory_reads() -> &'static LocalReadLimits {
    static LIMITS: std::sync::OnceLock<LocalReadLimits> = std::sync::OnceLock::new();
    LIMITS.get_or_init(|| LocalReadLimits::new(2))
}

pub(crate) fn continuity_reads() -> &'static LocalReadLimits {
    static LIMITS: std::sync::OnceLock<LocalReadLimits> = std::sync::OnceLock::new();
    LIMITS.get_or_init(|| LocalReadLimits::new(2))
}

fn platform_layout() -> &'static HashMap<String, LocalReadSource> {
    static SOURCES: std::sync::OnceLock<HashMap<String, LocalReadSource>> = std::sync::OnceLock::new();
    SOURCES.get_or_init(|| {
        platform_prefixes()
            .into_iter()
            .map(|entry| (entry.path, entry.source))
            .collect()
    })
}

struct WaitingRead<'a> {
    limits: &'a LocalReadLimits,
    source: LocalReadSource,
}

impl Drop for WaitingRead<'_> {
    fn drop(&mut self) {
        let mut state = self.limits.state.lock().expect("local read admission poisoned");
        if let Some(count) = state.waiting.get_mut(&self.source) {
            *count -= 1;
            if *count == 0 {
                state.waiting.remove(&self.source);
            }
        }
        drop(state);
        self.limits.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::AppDb;
    use lianyin_share::structs::{music::Music, resource::ResourceFileVersion};

    #[test]
    fn pending_claims_skip_full_source_across_directories() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        let limits = LocalReadLimits::new(2);
        limits.state.lock().unwrap().prefixes =
            HashMap::from([("".into(), "slow".into()), ("/slow/fast".into(), "fast".into())]);
        let slow_a = limits.try_acquire(Path::new("/slow/a/track.wav")).unwrap();
        let _slow_b = limits.try_acquire(Path::new("/slow/b/track.wav")).unwrap();
        for path in ["/slow/a/track.wav", "/slow/b/track.wav", "/slow/fast/track.wav"] {
            let mut music = Music::default();
            music.meta.id = lianyin_share::structs::music::MusicId::new();
            music.private.local_path = path.into();
            db.observe_local_resources(&[(
                music,
                ResourceFileVersion {
                    size: 10,
                    modified_ns: None,
                },
            )])
            .unwrap();
        }
        let claim = || {
            limits.claim(
                |sources| db.claim_resource_metadata_outside_sources("[]", sources),
                |task| &task.local_path,
            )
        };
        let (fast, _lease) = claim().unwrap().unwrap();
        assert_eq!(fast.local_path, "/slow/fast/track.wav");
        assert!(claim().unwrap().is_none());
        drop(slow_a);
        assert_ne!(claim().unwrap().unwrap().0.local_path, fast.local_path);
    }
}
