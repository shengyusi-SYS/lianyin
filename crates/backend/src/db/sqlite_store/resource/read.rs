//! Candidate qualification uses exact content evidence, never legacy routes alone.

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    music::MusicId,
    resource::{FileContentKey, ResourceInstanceId, ResourceLocator, ResourceReadCandidate, ResourceRetention},
};
use rusqlite::{Connection, OptionalExtension, Row, types::Type};

use super::{SqliteStore, observation_from_row};

// A file can keep its original row after content deduplication. Once a tag
// change settles, that binding survives even if basic scan leaves the key unset.
// Legacy display redirects never extend the set of readable instances.
pub(in crate::db::sqlite_store) const READ_BINDINGS: &str = "WITH requested AS (
    SELECT m.id, COALESCE(route.effective_id, m.id) AS effective_id,
           route.basis, identity.algorithm AS required_algorithm, identity.digest AS required_digest
    FROM music m
    LEFT JOIN music_identity_redirect route ON route.previous_id = m.id
    LEFT JOIN file_content_identity identity ON identity.music_id = COALESCE(route.effective_id, m.id)
        AND (route.basis IS NULL OR route.basis = 'content')
    WHERE m.id = ?1
), bindings AS (
    SELECT id FROM requested
    UNION SELECT effective_id FROM requested WHERE basis = 'content'
    UNION SELECT alias.previous_id FROM requested
        JOIN music_identity_redirect alias ON alias.effective_id = requested.effective_id
        WHERE alias.basis = 'content' AND (requested.basis IS NULL OR requested.basis = 'content')
)";

pub(super) fn content_key_from_row(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<FileContentKey>> {
    let digest: Option<String> = row.get(index)?;
    digest
        .map(|digest| {
            FileContentKey::from_blake3_hex(&digest)
                .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error)))
        })
        .transpose()
}

fn retention_from_row(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<ResourceRetention>> {
    let retention: Option<String> = row.get(index)?;
    Ok(match retention.as_deref() {
        Some("managed") => Some(ResourceRetention::Managed),
        Some("cache") => Some(ResourceRetention::Cache),
        Some("solidified") => Some(ResourceRetention::Solidified),
        Some("downloaded") => Some(ResourceRetention::Downloaded),
        None => None,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                index,
                Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unknown resource retention",
                )),
            ));
        }
    })
}

fn candidate_from_row(row: &Row<'_>) -> rusqlite::Result<ResourceReadCandidate> {
    let retention = retention_from_row(row, 8)?;
    let endpoint: Option<String> = row.get(9)?;
    let (locator, observation) = match endpoint {
        Some(endpoint_id) => (
            ResourceLocator::PeerMusic {
                endpoint_id,
                music_id: row.get(10)?,
            },
            None,
        ),
        None => (
            ResourceLocator::LocalFile { path: row.get(2)? },
            Some(observation_from_row(row, 1, 4)?),
        ),
    };
    Ok(ResourceReadCandidate {
        music_id: row.get(0)?,
        locator,
        observation,
        external_revision: None,
        content_key: content_key_from_row(row, 7)?,
        required_content_key: content_key_from_row(row, 11)?,
        library_id: row.get(3)?,
        retention,
    })
}

impl SqliteStore {
    /// Walk only the ancestry of the requested instances. A play must not
    /// materialize every library directory or probe files for their location.
    pub(crate) fn playback_file_origins(
        &self,
        instances: &[ResourceInstanceId],
    ) -> Result<std::collections::HashMap<ResourceInstanceId, crate::db::FileOrigin>> {
        if instances.is_empty() {
            return Ok(Default::default());
        }
        let conn = self.query_connection("playback_file_origins")?;
        let mut stmt = conn.prepare_cached(
            "SELECT r.id,CASE WHEN r.retention='cache' THEN a.origin_root ELSE p.root_library_id END,COALESCE(p.network_mount,0),COALESCE(p.is_default,0),r.retention,
                    CASE WHEN r.continuity_pending=0 THEN COALESCE(a.source_basis,r.source_basis) END
             FROM json_each(?1) ids CROSS JOIN music_resource_instance r ON r.id=ids.value
             LEFT JOIN library_file_root d ON d.library_id=r.library_id
             LEFT JOIN library_root_policy p ON p.root_library_id=d.root_library_id
             LEFT JOIN acquired_file_source a ON r.retention='cache' AND a.instance_id=r.id AND a.algorithm=r.content_algorithm AND a.digest=r.content_digest",
        )?;
        let rows = stmt.query_map([serde_json::to_string(instances)?], |row| {
            Ok((
                row.get(0)?,
                crate::db::FileOrigin {
                    root: row.get(1)?,
                    network_mount: row.get(2)?,
                    main_library: row.get(3)?,
                    retention: retention_from_row(row, 4)?,
                    // Missing or unreadable optional metadata must not block playback.
                    audio: row
                        .get_ref(5)?
                        .as_str_or_null()?
                        .and_then(|raw| serde_json::from_str(raw).ok()),
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Byte identity of the requested reference. A legacy display redirect
    /// carries no evidence that its representative has the same file bytes.
    pub(crate) fn music_resource_content_key(&self, music_id: &MusicId) -> Result<Option<FileContentKey>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Self::music_resource_content_key_in_conn(&conn, music_id)
    }

    pub(in crate::db::sqlite_store) fn music_resource_content_key_in_conn(
        conn: &Connection,
        music_id: &MusicId,
    ) -> Result<Option<FileContentKey>> {
        let digest: Option<String> = conn
            .prepare_cached(
                "SELECT identity.digest FROM music requested \
             LEFT JOIN music_identity_redirect route ON route.previous_id = requested.id \
             JOIN file_content_identity identity ON identity.music_id = \
               CASE WHEN route.basis = 'content' THEN route.effective_id ELSE requested.id END \
             WHERE requested.id = ?1 \
             UNION ALL SELECT content_digest FROM music_resource_instance \
               WHERE music_id = ?1 AND content_digest IS NOT NULL AND continuity_pending=0 AND source_retired=0 \
             UNION ALL SELECT content_digest FROM music_source_locator \
               WHERE music_id = ?1 AND content_digest IS NOT NULL LIMIT 1",
            )?
            .query_row([music_id], |row| row.get(0))
            .optional()?;
        digest
            .map(|digest| FileContentKey::from_blake3_hex(&digest).map_err(Into::into))
            .transpose()
    }

    /// Only physical bindings in the current public scope can advertise bytes.
    pub(crate) fn public_music_for_content_key(&self, key: &FileContentKey) -> Result<Option<MusicId>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let sql = format!(
            "{} SELECT m.id FROM music_resource_instance r \
             JOIN music m ON m.id = r.music_id \
             WHERE r.content_algorithm = ?1 AND r.content_digest = ?2 AND r.retention <> 'cache' \
               AND r.availability IN ('unknown', 'available') \
               AND (EXISTS(SELECT 1 FROM public_shared_music_rows p WHERE p.rowid = m.rowid) \
                 OR EXISTS(SELECT 1 FROM list_music lm JOIN music_list ml ON ml.id = lm.list_id \
                   WHERE lm.music_id = m.id AND ml.kind = 'collection' AND ml.shared = 1 \
                     AND ml.is_visible = 1 AND ml.source_mode IS NULL AND ml.source_data IS NULL)) \
             UNION SELECT m.id FROM external_resource_instance r JOIN music m ON m.id=r.music_id \
             WHERE r.content_digest=?2 AND r.available=1 \
               AND (EXISTS(SELECT 1 FROM public_shared_music_rows p WHERE p.rowid=m.rowid) \
                 OR EXISTS(SELECT 1 FROM list_music lm JOIN music_list ml ON ml.id=lm.list_id \
                   WHERE lm.music_id=m.id AND ml.kind='collection' AND ml.shared=1 \
                     AND ml.is_visible=1 AND ml.source_mode IS NULL AND ml.source_data IS NULL)) LIMIT 1",
            super::super::catalog_scope::PUBLIC_SHARED_SCOPE_CTE
        );
        conn.query_row(
            &sql,
            rusqlite::params![FileContentKey::ALGORITHM, key.digest()],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    /// Acquisition has independently obtained these complete bytes. This lookup
    /// does not adopt the requesting catalog or alter any existing instance.
    pub(crate) fn local_resources_for_content_key(&self, key: &FileContentKey) -> Result<Vec<ResourceReadCandidate>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        conn.prepare_cached(
            "SELECT COALESCE(route.effective_id, r.music_id), r.id, r.local_path, r.library_id, \
             r.observation_revision, r.observed_size, r.modified_ns, r.content_digest, r.retention, NULL, NULL, NULL \
             FROM music_resource_instance r LEFT JOIN music_identity_redirect route ON route.previous_id = r.music_id \
             WHERE r.content_algorithm = ?1 AND r.content_digest = ?2 AND r.music_id IS NOT NULL AND r.source_retired=0 \
               AND r.availability IN ('unknown', 'available') ORDER BY CASE WHEN r.retention='cache' THEN 1 ELSE 0 END, r.id",
        )?
        .query_map(
            rusqlite::params![FileContentKey::ALGORITHM, key.digest()],
            candidate_from_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    /// Local instances precede saved peer locators. Within each kind keep the
    /// requested binding first, then stable IDs; display limits are irrelevant.
    pub(crate) fn resolve_music_resources(&self, music_id: &MusicId) -> Result<Vec<ResourceReadCandidate>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Self::resolve_music_resources_in_conn(&conn, music_id)
    }

    pub(in crate::db::sqlite_store) fn resolve_music_resources_in_conn(
        conn: &Connection,
        music_id: &MusicId,
    ) -> Result<Vec<ResourceReadCandidate>> {
        // Drive indexed lookups from the requested identity and its candidate sets.
        // Scope's COALESCE route includes legacy groupings and is not byte proof.
        let sql = format!(
            "{READ_BINDINGS}, qualified_keys AS (\
               SELECT content_algorithm AS algorithm, content_digest AS digest FROM music_resource_instance \
               WHERE music_id = ?1 AND content_digest IS NOT NULL AND continuity_pending=0 AND source_retired=0 \
               UNION SELECT content_algorithm, content_digest FROM music_source_locator \
               WHERE music_id = ?1 AND content_digest IS NOT NULL \
               UNION SELECT required_algorithm, required_digest FROM requested WHERE required_digest IS NOT NULL\
             ), candidate_ids AS (\
               SELECT r.id FROM bindings b CROSS JOIN music_resource_instance r ON r.music_id = b.id \
               WHERE r.music_id = ?1 OR r.continuity_pending = 0 \
               UNION SELECT r.id FROM qualified_keys k CROSS JOIN music_resource_instance r \
                 ON r.content_algorithm = k.algorithm AND r.content_digest = k.digest\
             ), peer_candidates AS (\
               SELECT endpoint_id, remote_music_id FROM music_source_locator WHERE music_id = ?1 \
               UNION SELECT p.endpoint_id, p.remote_music_id FROM qualified_keys k CROSS JOIN music_source_locator p \
                 ON p.content_algorithm = k.algorithm AND p.content_digest = k.digest\
             ) SELECT requested.effective_id, r.id, r.local_path, r.library_id, \
                 r.observation_revision, r.observed_size, r.modified_ns, r.content_digest, r.retention, \
                 NULL AS endpoint_id, NULL AS remote_music_id, requested.required_digest, 0 AS resource_kind, \
                 CASE WHEN r.music_id = ?1 THEN 0 ELSE 1 END AS preference, r.id AS stable_id \
               FROM requested CROSS JOIN candidate_ids candidates \
               CROSS JOIN music_resource_instance r ON r.id = candidates.id \
               WHERE r.music_id IS NOT NULL AND r.availability IN ('unknown', 'available') \
                 AND r.source_retired=0 AND (requested.required_digest IS NULL OR r.content_digest = requested.required_digest) \
             UNION ALL SELECT requested.effective_id, NULL, NULL, NULL, NULL, NULL, NULL, \
                 p.content_digest, NULL, p.endpoint_id, p.remote_music_id, requested.required_digest, 1, \
                 CASE WHEN p.music_id = ?1 THEN 0 ELSE 1 END, p.remote_music_id \
               FROM requested CROSS JOIN peer_candidates candidates CROSS JOIN music_source_locator p \
                 ON p.endpoint_id = candidates.endpoint_id AND p.remote_music_id = candidates.remote_music_id \
               WHERE requested.required_digest IS NULL OR p.content_digest IS NULL \
                 OR p.content_digest = requested.required_digest \
               ORDER BY resource_kind, preference, endpoint_id, stable_id"
        );
        conn.prepare_cached(&sql)?
            .query_map([music_id], candidate_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}
