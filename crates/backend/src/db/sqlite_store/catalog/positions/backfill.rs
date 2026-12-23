//! Only current rows are read, under the same short transaction as the cursor.
//! There is no replay queue of old metadata or file reads at startup.
use super::*;
use crate::db::sqlite_store::music::{META_COLUMNS_M, row_to_music_meta};
use lianyin_share::structs::music::MusicMeta;

impl SqliteStore {
    pub(crate) fn backfill_positions(&self, limit: usize) -> Result<bool> {
        let mut conn = self.query_connection("backfill_positions")?;
        let tx = conn.transaction()?;
        let Some((last, through)) = tx
            .query_row("SELECT last_row,through_row FROM catalog_position_backfill", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?
        else {
            return Ok(false);
        };
        let page = tx
            .prepare_cached(&format!(
                "SELECT m.rowid,{META_COLUMNS_M} FROM music m
             WHERE m.rowid>?1 AND m.rowid<=?2 ORDER BY m.rowid LIMIT ?3"
            ))?
            .query_map(params![last, through, i64::try_from(limit)?], |r| {
                Ok((r.get::<_, i64>(0)?, row_to_music_meta(r)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut changes = Changes::default();
        let mut existing = BTreeSet::new();
        let mut originals =
            tx.prepare_cached("SELECT id FROM catalog_position_member WHERE music_id=?1 OR reference_id=?1")?;
        for (_, meta) in &page {
            existing.extend(
                originals
                    .query_map([&meta.id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?,
            );
            seed(&tx, &mut changes, meta)?;
        }
        drop(originals);
        grouping::reconcile_batch(&tx, existing, changes.0, BTreeSet::new())?;
        let more = page.len() == limit && page.last().is_some_and(|(id, _)| *id < through);
        if more {
            tx.execute(
                "UPDATE catalog_position_backfill SET last_row=?1",
                [page.last().context("empty position page")?.0],
            )?;
        } else {
            tx.execute("DELETE FROM catalog_position_backfill", [])?;
        }
        tx.commit()?;
        Ok(more)
    }
}

fn seed(conn: &Connection, changes: &mut Changes, meta: &MusicMeta) -> Result<()> {
    let raw = &meta.id;
    let effective = observations::owner(conn, raw)?;
    let adopted = ResourceSourceBasis::from_meta(meta);
    let instances = conn
        .prepare_cached(
            "SELECT r.id,r.source_basis,a.original_music_id,a.source_basis FROM music_resource_instance r
         LEFT JOIN acquired_file_source a ON a.instance_id=r.id AND a.digest=r.content_digest
         WHERE r.music_id=?1 AND r.continuity_pending=0 AND r.source_retired=0
         AND NOT EXISTS(SELECT 1 FROM catalog_position_local p WHERE p.instance_id=r.id)",
        )?
        .query_map([raw], |r| {
            Ok((
                r.get::<_, ResourceInstanceId>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<MusicId>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (instance, source, original, receipt) in instances {
        if let Some(original) = original {
            let basis = receipt
                .as_deref()
                .map(serde_json::from_str::<Option<ResourceSourceBasis>>)
                .transpose()?
                .flatten();
            observations::observe_acquired(changes, conn, instance, &original, basis.as_ref())?;
        } else {
            let basis = restore_basis(source.as_deref(), &adopted)?;
            observations::observe_local(changes, conn, instance, raw, &basis)?;
        }
    }
    let external_rows = conn.prepare_cached(
        "SELECT r.id,r.source_basis FROM external_resource_instance r WHERE r.music_id=?1
         AND r.continuity_pending=0 AND NOT EXISTS (SELECT 1 FROM catalog_position_external p WHERE p.instance_id=r.id)"
    )?
        .query_map([raw], |r| Ok((r.get::<_, ResourceInstanceId>(0)?, r.get::<_, Option<String>>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (instance, source) in external_rows {
        observations::observe_external(changes, conn, instance, &restore_basis(source.as_deref(), &adopted)?)?;
    }
    // A historical adopted description is useful locally, but cannot tell
    // which publisher or playlist selection supplied it.
    if !conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM catalog_position_member WHERE music_id=?1 AND reference_id=?2)
                OR EXISTS(SELECT 1 FROM music_resource_instance r JOIN catalog_position_local l ON l.instance_id=r.id
                          WHERE r.music_id=?2)",
        )?
        .query_row(params![effective, raw], |r| r.get::<_, bool>(0))?
    {
        let origin = CatalogEntryOrigin {
            issuer: "legacy".into(),
            entry: raw.clone(),
            revision: 0,
        };
        changes.observe(conn, raw, &origin, &adopted)?;
    }
    Ok(())
}

fn restore_basis(raw: Option<&str>, adopted: &ResourceSourceBasis) -> Result<ResourceSourceBasis> {
    let Some(raw) = raw else { return Ok(adopted.clone()) };
    let mut basis: ResourceSourceBasis = serde_json::from_str(raw)?;
    // Pre-023 observations lack release credits and dates. Only use fields
    // already adopted for this very release, never another copy's tags.
    if basis.album == adopted.album
        && basis.track_number == adopted.track_number
        && basis.disc_number == adopted.disc_number
    {
        if basis.album_artist.is_empty() {
            basis.album_artist.clone_from(&adopted.album_artist);
        }
        if basis.release_date.is_empty() {
            basis.release_date.clone_from(&adopted.release_date);
        }
        if basis.edition.is_empty() {
            basis.edition.clone_from(&adopted.edition);
        }
        basis.disc_total = basis.disc_total.or(adopted.disc_total);
    }
    Ok(basis)
}
