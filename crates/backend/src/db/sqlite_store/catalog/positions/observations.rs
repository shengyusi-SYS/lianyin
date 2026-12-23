//! Resolve a source observation to its file, then attach just that observation
//! to the instance or locator which supplied it. No lookup by display tags.
use super::*;
use lianyin_share::structs::{music::MusicMeta, sharing::RemoteSource};

fn local_origin(id: &MusicId) -> CatalogEntryOrigin {
    CatalogEntryOrigin {
        issuer: String::new(),
        entry: id.clone(),
        revision: 0,
    }
}

pub(super) fn owner(conn: &Connection, raw: &MusicId) -> Result<MusicId> {
    // A historical display redirect alone does not prove equal bytes.
    Ok(conn
        .prepare_cached("SELECT effective_id FROM music_identity_redirect WHERE previous_id=?1 AND basis='content'")?
        .query_row([raw], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| raw.clone()))
}

fn add_local(conn: &Connection, instance: ResourceInstanceId, member: i64, changes: &mut Changes) -> Result<()> {
    if conn
        .prepare_cached(
            "INSERT INTO catalog_position_local(instance_id,member_id) VALUES(?1,?2) ON CONFLICT DO NOTHING",
        )?
        .execute(params![instance, member])?
        != 0
    {
        changes.0.insert(member);
    }
    Ok(())
}

/// Observation version and continuity have already been checked by the file
/// owner. A rescan of published bytes must not replace the receipt's entries.
pub(in crate::db::sqlite_store) fn local(
    conn: &Connection,
    instance: ResourceInstanceId,
    original: &MusicId,
    basis: &ResourceSourceBasis,
) -> Result<()> {
    let mut changes = Changes::default();
    observe_local(&mut changes, conn, instance, original, basis)?;
    changes.finish(conn)
}

pub(super) fn observe_local(
    changes: &mut Changes,
    conn: &Connection,
    instance: ResourceInstanceId,
    original: &MusicId,
    basis: &ResourceSourceBasis,
) -> Result<()> {
    let published: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM acquired_file_source a JOIN music_resource_instance r
         ON r.id=a.instance_id AND r.content_digest=a.digest WHERE r.id=?1)",
        )?
        .query_row([instance], |r| r.get(0))?;
    if published {
        return Ok(());
    }
    let member = changes.observe(conn, original, &local_origin(original), basis)?;
    conn.prepare_cached("DELETE FROM catalog_position_local WHERE instance_id=?1 AND member_id<>?2")?
        .execute(params![instance, member])?;
    add_local(conn, instance, member, changes)
}

pub(in crate::db::sqlite_store) fn external(
    conn: &Connection,
    instance: ResourceInstanceId,
    basis: &ResourceSourceBasis,
) -> Result<()> {
    let mut changes = Changes::default();
    observe_external(&mut changes, conn, instance, basis)?;
    changes.finish(conn)
}

pub(super) fn observe_external(
    changes: &mut Changes,
    conn: &Connection,
    instance: ResourceInstanceId,
    basis: &ResourceSourceBasis,
) -> Result<()> {
    let original: Option<MusicId> = conn
        .prepare_cached(
            "SELECT CASE WHEN p.music_id=r.music_id THEN p.reference_id ELSE r.music_id END
               FROM external_resource_instance r
               LEFT JOIN catalog_position_external e ON e.instance_id=r.id
               LEFT JOIN catalog_position_member p ON p.id=e.member_id
              WHERE r.id=?1 AND r.continuity_pending=0",
        )?
        .query_row([instance], |r| r.get(0))
        .optional()?;
    let Some(original) = original else { return Ok(()) };
    let member = changes.observe(conn, &original, &local_origin(&original), basis)?;
    if conn
        .prepare_cached(
            "INSERT INTO catalog_position_external(instance_id,member_id) VALUES (?1,?2)
         ON CONFLICT(instance_id) DO UPDATE SET member_id=excluded.member_id WHERE member_id<>excluded.member_id",
        )?
        .execute(params![instance, member])?
        != 0
    {
        changes.0.insert(member);
    }
    Ok(())
}

fn legacy_remote(source: &RemoteSource, original: &MusicMeta) -> (CatalogEntryOrigin, ResourceSourceBasis) {
    let origin = CatalogEntryOrigin {
        issuer: source.endpoint_id.clone(),
        entry: source.remote_id.clone(),
        revision: 0,
    };
    // Older publishers omit the dedicated entry projection. Prefer their
    // observed file labels over a display name adopted on the other device.
    let mut basis = super::super::super::resource::continuity::direct_instance(
        &original.resource_facts,
        &source.endpoint_id,
        &source.remote_id,
    )
    .filter(|file| {
        file.content_key
            .as_ref()
            .zip(original.content_key.as_ref())
            .is_none_or(|(a, b)| a == b)
    })
    .and_then(|file| file.source_basis.clone())
    .unwrap_or_else(|| ResourceSourceBasis::from_meta(original));
    basis.origin = None;
    (origin, basis)
}

pub(in crate::db::sqlite_store) fn remote(
    conn: &Connection,
    changes: &mut Changes,
    reference: &MusicId,
    source: &RemoteSource,
    original: &MusicMeta,
    local_issuer: &str,
) -> Result<BTreeSet<i64>> {
    let mut selected = BTreeSet::new();
    if let Some(entries) = &original.position_sources {
        for entry in entries {
            let Some(origin) = &entry.origin else { continue };
            if origin.issuer.is_empty() || origin.issuer == "legacy" {
                continue;
            }
            let id = if origin.issuer == local_issuer {
                // An echo can add a path, never replace our local observation.
                let Some(id) = conn
                    .prepare_cached(
                        "SELECT id FROM catalog_position_member WHERE issuer='' AND original_id=?1 AND music_id=?2",
                    )?
                    .query_row(params![origin.entry, owner(conn, reference)?], |r| r.get::<_, i64>(0))
                    .optional()?
                else {
                    continue;
                };
                id
            } else {
                let mut basis = entry.clone();
                basis.origin = None;
                changes.observe(conn, reference, origin, &basis)?
            };
            selected.insert(id);
        }
    } else {
        let (origin, basis) = legacy_remote(source, original);
        selected.insert(changes.observe(conn, reference, &origin, &basis)?);
    }
    // Individual pages can overlap. Drop a previous file immediately, but
    // only a completed inventory can withdraw grants for the same file.
    let mut stale = conn.prepare_cached(
        "DELETE FROM catalog_position_remote WHERE endpoint_id=?1 AND remote_music_id=?2
           AND (SELECT music_id FROM catalog_position_member p WHERE p.id=member_id)<>?3
           RETURNING member_id",
    )?;
    for id in stale.query_map(
        params![source.endpoint_id, source.remote_id, owner(conn, reference)?],
        |r| r.get::<_, i64>(0),
    )? {
        changes.0.insert(id?);
    }
    let mut insert = conn.prepare_cached(
        "INSERT INTO catalog_position_remote(endpoint_id,remote_music_id,member_id) VALUES(?1,?2,?3)
         ON CONFLICT DO NOTHING",
    )?;
    for &member in &selected {
        if insert.execute(params![source.endpoint_id, source.remote_id, member])? != 0 {
            changes.0.insert(member);
        }
    }
    Ok(selected)
}

/// A withdrawn library link retires only this provider's paths, and only
/// after the last library granting that original has let it go. Local files
/// and the observation itself are independent of the provider.
pub(in crate::db::sqlite_store) fn withdraw(conn: &Connection, endpoint: &str, members: &[i64]) -> Result<()> {
    let affected = conn
        .prepare_cached(
            "DELETE FROM catalog_position_remote INDEXED BY idx_position_remote_member
             WHERE endpoint_id=?1 AND member_id IN (SELECT value FROM json_each(?2))
               AND NOT EXISTS (
                 SELECT 1 FROM catalog_position_library a JOIN library l ON l.id=a.library_id
                 WHERE a.member_id=catalog_position_remote.member_id
                   AND json_extract(l.source,'$.origin_endpoint_id')=?1
               )
             RETURNING (SELECT music_id FROM catalog_position_member p WHERE p.id=member_id)",
        )?
        .query_map(params![endpoint, serde_json::to_string(members)?], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    updates::changed(conn, &affected)
}

/// An observation is eligible only through the selected endpoint or
/// external instance. A file-wide search here could pick another release.
pub(in crate::db::sqlite_store) fn selected_basis(
    conn: &Connection,
    peer: Option<(&str, &MusicId)>,
    selection: &lianyin_share::structs::resource::ResourceReadConstraint,
) -> Result<Option<ResourceSourceBasis>> {
    let mut stmt = conn.prepare_cached(
        "SELECT p.issuer,p.original_id,p.revision,p.evidence FROM catalog_position_member p
         WHERE p.id IN (
            SELECT member_id FROM catalog_position_remote WHERE endpoint_id=?1 AND remote_music_id=?2
            UNION ALL
            SELECT e.member_id FROM catalog_position_external e JOIN external_resource_instance r ON r.id=e.instance_id
             WHERE r.id=?3 AND ?1 IS NULL AND NOT ?5 AND r.continuity_pending=0
            UNION ALL
            SELECT e.member_id FROM catalog_position_local e JOIN music_resource_instance r ON r.id=e.instance_id
             WHERE r.id=?3 AND ?1 IS NULL AND ?5 AND r.continuity_pending=0
         ) AND NOT EXISTS(SELECT 1 FROM file_content_identity f WHERE f.music_id=p.music_id
                             AND f.digest<>?4) LIMIT 2",
    )?;
    let mut rows = stmt.query(params![
        peer.map(|v| v.0),
        peer.map(|v| v.1),
        selection.instance_id,
        selection.content_key.as_ref().map(|k| k.digest()),
        matches!(
            selection.version,
            Some(lianyin_share::structs::resource::ResourceReadVersion::LocalFile(_))
        )
    ])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let mut basis: ResourceSourceBasis = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
    basis.origin = Some(CatalogEntryOrigin {
        issuer: row.get(0)?,
        entry: row.get(1)?,
        revision: u64::try_from(row.get::<_, i64>(2)?)?,
    });
    if rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(basis))
}

/// A legacy receipt without a unique original is still a valid file. It does
/// not authorize all known positions of that digest to enter the main library.
pub(in crate::db::sqlite_store) fn acquired(
    conn: &Connection,
    instance: ResourceInstanceId,
    original: &MusicId,
    basis: Option<&ResourceSourceBasis>,
) -> Result<()> {
    let mut changes = Changes::default();
    observe_acquired(&mut changes, conn, instance, original, basis)?;
    changes.finish(conn)
}

pub(super) fn observe_acquired(
    changes: &mut Changes,
    conn: &Connection,
    instance: ResourceInstanceId,
    original: &MusicId,
    basis: Option<&ResourceSourceBasis>,
) -> Result<()> {
    let raw: MusicId = conn.query_row(
        "SELECT music_id FROM music_resource_instance WHERE id=?1",
        [instance],
        |r| r.get(0),
    )?;
    let music = owner(conn, &raw)?;
    // A detached, older copy has a different owner than the current track.
    let reference = if owner(conn, original)? == music {
        original
    } else {
        &raw
    };
    let member = if let Some(facts) = basis
        && let Some(origin) = &facts.origin
    {
        // A download receipt is a historical snapshot. Bind to a current
        // observation if it exists, never replay older labels over it.
        let current = conn
            .prepare_cached(
                "SELECT id FROM catalog_position_member WHERE issuer=?1 AND original_id=?2 AND music_id=?3",
            )?
            .query_row(params![origin.issuer, origin.entry, music], |r| r.get(0))
            .optional()?;
        if let Some(id) = current {
            id
        } else {
            let mut observation = facts.clone();
            observation.origin = None;
            changes.observe(conn, reference, origin, &observation)?
        }
    } else {
        // Without publisher evidence, resolve only a local reference
        // or a still-present direct legacy observation.
        // A historical remote label cannot fill in a missing grant.
        let mut statement = conn.prepare_cached(
            "SELECT p.id,p.evidence FROM catalog_position_member p
             WHERE p.music_id=?1 AND p.reference_id=?2
               AND (p.issuer IN ('','legacy') OR (p.revision=0 AND EXISTS (
                 SELECT 1 FROM catalog_position_remote r WHERE r.member_id=p.id
                  AND r.endpoint_id=p.issuer AND r.remote_music_id=p.original_id
               )))
               AND NOT EXISTS (
               SELECT 1 FROM catalog_position_external e JOIN external_resource_instance r ON r.id=e.instance_id
                WHERE e.member_id=p.id AND r.continuity_pending=1
             )",
        )?;
        let mut rows = statement.query(params![music, original])?;
        let evidence = basis.map(Evidence::new);
        let mut selected = None;
        while let Some(row) = rows.next()? {
            if let Some(expected) = &evidence {
                let candidate = serde_json::from_str::<ResourceSourceBasis>(row.get_ref(1)?.as_str()?)?;
                if !expected.compatible(&Evidence::new(&candidate), false) {
                    continue;
                }
            }
            // No guess when this older receipt can refer to two entries.
            if selected.is_some() {
                return Ok(());
            }
            selected = Some(row.get(0)?);
        }
        drop(rows);
        if let Some(id) = selected {
            id
        } else if let Some(facts) = basis {
            let mut origin = local_origin(original);
            origin.issuer = "legacy".into();
            changes.observe(conn, reference, &origin, facts)?
        } else {
            return Ok(());
        }
    };
    add_local(conn, instance, member, changes)
}

/// A detached instance may be the independent old cache of a source which
/// has just changed. Preserve only receipts for the bytes still in that copy.
pub(in crate::db::sqlite_store) fn rebind_local(
    conn: &Connection,
    instance: ResourceInstanceId,
    new_owner: &MusicId,
) -> Result<()> {
    conn.execute("DELETE FROM catalog_position_local WHERE instance_id=?1", [instance])?;
    let receipts = conn
        .prepare_cached(
            "SELECT a.original_music_id,a.source_basis FROM acquired_file_source a JOIN music_resource_instance r
         ON a.instance_id=r.id AND a.digest=r.content_digest WHERE r.id=?1 AND r.music_id=?2",
        )?
        .query_map(params![instance, new_owner], |r| {
            Ok((r.get::<_, MusicId>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (original, raw) in receipts {
        let basis = serde_json::from_str::<Option<ResourceSourceBasis>>(&raw)?;
        acquired(conn, instance, &original, basis.as_ref())?;
    }
    Ok(())
}

/// Generic import has no observation version. It may establish the first
/// entry, but must not turn later edits to adopted fields into source tags.
pub(in crate::db::sqlite_store) fn imported(
    conn: &Connection,
    music: &lianyin_share::structs::music::Music,
    local_issuer: &str,
) -> Result<()> {
    let id = &music.meta.id;
    if conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_position_member WHERE reference_id=?1)")?
        .query_row([id], |r| r.get::<_, bool>(0))?
    {
        return Ok(());
    }
    let mut changes = Changes::default();
    if let lianyin_share::structs::sharing::MusicOrigin::Remote { endpoints } = &music.private.origin
        && let [source] = endpoints.as_slice()
    {
        remote(conn, &mut changes, id, source, &music.meta, local_issuer)?;
    } else {
        let basis = ResourceSourceBasis::from_music(music);
        let member = changes.observe(conn, id, &local_origin(id), &basis)?;
        if !music.private.local_path.is_empty() {
            conn.prepare_cached(
                "INSERT INTO catalog_position_local(instance_id,member_id)
                 SELECT id,?1 FROM music_resource_instance WHERE music_id=?2 AND local_path=?3 ON CONFLICT DO NOTHING",
            )?
            .execute(params![
                member,
                id,
                lianyin_share::normalize_path_string(&music.private.local_path)
            ])?;
        }
    }
    changes.finish(conn)
}
