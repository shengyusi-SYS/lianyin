//! Local file detail and edit validation use the same ordered snapshot.
//! Nothing in this module selects a playback source or grants a remote path.
use super::*;
use lianyin_share::structs::{
    invoke::{
        CatalogPositionDetail, CatalogPositionEntry, CatalogPositionLocation as Location, CatalogPositionSelection,
        SaveToLibraryInvoke,
    },
    resource::FileContentKey,
};

fn locations(conn: &Connection, member: i64) -> Result<Vec<Location>> {
    let mut locations = conn
        .prepare_cached(
            "SELECT r.local_path,l.name,r.retention='cache' FROM catalog_position_local a
         JOIN music_resource_instance r ON r.id=a.instance_id
         LEFT JOIN library l ON l.id=r.library_id
         WHERE a.member_id=?1 AND r.continuity_pending=0 AND r.source_retired=0 ORDER BY r.id",
        )?
        .query_map([member], |r| {
            Ok(Location::Local {
                path: r.get(0)?,
                library: r.get(1)?,
                cached: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in conn
        .prepare_cached(
            "SELECT DISTINCT l.name FROM catalog_position_external a
         JOIN external_resource_instance r ON r.id=a.instance_id
         JOIN library l ON l.id=COALESCE(r.library_id,r.root_id)
         WHERE a.member_id=?1 AND r.continuity_pending=0 ORDER BY l.name",
        )?
        .query_map([member], |r| Ok(Location::External { library: r.get(0)? }))?
    {
        locations.push(row?);
    }
    for row in conn
        .prepare_cached(
            "SELECT DISTINCT endpoint_id FROM catalog_position_remote WHERE member_id=?1 ORDER BY endpoint_id",
        )?
        .query_map([member], |r| Ok(Location::Remote { endpoint: r.get(0)? }))?
    {
        locations.push(row?);
    }
    Ok(locations)
}

pub(super) struct Group {
    pub(super) anchor: i64,
    pub(super) entries: Vec<CatalogPositionEntry>,
}

impl Group {
    fn read(conn: &Connection, anchor: i64) -> Result<Self> {
        let mut stmt = conn.prepare_cached(
            "SELECT p.id,p.reference_id,p.music_id,p.issuer,p.original_id,p.revision,p.evidence,
                    m.quality,f.digest,p.manual_anchor
             FROM catalog_position_member p JOIN music m ON m.id=p.music_id
             LEFT JOIN file_content_identity f ON f.music_id=p.music_id
             WHERE p.position_id=?1 ORDER BY p.id<>?1,p.id",
        )?;
        let mut rows = stmt.query([anchor])?;
        let mut entries = Vec::new();
        let mut proof = blake3::Hasher::new();
        let mut save = Vec::new();
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let reference: MusicId = r.get(1)?;
            let mut basis: ResourceSourceBasis = serde_json::from_str(r.get_ref(6)?.as_str()?)?;
            basis.origin = Some(CatalogEntryOrigin {
                issuer: r.get(3)?,
                entry: r.get(4)?,
                revision: u64::try_from(r.get::<_, i64>(5)?)?,
            });
            let key = r
                .get::<_, Option<String>>(8)?
                .as_deref()
                .map(FileContentKey::from_blake3_hex)
                .transpose()?;
            let entry = CatalogPositionEntry {
                selection: CatalogPositionSelection {
                    member_id: id,
                    revision: String::new(),
                },
                music_id: r.get(2)?,
                quality: r.get(7)?,
                locations: locations(conn, id)?,
                basis,
                save_to_library: None,
            };
            let manual: Option<i64> = r.get(9)?;
            // An open selection refers to the shown version and peers, not
            // just a reusable SQLite row or the current display title.
            proof.update(&serde_json::to_vec(&(&entry, &reference, &key, manual))?);
            if let Some(key) = key
                && can_attach(conn, id, &key)?
            {
                save.push((entries.len(), reference, key));
            }
            entries.push(entry);
        }
        let revision = proof.finalize().to_hex().to_string();
        for entry in &mut entries {
            entry.selection.revision.clone_from(&revision);
        }
        for (i, original_id, content_key) in save {
            let selection = Some(entries[i].selection.clone());
            entries[i].save_to_library = Some(SaveToLibraryInvoke::Existing {
                original_id,
                content_key,
                selection,
            });
        }
        Ok(Self { anchor, entries })
    }

    pub(super) fn checked(conn: &Connection, selection: &CatalogPositionSelection) -> Result<Option<Self>> {
        let anchor = conn
            .prepare_cached("SELECT position_id FROM catalog_position_member WHERE id=?1")?
            .query_row([selection.member_id], |row| row.get::<_, Option<i64>>(0))
            .optional()?
            .flatten();
        let Some(anchor) = anchor else { return Ok(None) };
        let group = Self::read(conn, anchor)?;
        Ok(group.entries.iter().any(|e| e.selection == *selection).then_some(group))
    }
}

fn can_attach(conn: &Connection, id: i64, key: &FileContentKey) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(
           SELECT 1 FROM current_main_library_file r
            WHERE r.content_algorithm=?1 AND r.content_digest=?2 AND r.root_enabled=1)
         AND NOT EXISTS(
           SELECT 1 FROM catalog_position_local a JOIN current_main_library_file r ON r.id=a.instance_id
           WHERE a.member_id=?3)",
        )?
        .query_row(params![FileContentKey::ALGORITHM, key.digest(), id], |r| r.get(0))?)
}

pub(in crate::db::sqlite_store) fn details(conn: &Connection, root: &MusicId) -> Result<Vec<CatalogPositionDetail>> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT position_id FROM catalog_position_member WHERE music_id=?1 AND position_id IS NOT NULL
          ORDER BY position_id",
    )?;
    stmt.query_map([root], |r| r.get::<_, i64>(0))?
        .map(|row| {
            let group = Group::read(conn, row?)?;
            Ok(CatalogPositionDetail { entries: group.entries })
        })
        .collect()
}

pub(in crate::db::sqlite_store) enum Attachment {
    Current(MusicId),
    Add(crate::db::AcquiredFileFacts),
    Stale,
}

/// The user picked a particular original, not every entry with this digest.
/// Re-read its proof in the same transaction that records the receipt.
pub(in crate::db::sqlite_store) fn attachment(
    conn: &Connection,
    original: &MusicId,
    key: &FileContentKey,
    instance: ResourceInstanceId,
    selected: Option<&CatalogPositionSelection>,
) -> Result<Attachment> {
    use Attachment::{Add, Current, Stale};
    let valid: bool = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM current_main_library_file WHERE id=?1 AND root_enabled=1)")?
        .query_row([instance], |row| row.get(0))?;
    if !valid || SqliteStore::music_resource_content_key_in_conn(conn, original)?.as_ref() != Some(key) {
        return Ok(Stale);
    }
    let Some(selected) = selected else {
        // A legacy action is only valid while the original still has no entry.
        let indexed: bool = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_position_member WHERE reference_id=?1)")?
            .query_row([original], |r| r.get(0))?;
        return Ok(if indexed { Stale } else { Add(Default::default()) });
    };
    let row = conn
        .prepare_cached(
            "SELECT p.music_id, EXISTS(SELECT 1 FROM catalog_position_local a
             JOIN current_main_library_file r ON r.id=a.instance_id WHERE a.member_id=p.id)
         FROM catalog_position_member p JOIN file_content_identity f ON f.music_id=p.music_id
         WHERE p.id=?1 AND p.reference_id=?2 AND f.digest=?3",
        )?
        .query_row(params![selected.member_id, original, key.digest()], |r| {
            Ok((r.get::<_, MusicId>(0)?, r.get::<_, bool>(1)?))
        })
        .optional()?;
    let Some((music, attached)) = row else { return Ok(Stale) };
    if attached {
        return Ok(Current(music));
    }
    let Some(group) = Group::checked(conn, selected)? else {
        return Ok(Stale);
    };
    let Some(entry) = group
        .entries
        .into_iter()
        .find(|entry| entry.selection == *selected && entry.save_to_library.is_some())
    else {
        return Ok(Stale);
    };
    Ok(Add(crate::db::AcquiredFileFacts {
        basis: Some(entry.basis),
        ..Default::default()
    }))
}
