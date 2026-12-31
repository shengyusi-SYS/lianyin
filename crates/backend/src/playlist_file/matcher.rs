use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

use lianyin_share::structs::invoke::{PlaylistImportSkipReason, PlaylistImportSkippedSample};

use crate::playlist_file::{
    MAX_SKIPPED_SAMPLES, MatchedPlaylist, ParsedPlaylist, ParsedPlaylistEntry, ParsedPlaylistEntryKind,
    PlaylistImportCandidate, PlaylistImportMatchMethod, skip_breakdown_from_counts,
};

#[derive(Default)]
struct PlaylistLibraryIndex {
    raw_paths: HashMap<String, Vec<usize>>,
    simplified_paths: HashMap<String, Vec<usize>>,
    canonical_paths: HashMap<String, Vec<usize>>,
    names: NameIndex,
}

// Resolving a bare export name must not canonicalize every catalog path.
#[derive(Default)]
struct NameIndex {
    filenames: HashMap<String, Vec<usize>>,
    titles: HashMap<String, Vec<usize>>,
}

enum CandidateResolution {
    None,
    Unique(usize),
    Ambiguous,
}

enum EntryResolution {
    Matched {
        candidate_index: usize,
        method: PlaylistImportMatchMethod,
    },
    Skipped(PlaylistImportSkipReason),
}

impl PlaylistLibraryIndex {
    fn build(candidates: &[PlaylistImportCandidate]) -> Self {
        let mut index = Self::default();
        for (candidate_index, candidate) in candidates.iter().enumerate() {
            if candidate.local_path.is_empty() {
                continue;
            }
            index
                .raw_paths
                .entry(candidate.local_path.clone())
                .or_default()
                .push(candidate_index);
            index
                .simplified_paths
                .entry(path_key(dunce::simplified(Path::new(&candidate.local_path))))
                .or_default()
                .push(candidate_index);
            if let Ok(canonical) = fs::canonicalize(&candidate.local_path) {
                index
                    .canonical_paths
                    .entry(path_key(&canonical))
                    .or_default()
                    .push(candidate_index);
            }
            index.names.insert(candidate_index, candidate);
        }
        index
    }

    fn resolve_entry(
        &self,
        entry: &ParsedPlaylistEntry,
        imported_path: &Path,
        candidates: &[PlaylistImportCandidate],
    ) -> EntryResolution {
        let exact_keys = [
            self.raw_paths.get(&path_key(imported_path)),
            self.simplified_paths.get(&path_key(dunce::simplified(imported_path))),
            fs::canonicalize(imported_path)
                .ok()
                .and_then(|canonical| self.canonical_paths.get(&path_key(&canonical))),
        ];
        for indexes in exact_keys.into_iter().flatten() {
            return match resolve_candidates(indexes.iter().copied(), candidates) {
                CandidateResolution::Unique(candidate_index) => {
                    resolved_candidate(candidate_index, PlaylistImportMatchMethod::ExactPath, candidates)
                }
                CandidateResolution::Ambiguous => EntryResolution::Skipped(PlaylistImportSkipReason::AmbiguousMatch),
                CandidateResolution::None => continue,
            };
        }
        if !entry.raw_is_single_component {
            return EntryResolution::Skipped(PlaylistImportSkipReason::NotInLibrary);
        }

        self.names.resolve(&entry.raw_location, candidates)
    }
}

impl NameIndex {
    fn insert(&mut self, candidate_index: usize, candidate: &PlaylistImportCandidate) {
        if let Some(filename) = extract_playlist_candidate_leaf(&candidate.local_path) {
            self.filenames
                .entry(filename.to_string())
                .or_default()
                .push(candidate_index);
        }
        self.titles
            .entry(candidate.title.clone())
            .or_default()
            .push(candidate_index);
    }

    fn resolve(&self, raw: &str, candidates: &[PlaylistImportCandidate]) -> EntryResolution {
        let filename_indexes = self.filenames.get(raw).map(Vec::as_slice).unwrap_or(&[]);
        let title_indexes = self.titles.get(raw).map(Vec::as_slice).unwrap_or(&[]);
        let candidate_index =
            match resolve_candidates(filename_indexes.iter().chain(title_indexes).copied(), candidates) {
                CandidateResolution::None => {
                    return EntryResolution::Skipped(PlaylistImportSkipReason::NotInLibrary);
                }
                CandidateResolution::Ambiguous => {
                    return EntryResolution::Skipped(PlaylistImportSkipReason::AmbiguousMatch);
                }
                CandidateResolution::Unique(index) => index,
            };
        let method = if filename_indexes.contains(&candidate_index) {
            PlaylistImportMatchMethod::UniqueFilename
        } else {
            PlaylistImportMatchMethod::UniqueTitle
        };
        resolved_candidate(candidate_index, method, candidates)
    }
}

/// Opened documents need only the exact name union. Keep its snapshot and
/// index together so a match can never refer to a different catalog revision.
pub(crate) fn name_resolver(candidates: Vec<PlaylistImportCandidate>) -> impl Fn(&str) -> Option<std::path::PathBuf> {
    let mut names = NameIndex::default();
    for (index, candidate) in candidates.iter().enumerate() {
        if !candidate.local_path.is_empty() {
            names.insert(index, candidate);
        }
    }
    move |name| match names.resolve(name, &candidates) {
        EntryResolution::Matched { candidate_index, .. } => {
            Some(candidates[candidate_index].local_path.as_str().into())
        }
        EntryResolution::Skipped(_) => None,
    }
}

pub(crate) fn match_playlist(parsed: &ParsedPlaylist, candidates: &[PlaylistImportCandidate]) -> MatchedPlaylist {
    let index = PlaylistLibraryIndex::build(candidates);
    let mut matched_music_ids = Vec::new();
    let mut match_methods = Vec::new();
    let mut seen_music_ids = HashSet::new();
    let mut duplicate_entries = 0;
    let mut title_matched_entries = 0;
    let mut remote_url_entries = 0;
    let mut invalid_entries = 0;
    let mut not_in_library = 0;
    let mut library_path_missing = 0;
    let mut ambiguous_matches = 0;
    let mut remote_url_skipped = 0;
    let mut invalid_skipped = 0;
    let mut skipped_samples = Vec::new();

    for entry in &parsed.entries {
        let resolution = match &entry.kind {
            ParsedPlaylistEntryKind::RemoteUrl(_) => {
                remote_url_entries += 1;
                remote_url_skipped += 1;
                EntryResolution::Skipped(PlaylistImportSkipReason::RemoteUrlUnsupported)
            }
            ParsedPlaylistEntryKind::Invalid => {
                invalid_entries += 1;
                invalid_skipped += 1;
                EntryResolution::Skipped(PlaylistImportSkipReason::InvalidEntry)
            }
            ParsedPlaylistEntryKind::LocalPath(path) => index.resolve_entry(entry, path, candidates),
        };
        match resolution {
            EntryResolution::Matched {
                candidate_index,
                method,
            } => {
                let music_id = candidates[candidate_index].music_id.clone();
                if !seen_music_ids.insert(music_id.clone()) {
                    duplicate_entries += 1;
                }
                if method == PlaylistImportMatchMethod::UniqueTitle {
                    title_matched_entries += 1;
                }
                matched_music_ids.push(music_id);
                match_methods.push(method);
            }
            EntryResolution::Skipped(reason) => {
                match reason {
                    PlaylistImportSkipReason::NotInLibrary => not_in_library += 1,
                    PlaylistImportSkipReason::LibraryPathMissing => library_path_missing += 1,
                    PlaylistImportSkipReason::AmbiguousMatch => ambiguous_matches += 1,
                    PlaylistImportSkipReason::RemoteUrlUnsupported | PlaylistImportSkipReason::InvalidEntry => {}
                }
                push_skipped_sample(&mut skipped_samples, entry, reason);
            }
        }
    }

    let skipped_entries =
        not_in_library + library_path_missing + ambiguous_matches + remote_url_skipped + invalid_skipped;
    let counts = [
        (PlaylistImportSkipReason::AmbiguousMatch, ambiguous_matches),
        (PlaylistImportSkipReason::NotInLibrary, not_in_library),
        (PlaylistImportSkipReason::LibraryPathMissing, library_path_missing),
        (PlaylistImportSkipReason::RemoteUrlUnsupported, remote_url_skipped),
        (PlaylistImportSkipReason::InvalidEntry, invalid_skipped),
    ];
    let matched = MatchedPlaylist {
        total_entries: parsed.entries.len() as u32,
        matched_entries: matched_music_ids.len() as u32,
        title_matched_entries,
        duplicate_entries,
        remote_url_entries,
        invalid_entries,
        skipped_entries,
        skip_breakdown: skip_breakdown_from_counts(&counts),
        skipped_samples,
        matched_music_ids,
        match_methods,
    };
    matched.assert_count_invariants();
    matched
}

fn resolve_candidates(
    mut indexes: impl Iterator<Item = usize> + Clone,
    candidates: &[PlaylistImportCandidate],
) -> CandidateResolution {
    let Some(first) = indexes.clone().next() else {
        return CandidateResolution::None;
    };
    if indexes.clone().nth(1).is_none() {
        return CandidateResolution::Unique(first);
    }
    let music_id = &candidates[first].music_id;
    if indexes.clone().any(|index| candidates[index].music_id != *music_id) {
        return CandidateResolution::Ambiguous;
    }
    // Several paths can now name the same confirmed content. Preserve the
    // first match preference, but don't reject a readable copy for a missing one.
    let selected = indexes
        .find(|index| Path::new(&candidates[*index].local_path).exists())
        .unwrap_or(first);
    CandidateResolution::Unique(selected)
}

fn resolved_candidate(
    candidate_index: usize,
    method: PlaylistImportMatchMethod,
    candidates: &[PlaylistImportCandidate],
) -> EntryResolution {
    if Path::new(&candidates[candidate_index].local_path).exists() {
        EntryResolution::Matched {
            candidate_index,
            method,
        }
    } else {
        EntryResolution::Skipped(PlaylistImportSkipReason::LibraryPathMissing)
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn extract_playlist_candidate_leaf(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw.ends_with(['/', '\\']) {
        return None;
    }
    let bytes = raw.as_bytes();
    let without_drive = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &raw[2..]
    } else {
        raw
    };
    let leaf = without_drive.rsplit(['/', '\\']).next().unwrap_or_default();
    (!leaf.is_empty() && leaf != "." && leaf != "..").then_some(leaf)
}

fn push_skipped_sample(
    samples: &mut Vec<PlaylistImportSkippedSample>,
    entry: &ParsedPlaylistEntry,
    reason: PlaylistImportSkipReason,
) {
    if samples.len() >= MAX_SKIPPED_SAMPLES {
        return;
    }
    samples.push(PlaylistImportSkippedSample {
        display: safe_skip_display(entry),
        reason,
    });
}

fn safe_skip_display(entry: &ParsedPlaylistEntry) -> String {
    match &entry.kind {
        ParsedPlaylistEntryKind::RemoteUrl(_) => "Remote URL".to_string(),
        ParsedPlaylistEntryKind::Invalid => "Invalid playlist entry".to_string(),
        ParsedPlaylistEntryKind::LocalPath(path) => {
            if let Some(leaf) = extract_playlist_candidate_leaf(&entry.raw_location) {
                return leaf.to_string();
            }
            let path_display = path.to_string_lossy();
            extract_playlist_candidate_leaf(&path_display)
                .unwrap_or("Local playlist entry")
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::music::MusicId;
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    fn music_id(value: u128) -> MusicId {
        uuid::Uuid::from_u128(value).into()
    }
    fn candidate(id: u128, title: &str, path: impl Into<String>) -> PlaylistImportCandidate {
        PlaylistImportCandidate {
            music_id: music_id(id),
            title: title.to_string(),
            local_path: path.into(),
        }
    }
    fn local_entry(raw: &str, path: PathBuf, single: bool) -> ParsedPlaylistEntry {
        ParsedPlaylistEntry {
            raw_location: raw.to_string(),
            display_hint: None,
            kind: ParsedPlaylistEntryKind::LocalPath(path),
            raw_is_single_component: single,
        }
    }
    fn parsed(entries: Vec<ParsedPlaylistEntry>) -> ParsedPlaylist {
        ParsedPlaylist {
            format: lianyin_share::structs::invoke::PlaylistImportFormat::M3u8,
            suggested_name: Some("roundtrip".into()),
            entries,
        }
    }

    #[test]
    fn playlist_import_roundtrip_match_extracts_portable_candidate_leaf_exactly() {
        for (path, expected) in [
            ("music/track.flac", Some("track.flac")),
            ("music\\track.flac", Some("track.flac")),
            ("C:track.flac", Some("track.flac")),
            ("C:\\music\\track.flac", Some("track.flac")),
            ("track.flac", Some("track.flac")),
            ("music/", None),
            ("C:", None),
            ("/", None),
            ("", None),
            (".", None),
            ("..", None),
        ] {
            assert_eq!(extract_playlist_candidate_leaf(path), expected, "path: {path}");
        }
    }

    #[test]
    fn playlist_import_roundtrip_match_uses_unique_union_and_keeps_order() {
        let dir = TempDir::new().unwrap();
        let filename_path = dir.path().join("track.flac");
        let title_path = dir.path().join("title-source.flac");
        fs::write(&filename_path, b"filename").unwrap();
        fs::write(&title_path, b"title").unwrap();
        let candidates = vec![
            candidate(1, "Other", filename_path.to_string_lossy()),
            candidate(2, "Track title", title_path.to_string_lossy()),
        ];
        let result = match_playlist(
            &parsed(vec![
                local_entry("Track title", dir.path().join("Track title"), true),
                local_entry("track.flac", dir.path().join("track.flac"), true),
                local_entry("track.flac", dir.path().join("track.flac"), true),
            ]),
            &candidates,
        );
        assert_eq!(result.matched_music_ids, vec![music_id(2), music_id(1), music_id(1)]);
        assert_eq!(
            result.match_methods,
            vec![
                PlaylistImportMatchMethod::UniqueTitle,
                PlaylistImportMatchMethod::ExactPath,
                PlaylistImportMatchMethod::ExactPath
            ]
        );
        assert_eq!((result.title_matched_entries, result.duplicate_entries), (1, 1));

        let cross = vec![
            candidate(3, "Other", "C:\\library\\collision"),
            candidate(4, "collision", "C:\\library\\other.flac"),
        ];
        let ambiguous = match_playlist(
            &parsed(vec![local_entry("collision", PathBuf::from("collision"), true)]),
            &cross,
        );
        assert_eq!(
            ambiguous.skip_breakdown[0].reason,
            PlaylistImportSkipReason::AmbiguousMatch
        );
    }

    #[test]
    fn playlist_import_roundtrip_match_rejects_exact_and_weak_collisions() {
        let dir = TempDir::new().unwrap();
        let shared = dir.path().join("shared.flac");
        fs::write(&shared, b"shared").unwrap();
        let exact_candidates = vec![
            candidate(1, "One", shared.to_string_lossy()),
            candidate(2, "Two", shared.to_string_lossy()),
        ];
        let exact = match_playlist(
            &parsed(vec![local_entry("shared.flac", shared, true)]),
            &exact_candidates,
        );
        assert_eq!(exact.skip_breakdown[0].reason, PlaylistImportSkipReason::AmbiguousMatch);

        let weak = vec![
            candidate(1, "Same title", "C:\\one\\same.flac"),
            candidate(2, "Same title", "D:/two/same.flac"),
        ];
        for raw in ["same.flac", "Same title"] {
            let result = match_playlist(&parsed(vec![local_entry(raw, PathBuf::from(raw), true)]), &weak);
            assert_eq!(
                result.skip_breakdown[0].reason,
                PlaylistImportSkipReason::AmbiguousMatch
            );
        }
    }

    #[test]
    fn playlist_import_roundtrip_match_does_not_fallback_structured_or_leak_samples() {
        let candidates = vec![candidate(1, "https://secret.invalid/token", "C:\\private\\track.flac")];
        let result = match_playlist(
            &parsed(vec![
                local_entry("old/track.flac", PathBuf::from("old/track.flac"), false),
                ParsedPlaylistEntry {
                    raw_location: "https://secret.invalid/token".into(),
                    display_hint: Some("https://secret.invalid/token".into()),
                    kind: ParsedPlaylistEntryKind::RemoteUrl("https://secret.invalid/token".into()),
                    raw_is_single_component: false,
                },
            ]),
            &candidates,
        );
        assert_eq!(result.skip_breakdown[0].reason, PlaylistImportSkipReason::NotInLibrary);
        assert_eq!(
            result.skip_breakdown[1].reason,
            PlaylistImportSkipReason::RemoteUrlUnsupported
        );
        assert_eq!(result.skipped_samples[0].display, "track.flac");
        assert_eq!(result.skipped_samples[1].display, "Remote URL");
        assert!(
            result
                .skipped_samples
                .iter()
                .all(|sample| !sample.display.contains("secret.invalid"))
        );
    }

    #[test]
    fn playlist_import_roundtrip_match_does_not_trim_filename_or_title_keys() {
        let candidates = vec![
            candidate(1, "Other", "C:\\library\\track.flac"),
            candidate(2, "Title", "C:\\library\\title-source.flac"),
        ];
        let result = match_playlist(
            &parsed(vec![
                local_entry(" track.flac", PathBuf::from("track.flac"), true),
                local_entry("Title ", PathBuf::from("Title"), true),
            ]),
            &candidates,
        );

        assert!(result.matched_music_ids.is_empty());
        assert_eq!(result.skip_breakdown.len(), 1);
        assert_eq!(result.skip_breakdown[0].reason, PlaylistImportSkipReason::NotInLibrary);
        assert_eq!(result.skip_breakdown[0].count, 2);
    }
}
