//! A position is a reversible view over original entries. The file owner is
//! always an effective MusicId. Neither matching nor correction can redirect it.
mod backfill;
mod correction;
mod details;
mod grouping;
mod matching;
mod observations;
mod playback;
#[cfg(not(feature = "local-preview"))]
mod private;
mod projection;
mod updates;

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use lianyin_share::structs::{
    music::MusicId,
    resource::{CatalogEntryOrigin, ResourceInstanceId, ResourceSourceBasis},
};
use rusqlite::{Connection, OptionalExtension, params};

use super::SqliteStore;
pub(super) use matching::{Evidence, normalize};

pub(in crate::db::sqlite_store) use details::{Attachment, attachment, details};
pub(in crate::db::sqlite_store) use observations::{
    acquired, external, imported, local, rebind_local, remote, selected_basis, withdraw,
};
pub(in crate::db::sqlite_store) use projection::Projection;
pub(in crate::db::sqlite_store) use updates::install_updates;

/// One collection per ingest batch. Old neighbors matter too when a new
/// observation removes a conflict or makes a previous candidate ambiguous.
#[derive(Default)]
pub(in crate::db::sqlite_store) struct Changes(BTreeSet<i64>);

impl Changes {
    fn before_change(&mut self, conn: &Connection, id: i64) -> Result<()> {
        self.0.extend(
            conn.prepare_cached(
                "SELECT n.id FROM catalog_position_member p CROSS JOIN catalog_position_member n
             WHERE p.id=?1 AND (n.position_id=p.position_id OR n.music_id=p.music_id
              OR n.track_key=p.track_key OR n.tags_key=p.tags_key)",
            )?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?,
        );
        Ok(())
    }

    /// The empty issuer is local. A copy carries its publisher's entry and
    /// revision, even when it can now be served independently.
    fn observe(
        &mut self,
        conn: &Connection,
        reference: &MusicId,
        origin: &CatalogEntryOrigin,
        basis: &ResourceSourceBasis,
    ) -> Result<i64> {
        let music = observations::owner(conn, reference)?;
        // A historical row with adopted fields only has no publisher yet.
        // Refresh it in place when that same original is actually observed.
        if origin.issuer != "legacy" {
            conn.prepare_cached(
                "UPDATE OR IGNORE catalog_position_member AS p SET issuer=?1,original_id=?2,revision=0
                 WHERE p.issuer='legacy' AND p.original_id=?3 AND p.reference_id=?3 AND p.music_id=?4
                   AND NOT EXISTS(SELECT 1 FROM catalog_position_local l WHERE l.member_id=p.id)",
            )?
            .execute(params![origin.issuer, origin.entry, reference, music])?;
        }
        let old = conn
            .prepare_cached(
                "SELECT id, evidence, revision FROM catalog_position_member
             WHERE issuer=?1 AND original_id=?2 AND music_id=?3",
            )?
            .query_row(params![origin.issuer, origin.entry, music], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?;
        let raw = serde_json::to_string(basis)?;
        let local_observation = origin.issuer.is_empty() && origin.revision == 0;
        let mut revision = if local_observation {
            1
        } else {
            i64::try_from(origin.revision)?
        };
        if let Some((id, previous, known)) = old {
            if local_observation {
                if previous == raw && known > 0 {
                    return Ok(id);
                }
                revision = known.checked_add(1).context("catalog revision overflow")?;
            } else if known > 0 && known >= revision || previous == raw && known == revision {
                return Ok(id);
            }
            self.before_change(conn, id)?;
        }
        let facts = Evidence::new(basis);
        let id = conn.prepare_cached(
            "INSERT INTO catalog_position_member(issuer,original_id,music_id,evidence,revision,track_key,tags_key,reference_id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(issuer,original_id,music_id) DO UPDATE SET
               evidence=excluded.evidence,revision=excluded.revision,track_key=excluded.track_key,tags_key=excluded.tags_key
             RETURNING id"
        )?.query_row(params![origin.issuer,origin.entry,music,raw,revision,facts.track_key(),facts.tags_key(),reference], |r| r.get(0))?;
        self.0.insert(id);
        Ok(id)
    }

    pub(in crate::db::sqlite_store) fn finish(self, conn: &Connection) -> Result<()> {
        grouping::reconcile(conn, self.0)
    }
}

/// A metadata choice can replace a credit without changing the observation.
pub(super) fn refresh_credits(conn: &Connection, music: &MusicId, previous: BTreeSet<String>) -> Result<()> {
    let ids = conn
        .prepare_cached("SELECT id FROM catalog_position_member WHERE music_id=?1")?
        .query_map([music], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    grouping::reconcile_batch(conn, ids, BTreeSet::new(), previous)
}

/// Preserve the original entries and the paths that actually supplied each
/// one. Only the exact-content transaction may move them to a new file owner.
pub(in crate::db::sqlite_store) fn redirect(conn: &Connection, previous: &MusicId, effective: &MusicId) -> Result<()> {
    let mut changes = Changes::default();
    let ids = conn
        .prepare_cached(
            "SELECT a.id,b.id FROM catalog_position_member a LEFT JOIN catalog_position_member b
         ON b.issuer=a.issuer AND b.original_id=a.original_id AND b.music_id=?2 WHERE a.music_id=?1",
        )?
        .query_map(params![previous, effective], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, duplicate) in ids {
        changes.before_change(conn, id)?;
        if let Some(target) = duplicate {
            // The very same original can arrive over two paths before its
            // digest is known. Keep one observation and both sets of paths.
            changes.before_change(conn, target)?;
            conn.execute(
                "UPDATE catalog_position_member AS dst
                    SET (evidence, revision, track_key, tags_key)=(SELECT evidence, revision, track_key, tags_key
                      FROM catalog_position_member WHERE id=?1)
                  WHERE dst.id=?2 AND dst.revision<(SELECT revision FROM catalog_position_member WHERE id=?1)",
                params![id, target],
            )?;
            for table in [
                "catalog_position_local",
                "catalog_position_external",
                "catalog_position_remote",
                "catalog_position_library",
            ] {
                conn.execute(
                    &format!("UPDATE OR IGNORE {table} SET member_id=?2 WHERE member_id=?1"),
                    params![id, target],
                )?;
            }
            correction::replace(conn, id, target)?;
            conn.execute("DELETE FROM catalog_position_member WHERE id=?1", [id])?;
            changes.0.insert(target);
        } else {
            conn.execute(
                "UPDATE catalog_position_member SET music_id=?2 WHERE id=?1",
                params![id, effective],
            )?;
        }
    }
    changes.finish(conn)
}

// Replacing one description can remove the only conflict on another
// release. Capture the original objects before credits or edges cascade.
fn affected_releases(conn: &Connection, ids: &serde_json::Value) -> Result<BTreeSet<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT m.source_id FROM catalog_source_credit m JOIN catalog_object o ON o.id=m.source_id
          WHERE m.music_id IN (SELECT value FROM json_each(?1)) AND o.kind='release'
         UNION SELECT a.object_id FROM catalog_position_member p
           CROSS JOIN catalog_release_overlap a ON a.member_id=p.id
          WHERE p.music_id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([ids], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(in crate::db::sqlite_store) fn remove(conn: &Connection, ids: &serde_json::Value) -> Result<()> {
    let mut changes = Changes::default();
    let previous = affected_releases(conn, ids)?;
    let mut anchors = Vec::new();
    for row in conn
        .prepare_cached(
            "SELECT id,manual_anchor FROM catalog_position_member WHERE music_id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([ids], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))?
    {
        let (member, manual) = row?;
        changes.before_change(conn, member)?;
        if Some(member) == manual {
            anchors.push(member);
        }
    }
    conn.execute(
        "INSERT INTO changed_positions(music_id)
          SELECT music_id FROM catalog_position_member WHERE music_id IN (SELECT value FROM json_each(?1))
          ON CONFLICT DO NOTHING",
        [ids],
    )?;
    conn.execute(
        "DELETE FROM catalog_position_member WHERE music_id IN (SELECT value FROM json_each(?1))",
        [ids],
    )?;
    for anchor in anchors {
        correction::keep_remainder(conn, anchor, anchor)?;
    }
    grouping::reconcile_batch(conn, BTreeSet::new(), changes.0, previous)
}

/// Confirming bytes only changes automatic grouping if distinct original
/// entries already refer to the same file.
pub(in crate::db::sqlite_store) fn content_changed(conn: &Connection, music: &MusicId) -> Result<()> {
    let ids = conn
        .prepare_cached("SELECT id FROM catalog_position_member WHERE music_id=?1")?
        .query_map([music], |r| r.get(0))?
        .collect::<rusqlite::Result<BTreeSet<i64>>>()?;
    if ids.len() == 1 {
        updates::changed(conn, &[music.clone()].into())?;
    } else if !ids.is_empty() {
        grouping::reconcile(conn, ids)?;
    }
    Ok(())
}
