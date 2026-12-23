//! One-time migration of derived text; ordinary writes remain with music owners.

use anyhow::Result;
use rusqlite::{Transaction, params, params_from_iter};
use rusqlite_migration::{HookError, HookResult};

use super::{
    SqliteStore,
    music::{MusicNormFields, MusicSearchKeyFields},
};

pub(super) const TRIGGERS_DDL: &str = include_str!("search_index/triggers.sql");

#[cfg(test)]
mod tests;

pub(super) fn migrate(tx: &Transaction<'_>) -> HookResult {
    backfill(tx).map_err(|error| HookError::Hook(error.to_string()))
}

fn backfill(tx: &Transaction<'_>) -> Result<()> {
    let mut last_rowid: Option<i64> = None;
    loop {
        let sql = if last_rowid.is_some() {
            "SELECT rowid, id, title, artist, album, album_artist FROM music WHERE rowid > ?1 ORDER BY rowid LIMIT 256"
        } else {
            "SELECT rowid, id, title, artist, album, album_artist FROM music ORDER BY rowid LIMIT 256"
        };
        let rows = tx
            .prepare(sql)?
            .query_map(params_from_iter(last_rowid), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (rowid, id, title, artist, album, album_artist) in rows {
            let norms = MusicNormFields::from_raw(&title, &artist, &album, &album_artist);
            tx.execute(
                "UPDATE music SET title_original=?1, artist_original=?2, album_original=?3, album_artist_original=?4, \
                 title_norm=?5, artist_norm=?6, album_norm=?7, album_artist_norm=?8 WHERE rowid=?9",
                params![
                    norms.title_original,
                    norms.artist_original,
                    norms.album_original,
                    norms.album_artist_original,
                    norms.title,
                    norms.artist,
                    norms.album,
                    norms.album_artist,
                    rowid
                ],
            )?;
            // Numeric segments now participate in the shared normalization, so
            // existing derived sort keys must agree with newly written rows too.
            SqliteStore::update_music_search_keys_in_conn(
                tx,
                &id,
                &MusicSearchKeyFields::from_raw(&title, &artist, &album, &album_artist),
            )?;
            last_rowid = Some(rowid);
        }
    }
    tx.execute_batch(TRIGGERS_DDL)?;
    tx.execute("INSERT INTO music_fts(music_fts) VALUES ('rebuild')", [])?;
    Ok(())
}

/// Current-schema adopted description projection only; no resource admission.
pub(super) fn refresh_adopted_text(
    conn: &rusqlite::Connection,
    meta: &lianyin_share::structs::music::MusicMeta,
) -> Result<()> {
    let norm = MusicNormFields::from_meta(meta);
    conn.execute("UPDATE music SET title_original=?2,artist_original=?3,album_original=?4,album_artist_original=?5,title_norm=?6,artist_norm=?7,album_norm=?8,album_artist_norm=?9 WHERE id=?1",
        params![meta.id,norm.title_original,norm.artist_original,norm.album_original,norm.album_artist_original,norm.title,norm.artist,norm.album,norm.album_artist])?;
    SqliteStore::update_music_search_keys_in_conn(conn, meta.id.as_str(), &MusicSearchKeyFields::from_meta(meta))?;
    Ok(())
}
