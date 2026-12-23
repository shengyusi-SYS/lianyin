//! Candidate indexes delimit work. Every pair still has to agree on its own
//! evidence. Sharing a candidate with someone is not a transitive match.
use std::collections::{BTreeMap, BTreeSet};

use super::super::credits;
use super::{Connection, Evidence, MusicId, ResourceSourceBasis, Result, params};

struct Member {
    id: i64,
    music: MusicId,
    position: Option<i64>,
    manual: Option<i64>,
    confirmed: bool,
    publisher: String,
    facts: Evidence,
    basis: ResourceSourceBasis,
    direct: bool,
    edition: Option<i64>,
    indexed: bool,
}

fn neighborhood(conn: &Connection, seed: i64) -> Result<Vec<Member>> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE affected(id) AS (
            SELECT ?1
            UNION
            SELECT n.id FROM affected a CROSS JOIN catalog_position_member p
              CROSS JOIN catalog_position_member n
            WHERE p.id=a.id AND (n.position_id=p.position_id OR n.music_id=p.music_id
               OR n.track_key=p.track_key OR n.tags_key=p.tags_key OR n.manual_anchor=p.manual_anchor)
         )
         SELECT p.id,p.music_id,p.position_id,f.music_id IS NOT NULL,p.evidence,p.issuer,p.manual_anchor,
                p.reference_id=p.music_id,p.edition_id,EXISTS(SELECT 1 FROM catalog_edition_index WHERE id=p.id)
         FROM affected a CROSS JOIN catalog_position_member p
         LEFT JOIN file_content_identity f ON f.music_id=p.music_id WHERE p.id=a.id ORDER BY p.id",
    )?;
    let mut rows = stmt.query([seed])?;
    let mut members = Vec::new();
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(4)?.as_str()?;
        let basis: ResourceSourceBasis = serde_json::from_str(raw)?;
        members.push(Member {
            id: row.get(0)?,
            music: row.get(1)?,
            position: row.get(2)?,
            confirmed: row.get(3)?,
            publisher: row.get(5)?,
            manual: row.get(6)?,
            facts: Evidence::new(&basis),
            basis,
            direct: row.get(7)?,
            edition: row.get(8)?,
            indexed: row.get(9)?,
        });
    }
    Ok(members)
}

impl Member {
    fn same_track(&self, other: &Self) -> bool {
        self.facts.track_key().is_some() && self.facts.track_key() == other.facts.track_key()
    }

    fn same_file(&self, other: &Self) -> bool {
        self.confirmed && self.music == other.music
    }

    fn same_track_or_file(&self, other: &Self) -> bool {
        self.same_track(other) || self.same_file(other)
    }

    fn has_matching_evidence(&self, other: &Self) -> bool {
        self.same_track_or_file(other)
            || (self.facts.tags_key().is_some() && self.facts.tags_key() == other.facts.tags_key())
    }

    fn compatible(&self, other: &Self) -> bool {
        self.facts.compatible(&other.facts, self.publisher == other.publisher)
    }
}

type Group<'a> = Vec<&'a Member>;

/// Join a candidate only when some pair supplies the proof and no member
/// contradicts it. A partially tagged copy cannot hide a known conflict.
fn matches(a: &Group<'_>, b: &Group<'_>, proof: fn(&Member, &Member) -> bool) -> bool {
    a.iter().any(|x| b.iter().any(|y| proof(x, y))) && a.iter().all(|x| b.iter().all(|y| x.compatible(y)))
}

/// Process stronger evidence first. At each step only equal candidate sets
/// can coalesce: for incompatible A and C with a weak B matching either,
/// the sets AB, ABC, BC are distinct. A weaker input cannot split a proven pair.
fn natural_groups<'a>(members: impl Iterator<Item = &'a Member>, respect_splits: bool) -> Vec<Group<'a>> {
    let mut groups: Vec<_> = members.map(|member| vec![member]).collect();
    // A split separates the chosen entry, not its former peers. Respect
    // their side only while the original evidence still supports it.
    // New observations have no side and must match unambiguously.
    let anchors: BTreeMap<_, _> = groups
        .iter()
        .flatten()
        .filter(|_| respect_splits)
        .filter_map(|m| m.manual.map(|id| (id, *m)))
        .collect();
    let side = |m: &&Member| {
        if anchors.len() < 2 {
            return None;
        }
        if let Some(anchor) = m.manual {
            return Some(anchor);
        }
        let anchor = anchors.get(&m.position?)?;
        (m.has_matching_evidence(anchor) && m.compatible(anchor)).then_some(anchor.id)
    };
    // Broaden the evidence at each pass. Dropping earlier matches would
    // turn one side's missing tags into a tie-breaker after a manual split.
    for proof in [
        Member::same_track as fn(&Member, &Member) -> bool,
        Member::same_track_or_file,
        Member::has_matching_evidence,
    ] {
        if groups.len() < 2 {
            break;
        }
        let sides: Vec<_> = groups.iter().map(|g| g.iter().find_map(side)).collect();
        let mut joined = BTreeMap::<_, Group<'a>>::new();
        for (index, group) in groups.iter().enumerate() {
            let candidates = groups
                .iter()
                .enumerate()
                .filter_map(|(i, other)| {
                    let separated = matches!((sides[index], sides[i]), (Some(a), Some(b)) if a != b);
                    (i == index || (!separated && matches(group, other, proof))).then_some(i)
                })
                .collect::<Vec<_>>();
            joined.entry(candidates).or_default().extend_from_slice(group);
        }
        groups = joined.into_values().collect();
    }
    groups
}

/// Only a retained position's own evidence participates in matching. An
/// explicitly attached outlier contributes no votes for other encodings.
/// Another confirmed path to the same file follows the single compatible
/// assignment, unless the bytes also occur at a different possible position.
fn positions(members: &[Member]) -> BTreeMap<i64, i64> {
    let mut positions = BTreeMap::new();
    let pinned: Vec<_> = members.iter().filter_map(|m| m.manual.map(|a| (m, a))).collect();
    for member in members {
        if let Some(anchor) = member.manual {
            if anchor != member.id {
                positions.insert(member.id, anchor);
            }
            continue;
        }
        if member.confirmed {
            let mut copies = pinned
                .iter()
                .filter(|(p, _)| member.same_file(p) && member.compatible(p))
                .map(|(_, a)| *a);
            if let Some(first) = copies.next()
                && copies.all(|a| a == first)
            {
                positions.insert(member.id, first);
            }
        }
    }
    for group in natural_groups(members.iter().filter(|m| !positions.contains_key(&m.id)), true) {
        let anchor = group
            .iter()
            .find_map(|m| m.manual)
            .or_else(|| group.iter().map(|m| m.id).min())
            .expect("nonempty group");
        positions.extend(group.into_iter().map(|m| (m.id, anchor)));
    }
    positions
}

pub(super) fn reconcile(conn: &Connection, dirty: BTreeSet<i64>) -> Result<()> {
    reconcile_batch(conn, BTreeSet::new(), dirty, BTreeSet::new())
}

/// The adopted description owns the original spelling. Another issuer can
/// reference it, or the same second spelling, without creating extra credits.
fn editions(members: &[Member], natural: &BTreeMap<i64, i64>) -> BTreeMap<i64, Option<i64>> {
    let mut by_file = BTreeMap::<_, Vec<_>>::new();
    for m in members {
        by_file.entry(&m.music).or_default().push(m);
    }
    let mut assignments = BTreeMap::new();
    for mut observations in by_file.into_values() {
        observations.sort_by_key(|m| (!m.direct, m.id));
        let primary = observations[0].id;
        let mut descriptions = BTreeMap::new();
        for m in observations {
            // Case and whitespace already compare equally in the search
            // indexes. Keep the spelling in evidence without manufacturing
            // another set of credits from its flattened artist string.
            let key = (natural[&m.id], &m.facts.tags);
            let edition = *descriptions
                .entry(key)
                .or_insert_with(|| (primary != m.id).then_some(m.id));
            assignments.insert(m.id, edition);
        }
    }
    assignments
}

pub(super) fn reconcile_batch(
    conn: &Connection,
    mut pending: BTreeSet<i64>,
    dirty: BTreeSet<i64>,
    mut previous: BTreeSet<String>,
) -> Result<()> {
    pending.extend(&dirty);
    if pending.is_empty() && previous.is_empty() {
        return Ok(());
    }
    let mut update =
        conn.prepare_cached("UPDATE catalog_position_member SET position_id=?2,edition_id=?3 WHERE id=?1")?;
    let mut affected = BTreeSet::new();
    let mut reindex = BTreeSet::new();
    let mut originals = Vec::new();
    while let Some(seed) = pending.pop_first() {
        let members = neighborhood(conn, seed)?;
        let assigned = positions(&members);
        // Manual attachment changes the local row only. It cannot prove
        // that two releases or the singers on them share an identity.
        let independent = members.iter().any(|m| m.manual.is_some()).then(|| {
            let mut natural = BTreeMap::new();
            for group in natural_groups(members.iter(), false) {
                let key = group[0].id;
                natural.extend(group.into_iter().map(|m| (m.id, key)));
            }
            natural
        });
        let natural = independent.as_ref().unwrap_or(&assigned);
        let editions = editions(&members, natural);
        let observed = members.iter().any(|m| dirty.contains(&m.id));
        for m in members {
            pending.remove(&m.id);
            let position = assigned[&m.id];
            let edition = editions[&m.id];
            let changed = m.position != Some(position) || m.edition != edition;
            if changed {
                update.execute(params![m.id, position, edition])?;
            }
            let needs_index = edition == Some(m.id);
            // Before 030 an alternate credit inherited the adopted file's
            // namespace. Rebuild it once even when its spelling is staying.
            if m.indexed != needs_index || (needs_index && (observed || m.edition != edition)) {
                reindex.insert(m.music.clone());
            }
            if observed || changed || m.indexed != needs_index {
                affected.insert(m.music.clone());
            }
            originals.push(credits::Original {
                id: m.id,
                file: m.music,
                edition,
                group: natural[&m.id],
                explicit: m.facts.tags_key().is_some() || m.facts.track_key().is_some(),
                issuer: m.publisher,
                basis: m.basis,
            });
        }
    }
    if !reindex.is_empty() {
        previous.extend(super::affected_releases(conn, &serde_json::to_value(&reindex)?)?);
        super::super::rows::refresh_editions(conn, &reindex)?;
    }
    credits::refresh(conn, &originals, previous, &mut affected)?;
    super::updates::changed(conn, &affected)
}
