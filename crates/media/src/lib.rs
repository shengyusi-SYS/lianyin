#[cfg(target_os = "ios")]
pub mod ios;
// pub mod fingerprint;
pub mod direct_probe;
pub mod directory_cover;
pub mod file_identity;
pub mod lyrics;
pub mod metadata;
pub mod system_volume;

pub use direct_probe::probe_direct_capable;
pub use directory_cover::{DirectoryCoverAsset, discover_directory_cover};
pub use lyrics::{LyricsCandidate, LyricsCandidateContent, ParsedLyrics, parse_lyrics_candidate};
pub use metadata::{
    MusiclistCoverAsset, ScrapedMusicMetadata, audio_content_type, get_basic_music_info, import_musiclist_cover,
    is_audio_file, normalize_audio_format, probe_preferred_audio_extension, scrape_music_metadata,
    scrape_music_metadata_with_lyrics,
};
pub use system_volume::{VolumeControl, create_volume_controller, get_default_volume, set_default_volume};

#[cfg(test)]
mod metadata_tests;

pub fn main() {}

#[cfg(test)]
#[test]
fn directory_cover_selects_first_valid_candidate() {
    crate::directory_cover::assert_directory_cover_selects_first_valid_candidate();
}

#[cfg(test)]
#[test]
fn directory_cover_hash_changes_when_candidate_metadata_changes() {
    crate::directory_cover::assert_directory_cover_hash_changes_when_candidate_metadata_changes();
}
