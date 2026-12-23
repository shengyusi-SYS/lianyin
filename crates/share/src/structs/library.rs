use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use anyhow::{Ok, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::structs::{settings::AudioRetention, sharing::ContentSource};

pub type LibraryId = String;

/// Device-local preference. An explicit override survives changes to either default.
#[derive(Clone, Copy, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct LibraryRetention {
    pub selected: Option<AudioRetention>,
    pub inherited: AudioRetention,
    pub main_shared: bool,
}

impl LibraryRetention {
    pub fn effective(self) -> AudioRetention {
        self.selected.unwrap_or(self.inherited)
    }
}

/// Effective local root policy; descendants inherit it. Never adopted from a peer.
#[derive(Clone, Copy, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LibraryScanPolicy {
    #[serde(default)]
    pub retention: LibraryRetention,
    /// A filesystem root backed by a network mount, even when it has a local path.
    #[serde(default)]
    pub network_mount: bool,
    pub basic_mode: bool,
    pub auto_watch: bool,
    pub watch_supported: bool,
}

impl Default for LibraryScanPolicy {
    fn default() -> Self {
        Self {
            retention: Default::default(),
            network_mount: false,
            basic_mode: false,
            auto_watch: true,
            watch_supported: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LibraryScanPolicyError {
    #[error("library no longer exists")]
    NotFound,
    #[error("scan policy belongs to the root library")]
    RootRequired,
    #[error("automatic watching is not supported for this library")]
    WatchUnsupported,
    #[error("resource location is fixed for this library")]
    FixedLocation,
    #[error("the main library already holds its audio files")]
    FixedRetention,
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize, Hash)]
pub struct LibraryMeta {
    pub id: LibraryId,
    pub path: String,
    pub name: String,
    pub cover_hash: String,
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LibraryStats {
    pub music_count: u64,
    pub children_count: u64,
    pub total_size: u64,
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LibraryPrivate {
    #[serde(default)]
    pub scan_policy: LibraryScanPolicy,
    #[serde(default)]
    pub external: Option<super::external_source::ExternalLibrarySummary>,
    pub enabled: bool,
    pub is_scanning: bool,
    /// 该库（含子库）的所有 Local 音乐刮削是否就绪（completed/failed 均视为就绪）
    pub scrape_ready: bool,
    pub last_scanned: Option<u64>,
    pub shared: bool,
    pub source: Option<ContentSource>,
    /// 标记为主库（默认缓存远程文件的目标库）
    pub is_default: bool,
}

#[derive(Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub meta: LibraryMeta,
    pub stats: LibraryStats,
    pub private: LibraryPrivate,
    pub parent_id: Option<LibraryId>,
}

/// A complete ancestor chain with at least one shared library is public.
pub fn library_is_inside_public_shared_scope(libraries: &HashMap<String, Library>, library_id: Option<&str>) -> bool {
    let mut visited = HashSet::new();
    let mut shared_seen = false;
    let mut current_id = library_id;

    while let Some(id) = current_id {
        if !visited.insert(id.to_string()) {
            return false;
        }
        let Some(library) = libraries.get(id) else {
            return false;
        };
        shared_seen |= library.private.shared;
        current_id = library.parent_id.as_deref();
    }

    shared_seen
}

impl Library {
    pub fn new(id: LibraryId, path: &Path) -> Result<Self> {
        let path = dunce::simplified(path);
        let name = path
            .file_name()
            .ok_or(anyhow!("无法识别目录路径"))?
            .to_string_lossy()
            .to_string();
        let path = crate::normalize_path(path);
        Ok(Self {
            meta: LibraryMeta {
                id,
                path,
                name,
                cover_hash: String::new(),
            },
            stats: LibraryStats::default(),
            private: LibraryPrivate {
                scan_policy: Default::default(),
                external: None,
                enabled: true,
                is_scanning: false,
                scrape_ready: true,
                last_scanned: None,
                shared: false,
                source: None,
                is_default: false,
            },
            parent_id: None,
        })
    }

    pub fn empty(id: LibraryId) -> Self {
        Self {
            meta: LibraryMeta {
                id,
                path: "".to_string(),
                name: "empty".to_string(),
                cover_hash: String::new(),
            },
            stats: LibraryStats::default(),
            private: LibraryPrivate {
                scan_policy: Default::default(),
                external: None,
                enabled: true,
                is_scanning: false,
                scrape_ready: true,
                last_scanned: None,
                shared: false,
                source: None,
                is_default: false,
            },
            parent_id: None,
        }
    }

    pub fn check(&self) -> bool {
        if self.meta.name == *"empty" {
            return false;
        }
        if self.meta.path.is_empty() {
            return false;
        }
        true
    }
}

impl fmt::Display for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Library {{ id: {}, name: {}, path: {}, music_count: {} }}",
            self.meta.id, self.meta.name, self.meta.path, self.stats.music_count
        )
    }
}

impl fmt::Debug for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A local root's observed directory ranges. Direct observations affect the
/// directory and its ancestors; subtree observations also affect descendants.
#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LibraryScanScope {
    pub root_path: String,
    pub direct_directories: Vec<String>,
    pub subtrees: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub departed_directories: Vec<String>,
}

impl LibraryScanScope {
    pub fn invalidates(&self, library_path: &str) -> bool {
        self.departed_directories
            .iter()
            .any(|directory| Path::new(directory).starts_with(library_path))
    }

    pub fn affects(&self, library_path: &str) -> bool {
        let path = Path::new(library_path);
        path.starts_with(&self.root_path)
            && (self.invalidates(library_path)
                || self
                    .direct_directories
                    .iter()
                    .any(|directory| Path::new(directory).starts_with(path))
                || self.subtrees.iter().any(|subtree| {
                    let subtree = Path::new(subtree);
                    path.starts_with(subtree) || subtree.starts_with(path)
                }))
    }
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct LibraryScanProcess {
    pub library_id: LibraryId,
    pub folder_count: u64,
    pub music_count: u64,
    pub total_size: u64,
    pub is_scanning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_scope: Option<LibraryScanScope>,
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct RootLibraryScrapeStatsSnapshot {
    pub root_library_id: LibraryId,
    pub total_count: u64,
    pub direct_count: u64,
    pub completed_count: u64,
    pub failed_count: u64,
    pub is_busy: bool,
    pub can_manual_scan: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootScanOrigin {
    AcceptedScan,
    LocalRequeue,
    RecoveryResume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootScanPhase {
    Enumerating,
    Stopping,
    Scraping,
    Finished,
}

/// Latest activity in this process. A subsequent activity replaces it; restart
/// does not recover an old activity ID. Counts are root content, not per-run work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootScanActivity {
    pub activity_id: String,
    pub origin: RootScanOrigin,
    pub phase: RootScanPhase,
    /// Enumeration acknowledged a stop; already committed metadata still drains.
    pub scan_stopped: bool,
    /// Directory enumeration or its state cleanup failed; committed work remains.
    pub scan_failure: Option<String>,
    /// Frozen root-content snapshot at settlement, not the root's current state.
    pub result: Option<RootLibraryScrapeStatsSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootScanStatus {
    pub snapshot: RootLibraryScrapeStatsSnapshot,
    pub activity: Option<RootScanActivity>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootScanStopRejection {
    RootNotFound,
    NotLocalRoot,
    ActivityNotFound,
    ActivityChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RootScanStopReturn {
    Stopping(RootScanActivity),
    EnumerationFinished(RootScanActivity),
    Rejected(RootScanStopRejection),
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::structs::sharing::{ContentSource, SharedContentMode};

    #[test]
    fn library_meta_cover_hash_json_roundtrip() {
        let library = Library {
            meta: LibraryMeta {
                id: "library-1".to_string(),
                path: "/Users/demo/Music".to_string(),
                name: "Demo Library".to_string(),
                cover_hash: "ABC123".to_string(),
            },
            private: LibraryPrivate {
                source: Some(ContentSource {
                    auto_update: true,
                    origin_endpoint_id: "endpoint-1".to_string(),
                    origin_id: "remote-library-1".to_string(),
                    origin_display_name: "Remote Host".to_string(),
                    mode: SharedContentMode::Favorited,
                    resolved_cover_hash_snapshot: None,
                    last_synced: None,
                    updated_at: Utc::now(),
                    subscription_state: Default::default(),
                    content_sync_state: Default::default(),
                    availability_state: Default::default(),
                    source_state: Default::default(),
                    access_state: Default::default(),
                    last_seen_revision_id: None,
                    last_sync_error: None,
                    last_sync_attempt_at: None,
                    last_successful_sync_at: None,
                    next_auto_sync_after: None,
                    last_track_resolution: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        let json = serde_json::to_string(&library).unwrap();
        let roundtrip: Library = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip.meta.cover_hash, "ABC123");
        assert_eq!(roundtrip.meta.path, "/Users/demo/Music");

        let mut remote_view = roundtrip.clone();
        remote_view.meta.path.clear();

        let remote_json = serde_json::to_string(&remote_view).unwrap();
        let remote_roundtrip: Library = serde_json::from_str(&remote_json).unwrap();
        assert_eq!(remote_roundtrip.meta.cover_hash, "ABC123");
        assert!(remote_roundtrip.meta.path.is_empty());
    }
}
