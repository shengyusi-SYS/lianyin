//! Reversible, local alignment of observed credits. A source key always
//! identifies the original object. Only the indexed membership can move.
mod releases;

use std::collections::{BTreeMap, BTreeSet};

use super::{Connection, MusicId, Result, ensure, params, positions::normalize};
use lianyin_share::structs::resource::ResourceSourceBasis;

pub(super) struct Original {
    pub id: i64,
    pub file: MusicId,
    pub edition: Option<i64>,
    /// Calculated without manual attachments or object membership.
    pub group: i64,
    pub explicit: bool,
    pub issuer: String,
    pub basis: ResourceSourceBasis,
}

struct Credit {
    row: i64,
    file: MusicId,
    source: String,
    displayed: String,
}

impl Credit {
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            row: r.get(0)?,
            file: r.get(1)?,
            source: r.get(2)?,
            displayed: r.get(3)?,
        })
    }

    fn display(&self, conn: &Connection, target: &str, changed: &mut BTreeSet<MusicId>) -> Result<()> {
        if target == self.displayed {
            return Ok(());
        }
        if target == self.source {
            conn.prepare_cached(
                "DELETE FROM catalog_credit_origin WHERE (object_id,music_id,namespace,role,position) =
                (SELECT object_id,music_id,namespace,role,position FROM catalog_object_member WHERE rowid=?1)",
            )?
            .execute([self.row])?;
        } else if self.displayed == self.source {
            conn.prepare_cached(
                "INSERT INTO catalog_credit_origin
                SELECT object_id,music_id,namespace,role,position,object_id FROM catalog_object_member WHERE rowid=?1",
            )?
            .execute([self.row])?;
        }
        // The composite foreign key follows this update and drops the
        // derivation automatically when the original spelling is replaced.
        conn.prepare_cached("UPDATE catalog_object_member SET object_id=?2 WHERE rowid=?1")?
            .execute(params![self.row, target])?;
        changed.insert(self.file.clone());
        Ok(())
    }
}

/// Prefer a shared authoritative identity, then a stable scoped key. Two
/// incompatible ids issued in the same scope must not be joined by a name.
fn representative<'a>(conn: &Connection, ids: &BTreeSet<&'a str>) -> Result<Option<&'a str>> {
    if ids.len() < 2 {
        return Ok(ids.first().copied());
    }
    let mut owners = BTreeMap::new();
    let mut best = None;
    let mut keys =
        conn.prepare_cached("SELECT namespace,evidence_key,reliable FROM catalog_object_key WHERE object_id=?1")?;
    for &id in ids {
        let mut rows = keys.query([id])?;
        while let Some(r) = rows.next()? {
            let namespace: String = r.get(0)?;
            let key: String = r.get(1)?;
            let reliable: bool = r.get(2)?;
            if reliable {
                let (authority, _) = serde_json::from_str::<(String, String)>(&key)?;
                if owners
                    .insert((namespace.clone(), authority), id)
                    .is_some_and(|other| other != id)
                {
                    return Ok(None);
                }
            }
            let rank = (!reliable, namespace != "global:musicbrainz", namespace, key, id);
            if best.as_ref().is_none_or(|b| rank < *b) {
                best = Some(rank);
            }
        }
    }
    Ok(best.map(|(_, _, _, _, id)| id))
}

/// A handle can follow the whole source when all of its credits moved to
/// one destination. Partial matches never redirect the remaining works.
pub(super) fn resolve(conn: &Connection, source: String) -> Result<String> {
    if conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_object_member WHERE object_id=?1)")?
        .query_row([&source], |row| row.get::<_, bool>(0))?
    {
        return Ok(source);
    }
    let targets = conn
        .prepare_cached("SELECT DISTINCT object_id FROM catalog_credit_origin WHERE source_id=?1 LIMIT 2")?
        .query_map([&source], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(targets.len() <= 1, "catalog object split; refresh required");
    Ok(targets.into_iter().next().unwrap_or(source))
}

struct Artist {
    credit: Credit,
    role: String,
    index: i64,
    name: String,
    identified: bool,
}

impl Artist {
    fn key(&self, group: i64) -> (i64, &str, i64, &str) {
        (group, &self.role, self.index, &self.name)
    }
}

#[derive(Default)]
struct Slot<'a> {
    originals: Vec<&'a Original>,
    artists: Vec<Artist>,
    release: Option<(Credit, String)>,
}

fn artists(conn: &Connection, slots: &[Slot<'_>], changed: &mut BTreeSet<MusicId>) -> Result<()> {
    let identified: BTreeSet<_> = slots
        .iter()
        .flat_map(|slot| {
            slot.artists
                .iter()
                .filter(|a| a.identified)
                .map(move |a| a.key(slot.originals[0].group))
        })
        .collect();
    let mut roles = BTreeMap::<_, Vec<&Credit>>::new();
    for slot in slots {
        let group = slot.originals[0].group;
        for artist in &slot.artists {
            let unique = |role: &str| {
                let mut matches = slot.artists.iter().filter(|a| a.role == role && a.name == artist.name);
                let candidate = matches.next()?;
                matches.next().is_none().then_some(candidate)
            };
            if artist.name.is_empty() || unique(&artist.role).is_none() {
                artist.credit.display(conn, &artist.credit.source, changed)?;
                continue;
            }
            // Match each role first. Only a text-only role can follow its
            // unique counterpart, never use a name to unite two known ids.
            let own = artist.key(group);
            let other = if artist.role == "release" { "track" } else { "release" };
            let key = unique(other)
                .map(|a| a.key(group))
                .filter(|peer| !identified.contains(&own) && identified.contains(peer))
                .unwrap_or(own);
            roles.entry(key).or_default().push(&artist.credit);
        }
    }
    for matches in roles.into_values() {
        let sources = matches.iter().map(|c| c.source.as_str()).collect();
        let target = representative(conn, &sources)?;
        for c in matches {
            c.display(conn, target.unwrap_or(&c.source), changed)?;
        }
    }
    Ok(())
}

pub(super) fn refresh(
    conn: &Connection,
    originals: &[Original],
    previous: BTreeSet<String>,
    changed: &mut BTreeSet<MusicId>,
) -> Result<()> {
    let mut slots = BTreeMap::<_, Slot>::new();
    let mut files = BTreeSet::new();
    for original in originals {
        files.insert(&original.file);
        slots
            .entry((original.file.clone(), original.edition))
            .or_default()
            .originals
            .push(original);
    }
    if !files.is_empty() {
        let mut read = conn.prepare_cached(
            "SELECT m.credit_row,m.music_id,m.source_id,m.object_id,m.edition_id,o.kind,m.role,m.position,m.name,
                EXISTS(SELECT 1 FROM catalog_object_key k WHERE k.object_id=m.source_id AND k.reliable=1)
               FROM json_each(?1) f CROSS JOIN catalog_source_credit m ON m.music_id=f.value
               CROSS JOIN catalog_object o ON o.id=m.source_id",
        )?;
        let mut rows = read.query([serde_json::to_string(&files)?])?;
        while let Some(r) = rows.next()? {
            let credit = Credit::read(r)?;
            let Some(slot) = slots.get_mut(&(credit.file.clone(), r.get(4)?)) else {
                continue;
            };
            let name = normalize(r.get_ref(8)?.as_str()?);
            if r.get_ref(5)?.as_str()? == "release" {
                slot.release = Some((credit, name));
            } else {
                slot.artists.push(Artist {
                    credit,
                    role: r.get(6)?,
                    index: r.get(7)?,
                    name,
                    identified: r.get(9)?,
                });
            }
        }
    }
    let slots = slots.into_values().collect::<Vec<_>>();
    artists(conn, &slots, changed)?;
    releases::refresh(conn, &slots, previous, changed)
}
