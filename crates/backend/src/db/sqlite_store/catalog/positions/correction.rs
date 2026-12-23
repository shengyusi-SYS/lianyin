//! User decisions are local constraints over entries. Only the position and
//! its chosen anchor can change; labels, ownership and lists stay untouched.
use super::{details::Group, *};
use anyhow::anyhow;
use lianyin_share::structs::invoke::{CatalogEditOutcome, CorrectCatalogPositionInvoke};

fn pin(conn: &Connection, member: i64, anchor: i64) -> Result<()> {
    conn.prepare_cached("UPDATE catalog_position_member SET manual_anchor=?2 WHERE id=?1")?
        .execute(params![member, anchor])?;
    Ok(())
}

/// Moving a group's representative must leave its other members in their
/// own position. Prefer an original peer over a previously attached outlier.
pub(super) fn keep_remainder(conn: &Connection, anchor: i64, moving: i64) -> Result<()> {
    if anchor != moving {
        return pin(conn, anchor, anchor);
    }
    let next: Option<i64> = conn
        .prepare_cached(
            "SELECT id FROM catalog_position_member WHERE position_id=?1 AND id<>?1
           ORDER BY manual_anchor IS NOT NULL, id LIMIT 1",
        )?
        .query_row([moving], |r| r.get(0))
        .optional()?;
    if let Some(next) = next {
        conn.execute(
            "UPDATE catalog_position_member SET position_id=?2,
                    manual_anchor=CASE WHEN manual_anchor=?1 THEN ?2 ELSE manual_anchor END
             WHERE position_id=?1 AND id<>?1",
            params![moving, next],
        )?;
        pin(conn, next, next)?;
    }
    Ok(())
}

/// If an exact-content transaction coalesces observations of the same raw
/// entry, the surviving handle inherits the existing local choice.
pub(super) fn replace(conn: &Connection, old: i64, new: i64) -> Result<()> {
    conn.execute(
        "UPDATE list_music SET position_member_id=?2 WHERE position_member_id=?1",
        params![old, new],
    )?;
    let manual: Option<i64> = conn
        .prepare_cached("SELECT manual_anchor FROM catalog_position_member WHERE id=?1")?
        .query_row([old], |r| r.get(0))?;
    let Some(anchor) = manual else { return Ok(()) };
    conn.execute(
        "UPDATE catalog_position_member SET manual_anchor=COALESCE(NULLIF(manual_anchor,?3),?2) WHERE id=?1",
        params![new, if anchor == old { new } else { anchor }, old],
    )?;
    if old == anchor {
        conn.execute(
            "UPDATE catalog_position_member SET manual_anchor=
            (SELECT manual_anchor FROM catalog_position_member WHERE id=?2) WHERE manual_anchor=?1",
            params![old, new],
        )?;
    }
    Ok(())
}

impl SqliteStore {
    pub(crate) fn correct_catalog_position(&self, edit: CorrectCatalogPositionInvoke) -> Result<CatalogEditOutcome> {
        use CatalogEditOutcome::{Applied, Stale};
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let (source, target) = match edit {
            CorrectCatalogPositionInvoke::Merge { source, target } => (source, Some(target)),
            CorrectCatalogPositionInvoke::Split { source } => (source, None),
        };
        let Some(current) = Group::checked(&tx, &source)? else {
            return Ok(Stale);
        };
        let id = source.member_id;
        let anchor = if let Some(target) = target {
            let Some(destination) = Group::checked(&tx, &target)? else {
                return Ok(Stale);
            };
            if current.anchor == destination.anchor {
                return Ok(Stale);
            }
            destination.anchor
        } else {
            if current.entries.len() < 2 {
                return Ok(Stale);
            }
            id
        };
        let mut changes = Changes::default();
        changes.before_change(&tx, id)?;
        keep_remainder(&tx, current.anchor, id)?;
        if anchor != id {
            pin(&tx, anchor, anchor)?;
        }
        pin(&tx, id, anchor)?;
        changes.finish(&tx)?;
        tx.commit()?;
        Ok(Applied)
    }
}
