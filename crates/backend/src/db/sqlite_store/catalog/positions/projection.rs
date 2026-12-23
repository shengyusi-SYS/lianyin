//! Scope is decided before serializing original evidence. A local correction
//! or another path to the same bytes cannot widen an outbound projection.
use super::*;
use lianyin_share::structs::music::MusicMeta;
use std::collections::{HashMap, HashSet};

struct Grant {
    member: i64,
    edition: Option<i64>,
    basis: ResourceSourceBasis,
}

struct GrantedFile {
    file: MusicId,
    sources: Vec<Grant>,
}

pub(in crate::db::sqlite_store) struct Projection(HashMap<MusicId, GrantedFile>);

impl Projection {
    /// One query per bounded page, using the same inherited sharing scope as
    /// the catalog. Only an exact playlist grant can admit its raw reference.
    pub(in crate::db::sqlite_store) fn read(
        conn: &Connection,
        issuer: &str,
        ids: &[MusicId],
        library: Option<&str>,
        lists: &HashSet<MusicId>,
    ) -> Result<Self> {
        let mut result = HashMap::new();
        if ids.is_empty() {
            return Ok(Self(result));
        }
        let mut stmt = conn.prepare_cached(super::super::super::catalog_scope::PUBLIC_POSITION_SOURCES)?;
        let mut rows = stmt.query(params![
            serde_json::to_string(ids)?,
            library,
            serde_json::to_string(lists)?
        ])?;
        while let Some(row) = rows.next()? {
            let id: MusicId = row.get(0)?;
            let author: String = row.get(1)?;
            let mut basis: ResourceSourceBasis = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
            basis.origin = Some(CatalogEntryOrigin {
                issuer: if author.is_empty() { issuer.to_owned() } else { author },
                entry: row.get(2)?,
                revision: u64::try_from(row.get::<_, i64>(3)?)?,
            });
            let grant = match result.entry(id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(GrantedFile {
                    file: row.get(6)?,
                    sources: Vec::new(),
                }),
            };
            grant.sources.push(Grant {
                member: row.get(5)?,
                edition: row.get(7)?,
                basis,
            });
        }
        Ok(Self(result))
    }

    // Exact and library reads display the same granted representative when
    // their scopes agree. No local position decision changes the grant.
    pub(in crate::db::sqlite_store) fn representative(&self, requested: &MusicId, resolved: &MusicId) -> Option<i64> {
        // A legacy display redirect need not point at the granted file.
        let grant = self.0.get(requested).filter(|g| &g.file == resolved)?;
        grant.sources.iter().map(|g| g.member).min()
    }

    pub(in crate::db::sqlite_store) fn apply(&self, requested: &MusicId, meta: &mut MusicMeta) {
        // Keep all origins of the matched description so the receiver can
        // make its own grouping decisions. A file manifest keeps all grants.
        let grants = self.0.get(requested).map_or(&[][..], |file| file.sources.as_slice());
        let selected = meta
            .selection
            .take()
            .map(|s| grants.iter().find(|g| g.member == s.member_id));
        meta.set_shared_position_sources(
            grants
                .iter()
                .filter(|g| selected.is_none_or(|matched| matched.is_some_and(|s| s.edition == g.edition)))
                .map(|g| g.basis.clone())
                .collect(),
        );
    }
    pub(in crate::db::sqlite_store) fn origins(&self, requested: &MusicId) -> HashMap<i64, CatalogEntryOrigin> {
        self.0
            .get(requested)
            .into_iter()
            .flat_map(|g| &g.sources)
            .filter_map(|g| Some((g.member, g.basis.origin.clone()?)))
            .collect()
    }
}

impl SqliteStore {
    /// Public pages contain canonical IDs. Exact reads and submissions use the
    /// requested IDs separately, even when the display was redirected.
    pub(in crate::db::sqlite_store) fn attach_public_facts(
        &self,
        conn: &Connection,
        items: &mut [MusicMeta],
        library: Option<&str>,
    ) -> Result<()> {
        self.attach_resource_facts_in_conn(conn, items)?;
        let ids = items.iter().map(|item| item.id.clone()).collect::<Vec<_>>();
        let projection = Projection::read(conn, &self.auth_public_key.to_string(), &ids, library, &HashSet::new())?;
        for (id, item) in ids.iter().zip(items) {
            projection.apply(id, item);
        }
        Ok(())
    }
}
