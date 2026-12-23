//! A shared, independently recognized track is the witness, never the
//! displayed release. Recheck the other slots when either side changes.
use super::super::{ensure_object, positions::Evidence};
use super::{BTreeMap, BTreeSet, Connection, Credit, MusicId, Result, Slot, normalize, params, representative};
use lianyin_share::structs::{music::CatalogIdentifierKind, resource::ResourceSourceBasis};

type Ids = BTreeSet<String>;

/// Several observations of the same file may share a single display
/// credit. Keep the other issuer's release key for its remaining tracks.
fn overlaps(conn: &Connection, slots: &[Slot<'_>]) -> Result<BTreeSet<(i64, String)>> {
    let mut confirmed = BTreeMap::<i64, Vec<_>>::new();
    for slot in slots {
        let Some((release, name)) = &slot.release else { continue };
        for original in &slot.originals {
            if original.explicit && !name.is_empty() && *name == normalize(&original.basis.album) {
                confirmed
                    .entry(original.group)
                    .or_default()
                    .push((release, *original, slot.originals.len() > 1));
            }
        }
    }
    let mut result = BTreeSet::new();
    for (anchor, sources) in confirmed {
        if sources.len() < 2 {
            continue;
        }
        let mut ids = Ids::new();
        for (release, original, coalesced) in sources {
            ids.insert(release.source.clone());
            let b = &original.basis;
            if coalesced
                && !matches!(original.issuer.as_str(), "" | "legacy")
                && b.identifiers.iter().any(|id| {
                    id.kind == CatalogIdentifierKind::Release && id.authority == "source" && !id.value.is_empty()
                })
            {
                let key = serde_json::to_string(&(&b.album, [&b.album_artist], &b.edition, &b.release_date))?;
                ids.insert(ensure_object(
                    conn,
                    &format!("remote:{}", original.issuer),
                    "release",
                    &b.identifiers,
                    &key,
                )?);
            }
        }
        if ids.len() > 1 {
            result.extend(ids.into_iter().map(|id| (anchor, id)));
        }
    }
    Ok(result)
}

fn update_overlaps(conn: &Connection, slots: &[Slot<'_>], seeds: &mut Ids) -> Result<()> {
    let members = slots
        .iter()
        .flat_map(|s| s.originals.iter().map(|m| m.id))
        .collect::<Vec<_>>();
    if members.is_empty() {
        return Ok(());
    }
    let old: BTreeSet<_> = conn
        .prepare_cached(
            "SELECT member_id,object_id FROM catalog_release_overlap
             WHERE member_id IN (SELECT value FROM json_each(?1))",
        )?
        .query_map([serde_json::to_string(&members)?], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let next = overlaps(conn, slots)?;
    for (member, source) in old.difference(&next) {
        conn.prepare_cached("DELETE FROM catalog_release_overlap WHERE member_id=?1 AND object_id=?2")?
            .execute(params![member, source])?;
        seeds.insert(source.clone());
    }
    for (member, source) in next.difference(&old) {
        conn.prepare_cached("INSERT INTO catalog_release_overlap(member_id,object_id) VALUES(?1,?2)")?
            .execute(params![member, source])?;
        seeds.insert(source.clone());
    }
    Ok(())
}

/// Old assignments delimit work when an overlap disappears. Only a live
/// witness establishes an edge for the new decision.
fn neighbors(conn: &Connection, mut pending: Ids) -> Result<BTreeMap<String, Ids>> {
    let mut seen = Ids::new();
    let mut edges = BTreeMap::<String, Ids>::new();
    let mut query = conn.prepare_cached(
        "SELECT b.object_id,1 FROM catalog_release_overlap a
           CROSS JOIN catalog_release_overlap b ON b.member_id=a.member_id
          WHERE a.object_id=?1 AND b.object_id<>?1
         UNION SELECT source_id,0 FROM catalog_credit_origin WHERE object_id=?1
         UNION SELECT object_id,0 FROM catalog_credit_origin WHERE source_id=?1",
    )?;
    while let Some(id) = pending.pop_first() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let mut rows = query.query([&id])?;
        while let Some(r) = rows.next()? {
            let other: String = r.get(0)?;
            let active: bool = r.get(1)?;
            if !seen.contains(&other) {
                pending.insert(other.clone());
            }
            let group = edges.entry(id.clone()).or_default();
            if active {
                group.insert(other);
            }
        }
    }
    Ok(edges)
}

#[derive(Default)]
struct Release {
    credits: BTreeMap<i64, Credit>,
    evidence: Vec<Evidence>,
}

fn members(conn: &Connection, ids: impl Iterator<Item = String>) -> Result<BTreeMap<String, Release>> {
    let mut releases = BTreeMap::<String, Release>::new();
    let mut read = conn.prepare_cached(
        "SELECT c.credit_row,c.music_id,c.source_id,c.object_id,p.evidence
           FROM catalog_source_credit c LEFT JOIN catalog_position_member p
             ON p.music_id=c.music_id AND p.edition_id IS c.edition_id
          WHERE c.object_id=?1",
    )?;
    for id in ids {
        let mut rows = read.query([id])?;
        while let Some(row) = rows.next()? {
            let c = Credit::read(row)?;
            let release = releases.entry(c.source.clone()).or_default();
            release.credits.insert(c.row, c);
            if let Some(raw) = row.get::<_, Option<String>>(4)? {
                let basis: ResourceSourceBasis = serde_json::from_str(&raw)?;
                release.evidence.push(Evidence::new(&basis));
            }
        }
    }
    Ok(releases)
}

pub(super) fn refresh(
    conn: &Connection,
    slots: &[Slot<'_>],
    mut seeds: Ids,
    changed: &mut BTreeSet<MusicId>,
) -> Result<()> {
    update_overlaps(conn, slots, &mut seeds)?;
    seeds.extend(
        slots
            .iter()
            .filter_map(|s| s.release.as_ref().map(|(c, _)| c.source.clone())),
    );
    let mut edges = neighbors(conn, seeds)?;
    if edges.is_empty() {
        return Ok(());
    }
    let releases = members(conn, edges.keys().cloned())?;
    while let Some((first, mut pending)) = edges.pop_first() {
        let mut component = Ids::from([first]);
        while let Some(id) = pending.pop_first() {
            if let Some(next) = edges.remove(&id) {
                pending.extend(next);
                component.insert(id);
            }
        }
        let mut target = representative(conn, &component.iter().map(String::as_str).collect())?;
        // No transitive bridge through a third, partially tagged release.
        let mut known: Vec<&Evidence> = Vec::new();
        for release in component.iter().filter_map(|id| releases.get(id)) {
            if !release
                .evidence
                .iter()
                .all(|fact| known.iter().all(|old| old.consistent_release(fact)))
            {
                target = None;
                break;
            }
            known.extend(&release.evidence);
        }
        for id in &component {
            if let Some(release) = releases.get(id) {
                for c in release.credits.values() {
                    c.display(conn, target.unwrap_or(id), changed)?;
                }
            }
        }
    }
    Ok(())
}
