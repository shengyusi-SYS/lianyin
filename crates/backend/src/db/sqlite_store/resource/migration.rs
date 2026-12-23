use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use lianyin_share::structs::{music::MusicId, sharing::RemoteSource};
use rusqlite::{Transaction, params};
use rusqlite_migration::{HookError, HookResult};

use super::super::music::row_to_full_music;
use super::register_remote_source;

pub(in crate::db::sqlite_store) fn migrate_legacy_resources(tx: &Transaction<'_>) -> HookResult {
    migrate(tx).map_err(|error| HookError::Hook(error.to_string()))
}

fn migrate(tx: &Transaction<'_>) -> Result<()> {
    let rows = tx
        .prepare("SELECT id, canonical_id FROM music ORDER BY id")?
        .query_map([], |row| {
            Ok((row.get::<_, MusicId>(0)?, row.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    for (id, target) in &rows {
        if target.is_none() {
            continue;
        }
        let mut effective = id.clone();
        let mut seen = HashSet::new();
        loop {
            ensure!(
                seen.insert(effective.clone()),
                "legacy music identity contains a cycle; original database was preserved"
            );
            let next = rows
                .get(&effective)
                .context("legacy music identity has a missing target; original database was preserved")?;
            match next {
                Some(next) => effective = MusicId::try_from(next.as_str())?,
                None => break,
            }
        }
        tx.execute(
            "INSERT INTO music_identity_redirect(previous_id, effective_id, basis) VALUES (?1, ?2, 'legacy')",
            params![id, effective],
        )?;
    }

    // Decode the raw JSON even for Local rows; the old read projection hid their aliases.
    let mut stmt =
        tx.prepare("SELECT music.*, NULL AS content_digest FROM music ORDER BY canonical_id IS NOT NULL, id")?;
    let music_rows = stmt
        .query_map([], |row| {
            Ok((
                row_to_full_music(row)?,
                row.get::<_, String>("origin_endpoints")?,
                row.get::<_, String>("origin_endpoint_id")?,
                row.get::<_, String>("origin_remote_id")?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (music, origins, endpoint, remote_id) in music_rows {
        // This hook runs with schema v4. Runtime admission also updates v8
        // catalog membership/statistics, so seed the v4 resource fact directly.
        let path = lianyin_share::normalize_path_string(&music.private.local_path);
        if !path.is_empty() {
            tx.execute("INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observed_size,availability,hash_state) VALUES (?1,?2,?3,?4,?5,'unknown','pending') ON CONFLICT(local_path) DO NOTHING",
                params![lianyin_share::structs::resource::ResourceInstanceId::new(),music.meta.id,path,music.private.library_id,i64::try_from(music.meta.size)?])?;
        }
        let sources: Vec<RemoteSource> = serde_json::from_str(&origins)
            .context("legacy music aliases could not be decoded; original database was preserved")?;
        for source in &sources {
            register_remote_source(tx, &music.meta.id, source)?;
        }
        if !endpoint.is_empty() && !remote_id.is_empty() {
            register_remote_source(
                tx,
                &music.meta.id,
                &RemoteSource {
                    endpoint_id: endpoint,
                    remote_id: MusicId::try_from(remote_id)?,
                },
            )?;
        }
    }

    // Only an unambiguous original row/locator pair may later undo a legacy route.
    // Keep this evidence separate from ordinary DTO updates to music.local_path.
    let paths = tx
        .prepare("SELECT id, local_path FROM music WHERE local_path <> ''")?
        .query_map([], |row| Ok((row.get::<_, MusicId>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut by_path: HashMap<String, Vec<MusicId>> = HashMap::new();
    for (music_id, path) in paths {
        by_path
            .entry(lianyin_share::normalize_path_string(&path))
            .or_default()
            .push(music_id);
    }
    for (path, ids) in by_path {
        if let [music_id] = ids.as_slice() {
            tx.execute(
                "UPDATE music_resource_instance SET legacy_music_id = ?1 WHERE local_path = ?2",
                params![music_id, path],
            )?;
        }
    }
    Ok(())
}
