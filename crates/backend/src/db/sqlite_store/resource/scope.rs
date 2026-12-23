//! Physical byte transitions and their effect on the common catalog scope.

use anyhow::Result;
use lianyin_share::structs::{music::MusicId, resource::ResourceInstanceId};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

#[derive(PartialEq, Eq)]
pub(super) struct ResourceScope {
    instance_id: ResourceInstanceId,
    music_id: Option<MusicId>,
    library_id: Option<String>,
    size: i64,
}

pub(super) fn scope_for_path(conn: &Connection, path: &str) -> Result<Option<ResourceScope>> {
    conn.prepare_cached(
        "SELECT r.id, COALESCE(route.effective_id,r.music_id), r.library_id, r.observed_size \
         FROM current_local_resource r LEFT JOIN music_identity_redirect route ON route.previous_id=r.music_id \
         WHERE r.local_path = ?1",
    )?
    .query_row([path], |row| {
        Ok(ResourceScope {
            instance_id: row.get(0)?,
            music_id: row.get(1)?,
            library_id: row.get(2)?,
            size: row.get(3)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

use super::super::catalog_scope::contains as scope_contains;

pub(super) fn account_resource_transition(
    conn: &Connection,
    previous: Option<ResourceScope>,
    current: Option<ResourceScope>,
) -> Result<BTreeSet<String>> {
    let mut changed_libraries = BTreeSet::new();
    if previous == current {
        return Ok(changed_libraries);
    }
    let same_membership = previous
        .as_ref()
        .zip(current.as_ref())
        .is_some_and(|(old, new)| old.library_id == new.library_id && old.music_id == new.music_id);
    if let Some(previous) = previous
        && let Some(library_id) = previous.library_id
    {
        let removed_catalog = !same_membership
            && match previous.music_id {
                Some(id) => !scope_contains(conn, &library_id, &id, None)?,
                None => false,
            };
        conn.prepare_cached("UPDATE library SET total_size = total_size - ?1 WHERE id = ?2")?
            .execute(params![previous.size, library_id])?;
        if removed_catalog {
            changed_libraries.insert(library_id);
        }
    }
    if let Some(current) = current
        && let Some(library_id) = current.library_id
    {
        let added_catalog = !same_membership
            && match current.music_id {
                Some(id) => !scope_contains(conn, &library_id, &id, Some(current.instance_id))?,
                None => false,
            };
        conn.prepare_cached("UPDATE library SET total_size = total_size + ?1 WHERE id = ?2")?
            .execute(params![current.size, library_id])?;
        if added_catalog {
            changed_libraries.insert(library_id);
        }
    }
    Ok(changed_libraries)
}
