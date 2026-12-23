use serde::{Deserialize, Serialize};

use crate::structs::music::MusicId;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LyricsStatus {
    Synced,
    Plain,
    Empty,
    ParseFailed,
    PermissionDenied,
    Unsupported,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LyricsFormat {
    Lrc,
    Vtt,
    Ttml,
    Structured,
    Plain,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LyricsSource {
    SidecarLrc,
    SidecarVtt,
    SidecarTtml,
    Navidrome,
    Embedded,
    Sentinel,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LyricsParseStatus {
    Ok,
    Empty,
    Invalid,
    Unsupported,
    TooLarge,
    DecodeFailed,
}

/// A timed word, syllable or character. Byte offsets address the final UTF-8 line, end exclusive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LyricCue {
    pub start_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    pub byte_start: u32,
    pub byte_end: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LyricRole {
    Translation,
    Pronunciation,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LyricVariant {
    pub role: LyricRole,
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<LyricCue>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LyricLine {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub text: String,
    /// Unlabelled companion text (same-time LRC or two-line WebVTT).
    pub translation: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<LyricCue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<LyricVariant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Harmony follows the parent lyric for scrolling but sings on its own clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_of_ms: Option<u64>,
}

/// An exact language tag wins. OpenSubsonic often uses three-letter tags.
pub fn automatic_translation<'a>(languages: &[&'a str], locale: &str) -> Option<&'a str> {
    fn base(tag: &str) -> &str {
        let language = tag.split(['-', '_']).next().unwrap_or_default();
        match language {
            "zho" | "chi" => "zh",
            "eng" => "en",
            _ => language,
        }
    }
    if let [only] = languages {
        return Some(*only);
    }
    languages
        .iter()
        .copied()
        .find(|tag| tag.eq_ignore_ascii_case(locale))
        .or_else(|| {
            languages
                .iter()
                .copied()
                .find(|tag| base(tag).eq_ignore_ascii_case(base(locale)))
        })
}

/// Reduce optional detail one level at a time before giving up readable lyrics.
pub fn reduce_lyric_detail(lines: &mut [LyricLine]) -> bool {
    if lines
        .iter()
        .flat_map(|line| &line.variants)
        .any(|variant| !variant.cues.is_empty() || variant.role == LyricRole::Pronunciation)
    {
        for line in lines {
            line.variants.retain(|v| v.role == LyricRole::Translation);
            for variant in &mut line.variants {
                variant.cues.clear();
            }
        }
    } else if lines.iter().any(|l| !l.cues.is_empty()) {
        for line in lines {
            line.cues.clear();
        }
    } else if lines.iter().any(|l| !l.variants.is_empty()) {
        for line in lines {
            line.variants.clear();
        }
    } else {
        return false;
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MusicLyrics {
    pub requested_music_id: MusicId,
    pub resolved_music_id: MusicId,
    pub source_endpoint_id: Option<String>,
    pub source_auth_epoch: Option<u64>,
    pub status: LyricsStatus,
    pub format: LyricsFormat,
    pub source: LyricsSource,
    pub content_hash: String,
    pub parse_status: LyricsParseStatus,
    pub lines: Vec<LyricLine>,
    pub plain_text: String,
    pub updated_at_ms: u64,
}

impl MusicLyrics {
    /// Collect before pagination so a missing verse cannot change the selected language.
    pub fn translation_languages(&self) -> Vec<&str> {
        let mut languages: Vec<&str> = Vec::new();
        for variant in self.lines.iter().flat_map(|line| &line.variants) {
            if variant.role == LyricRole::Translation
                && !languages.iter().any(|tag| tag.eq_ignore_ascii_case(&variant.language))
            {
                languages.push(variant.language.as_str());
            }
        }
        languages
    }

    fn without_content(
        requested_music_id: MusicId,
        resolved_music_id: MusicId,
        status: LyricsStatus,
        parse_status: LyricsParseStatus,
    ) -> Self {
        Self {
            requested_music_id,
            resolved_music_id,
            source_endpoint_id: None,
            source_auth_epoch: None,
            status,
            format: LyricsFormat::Unknown,
            source: LyricsSource::Sentinel,
            content_hash: String::new(),
            parse_status,
            lines: Vec::new(),
            plain_text: String::new(),
            updated_at_ms: 0,
        }
    }

    pub fn empty(requested_music_id: MusicId, resolved_music_id: MusicId) -> Self {
        Self::without_content(
            requested_music_id,
            resolved_music_id,
            LyricsStatus::Empty,
            LyricsParseStatus::Empty,
        )
    }

    pub fn permission_denied(requested_music_id: MusicId) -> Self {
        Self::without_content(
            requested_music_id.clone(),
            requested_music_id,
            LyricsStatus::PermissionDenied,
            LyricsParseStatus::Empty,
        )
    }

    pub fn unavailable(requested_music_id: MusicId) -> Self {
        Self::without_content(
            requested_music_id.clone(),
            requested_music_id,
            LyricsStatus::Unavailable,
            LyricsParseStatus::Empty,
        )
    }

    pub fn unsupported_sentinel(
        requested_music_id: MusicId,
        resolved_music_id: MusicId,
        format: LyricsFormat,
        parse_status: LyricsParseStatus,
        content_hash: impl Into<String>,
        updated_at_ms: u64,
    ) -> Self {
        let content_hash = content_hash.into();

        debug_assert!(
            !content_hash.is_empty(),
            "unsupported sentinel must carry a non-empty content hash"
        );
        debug_assert!(
            matches!(
                parse_status,
                LyricsParseStatus::Unsupported | LyricsParseStatus::TooLarge | LyricsParseStatus::DecodeFailed
            ),
            "unsupported sentinel should use an unsupported-style parse status"
        );

        Self {
            requested_music_id,
            resolved_music_id,
            source_endpoint_id: None,
            source_auth_epoch: None,
            status: LyricsStatus::Unsupported,
            format,
            source: LyricsSource::Sentinel,
            content_hash,
            parse_status,
            lines: Vec::new(),
            plain_text: String::new(),
            updated_at_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::{LyricLine, LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus, MusicLyrics};
    use crate::structs::music::MusicId;

    fn music_id(value: u128) -> MusicId {
        Uuid::from_u128(value).into()
    }

    #[test]
    fn music_lyrics_roundtrip_preserves_synced_payload() {
        let lyrics = MusicLyrics {
            requested_music_id: music_id(1),
            resolved_music_id: music_id(2),
            source_endpoint_id: Some("endpoint-a".to_string()),
            source_auth_epoch: Some(7),
            status: LyricsStatus::Synced,
            format: LyricsFormat::Lrc,
            source: LyricsSource::Embedded,
            content_hash: "hash-123".to_string(),
            parse_status: LyricsParseStatus::Ok,
            lines: vec![LyricLine {
                start_ms: 1_000,
                end_ms: Some(2_000),
                text: "line".to_string(),
                translation: Some("译文".to_string()),
                ..Default::default()
            }],
            plain_text: String::new(),
            updated_at_ms: 42,
        };

        let value = serde_json::to_value(&lyrics).unwrap();
        let roundtrip: MusicLyrics = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(roundtrip, lyrics);
        assert_eq!(value["status"], json!("synced"));
        assert_eq!(value["source_endpoint_id"], json!("endpoint-a"));
        assert_eq!(value["source_auth_epoch"], json!(7));
        assert_eq!(value["format"], json!("lrc"));
        assert_eq!(value["source"], json!("embedded"));
        assert_eq!(value["parse_status"], json!("ok"));
    }

    #[test]
    fn empty_and_non_content_helpers_clear_hash_and_body() {
        let requested = music_id(3);
        let resolved = music_id(4);

        let empty = MusicLyrics::empty(requested.clone(), resolved.clone());
        let denied = MusicLyrics::permission_denied(requested.clone());
        let unavailable = MusicLyrics::unavailable(requested.clone());

        assert_eq!(empty.status, LyricsStatus::Empty);
        assert_eq!(empty.requested_music_id, requested);
        assert_eq!(empty.resolved_music_id, resolved);
        assert!(empty.content_hash.is_empty());
        assert!(empty.lines.is_empty());
        assert!(empty.plain_text.is_empty());

        assert_eq!(denied.status, LyricsStatus::PermissionDenied);
        assert_eq!(denied.requested_music_id, requested);
        assert_eq!(denied.resolved_music_id, requested);
        assert!(denied.content_hash.is_empty());
        assert!(denied.lines.is_empty());
        assert!(denied.plain_text.is_empty());

        assert_eq!(unavailable.status, LyricsStatus::Unavailable);
        assert_eq!(unavailable.requested_music_id, requested);
        assert_eq!(unavailable.resolved_music_id, requested);
        assert!(unavailable.content_hash.is_empty());
        assert!(unavailable.lines.is_empty());
        assert!(unavailable.plain_text.is_empty());
    }

    #[test]
    fn unsupported_helper_keeps_sentinel_hash_without_body() {
        let lyrics = MusicLyrics::unsupported_sentinel(
            music_id(5),
            music_id(6),
            LyricsFormat::Vtt,
            LyricsParseStatus::TooLarge,
            "sentinel-hash",
            128,
        );

        assert_eq!(lyrics.status, LyricsStatus::Unsupported);
        assert_eq!(lyrics.format, LyricsFormat::Vtt);
        assert_eq!(lyrics.source, LyricsSource::Sentinel);
        assert_eq!(lyrics.parse_status, LyricsParseStatus::TooLarge);
        assert_eq!(lyrics.content_hash, "sentinel-hash");
        assert!(lyrics.lines.is_empty());
        assert!(lyrics.plain_text.is_empty());
        assert_eq!(lyrics.updated_at_ms, 128);
    }
}
