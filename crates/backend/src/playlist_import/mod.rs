use std::path::PathBuf;

use lianyin_share::structs::{
    invoke::{PlaylistImportFormat, PlaylistImportSkipCount, PlaylistImportSkipReason, PlaylistImportSkippedSample},
    music::MusicId,
};
use thiserror::Error;

pub(crate) mod directory;
pub(crate) mod draft;
pub mod matcher;
pub mod parser;

pub const MAX_PLAYLIST_IMPORT_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_SKIPPED_SAMPLES: usize = 20;
pub const HLS_MANIFEST_TAGS: [&str; 4] = [
    "#EXT-X-STREAM-INF",
    "#EXT-X-TARGETDURATION",
    "#EXT-X-MEDIA",
    "#EXT-X-ENDLIST",
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PlaylistImportError {
    #[error("playlist file not found: {path}")]
    FileMissing { path: PathBuf },
    #[error("unsupported playlist format: {path}")]
    UnsupportedFormat { path: PathBuf },
    #[error("playlist appears to be an HLS manifest: {path}")]
    HlsManifest { path: PathBuf },
    #[error("playlist file exceeds {max_bytes} bytes: {path} ({size} bytes)")]
    TooLarge { path: PathBuf, size: u64, max_bytes: u64 },
    #[error("failed to parse playlist {path}: {reason}")]
    ParseFailed { path: PathBuf, reason: String },
    #[error("music library changed while creating playlist import draft")]
    CandidateSnapshotChanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPlaylist {
    pub format: PlaylistImportFormat,
    pub suggested_name: Option<String>,
    pub entries: Vec<ParsedPlaylistEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPlaylistEntry {
    pub raw_location: String,
    pub kind: ParsedPlaylistEntryKind,
    pub display_hint: Option<String>,
    pub raw_is_single_component: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedPlaylistEntryKind {
    LocalPath(PathBuf),
    RemoteUrl(String),
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistImportCandidate {
    /// Reference selected by this path: equal-content identity when proven,
    /// otherwise the original binding, even if display metadata is redirected.
    pub music_id: MusicId,
    pub title: String,
    pub local_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistImportMatchMethod {
    ExactPath,
    UniqueFilename,
    UniqueTitle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedPlaylist {
    pub matched_music_ids: Vec<MusicId>,
    pub match_methods: Vec<PlaylistImportMatchMethod>,
    pub total_entries: u32,
    pub matched_entries: u32,
    pub title_matched_entries: u32,
    pub duplicate_entries: u32,
    pub remote_url_entries: u32,
    pub invalid_entries: u32,
    pub skipped_entries: u32,
    pub skip_breakdown: Vec<PlaylistImportSkipCount>,
    pub skipped_samples: Vec<PlaylistImportSkippedSample>,
}

impl MatchedPlaylist {
    pub fn assert_count_invariants(&self) {
        assert_eq!(self.total_entries, self.matched_entries + self.skipped_entries);
        assert_eq!(
            self.skipped_entries,
            self.skip_breakdown.iter().map(|item| item.count).sum::<u32>()
        );
        assert!(self.title_matched_entries <= self.matched_entries);
        assert_eq!(self.matched_music_ids.len(), self.match_methods.len());
        assert_eq!(self.matched_entries as usize, self.matched_music_ids.len());
    }
}

pub(crate) fn skip_breakdown_from_counts(counts: &[(PlaylistImportSkipReason, u32)]) -> Vec<PlaylistImportSkipCount> {
    counts
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(reason, count)| PlaylistImportSkipCount {
            reason: reason.clone(),
            count: *count,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::invoke::PlaylistImportFormat;

    use super::{MatchedPlaylist, ParsedPlaylist};

    #[test]
    fn matched_playlist_count_invariants_accept_empty_result() {
        let matched = MatchedPlaylist {
            matched_music_ids: Vec::new(),
            match_methods: Vec::new(),
            total_entries: 1,
            matched_entries: 0,
            title_matched_entries: 0,
            duplicate_entries: 0,
            remote_url_entries: 0,
            invalid_entries: 0,
            skipped_entries: 1,
            skip_breakdown: Vec::new(),
            skipped_samples: Vec::new(),
        };

        matched.assert_count_invariants();

        let _parsed = ParsedPlaylist {
            format: PlaylistImportFormat::M3u,
            suggested_name: Some("test".to_string()),
            entries: Vec::new(),
        };
    }
}
