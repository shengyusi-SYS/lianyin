use serde::{Deserialize, Serialize};

use super::library::LibraryId;
use super::music::{CoverHash, MusicId, MusicListEntryId, MusicMeta};
use super::music_list::{MusicListId, SortField, SortOrder};

/// 搜索匹配模式
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SearchMatchMode {
    #[default]
    Fuzzy,
    Exact,
}

/// 搜索目标类型
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum SearchTarget {
    #[default]
    Music,
    Album,
    Artist,
}

/// 专辑排序字段
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum AlbumSortField {
    #[default]
    Name, // ORDER BY album COLLATE NOCASE
    Artist,     // ORDER BY album_artist COLLATE NOCASE
    TrackCount, // ORDER BY track_count
}

/// 艺术家排序字段
#[derive(Clone, Copy, Default, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum ArtistSortField {
    #[default]
    Name, // ORDER BY artist COLLATE NOCASE
    TrackCount, // ORDER BY track_count
}

fn default_true() -> bool {
    true
}

// ============================================================================
// 游标分页（Keyset Pagination）
// ============================================================================

/// Keyset 分页游标
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicCursor {
    /// Stable tie-breaker for two original positions of one exact file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<i64>,
    /// 排序字段的值（整数类型序列化为十进制字符串，SQL 层按原类型比较）
    pub sort_value: String,
    /// 用于相同排序值的去重
    pub id: MusicId,
}

/// 分页音乐列表响应（keyset + 可选 total）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaginatedMusics {
    pub items: Vec<MusicMeta>,
    /// 总数（首次加载时获取，后续分页可省略）
    pub total: u64,
    /// 可展示总数（远端库首次请求提供；未完成文件摘要的条目也计入）
    pub display_total: Option<u64>,
    pub next_cursor: Option<MusicCursor>,
    pub has_more: bool,
}

// ============================================================================
// 专辑/艺术家聚合
// ============================================================================

/// A catalog view retains the exact library/direct-resource scope of its source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogViewScope {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    pub endpoint_id: Option<String>,
    pub library_id: LibraryId,
    pub has_file: bool,
}
impl Default for CatalogViewScope {
    fn default() -> Self {
        Self {
            personal: false,
            endpoint_id: None,
            library_id: String::new(),
            has_file: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogObjectRef {
    pub object_id: String,
    pub scope: CatalogViewScope,
}

/// 专辑聚合信息（后端 GROUP BY 生成）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AlbumInfo {
    #[serde(default)]
    pub is_primary_for_artist: Option<bool>,
    #[serde(default)]
    pub object_id: String,
    #[serde(default)]
    pub scope: CatalogViewScope,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub expected_tracks: Option<u32>,
    #[serde(default)]
    pub known_positions: u32,
    pub album: String,
    pub album_artist: String,
    pub cover_hash: CoverHash,
    pub album_cover_hash: CoverHash,
    pub track_count: u32,
    pub total_duration_ms: u64,
    pub year: u16,
}

/// 艺术家聚合信息（后端 GROUP BY 生成）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtistInfo {
    #[serde(default)]
    pub object_id: String,
    #[serde(default)]
    pub scope: CatalogViewScope,
    pub artist: String,
    pub artist_letter: String,
    pub avatar_cover_hash: CoverHash,
    /// One visible release credit for display. Never an album identity or a navigation target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_album: Option<String>,
    pub album_count: u32,
    pub track_count: u32,
    pub total_duration_ms: u64,
}

/// Local continuation of a paged peer response. A publisher only sees raw
/// offsets, never the consumer's positions or corrections.
#[derive(Clone, Debug, Default)]
pub struct RemoteTrackCursor {
    pub raw_offset: u32,
    pub displayed: u64,
    pub duration_ms: u64,
    pub positions: std::collections::HashSet<i64>,
}

/// 艺术家详情页载荷
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtistDetailPayload {
    #[serde(skip)]
    pub continuation: Option<RemoteTrackCursor>,
    #[serde(default)]
    pub related_total: u64,
    #[serde(default)]
    pub related_has_more: bool,
    #[serde(default)]
    pub related_revision: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub albums: Vec<AlbumInfo>,
    #[serde(default)]
    pub total_duration_ms: u64,
    pub tracks: Vec<MusicMeta>,
    pub avatar_cover_hash: CoverHash,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AlbumDetailPayload {
    #[serde(skip)]
    pub continuation: Option<RemoteTrackCursor>,
    #[serde(default)]
    pub related_total: u64,
    #[serde(default)]
    pub related_has_more: bool,
    #[serde(default)]
    pub related_revision: String,
    #[serde(default)]
    pub revision: String,
    pub tracks: Vec<MusicMeta>,
    pub total: u64,
    pub has_more: bool,
    pub album: AlbumInfo,
    pub artists: Vec<ArtistInfo>,
}

fn detail_limit() -> u32 {
    200
}

/// 分页专辑列表响应（OFFSET 分页）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaginatedAlbums {
    pub items: Vec<AlbumInfo>,
    pub total: u64,
    pub has_more: bool,
}

/// 分页艺术家列表响应（OFFSET 分页）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaginatedArtists {
    pub items: Vec<ArtistInfo>,
    pub total: u64,
    pub has_more: bool,
}

// ============================================================================
// 统一查询请求（Invoke + P2P 共用）
// ============================================================================

/// 库内曲目分页查询（keyset）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetLibraryMusicsQuery {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    pub library_id: LibraryId,
    pub cursor: Option<MusicCursor>,
    pub limit: u32,
    pub sort_by: SortField,
    pub sort_order: SortOrder,
    #[serde(default = "default_true")]
    pub has_file: bool,
    #[serde(default = "default_true")]
    pub include_total: bool,
}

/// 专辑列表查询（OFFSET 分页）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetAlbumsQuery {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    pub library_id: LibraryId,
    pub offset: u32,
    pub limit: u32,
    #[serde(default = "default_true")]
    pub has_file: bool,
    #[serde(default)]
    pub sort_by: AlbumSortField,
    #[serde(default)]
    pub sort_order: SortOrder,
}

/// 艺术家列表查询（OFFSET 分页）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetArtistsQuery {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    pub library_id: LibraryId,
    pub offset: u32,
    pub limit: u32,
    #[serde(default = "default_true")]
    pub has_file: bool,
    #[serde(default)]
    pub sort_by: ArtistSortField,
    #[serde(default)]
    pub sort_order: SortOrder,
}

/// 专辑详情：曲目与关联艺术家独立分页。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetAlbumTracksQuery {
    #[serde(skip)]
    pub continuation: Option<RemoteTrackCursor>,
    /// Independent bounded page of related catalog objects (zero limit uses the default).
    #[serde(default)]
    pub related_offset: u32,
    #[serde(default = "detail_limit")]
    pub related_limit: u32,

    #[serde(default)]
    pub object_id: String,
    #[serde(default)]
    pub scope: CatalogViewScope,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "detail_limit")]
    pub limit: u32,
    pub album: String,
    pub album_artist: String,
}

/// 艺术家详情：曲目与关联专辑独立分页。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GetArtistTracksQuery {
    #[serde(skip)]
    pub continuation: Option<RemoteTrackCursor>,
    /// Independent bounded page of related catalog objects (zero limit uses the default).
    #[serde(default)]
    pub related_offset: u32,
    #[serde(default = "detail_limit")]
    pub related_limit: u32,

    #[serde(default)]
    pub object_id: String,
    #[serde(default)]
    pub scope: CatalogViewScope,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "detail_limit")]
    pub limit: u32,
    pub artist: String,
}

/// 歌单/播放列表曲目查询（OFFSET 分页）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetListTracksQuery {
    pub list_id: MusicListId,
    pub offset: u32,
    pub limit: u32,
    #[serde(default)]
    pub sort_by: Option<SortField>,
    #[serde(default)]
    pub sort_order: Option<SortOrder>,
}

/// FTS5 全文搜索查询（OFFSET 分页，硬上限 2000）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchMusicsQuery {
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    #[serde(default)]
    pub match_mode: SearchMatchMode,
    #[serde(default)]
    pub sort_by: Option<SortField>,
    #[serde(default)]
    pub sort_order: Option<SortOrder>,
}

/// 精确专辑搜索查询（OFFSET 分页）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchAlbumsQuery {
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    pub match_mode: SearchMatchMode,
    pub sort_by: AlbumSortField,
    pub sort_order: SortOrder,
}

impl SearchAlbumsQuery {
    pub fn ensure_exact(&self) -> anyhow::Result<()> {
        if self.match_mode != SearchMatchMode::Exact {
            anyhow::bail!("SearchAlbumsQuery only supports exact match mode");
        }
        Ok(())
    }
}

/// 精确艺术家搜索查询（OFFSET 分页）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchArtistsQuery {
    pub keyword: String,
    pub offset: u32,
    pub limit: u32,
    pub match_mode: SearchMatchMode,
    pub sort_by: ArtistSortField,
    pub sort_order: SortOrder,
}

impl SearchArtistsQuery {
    pub fn ensure_exact(&self) -> anyhow::Result<()> {
        if self.match_mode != SearchMatchMode::Exact {
            anyhow::bail!("SearchArtistsQuery only supports exact match mode");
        }
        Ok(())
    }
}

// ============================================================================
// Zone 导航相关
// ============================================================================

/// 适配不同列表类型的播放游标
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayCursor {
    /// explicit 列表：按 entry_id 导航
    ExplicitEntry { entry_id: MusicListEntryId },
    /// 动态列表：keyset 游标
    Keyset(MusicCursor),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structs::invoke::SearchRemoteMusicsInvoke;

    #[test]
    fn search_musics_query_defaults_to_fuzzy_music_when_mode_fields_omitted() {
        let query: SearchMusicsQuery = serde_json::from_value(serde_json::json!({
            "keyword": "jay",
            "offset": 0,
            "limit": 20
        }))
        .unwrap();

        assert_eq!(query.match_mode, SearchMatchMode::Fuzzy);
        assert_eq!(query.sort_by, None);
        assert_eq!(query.sort_order, None);
    }

    #[test]
    fn remote_library_contract_library_query_defaults_include_total_true() {
        let query: GetLibraryMusicsQuery = serde_json::from_value(serde_json::json!({
            "library_id": "lib-1",
            "cursor": null,
            "limit": 100,
            "sort_by": "Title",
            "sort_order": "Asc"
        }))
        .unwrap();

        assert!(query.include_total);
    }

    #[test]
    fn search_albums_query_round_trips_sort_fields() {
        let query = SearchAlbumsQuery {
            keyword: "album".to_string(),
            offset: 10,
            limit: 30,
            match_mode: SearchMatchMode::Exact,
            sort_by: AlbumSortField::Artist,
            sort_order: SortOrder::Desc,
        };

        let json = serde_json::to_string(&query).unwrap();
        let roundtrip: SearchAlbumsQuery = serde_json::from_str(&json).unwrap();

        assert_eq!(roundtrip.match_mode, SearchMatchMode::Exact);
        assert_eq!(roundtrip.sort_by, AlbumSortField::Artist);
        assert_eq!(roundtrip.sort_order, SortOrder::Desc);
    }

    #[test]
    fn search_artists_query_round_trips_sort_fields() {
        let query = SearchArtistsQuery {
            keyword: "artist".to_string(),
            offset: 2,
            limit: 12,
            match_mode: SearchMatchMode::Exact,
            sort_by: ArtistSortField::TrackCount,
            sort_order: SortOrder::Desc,
        };

        let json = serde_json::to_string(&query).unwrap();
        let roundtrip: SearchArtistsQuery = serde_json::from_str(&json).unwrap();

        assert_eq!(roundtrip.match_mode, SearchMatchMode::Exact);
        assert_eq!(roundtrip.sort_by, ArtistSortField::TrackCount);
        assert_eq!(roundtrip.sort_order, SortOrder::Desc);
    }

    #[test]
    fn search_remote_musics_invoke_round_trips_exact_params() {
        let invoke = SearchRemoteMusicsInvoke {
            endpoint_id: "peer-1".to_string(),
            keyword: "青花瓷".to_string(),
            offset: 0,
            limit: 50,
            match_mode: SearchMatchMode::Exact,
            sort_by: Some(SortField::Title),
            sort_order: Some(SortOrder::Asc),
        };

        let json = serde_json::to_string(&invoke).unwrap();
        let roundtrip: SearchRemoteMusicsInvoke = serde_json::from_str(&json).unwrap();

        assert_eq!(roundtrip.endpoint_id, "peer-1");
        assert_eq!(roundtrip.match_mode, SearchMatchMode::Exact);
        assert_eq!(roundtrip.sort_by, Some(SortField::Title));
        assert_eq!(roundtrip.sort_order, Some(SortOrder::Asc));
    }

    #[test]
    fn search_albums_query_is_exact_only() {
        let query = SearchAlbumsQuery {
            keyword: "album".to_string(),
            offset: 0,
            limit: 20,
            match_mode: SearchMatchMode::Fuzzy,
            sort_by: AlbumSortField::Name,
            sort_order: SortOrder::Asc,
        };

        assert!(query.ensure_exact().is_err());
    }

    #[test]
    fn search_albums_query_accepts_exact() {
        let query = SearchAlbumsQuery {
            keyword: "album".to_string(),
            offset: 0,
            limit: 20,
            match_mode: SearchMatchMode::Exact,
            sort_by: AlbumSortField::Name,
            sort_order: SortOrder::Asc,
        };

        assert!(query.ensure_exact().is_ok());
    }

    #[test]
    fn search_albums_query_requires_sort_fields() {
        let error = serde_json::from_value::<SearchAlbumsQuery>(serde_json::json!({
            "keyword": "album",
            "offset": 0,
            "limit": 20,
            "match_mode": "Exact"
        }))
        .unwrap_err();

        assert!(error.to_string().contains("sort_by"));
    }

    #[test]
    fn search_artists_query_is_exact_only() {
        let query = SearchArtistsQuery {
            keyword: "artist".to_string(),
            offset: 0,
            limit: 20,
            match_mode: SearchMatchMode::Fuzzy,
            sort_by: ArtistSortField::Name,
            sort_order: SortOrder::Asc,
        };

        assert!(query.ensure_exact().is_err());
    }

    #[test]
    fn search_artists_query_accepts_exact() {
        let query = SearchArtistsQuery {
            keyword: "artist".to_string(),
            offset: 0,
            limit: 20,
            match_mode: SearchMatchMode::Exact,
            sort_by: ArtistSortField::Name,
            sort_order: SortOrder::Asc,
        };

        assert!(query.ensure_exact().is_ok());
    }

    #[test]
    fn search_artists_query_requires_sort_fields() {
        let error = serde_json::from_value::<SearchArtistsQuery>(serde_json::json!({
            "keyword": "artist",
            "offset": 0,
            "limit": 20,
            "match_mode": "Exact"
        }))
        .unwrap_err();

        assert!(error.to_string().contains("sort_by"));
    }
}
