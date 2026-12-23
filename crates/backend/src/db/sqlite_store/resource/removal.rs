//! Explicit catalog deletion follows resource scope; retiring a library does not delete catalog rows.

use anyhow::Result;
use rusqlite::Transaction;

use super::recompute_library_stats;

/// Caller has already removed the requested members and owns their publication
/// results. `raw_ids` includes every redirect source for the selected catalogs.
pub(in crate::db::sqlite_store) fn delete_catalog_records_in_tx(
    tx: &Transaction<'_>,
    raw_ids: &[String],
) -> Result<()> {
    if raw_ids.is_empty() {
        return Ok(());
    }
    let ids = serde_json::to_value(raw_ids)?;
    let libraries = tx
        .prepare_cached(
            "SELECT DISTINCT library_id FROM catalog_library_scope \
         WHERE music_id IN (SELECT value FROM json_each(?1)) AND library_id IS NOT NULL ORDER BY library_id",
        )?
        .query_map([&ids], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    tx.execute(
        "DELETE FROM music_identity_redirect WHERE previous_id IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    // A new admission may reuse this position and its completed digest. Retire
    // the old observation first, so its worker cannot settle that new binding.
    tx.execute(
        "UPDATE music_resource_instance SET observation_revision = observation_revision + 1, \
           hash_state = CASE WHEN hash_state = 'in_progress' THEN 'pending' ELSE hash_state END \
         WHERE music_id IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    // Foreign keys retain instance positions and complete keys with no adopted
    // catalog binding; late work cannot recreate the deleted binding.
    super::super::catalog::positions::remove(tx, &ids)?;
    tx.execute(
        "DELETE FROM music WHERE id IN (SELECT value FROM json_each(?1))",
        [&ids],
    )?;
    for library_id in libraries {
        recompute_library_stats(tx, &library_id)?;
    }
    Ok(())
}
