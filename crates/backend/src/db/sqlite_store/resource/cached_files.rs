//! Private copies are addressed by observation, not by a mutable catalog row.
//! Query the original association and the current read owner in one snapshot.
use super::super::music::{META_COLUMNS_M, row_to_music_meta};
use super::{SqliteStore, observation_from_row};
use anyhow::{Context, Result, anyhow};
use lianyin_share::structs::{
    invoke::{CachedAudio, CachedAudioRef, GetAudioCachePageInvoke, GetAudioCachePageReturn},
    music::MusicId,
    resource::{FileContentKey, ResourceObservation},
};
use rusqlite::{OptionalExtension, params, types::Type};
// Cache rows keep the first acquired association even if the display identity
// later changes. Legacy instances may use their own unchanged binding only.
const CACHE_ROWS: &str = "
    FROM music_resource_instance r
    LEFT JOIN acquired_file_source a
      ON a.instance_id=r.id AND a.algorithm=r.content_algorithm AND a.digest=r.content_digest
    JOIN music m ON m.id=r.music_id
    WHERE r.retention='cache' AND r.content_digest IS NOT NULL
      AND r.continuity_pending=0 AND r.source_retired=0 AND r.availability IN ('available','unknown')
      AND (a.instance_id IS NOT NULL OR NOT EXISTS (
          SELECT 1 FROM acquired_file_source prior WHERE prior.instance_id=r.id))";

fn cache_selection(row: &rusqlite::Row<'_>) -> rusqlite::Result<CachedAudioRef> {
    Ok(CachedAudioRef {
        original_id: row.get(0)?,
        content_key: FileContentKey::from_blake3_hex(&row.get::<_, String>(1)?)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(1, Type::Text, Box::new(error)))?,
        observation: observation_from_row(row, 2, 3)?,
    })
}

const CACHE_SELECTION: &str = "COALESCE(a.original_music_id,r.music_id) AS original_id,r.content_digest AS file_key,r.id AS instance,r.observation_revision,r.observed_size,r.modified_ns,r.music_id AS current_id";

pub(super) fn selected_cache(
    conn: &rusqlite::Connection,
    observation: ResourceObservation,
) -> Result<Option<(CachedAudioRef, MusicId)>> {
    let mut query = conn.prepare_cached(&format!("SELECT {CACHE_SELECTION} {CACHE_ROWS} AND r.id=?1"))?;
    Ok(query
        .query_row([observation.instance_id], |row| {
            Ok((cache_selection(row)?, row.get("current_id")?))
        })
        .optional()?
        .filter(|(file, _)| file.observation == observation))
}

/// The original reference is provenance. Only this file's *current* binding
/// can be used for playback and adoption, including during receipt recovery.
pub(super) fn acquisition_owner(
    conn: &rusqlite::Connection,
    original: &MusicId,
    key: &FileContentKey,
    source: Option<ResourceObservation>,
) -> Result<MusicId> {
    let Some(observation) = source else {
        return Ok(original.clone());
    };
    let (file, owner) = selected_cache(conn, observation)?.context("cached file unavailable")?;
    anyhow::ensure!(
        file.original_id == *original && file.content_key == *key,
        "cached file changed"
    );
    Ok(owner)
}

impl SqliteStore {
    pub(crate) fn audio_cache_page(&self, request: GetAudioCachePageInvoke) -> Result<GetAudioCachePageReturn> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let (total, total_bytes) = tx.query_row(
            &format!("SELECT count(*), COALESCE(sum(r.observed_size), 0) {CACHE_ROWS}"),
            [],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)),
        )?;
        let items = tx
            .prepare_cached(&format!(
                "SELECT {CACHE_SELECTION},r.local_path AS cache_path,{META_COLUMNS_M} {CACHE_ROWS} ORDER BY r.id DESC LIMIT ?1 OFFSET ?2"
            ))?
            .query_map(params![request.limit.clamp(1, 200), request.offset], |row| {
                let file = cache_selection(row)?;
                let mut meta = row_to_music_meta(row)?;
                meta.size = file.observation.file_version.size;
                meta.content_key = Some(file.content_key.clone());
                Ok(CachedAudio {path:row.get("cache_path")?, file, meta })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        Ok(GetAudioCachePageReturn {
            total,
            total_bytes,
            items,
        })
    }

    /// Resolve provenance at detail-open time rather than copying mutable
    /// preferences into every row and retaining a stale value in the UI.
    pub(crate) fn cache_origin(&self, selected: ResourceObservation) -> Result<(Option<String>, Option<String>)> {
        let conn = self.query_connection("cache_origin")?;
        Ok(conn
            .query_row(
                &format!(
                    "SELECT a.origin_root, (SELECT name FROM library WHERE id=a.origin_root AND parent_id IS NULL)
             {CACHE_ROWS} AND r.id=?1 AND r.observation_revision=?2"
                ),
                params![selected.instance_id, i64::try_from(selected.revision)?],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub(crate) fn verify_cached_audio(&self, file: &CachedAudioRef) -> Result<MusicId> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        acquisition_owner(&conn, &file.original_id, &file.content_key, Some(file.observation))
    }
}
