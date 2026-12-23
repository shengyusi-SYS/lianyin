//! Connection-local, coalesced invalidation. An early wake cannot publish
//! before commit: the reader takes the same mutex, and rollback removes the IDs.
use std::sync::Arc;

use rusqlite::functions::FunctionFlags;
use tokio::sync::Notify;

use super::*;

pub(in crate::db::sqlite_store) fn install_updates(conn: &Connection) -> Result<Arc<Notify>> {
    let pending = Arc::new(Notify::new());
    let wake = pending.clone();
    conn.create_scalar_function("wake_catalog_positions", 0, FunctionFlags::SQLITE_UTF8, move |_| {
        wake.notify_one();
        Ok(0)
    })?;
    conn.execute_batch(
        "CREATE TEMP TABLE changed_positions(music_id TEXT PRIMARY KEY);
         CREATE TEMP TRIGGER wake_positions AFTER INSERT ON changed_positions
            BEGIN SELECT wake_catalog_positions(); END;",
    )?;
    Ok(pending)
}

pub(super) fn changed(conn: &Connection, ids: &BTreeSet<MusicId>) -> Result<()> {
    if !ids.is_empty() {
        conn.prepare_cached(
            "INSERT INTO changed_positions(music_id) SELECT value FROM json_each(?1) WHERE true ON CONFLICT DO NOTHING",
        )?
        .execute([serde_json::to_string(ids)?])?;
    }
    Ok(())
}

impl SqliteStore {
    pub(crate) fn take_position_updates(&self) -> Result<Vec<MusicId>> {
        let conn = self.query_connection("take_position_updates")?;
        Ok(conn
            .prepare_cached("DELETE FROM changed_positions RETURNING music_id")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
