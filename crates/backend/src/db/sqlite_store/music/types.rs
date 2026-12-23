use super::*;

pub(crate) struct MusicNormFields {
    pub title_original: String,
    pub artist_original: String,
    pub album_original: String,
    pub album_artist_original: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
}

/// 四个文本字段的 exact/prefix 查询 key 与排序 key。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MusicSearchKeyFields {
    pub title_exact: String,
    pub artist_exact: String,
    pub album_exact: String,
    pub album_artist_exact: String,
    pub title_sort: String,
    pub title_script_bucket: i64,
    pub title_script_local_key: String,
    pub artist_sort: String,
    pub artist_script_bucket: i64,
    pub artist_script_local_key: String,
    pub album_sort: String,
    pub album_script_bucket: i64,
    pub album_script_local_key: String,
    pub album_artist_sort: String,
    pub album_artist_script_bucket: i64,
    pub album_artist_script_local_key: String,
}

impl MusicSearchKeyFields {
    pub(crate) fn from_raw(title: &str, artist: &str, album: &str, album_artist: &str) -> Self {
        use crate::search::{build_exact_match_key, build_script_sort_parts};
        let title_parts = build_script_sort_parts(title);
        let artist_parts = build_script_sort_parts(artist);
        let album_parts = build_script_sort_parts(album);
        let album_artist_parts = build_script_sort_parts(album_artist);
        Self {
            title_exact: build_exact_match_key(title),
            artist_exact: build_exact_match_key(artist),
            album_exact: build_exact_match_key(album),
            album_artist_exact: build_exact_match_key(album_artist),
            title_sort: title_parts.sort_key,
            title_script_bucket: title_parts.script_bucket.as_i64(),
            title_script_local_key: title_parts.script_local_key,
            artist_sort: artist_parts.sort_key,
            artist_script_bucket: artist_parts.script_bucket.as_i64(),
            artist_script_local_key: artist_parts.script_local_key,
            album_sort: album_parts.sort_key,
            album_script_bucket: album_parts.script_bucket.as_i64(),
            album_script_local_key: album_parts.script_local_key,
            album_artist_sort: album_artist_parts.sort_key,
            album_artist_script_bucket: album_artist_parts.script_bucket.as_i64(),
            album_artist_script_local_key: album_artist_parts.script_local_key,
        }
    }

    pub(crate) fn from_meta(meta: &MusicMeta) -> Self {
        Self::from_raw(&meta.title, &meta.artist, &meta.album, &meta.album_artist)
    }
}

impl MusicNormFields {
    pub(crate) fn from_raw(title: &str, artist: &str, album: &str, album_artist: &str) -> Self {
        use crate::search::normalize_field;
        use crate::search::query::original_text;
        Self {
            title_original: original_text(title),
            artist_original: original_text(artist),
            album_original: original_text(album),
            album_artist_original: original_text(album_artist),
            title: normalize_field(title),
            artist: normalize_field(artist),
            album: normalize_field(album),
            album_artist: normalize_field(album_artist),
        }
    }

    pub(crate) fn from_meta(meta: &MusicMeta) -> Self {
        let artist = std::iter::once(meta.artist.as_str())
            .chain(meta.artists.iter().map(String::as_str))
            .chain(meta.artist_credit.members.iter().map(|member| member.name.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        Self::from_raw(&meta.title, &artist, &meta.album, &meta.album_artist)
    }
}
