//! Read one OS delivery before asking the Zone to replace playback.
//! Only the top-level documents expand. Network addresses are never fetched here.
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, ensure};
use lianyin_share::{
    frontend_wake::ForegroundActivation,
    structs::{invoke::PlaybackActionFailure, resource::ResourceFileVersion},
    user_text::{NAME_MAX_CHARACTERS, normalize_required_name},
};

use crate::{
    db::AppDb,
    music_player::audio_input::queue::network_address,
    playlist_file::{
        ParsedPlaylistEntryKind, PlaylistImportError,
        matcher::name_resolver,
        parser::{parse_playlist_file, playlist_format},
    },
};

#[derive(Clone)]
pub(super) enum Item {
    File(usize),
    Link(url::Url, Option<String>),
}

#[derive(Clone, Default)]
pub(super) struct OpenedBatch {
    pub files: Vec<(PathBuf, ResourceFileVersion)>,
    pub items: Vec<Item>,
    pub skipped: usize,
    pub name: Option<String>,
}

impl OpenedBatch {
    /// The file table is unique by path. The occurrence list is deliberately not.
    pub fn inspect(db: &AppDb, request: ForegroundActivation) -> Result<Self> {
        let single = request.files.len() == 1 && request.skipped_files == 0;
        let mut batch = Self {
            skipped: request.skipped_files,
            ..Default::default()
        };
        let mut files = FileTable::default();
        // Build the name index once, and only for portable export rows whose
        // literal path is unavailable. Most deliveries need no catalog read.
        let mut names = None;
        let mut by_name = |name: &str| -> Result<Option<PathBuf>> {
            let resolve = match &names {
                Some(resolve) => resolve,
                None => names.insert(name_resolver(db.get_playlist_import_candidate_snapshot()?.candidates)),
            };
            Ok(resolve(name))
        };
        for path in request.files {
            if !path.is_absolute() {
                batch.skipped += 1;
                continue;
            }
            if playlist_format(&path).is_none() {
                batch.add(files.inspect(path));
                continue;
            }
            let playlist = match parse_playlist_file(&path) {
                Ok(playlist) if !playlist.entries.is_empty() => playlist,
                Err(PlaylistImportError::HlsManifest { .. }) if single => {
                    return Err(PlaybackActionFailure::LocalHlsManifest.into());
                }
                _ => {
                    batch.skipped += 1;
                    continue;
                }
            };
            if single {
                batch.name = playlist.suggested_name.and_then(|stem| {
                    let name: String = stem.trim().chars().take(NAME_MAX_CHARACTERS).collect();
                    normalize_required_name(&name).ok()
                });
            }
            for entry in playlist.entries {
                let item = match entry.kind {
                    ParsedPlaylistEntryKind::RemoteUrl(address) => network_address(&address)
                        .ok()
                        .map(|url| Item::Link(url, entry.display_hint)),
                    ParsedPlaylistEntryKind::LocalPath(path) if playlist_format(&path).is_none() => {
                        match files.inspect(path) {
                            None if entry.raw_is_single_component => {
                                by_name(&entry.raw_location)?.and_then(|path| files.inspect(path))
                            }
                            exact => exact,
                        }
                    }
                    _ => None,
                };
                batch.add(item);
            }
        }
        ensure!(!batch.items.is_empty(), PlaybackActionFailure::NoReadableAudioFiles);
        batch.files = files.verified;
        Ok(batch)
    }

    fn add(&mut self, item: Option<Item>) {
        if let Some(item) = item {
            self.items.push(item);
        } else {
            self.skipped += 1;
        }
    }
}

#[derive(Default)]
struct FileTable {
    indices: HashMap<PathBuf, usize>,
    verified: Vec<(PathBuf, ResourceFileVersion)>,
}

impl FileTable {
    fn inspect(&mut self, path: PathBuf) -> Option<Item> {
        let path = audio_path(path)?;
        if let Some(&index) = self.indices.get(&path) {
            return Some(Item::File(index));
        }
        let version = inspect_audio_file(&path)?;
        let index = self.verified.len();
        self.indices.insert(path.clone(), index);
        self.verified.push((path, version));
        Some(Item::File(index))
    }
}

/// Resolve ".." through the filesystem so symlinks keep their meaning.
fn audio_path(path: PathBuf) -> Option<PathBuf> {
    use lianyin_media::metadata;
    if !path.is_absolute() || path.to_str().is_none() || !metadata::can_open_audio_file(&path) {
        return None;
    }
    if path.components().any(|part| part == Component::ParentDir) {
        dunce::canonicalize(path).ok()
    } else {
        Some(path.components().collect())
    }
}

/// Tags, cover art and hashing stay with the background scraper.
fn inspect_audio_file(path: &Path) -> Option<ResourceFileVersion> {
    use lianyin_media::file_identity::resource_file_version;
    let attributes = path.metadata().ok()?;
    if !attributes.is_file() || attributes.len() == 0 {
        return None;
    }
    std::fs::File::open(path).ok()?;
    let version = resource_file_version(&attributes).ok()?;
    if !version.modified_ns.is_some_and(|ns| ns > 0) {
        return None;
    }
    Some(version)
}
