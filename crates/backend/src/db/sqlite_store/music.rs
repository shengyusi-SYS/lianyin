//! Music 数据库操作（新 schema：结构化列，无 data JSON）

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use lianyin_share::structs::{
    invoke::CompleteSourceDescriptor,
    music::{Music, MusicDetail, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
    music_list::{SortField, SortOrder},
    query::{AlbumSortField, ArtistSortField, MusicCursor, PaginatedAlbums, PaginatedArtists, PaginatedMusics},
    resource::FileContentKey,
    sharing::{MusicOrigin, RemoteSource},
};

use super::SqliteStore;
use super::text_sort::{Columns, row_cursor_bound, row_order_clause, row_sort_value_expr};

// Keep one indexed projection for raw rows, catalog pages and resolved display
// rows. Only a proven content redirect may lend another row's byte identity.
macro_rules! content_digest_sql {
    ($id:literal) => {
        concat!(
            "(SELECT content.digest FROM file_content_identity content WHERE content.music_id = ",
            "COALESCE((SELECT route.effective_id FROM music_identity_redirect route WHERE route.previous_id = ",
            $id,
            " AND route.basis = 'content'), ",
            $id,
            ")) AS content_digest"
        )
    };
}

/// MusicMeta SELECT 列列表（用于复用；外层音乐别名为 m）
pub(super) const META_COLUMNS: &str = concat!(
    "id, hash, cover_hash, album_cover_hash, title, artist, artists, \
    album, album_artist, quality, size, duration_ms, source, track_number, disc_number, \
    year, genre, artist_letter, origin_type, file_name, artist_credit, release_evidence, ",
    content_digest_sql!("m.id")
);

/// 带 `m.` 前缀的 MusicMeta 列列表（用于与 `list_music` 等含同名 `id` 列的表 JOIN，避免列歧义）
pub(super) const META_COLUMNS_M: &str = concat!(
    "m.id, m.hash, m.cover_hash, m.album_cover_hash, m.title, \
    m.artist, m.artists, m.album, m.album_artist, m.quality, m.size, m.duration_ms, m.source, \
    m.track_number, m.disc_number, m.year, m.genre, m.artist_letter, m.origin_type, m.file_name, m.artist_credit, m.release_evidence, ",
    content_digest_sql!("m.id")
);

fn content_key_from_row(row: &Row) -> rusqlite::Result<Option<FileContentKey>> {
    row.get::<_, Option<String>>("content_digest")?
        .map(|digest| {
            FileContentKey::from_blake3_hex(&digest).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    row.as_ref().column_index("content_digest").unwrap_or(0),
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()
}

/// 四个文本字段的多语言归一化结果（写入 `*_norm` 列）。
mod types;

pub(crate) use lyrics::MusicLyricsRow;
pub(crate) use sync::get_root_scrape_counts;
pub(crate) use types::MusicNormFields;
pub(crate) use types::MusicSearchKeyFields;

/// 从 Row 构建 MusicMeta（结构化列直读，零 JSON 反序列化）
pub(super) fn row_to_music_meta(row: &Row) -> rusqlite::Result<MusicMeta> {
    let artists_json: String = row.get("artists")?;
    Ok(MusicMeta {
        resource_facts: Vec::new(),
        resource_scope_updates: Vec::new(),
        selection: None,
        position_sources: None,
        id: row.get("id")?,
        hash: row.get("hash")?,
        content_key: content_key_from_row(row)?,
        cover_hash: row.get("cover_hash")?,
        album_cover_hash: row.get("album_cover_hash")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        artists: serde_json::from_str(&artists_json).unwrap_or_default(),
        artist_credit: row
            .get::<_, String>("artist_credit")
            .ok()
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?
            .unwrap_or_default(),
        release: row
            .get::<_, String>("release_evidence")
            .ok()
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?
            .unwrap_or_default(),
        album: row.get("album")?,
        album_artist: row.get("album_artist")?,
        quality: row.get("quality")?,
        size: row.get::<_, i64>("size")? as u64,
        duration_ms: row.get::<_, i64>("duration_ms")? as u32,
        source: row.get("source")?,
        track_number: row.get::<_, i64>("track_number")? as u32,
        disc_number: row.get::<_, i64>("disc_number")? as u32,
        year: row.get::<_, i64>("year")? as u16,
        genre: row.get("genre")?,
        artist_letter: row.get("artist_letter")?,
        origin_type: row.get("origin_type")?,
        file_name: row.get("file_name")?,
    })
}

/// 从 Row 构建完整 Music（meta + detail + private）
pub(in crate::db::sqlite_store) fn row_to_full_music(row: &Row) -> rusqlite::Result<Music> {
    let meta = row_to_music_meta(row)?;
    let detail_json: String = row.get("detail")?;
    let detail: MusicDetail = serde_json::from_str(&detail_json).unwrap_or_default();
    let scrape_status_str: String = row.get("scrape_status")?;
    let origin_type: String = row.get("origin_type")?;
    let origin_endpoints_json: String = row.get("origin_endpoints")?;

    let origin = match origin_type.as_str() {
        "Remote" => {
            let endpoints: Vec<RemoteSource> = serde_json::from_str(&origin_endpoints_json)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
            MusicOrigin::Remote { endpoints }
        }
        _ => MusicOrigin::Local,
    };

    Ok(Music {
        meta,
        detail,
        private: MusicPrivate {
            library_id: row.get("library_id")?,
            local_path: row.get("local_path")?,
            scrape_status: ScrapeStatus::from_sql_str(&scrape_status_str),
            last_modified: row.get::<_, i64>("last_modified")? as u64,
            play_count: row.get::<_, i64>("play_count")? as u32,
            play_progress: row.get::<_, i64>("play_progress")? as u64,
            origin,
            canonical_id: row.get("canonical_id")?,
        },
    })
}

/// 返回 SQL 排序方向字符串
pub(crate) fn sort_order_sql(order: &SortOrder) -> &'static str {
    match order {
        SortOrder::Asc => "ASC",
        SortOrder::Desc => "DESC",
    }
}

/// Fill only unknown local file names from stored native paths; never open media.
pub(super) fn backfill_file_names(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let rows = {
        let mut statement = tx.prepare(
            "SELECT id, local_path FROM music WHERE origin_type = 'Local' AND file_name = '' AND local_path != ''",
        )?;
        statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, path) in rows {
        let file_name = Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        tx.execute(
            "UPDATE music SET file_name = ?1 WHERE id = ?2 AND file_name = ''",
            params![file_name, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn backfill_text_sort_parts(conn: &mut Connection) -> Result<()> {
    const BATCH_SIZE: usize = 256;
    let mut last_id: Option<String> = None;

    loop {
        let rows: Vec<(String, String, String, String, String, MusicSearchKeyFields)> = {
            let pending_backfill_filter = "(\
                (title != '' AND (title_exact_key = '' OR title_sort_key = '' OR (title_script_bucket = 0 AND title_script_local_key = ''))) OR \
                (artist != '' AND (artist_exact_key = '' OR artist_sort_key = '' OR (artist_script_bucket = 0 AND artist_script_local_key = ''))) OR \
                (album != '' AND (album_exact_key = '' OR album_sort_key = '' OR (album_script_bucket = 0 AND album_script_local_key = ''))) OR \
                (album_artist != '' AND (album_artist_exact_key = '' OR album_artist_sort_key = '' OR (album_artist_script_bucket = 0 AND album_artist_script_local_key = '')))\
            )";
            let sql = if last_id.is_some() {
                &format!(
                    "SELECT id, title, artist, album, album_artist, \
                        title_exact_key, artist_exact_key, album_exact_key, album_artist_exact_key, \
                        title_sort_key, title_script_bucket, title_script_local_key, \
                        artist_sort_key, artist_script_bucket, artist_script_local_key, \
                        album_sort_key, album_script_bucket, album_script_local_key, \
                        album_artist_sort_key, album_artist_script_bucket, album_artist_script_local_key \
                 FROM music WHERE id > ?1 AND {pending_backfill_filter} ORDER BY id ASC LIMIT ?2"
                )
            } else {
                &format!(
                    "SELECT id, title, artist, album, album_artist, \
                        title_exact_key, artist_exact_key, album_exact_key, album_artist_exact_key, \
                        title_sort_key, title_script_bucket, title_script_local_key, \
                        artist_sort_key, artist_script_bucket, artist_script_local_key, \
                        album_sort_key, album_script_bucket, album_script_local_key, \
                        album_artist_sort_key, album_artist_script_bucket, album_artist_script_local_key \
                 FROM music WHERE {pending_backfill_filter} ORDER BY id ASC LIMIT ?1"
                )
            };
            let mut stmt = conn.prepare_cached(sql)?;
            if let Some(ref last_id) = last_id {
                stmt.query_map(params![last_id, BATCH_SIZE as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        MusicSearchKeyFields {
                            title_exact: row.get(5)?,
                            artist_exact: row.get(6)?,
                            album_exact: row.get(7)?,
                            album_artist_exact: row.get(8)?,
                            title_sort: row.get(9)?,
                            title_script_bucket: row.get(10)?,
                            title_script_local_key: row.get(11)?,
                            artist_sort: row.get(12)?,
                            artist_script_bucket: row.get(13)?,
                            artist_script_local_key: row.get(14)?,
                            album_sort: row.get(15)?,
                            album_script_bucket: row.get(16)?,
                            album_script_local_key: row.get(17)?,
                            album_artist_sort: row.get(18)?,
                            album_artist_script_bucket: row.get(19)?,
                            album_artist_script_local_key: row.get(20)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                stmt.query_map(params![BATCH_SIZE as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        MusicSearchKeyFields {
                            title_exact: row.get(5)?,
                            artist_exact: row.get(6)?,
                            album_exact: row.get(7)?,
                            album_artist_exact: row.get(8)?,
                            title_sort: row.get(9)?,
                            title_script_bucket: row.get(10)?,
                            title_script_local_key: row.get(11)?,
                            artist_sort: row.get(12)?,
                            artist_script_bucket: row.get(13)?,
                            artist_script_local_key: row.get(14)?,
                            album_sort: row.get(15)?,
                            album_script_bucket: row.get(16)?,
                            album_script_local_key: row.get(17)?,
                            album_artist_sort: row.get(18)?,
                            album_artist_script_bucket: row.get(19)?,
                            album_artist_script_local_key: row.get(20)?,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };

        if rows.is_empty() {
            break;
        }

        let tx = conn.transaction()?;
        for (id, title, artist, album, album_artist, current) in &rows {
            let desired = MusicSearchKeyFields::from_raw(title, artist, album, album_artist);
            if *current != desired {
                SqliteStore::update_music_search_keys_in_conn(&tx, id, &desired)?;
            }
        }
        tx.commit()?;

        last_id = rows.last().map(|row| row.0.clone());
        if rows.len() < BATCH_SIZE {
            break;
        }
    }

    Ok(())
}

// ===== Module: metadata =====
pub(super) mod adoption;
mod metadata;

// ===== Module: lyrics =====
mod auxiliary;
mod lyrics;

// ===== Module: sync =====
mod sync;

// ===== Module: query =====
mod query;

// ===== Module: search =====
mod search;

// ===== Module: crud =====
mod crud;

#[cfg(test)]
mod tests;
