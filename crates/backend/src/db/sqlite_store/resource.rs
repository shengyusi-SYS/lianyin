//! Resource observations and exact identity transactions; legacy Music is a read projection.

#[cfg(test)]
use anyhow::anyhow;
use anyhow::{Result, ensure};
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::{FileContentKey, ResourceFileVersion, ResourceInstanceId, ResourceObservation},
    sharing::{MusicOrigin, RemoteSource},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

use super::SqliteStore;

// These predicates require outer catalog alias `m`. Expand the flat redirect in
// the indexed direction; filtering the COALESCE projection scans instances per row.
pub(super) const LOCAL_RESOURCE_SCOPE: &str = "(EXISTS(SELECT 1 FROM current_local_resource resources \
    WHERE resources.music_id IN (SELECT m.id UNION ALL \
      SELECT previous_id FROM music_identity_redirect WHERE effective_id = m.id)) OR EXISTS(SELECT 1 FROM current_external_resource ext WHERE ext.available=1 AND ext.music_id IN (SELECT m.id UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=m.id)))";

mod acquired;
mod cached_files;
mod cleanup;
#[cfg(test)]
mod cleanup_tests;
pub(super) mod continuity;
#[cfg(test)]
mod continuity_tests;
mod directory_cleanup;
mod hash_work;
mod identity;
mod management;
pub(crate) use hash_work::ResourceHashTask;
pub(super) use identity::adopt_catalog_key_in_tx;
pub(super) mod migration;
mod observation;
mod publication;
pub(crate) use publication::{AcquiredMusicResourceInput, ResourcePublicationCompensation};
mod read;
pub(super) use read::READ_BINDINGS;
pub(super) const REMOTE_SOURCE_PROJECTION_LIMIT: usize = 16;
mod remote;
pub(super) use remote::{
    confirm_remote_locator_key, record_remote_metadata_resolution, refresh_remote_source_projection,
    remote_identities_in_conn, remote_locator_key_in_conn, remote_metadata_target_in_conn,
};
mod removal;
pub(super) use removal::delete_catalog_records_in_tx;
mod scope;
mod work;
pub(super) use super::catalog_scope::recompute_library_stats;
pub(crate) use work::ResourceMetadataTask;
#[cfg(test)]
mod hash_work_tests;
#[cfg(test)]
mod management_tests;
#[cfg(test)]
mod observation_tests;
#[cfg(test)]
mod publication_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod work_tests;

pub(super) fn resolve_identity_in_conn(conn: &Connection, music_id: &MusicId) -> Result<Option<MusicId>> {
    conn.query_row(
        "SELECT COALESCE(r.effective_id, m.id) FROM music m \
         LEFT JOIN music_identity_redirect r ON r.previous_id = m.id WHERE m.id = ?1",
        [music_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

/// Generic DTO writes can admit a new location, but cannot invalidate an observed version.
/// Scanners and hash workers update existing observations through their explicit contract.
pub(super) fn record_music_input(conn: &Connection, music: &Music) -> Result<BTreeSet<String>> {
    let changed_libraries = if music.private.local_path.is_empty() {
        BTreeSet::new()
    } else {
        admit_local_location_with_changes(conn, music, None)?.1
    };
    if let MusicOrigin::Remote { endpoints } = &music.private.origin {
        for source in endpoints {
            register_remote_source(conn, &music.meta.id, source)?;
        }
    }
    Ok(changed_libraries)
}

pub(super) fn register_remote_source(conn: &Connection, music_id: &MusicId, source: &RemoteSource) -> Result<()> {
    ensure!(
        !source.endpoint_id.is_empty(),
        "remote resource source needs an endpoint"
    );
    let existing: Option<MusicId> = conn
        .query_row(
            "SELECT music_id FROM music_remote_alias WHERE endpoint_id = ?1 AND remote_music_id = ?2",
            params![source.endpoint_id, source.remote_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        ensure!(
            resolve_identity_in_conn(conn, &existing)? == resolve_identity_in_conn(conn, music_id)?,
            "remote alias maps to conflicting catalog identities"
        );
    } else {
        conn.execute(
            "INSERT INTO music_remote_alias(endpoint_id, remote_music_id, music_id) VALUES (?1, ?2, ?3)",
            params![source.endpoint_id, source.remote_id, music_id],
        )?;
    }
    conn.execute(
        "INSERT INTO music_source_locator(endpoint_id, remote_music_id, music_id) VALUES (?1, ?2, ?3) \
         ON CONFLICT(endpoint_id, remote_music_id) DO NOTHING",
        params![source.endpoint_id, source.remote_id, music_id],
    )?;
    Ok(())
}

fn admit_local_location(
    conn: &Connection,
    music: &Music,
    version: Option<ResourceFileVersion>,
) -> Result<ResourceObservation> {
    admit_local_location_with_changes(conn, music, version).map(|(observation, _)| observation)
}

fn admit_local_location_with_changes(
    conn: &Connection,
    music: &Music,
    version: Option<ResourceFileVersion>,
) -> Result<(ResourceObservation, BTreeSet<String>)> {
    let path = lianyin_share::normalize_path_string(&music.private.local_path);
    ensure!(!path.is_empty(), "local resource needs an explicit path");
    let size = i64::try_from(version.map_or(music.meta.size, |version| version.size))?;
    let modified_ns = version
        .and_then(|version| version.modified_ns)
        .map(i64::try_from)
        .transpose()?;
    let id = ResourceInstanceId::new();
    let previous_scope = scope::scope_for_path(conn, &path)?;
    conn.prepare_cached(
        "INSERT INTO music_resource_instance(id, music_id, local_path, library_id, observed_size, modified_ns, availability) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(local_path) DO NOTHING",
    )?.execute(params![id, music.meta.id, path, music.private.library_id, size, modified_ns, if version.is_some() { "available" } else { "unknown" }])?;
    if version.is_some() {
        conn.prepare_cached(
            "UPDATE music_resource_instance SET \
             observation_revision = observation_revision + CASE WHEN observed_size <> ?1 OR modified_ns IS NOT ?2 THEN 1 ELSE 0 END, \
             content_algorithm = CASE WHEN observed_size <> ?1 OR modified_ns IS NOT ?2 THEN NULL ELSE content_algorithm END, \
             content_digest = CASE WHEN observed_size <> ?1 OR modified_ns IS NOT ?2 THEN NULL ELSE content_digest END, \
             hash_state = CASE WHEN observed_size <> ?1 OR modified_ns IS NOT ?2 THEN 'pending' ELSE hash_state END, \
             hash_requested_revision = CASE WHEN observed_size <> ?1 OR modified_ns IS NOT ?2 THEN NULL ELSE hash_requested_revision END, \
             observed_size = ?1, modified_ns = ?2, library_id = ?3, availability = 'available', source_retired=0, \
             music_id = COALESCE(music_id, ?5) WHERE local_path = ?4 AND (observed_size <> ?1 OR modified_ns IS NOT ?2 OR library_id IS NOT ?3 OR availability <> 'available' OR source_retired <> 0 OR music_id IS NULL)",
        )?.execute(params![size, modified_ns, music.private.library_id, path, music.meta.id])?;
    }
    let current_scope = scope::scope_for_path(conn, &path)?;
    let changed = scope::account_resource_transition(conn, previous_scope, current_scope)?;
    Ok((observation_for_path(conn, &path)?, changed))
}

fn observation_for_path(conn: &Connection, path: &str) -> Result<ResourceObservation> {
    conn.prepare_cached(
        "SELECT id, observation_revision, observed_size, modified_ns FROM music_resource_instance WHERE local_path = ?1",
    )?
    .query_row(
        [path],
        |row| observation_from_row(row,0,1),
    )
    .map_err(Into::into)
}

/// Local file projections select revision, size and optional mtime together.
/// Some queries put the instance ID before display or location columns.
fn observation_from_row(row: &rusqlite::Row<'_>, id: usize, revision: usize) -> rusqlite::Result<ResourceObservation> {
    Ok(ResourceObservation {
        instance_id: row.get(id)?,
        revision: nonnegative_integer(row, revision)?,
        file_version: ResourceFileVersion {
            size: nonnegative_integer(row, revision + 1)?,
            modified_ns: row
                .get::<_, Option<i64>>(revision + 2)?
                .map(|value| {
                    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(revision + 2, value))
                })
                .transpose()?,
        },
    })
}

pub(super) fn nonnegative_integer(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value = row.get::<_, i64>(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

pub(super) fn content_key_in_conn(conn: &Connection, music_id: &MusicId) -> Result<Option<FileContentKey>> {
    let digest: Option<String> = conn
        .query_row(
            "SELECT digest FROM file_content_identity WHERE music_id = ?1",
            [music_id],
            |row| row.get(0),
        )
        .optional()?;
    digest
        .map(|digest| FileContentKey::from_blake3_hex(&digest).map_err(Into::into))
        .transpose()
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn resolve_music_identity(&self, music_id: &MusicId) -> Result<Option<MusicId>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        resolve_identity_in_conn(&conn, music_id)
    }
}

fn source_read_available(path: &str) -> String {
    format!("(?2 = '{{}}' OR NOT local_source_busy({path}, ?2))")
}
