//! MusicList / list_music 相关数据库操作（统一播放列表 + 歌单）

use std::collections::HashSet;
use std::time::Instant;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use lianyin_share::structs::{
    invoke::{
        GetMusicLikeStateReturn, GetPlaylistTrackIndexReturn, GetPlaylistTracksReturn, MusicLikeState,
        MusicLikeUnavailableReason, PlaylistTrackEntry, QueueInsertPosition, SetMusicLikedReturn,
    },
    music::{MusicId, MusicListEntryId, MusicMeta},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    musiclist_display::MusicListDisplayMeta,
    player_state::{PlaybackOrderMode, QueuePlaybackState},
    playlist_order::{PlaylistMoveTarget, WorkingBaseKind, WorkingOrderOrigin},
    query::{MusicCursor, PaginatedMusics, PlayCursor},
    request::RemoteMusicSnapshot,
    resource::CatalogEntryOrigin,
    sharing::{ContentSource, ContentSyncState, FavoriteSourceState, SharedContentMode},
};

use super::SqliteStore;
use super::music::{META_COLUMNS, META_COLUMNS_M, row_to_music_meta, sort_order_sql};
use super::text_sort::{Columns, row_order_clause, row_sort_value_expr, row_sort_value_from_meta};
use crate::db::QueueMoveWriteAuthority;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusiclistRevisionRecord {
    pub musiclist_id: String,
    pub revision_id: String,
    pub digest: String,
    pub updated_at: i64,
}

pub(crate) enum SharedMusiclistRead {
    Available {
        meta: MusicListDisplayMeta,
        tracks: Vec<RemoteMusicSnapshot>,
        revision_id: String,
    },
    Unavailable,
    RevisionChanged,
}

#[derive(Clone, Debug)]
pub struct FavoritedMusiclistSnapshotInput {
    pub musiclist: MusicList,
    pub tracks: Vec<(MusicId, Option<CatalogEntryOrigin>)>,
}

#[derive(Clone, Debug)]
pub struct GuardedFavoriteSnapshotPersist {
    pub input: FavoritedMusiclistSnapshotInput,
    pub attempt_baseline_source: ContentSource,
}

#[derive(Serialize)]
struct StableMusiclistRevisionDigest<'a> {
    name: &'a str,
    description: &'a str,
    explicit_cover: &'a str,
    resolved_cover_hash: &'a str,
    sort_by: &'a SortField,
    sort_order: &'a SortOrder,
    music_ids: Vec<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    originals: Vec<(usize, &'a str, &'a MusicId)>,
}

fn compute_musiclist_revision_digest(
    name: &str,
    description: &str,
    explicit_cover: &str,
    resolved_cover_hash: &str,
    sort_by: &SortField,
    sort_order: &SortOrder,
    tracks: &[RemoteMusicSnapshot],
) -> Result<String> {
    let stable = StableMusiclistRevisionDigest {
        name,
        description,
        explicit_cover,
        resolved_cover_hash,
        sort_by,
        sort_order,
        music_ids: tracks.iter().map(|t| t.remote_music_id.as_str()).collect(),
        originals: tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.origin.as_ref().map(|o| (i, o.issuer.as_str(), &o.entry)))
            .collect(),
    };
    let bytes = serde_json::to_vec(&stable)?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

pub(in crate::db::sqlite_store) mod helpers;

// ============================================================================
// SORT_ORDER 常量
// ============================================================================

/// 间隔分配初始步长
const SORT_ORDER_GAP: i64 = 1000;

mod crud;

mod ordering;

mod query;

#[cfg(test)]
mod tests;
