use std::sync::OnceLock;

use lianyin_asset_manifest::FALLBACK_LOCALE;
use lianyin_share::structs::{
    music::MusicId,
    player_state::{
        PlaybackBackgroundIdentity, PlaybackSelectionPhase, PlaybackSourceProjection, PlaybackState, PlayerState,
    },
};

use crate::i18n::{I18n, build_i18n};

pub(crate) const PLAYBACK_FALLBACK_ARTIST_KEY: &str = "player-fallback-artist";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaybackMetadataFields {
    pub(crate) music_id: Option<MusicId>,
    pub(crate) cover_hash: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaybackFallbackText {
    pub(crate) title: String,
    pub(crate) artist: String,
}

pub(crate) fn playback_fallback_text(i18n: &I18n) -> PlaybackFallbackText {
    PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(PLAYBACK_FALLBACK_ARTIST_KEY),
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn default_playback_fallback_text() -> &'static PlaybackFallbackText {
    static FALLBACK: OnceLock<PlaybackFallbackText> = OnceLock::new();

    FALLBACK.get_or_init(|| {
        let i18n = build_i18n(FALLBACK_LOCALE);
        playback_fallback_text(&i18n)
    })
}

pub(crate) fn non_empty_text(value: Option<&str>) -> Option<String> {
    match value {
        Some(value) if !value.is_empty() => Some(value.to_string()),
        _ => None,
    }
}

pub(crate) fn display_title(value: Option<&str>, fallback: &PlaybackFallbackText) -> String {
    non_empty_text(value).unwrap_or_else(|| fallback.title.clone())
}

pub(crate) fn display_artist(value: Option<&str>, fallback: &PlaybackFallbackText) -> String {
    non_empty_text(value).unwrap_or_else(|| fallback.artist.clone())
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn display_album(value: Option<&str>) -> String {
    non_empty_text(value).unwrap_or_default()
}

/// An unresolved selection can update transport status without replacing the media item.
pub(crate) fn retains_system_media_track(state: &PlayerState) -> bool {
    state
        .selection
        .is_some_and(|selection| selection.phase == PlaybackSelectionPhase::Preparing)
        && (state.music_id.is_none()
            || state.title.as_deref().is_none_or(str::is_empty)
            || state
                .playback_source
                .as_ref()
                .is_some_and(|source| source.background == PlaybackBackgroundIdentity::Idle))
}

pub(crate) fn system_media_transport_patch(state: &PlayerState) -> PlayerState {
    PlayerState {
        zone_id: state.zone_id.clone(),
        control_authority_revision: state.control_authority_revision,
        playback_state: state.playback_state,
        playback_control: state.playback_control,
        precise_progress: state.precise_progress,
        ..Default::default()
    }
}

pub(crate) fn uses_song_metadata(state: &PlayerState) -> bool {
    source_uses_song_metadata(state.playback_source.as_ref())
}

fn source_uses_song_metadata(source: Option<&PlaybackSourceProjection>) -> bool {
    source.is_none_or(|source| source.background == PlaybackBackgroundIdentity::Queue && source.can_seek)
}

/// Shared presentation for a live programme. The station title remains in the ordinary metadata.
pub(crate) fn live_program_text(
    source: Option<&PlaybackSourceProjection>,
    station: Option<&str>,
) -> Option<(String, String)> {
    let program = source?.live_program.as_ref()?;
    if program.track_id.is_some() {
        return Some((program.title.clone(), program.artist.clone().unwrap_or_default()));
    }
    let subtitle = match (program.artist.as_deref(), station.filter(|station| !station.is_empty())) {
        (Some(artist), Some(station)) => format!("{artist} · {station}"),
        (Some(text), None) | (None, Some(text)) => text.to_owned(),
        (None, None) => String::new(),
    };
    Some((program.title.clone(), subtitle))
}

pub(crate) fn system_media_text(
    source: Option<&PlaybackSourceProjection>,
    title: Option<&str>,
    artist: Option<&str>,
) -> (String, String) {
    live_program_text(source, title).unwrap_or_else(|| {
        let fallback = default_playback_fallback_text();
        (
            display_title(title, fallback),
            if source_uses_song_metadata(source) {
                display_artist(artist, fallback)
            } else {
                String::new()
            },
        )
    })
}

pub(crate) fn should_reset_playback_metadata(
    current_background: Option<&PlaybackBackgroundIdentity>,
    current_music_id: Option<&MusicId>,
    patch: &PlayerState,
) -> bool {
    // Snapshots predating source identities describe Queue tracks. A missing field
    // in an incremental update keeps the accepted background, including a file.
    let current = current_background.unwrap_or(&PlaybackBackgroundIdentity::Queue);
    let next = patch
        .playback_source
        .as_ref()
        .map_or(current, |source| &source.background);
    if next != current {
        return true;
    }
    if *next != PlaybackBackgroundIdentity::Queue {
        return false;
    }
    if patch.selection.is_some() && patch.music_id.is_none() && current_music_id.is_some() {
        return true;
    }
    if let Some(next_music_id) = patch.music_id.as_ref() {
        return current_music_id != Some(next_music_id);
    }

    patch
        .playback_state
        .is_some_and(|playback_state| matches!(playback_state, PlaybackState::Stopped | PlaybackState::Error))
        && patch.title.is_none()
        && patch.artist.is_none()
        && patch.album.is_none()
        && patch.cover_hash.is_none()
        && patch.alias.is_none()
        && patch.quality.is_none()
        && patch.source_format.is_none()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn merge_playback_metadata(
    current: &PlaybackMetadataFields,
    patch: &PlayerState,
    requires_reset: bool,
) -> PlaybackMetadataFields {
    let previous_music_id = if requires_reset { None } else { current.music_id.clone() };
    let previous_cover_hash = if requires_reset {
        None
    } else {
        current.cover_hash.clone()
    };
    let previous_title = if requires_reset { None } else { current.title.clone() };
    let previous_artist = if requires_reset { None } else { current.artist.clone() };
    let previous_album = if requires_reset { None } else { current.album.clone() };

    PlaybackMetadataFields {
        music_id: patch.music_id.clone().or(previous_music_id),
        cover_hash: patch.cover_hash.clone().or(previous_cover_hash),
        title: patch.title.clone().or(previous_title),
        artist: patch.artist.clone().or(previous_artist),
        album: patch.album.clone().or(previous_album),
    }
}

pub(crate) fn reset_player_state_metadata(state: &mut PlayerState) {
    state.music_id = None;
    state.track_selection = None;
    state.host_file = None;
    state.cover_hash = None;
    state.title = None;
    state.alias = None;
    state.artist = None;
    state.album = None;
    state.quality = None;
    state.source_format = None;
    state.playback_position = None;
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::music::MusicId;
    use uuid::Uuid;

    use lianyin_share::structs::player_state::{PlaybackState, PlayerState};

    use crate::i18n::build_i18n;

    use super::{
        PLAYBACK_FALLBACK_ARTIST_KEY, PlaybackMetadataFields, display_artist, display_title, merge_playback_metadata,
        playback_fallback_text, reset_player_state_metadata, should_reset_playback_metadata,
    };

    fn test_music_id(seed: &str) -> MusicId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in seed.bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes).into()
    }

    #[test]
    fn fallback_text_comes_from_i18n_keys() {
        let i18n = build_i18n("zh-CN");
        let fallback = playback_fallback_text(&i18n);

        assert_eq!(fallback.title, "涟音");
        assert_eq!(fallback.artist, i18n.t(PLAYBACK_FALLBACK_ARTIST_KEY));
    }

    #[test]
    fn display_helpers_only_fallback_on_empty_or_missing() {
        let i18n = build_i18n("en");
        let fallback = playback_fallback_text(&i18n);

        assert_eq!(display_title(Some("Song A"), &fallback), "Song A");
        assert_eq!(display_title(Some(""), &fallback), "LianYin");
        assert_eq!(display_artist(None, &fallback), "V.A");
    }

    #[test]
    fn reset_required_when_track_identity_changes() {
        let patch = PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-2")),
            ..Default::default()
        };

        assert!(should_reset_playback_metadata(
            None,
            Some(&test_music_id("music-1")),
            &patch
        ));
        assert!(!should_reset_playback_metadata(
            None,
            Some(&test_music_id("music-2")),
            &patch
        ));
    }

    #[test]
    fn reset_required_for_empty_stopped_patch() {
        let patch = PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Stopped),
            ..Default::default()
        };

        assert!(should_reset_playback_metadata(
            None,
            Some(&test_music_id("music-1")),
            &patch
        ));
    }

    #[test]
    fn reset_helper_clears_track_metadata_fields() {
        let mut state = PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            title: Some("Song A".to_string()),
            alias: Some(vec!["Alt".to_string()]),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            quality: Some("FLAC".to_string()),
            playback_position: Some(Default::default()),
            ..Default::default()
        };

        reset_player_state_metadata(&mut state);

        assert!(state.music_id.is_none());
        assert!(state.cover_hash.is_none());
        assert!(state.title.is_none());
        assert!(state.alias.is_none());
        assert!(state.artist.is_none());
        assert!(state.album.is_none());
        assert!(state.quality.is_none());
        assert!(state.playback_position.is_none());
    }

    #[test]
    fn merge_playback_metadata_keeps_patch_values_after_reset() {
        let current = PlaybackMetadataFields {
            music_id: Some(test_music_id("music-old")),
            cover_hash: Some("cover-old".to_string()),
            title: Some("Old Song".to_string()),
            artist: Some("Old Artist".to_string()),
            album: Some("Old Album".to_string()),
        };
        let patch = PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_music_id(test_music_id("music-new"))
            .with_cover_hash("cover-new".to_string())
            .with_title("Decide".to_string())
            .with_artist("Artist New".to_string())
            .with_album("Album New".to_string())
            .with_playback_state(PlaybackState::Playing);

        let merged = merge_playback_metadata(&current, &patch, true);

        assert_eq!(
            merged,
            PlaybackMetadataFields {
                music_id: Some(test_music_id("music-new")),
                cover_hash: Some("cover-new".to_string()),
                title: Some("Decide".to_string()),
                artist: Some("Artist New".to_string()),
                album: Some("Album New".to_string()),
            }
        );
    }

    #[test]
    fn merge_playback_metadata_clears_cached_values_for_empty_stopped_patch() {
        let current = PlaybackMetadataFields {
            music_id: Some(test_music_id("music-old")),
            cover_hash: Some("cover-old".to_string()),
            title: Some("Old Song".to_string()),
            artist: Some("Old Artist".to_string()),
            album: Some("Old Album".to_string()),
        };
        let patch = PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_playback_state(PlaybackState::Stopped);

        let merged = merge_playback_metadata(&current, &patch, true);

        assert_eq!(merged, PlaybackMetadataFields::default());
    }
}

pub(crate) fn has_input_track(state: &PlayerState) -> bool {
    state
        .playback_source
        .as_ref()
        .and_then(PlaybackSourceProjection::input_track)
        .is_some()
}
