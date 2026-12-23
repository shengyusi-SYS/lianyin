//! Source-scoped catalog aliases are authoritative; legacy origin fields are a projection.

use std::collections::HashMap;

use anyhow::{Result, ensure};
use lianyin_share::structs::{music::MusicId, resource::FileContentKey, sharing::RemoteSource};
use rusqlite::{Connection, OptionalExtension, params};

use super::{SqliteStore, resolve_identity_in_conn};

pub(in crate::db::sqlite_store) fn remote_metadata_target_in_conn(
    conn: &Connection,
    source: &RemoteSource,
) -> Result<Option<MusicId>> {
    Ok(conn
        .query_row(
            "SELECT resolved_remote_music_id FROM music_remote_alias WHERE endpoint_id = ?1 AND remote_music_id = ?2",
            params![source.endpoint_id, source.remote_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

pub(in crate::db::sqlite_store) fn record_remote_metadata_resolution(
    conn: &Connection,
    source: &RemoteSource,
    resolved_remote_id: &MusicId,
) -> Result<()> {
    conn.execute(
        "UPDATE music_remote_alias SET resolved_remote_music_id = ?1 \
         WHERE endpoint_id = ?2 AND remote_music_id = ?3 AND resolved_remote_music_id IS NOT ?1",
        params![resolved_remote_id, source.endpoint_id, source.remote_id],
    )?;
    Ok(())
}

pub(in crate::db::sqlite_store) fn remote_locator_key_in_conn(
    conn: &Connection,
    source: &RemoteSource,
) -> Result<Option<FileContentKey>> {
    let digest: Option<String> = conn
        .query_row(
            "SELECT content_digest FROM music_source_locator WHERE endpoint_id = ?1 AND remote_music_id = ?2",
            params![source.endpoint_id, source.remote_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    digest
        .map(|digest| FileContentKey::from_blake3_hex(&digest).map_err(Into::into))
        .transpose()
}

pub(in crate::db::sqlite_store) fn confirm_remote_locator_key(
    conn: &Connection,
    source: &RemoteSource,
    key: &FileContentKey,
) -> Result<()> {
    ensure!(
        remote_locator_key_in_conn(conn, source)?
            .as_ref()
            .is_none_or(|current| current == key),
        "remote locator changed its confirmed complete file identity"
    );
    conn.execute(
        "UPDATE music_source_locator SET content_algorithm = ?1, content_digest = ?2 \
        WHERE endpoint_id = ?3 AND remote_music_id = ?4 AND content_digest IS NULL",
        params![
            FileContentKey::ALGORITHM,
            key.digest(),
            source.endpoint_id,
            source.remote_id
        ],
    )?;
    Ok(())
}

pub(in crate::db::sqlite_store) fn remote_identities_in_conn(
    conn: &Connection,
    endpoint_id: &str,
    remote_ids: &[&str],
) -> Result<HashMap<String, MusicId>> {
    let mut identities = HashMap::new();
    for batch in remote_ids.chunks(900) {
        let placeholders = vec!["?"; batch.len()].join(",");
        let sql = format!(
            "SELECT alias.remote_music_id, COALESCE(route.effective_id, alias.music_id) \
             FROM music_remote_alias alias \
             LEFT JOIN music_identity_redirect route ON route.previous_id = alias.music_id \
             WHERE alias.endpoint_id = ?1 AND alias.remote_music_id IN ({placeholders})"
        );
        let mut statement = conn.prepare_cached(&sql)?;
        let mut values: Vec<&dyn rusqlite::types::ToSql> = vec![&endpoint_id];
        values.extend(batch.iter().map(|id| id as &dyn rusqlite::types::ToSql));
        let rows = statement.query_map(values.as_slice(), |row| Ok((row.get(0)?, row.get(1)?)))?;
        for row in rows {
            let (remote_id, music_id) = row?;
            identities.insert(remote_id, music_id);
        }
    }
    Ok(identities)
}

/// Keep the old DTO usable while its readers move to resource descriptors.
/// Preference and the display limit cannot create, remove or rebind a source.
pub(in crate::db::sqlite_store) fn refresh_remote_source_projection(
    conn: &Connection,
    music_id: &MusicId,
    preferred: &[RemoteSource],
) -> Result<()> {
    let sources = conn
        .prepare_cached(
            "SELECT endpoint_id, remote_music_id FROM music_source_locator \
             WHERE music_id IN (SELECT ?1 UNION ALL \
               SELECT previous_id FROM music_identity_redirect WHERE effective_id = ?1) \
             ORDER BY endpoint_id, remote_music_id",
        )?
        .query_map([music_id], |row| {
            Ok(RemoteSource {
                endpoint_id: row.get(0)?,
                remote_id: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut projection = Vec::new();
    for source in preferred.iter().chain(&sources) {
        if sources.contains(source) && !projection.contains(source) {
            projection.push(source.clone());
            if projection.len() == super::REMOTE_SOURCE_PROJECTION_LIMIT {
                break;
            }
        }
    }
    let json = serde_json::to_string(&projection)?;
    let endpoint = projection
        .first()
        .map(|source| source.endpoint_id.as_str())
        .unwrap_or("");
    let remote_id = projection.first().map(|source| source.remote_id.as_str()).unwrap_or("");
    conn.execute(
        "UPDATE music SET origin_endpoints = ?1, origin_endpoint_id = ?2, origin_remote_id = ?3 \
         WHERE id = ?4 AND (origin_endpoints <> ?1 OR origin_endpoint_id <> ?2 OR origin_remote_id <> ?3)",
        params![json, endpoint, remote_id, music_id],
    )?;
    Ok(())
}

impl SqliteStore {
    /// Retire this peer's readable locators, retaining independent catalog aliases.
    pub(crate) fn revoke_endpoint_from_music(&self, endpoint_id: &str) -> Result<usize> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let raw_ids = tx
            .prepare_cached(
                "SELECT DISTINCT music_id FROM music_source_locator WHERE endpoint_id = ?1 ORDER BY music_id",
            )?
            .query_map([endpoint_id], |row| row.get::<_, MusicId>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.execute("DELETE FROM music_source_locator WHERE endpoint_id = ?1", [endpoint_id])?;
        let mut projections = std::collections::BTreeSet::new();
        for id in &raw_ids {
            projections.insert(id.clone());
            if let Some(effective) = resolve_identity_in_conn(&tx, id)? {
                projections.insert(effective);
            }
        }
        for id in projections {
            refresh_remote_source_projection(&tx, &id, &[])?;
        }
        tx.commit()?;
        Ok(raw_ids.len())
    }
}
