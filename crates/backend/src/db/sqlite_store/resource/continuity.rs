//! One owner for source continuity. Catalog adoption remains a separate transaction step.
use anyhow::{Context, Result};
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::{DirectResourceFact, DirectResourceInstance, FileContentKey, ResourceInstanceId, ResourceSourceBasis},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeMap;

use super::{SqliteStore, resolve_identity_in_conn};
mod local_move;

/// A forwarding endpoint may carry facts from other issuers. Only its own
/// single instance in the requested scope describes that publisher's file.
pub(in crate::db::sqlite_store) fn direct_instance<'a>(
    facts: &'a [DirectResourceFact],
    issuer: &str,
    scope: &MusicId,
) -> Option<&'a DirectResourceInstance> {
    let mut matches = facts
        .iter()
        .filter(|f| f.issuer == issuer && f.scope == *scope && f.permanent_count == 1)
        .filter_map(|f| f.single.as_ref());
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn accepted_facts(conn: &Connection, id: &MusicId) -> Result<Vec<DirectResourceFact>> {
    let rows = conn.prepare_cached("SELECT resource_facts FROM music_source_locator WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND resource_facts IS NOT NULL")?
        .query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut current = BTreeMap::new();
    for row in rows {
        for fact in serde_json::from_str::<Vec<DirectResourceFact>>(&row)? {
            let key = (fact.issuer.clone(), fact.scope.clone());
            let entry = current.entry(key).or_insert_with(|| fact.clone());
            if fact.revision > entry.revision {
                *entry = fact;
            }
        }
    }
    Ok(current.into_values().collect())
}

/// Missing and offline copies count until their owner explicitly removes them.
pub(in crate::db::sqlite_store) fn unique_local_instance(
    conn: &Connection,
    id: &MusicId,
    issuer: &str,
) -> Result<bool> {
    let id = resolve_identity_in_conn(conn, id)?.context("continuity catalog disappeared")?;
    let count: i64 = conn.query_row("SELECT (SELECT COUNT(*) FROM music_resource_instance WHERE retention<>'cache' AND source_retired=0 AND music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1)) + (SELECT COUNT(*) FROM external_resource_instance WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1))", [&id], |r| r.get(0))?;
    if count != 1 {
        return Ok(false);
    }
    let unknown: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM music_source_locator WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND resource_facts IS NULL)", [&id], |r| r.get(0))?;
    Ok(!unknown
        && accepted_facts(conn, &id)?
            .iter()
            .filter(|f| f.issuer != issuer)
            .all(|f| f.permanent_count == 0))
}

pub(in crate::db::sqlite_store) fn withdraw_catalog_key(conn: &Transaction<'_>, id: &MusicId) -> Result<()> {
    let id = resolve_identity_in_conn(conn, id)?.context("continuity catalog disappeared")?;
    conn.execute(
        "UPDATE file_content_identity SET music_id=NULL WHERE music_id=?1",
        [&id],
    )?;
    super::super::catalog::positions::content_changed(conn, &id)?;
    // Acquired files remain independently addressable after their source
    // changes. A detached copy must not take over the old catalog's references
    // while its new version is still awaiting its continuity decision.
    let cached = conn
        .prepare_cached(
            "SELECT r.id FROM music_resource_instance r WHERE r.retention='cache'
         AND r.music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1)
         AND EXISTS(SELECT 1 FROM acquired_file_source a WHERE a.instance_id=r.id
                    AND a.algorithm=r.content_algorithm AND a.digest=r.content_digest)",
        )?
        .query_map([&id], |row| row.get::<_, ResourceInstanceId>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for instance in cached {
        super::identity::detach_changed_resource(conn, instance)?;
    }
    // Preserve the prior detachment rule for historical files without proof.
    conn.execute("UPDATE music_resource_instance SET music_id=NULL WHERE retention='cache' AND music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1)", [&id])?;
    Ok(())
}

pub(super) fn observe_change(
    tx: &Transaction<'_>,
    instance: ResourceInstanceId,
    old_digest: Option<&str>,
    issuer: &str,
) -> Result<()> {
    let id: MusicId = tx.query_row(
        "SELECT music_id FROM music_resource_instance WHERE id=?1",
        [instance],
        |r| r.get(0),
    )?;
    // Save exactly one previous key until metadata resolves the current observation.
    tx.execute("UPDATE music_resource_instance SET continuity_pending=1,continuity_digest=COALESCE(continuity_digest,?2) WHERE id=?1", params![instance,old_digest])?;
    if unique_local_instance(tx, &id, issuer)? {
        withdraw_catalog_key(tx, &id)?;
    }
    tx.execute("UPDATE music SET scrape_status=CASE WHEN scrape_status='in_progress' THEN scrape_status ELSE 'pending' END WHERE id=?1", [&id])?;
    Ok(())
}

pub(super) fn settle_metadata(
    tx: &Transaction<'_>,
    instance: ResourceInstanceId,
    music: &Music,
    issuer: &str,
    redirects: &mut Vec<lianyin_share::structs::resource::MusicIdentityRedirect>,
) -> Result<MusicId> {
    let (id, previous, pending, old_digest, digest): (MusicId, Option<String>, bool, Option<String>, Option<String>) = tx.query_row("SELECT music_id,source_basis,continuity_pending,continuity_digest,content_digest FROM music_resource_instance WHERE id=?1", [instance], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let next = ResourceSourceBasis::from_music(music);
    let previous = previous
        .map(|v| serde_json::from_str::<ResourceSourceBasis>(&v))
        .transpose()?;
    let exact = old_digest.as_ref().zip(digest.as_ref()).is_some_and(|(a, b)| a == b);
    let mut target = id.clone();
    if pending && !exact {
        if unique_local_instance(tx, &id, issuer)? && previous.as_ref().is_none_or(|p| !p.incompatible_with(&next)) {
            withdraw_catalog_key(tx, &id)?;
        } else {
            if let Some(old) = old_digest {
                tx.execute("UPDATE file_content_identity SET music_id=?1 WHERE algorithm='blake3' AND digest=?2 AND music_id IS NULL", params![id,old])?;
            }
            target = super::identity::detach_changed_resource(tx, instance)?;
        }
    }
    tx.execute(
        "UPDATE music_resource_instance SET source_basis=?2,continuity_pending=0,continuity_digest=NULL WHERE id=?1",
        params![instance, serde_json::to_string(&next)?],
    )?;
    super::super::catalog::positions::local(tx, instance, &target, &next)?;
    if let Some(digest) = digest {
        let key = FileContentKey::from_blake3_hex(&digest)?;
        super::identity::adopt_catalog_key_in_tx(tx, &target, &key, redirects)?;
    }
    Ok(target)
}

pub(in crate::db::sqlite_store) fn facts_in_conn(
    conn: &Connection,
    id: &MusicId,
    issuer: &str,
) -> Result<Vec<DirectResourceFact>> {
    let mut facts = accepted_facts(conn, id)?;
    facts.retain(|f| f.issuer != issuer);
    let scopes = conn.prepare_cached("SELECT id,resource_revision FROM music WHERE id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1)")?
        .query_map([id], |r| Ok((r.get::<_,MusicId>(0)?,r.get::<_,i64>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (scope, revision) in scopes {
        let pending: bool = conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE music_id=?1 AND continuity_pending=1) OR EXISTS(SELECT 1 FROM external_resource_instance WHERE music_id=?1 AND continuity_pending=1)")?
            .query_row([&scope], |r| r.get(0))?;
        if pending {
            continue;
        }
        let rows = conn.prepare_cached("SELECT id,observation_revision,content_digest,source_basis FROM music_resource_instance WHERE music_id=?1 AND retention<>'cache' AND source_retired=0 UNION ALL SELECT id,revision,content_digest,source_basis FROM external_resource_instance WHERE music_id=?1")?
            .query_map([&scope], |r| Ok((r.get::<_,ResourceInstanceId>(0)?,r.get::<_,i64>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let single = if rows.len() == 1 {
            let (instance_id, revision, digest, basis) = &rows[0];
            Some(DirectResourceInstance {
                instance_id: *instance_id,
                revision: *revision as u64,
                content_key: digest.as_deref().map(FileContentKey::from_blake3_hex).transpose()?,
                source_basis: basis.as_deref().map(serde_json::from_str).transpose()?,
            })
        } else {
            None
        };
        facts.push(DirectResourceFact {
            issuer: issuer.into(),
            scope,
            revision: revision as u64,
            permanent_count: rows.len() as u64,
            single,
        });
    }
    Ok(facts)
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn music_resource_facts(&self, ids: &[MusicId]) -> Result<BTreeMap<MusicId, Vec<DirectResourceFact>>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("SQLite lock poisoned"))?;
        ids.iter()
            .map(|id| Ok((id.clone(), facts_in_conn(&conn, id, &self.auth_public_key.to_string())?)))
            .collect()
    }
}

impl SqliteStore {
    pub(crate) fn local_move_source_bases(&self, root: &str) -> Result<Vec<(ResourceInstanceId, ResourceSourceBasis)>> {
        let root = root.trim_end_matches('/');
        let rows = {
            let conn = self.query_connection("local_move_source_bases")?;
            conn.prepare_cached(
                "SELECT id, source_basis FROM music_resource_instance \
                 WHERE local_path >= ?1 AND local_path < ?2 AND music_id IS NOT NULL \
                 AND retention='managed' AND source_retired=0 AND source_basis IS NOT NULL",
            )?
            .query_map(params![format!("{root}/"), format!("{root}0")], |row| {
                Ok((row.get::<_, ResourceInstanceId>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.into_iter()
            .map(|(id, basis)| Ok((id, serde_json::from_str(&basis)?)))
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::db::sqlite_store) enum RemoteContinuity {
    Unchanged,
    Continued,
    Separate,
    Stale,
}

type FactScope = (String, MusicId);
type LocatorKey = (String, MusicId);

struct StoredFacts {
    source: LocatorKey,
    column: &'static str,
    facts: Vec<DirectResourceFact>,
}

/// Transaction-local index of the existing locator authority. Load/parse once,
/// advance in input order, then write only changed rows before installing aliases.
#[derive(Default)]
pub(in crate::db::sqlite_store) struct RemoteFactBatch {
    rows: Vec<StoredFacts>,
    by_source: BTreeMap<LocatorKey, usize>,
    by_scope: BTreeMap<FactScope, Vec<usize>>,
    newest: BTreeMap<FactScope, DirectResourceFact>,
    dirty: std::collections::BTreeSet<usize>,
}

impl RemoteFactBatch {
    pub(in crate::db::sqlite_store) fn load(
        conn: &Connection,
        sources: &[(String, MusicId)],
        catalogs: &[MusicId],
        scopes: &[(String, MusicId)],
    ) -> Result<Self> {
        let mut batch = Self::default();
        // Seed from this bounded input and its already-bound catalogs. Expand only
        // their relevant scopes through the derived reverse lookup; never parse
        // unrelated locator JSON while adopting a page.
        let rows = conn
            .prepare(
                "WITH seed(endpoint_id,remote_music_id) AS (
                SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?1)
                UNION
                SELECT l.endpoint_id,l.remote_music_id FROM json_each(?2) c
                JOIN music_source_locator l ON l.music_id=c.value
                UNION
                SELECT l.endpoint_id,l.remote_music_id FROM json_each(?2) c
                JOIN music_identity_redirect r ON r.effective_id=c.value
                JOIN music_source_locator l ON l.music_id=r.previous_id
             ), scopes(issuer,scope) AS (
                SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?3)
                UNION
                SELECT issuer,scope FROM resource_fact_locator
                WHERE (endpoint_id,remote_music_id) IN (
                    SELECT endpoint_id,remote_music_id FROM seed
                )
             ), selected(endpoint_id,remote_music_id) AS (
                SELECT endpoint_id,remote_music_id FROM seed
                UNION
                SELECT endpoint_id,remote_music_id FROM resource_fact_locator
                WHERE (issuer,scope) IN (SELECT issuer,scope FROM scopes)
             )
             SELECT l.endpoint_id,l.remote_music_id,l.resource_facts,l.resource_scope_updates
             FROM music_source_locator l
             WHERE (l.endpoint_id,l.remote_music_id) IN (
                 SELECT endpoint_id,remote_music_id FROM selected
             )",
            )?
            .query_map(
                rusqlite::params![
                    serde_json::to_string(sources)?,
                    serde_json::to_string(catalogs)?,
                    serde_json::to_string(scopes)?,
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, MusicId>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (endpoint, remote, facts, updates) in rows {
            for (column, json) in [("resource_facts", facts), ("resource_scope_updates", updates)] {
                let Some(json) = json else { continue };
                let facts: Vec<DirectResourceFact> = serde_json::from_str(&json)?;
                let index = batch.rows.len();
                let source = (endpoint.clone(), remote.clone());
                if column == "resource_facts" {
                    batch.by_source.insert(source.clone(), index);
                }
                for fact in &facts {
                    let key = (fact.issuer.clone(), fact.scope.clone());
                    batch.by_scope.entry(key.clone()).or_default().push(index);
                    if batch.newest.get(&key).is_none_or(|old| old.revision < fact.revision) {
                        batch.newest.insert(key, fact.clone());
                    }
                }
                batch.rows.push(StoredFacts { source, column, facts });
            }
        }
        Ok(batch)
    }

    pub(in crate::db::sqlite_store) fn accept(
        &mut self,
        incoming: &[DirectResourceFact],
        issuer: &str,
    ) -> Vec<DirectResourceFact> {
        let mut accepted = Vec::new();
        for fact in incoming {
            if fact.issuer == issuer || (fact.permanent_count == 1) != fact.single.is_some() {
                continue;
            }
            let key = (fact.issuer.clone(), fact.scope.clone());
            let current = self.newest.entry(key.clone()).or_insert_with(|| fact.clone());
            if fact.revision > current.revision {
                *current = fact.clone();
            }
            let current = current.clone();
            accepted.push(current.clone());
            if let Some(indices) = self.by_scope.get(&key) {
                for &index in indices {
                    let row = &mut self.rows[index];
                    for saved in &mut row.facts {
                        if saved.issuer == key.0 && saved.scope == key.1 && *saved != current {
                            *saved = current.clone();
                            self.dirty.insert(index);
                        }
                    }
                }
            }
        }
        accepted
    }

    fn for_source(&self, source: &lianyin_share::structs::sharing::RemoteSource) -> &[DirectResourceFact] {
        self.by_source
            .get(&(source.endpoint_id.clone(), source.remote_id.clone()))
            .map(|index| self.rows[*index].facts.as_slice())
            .unwrap_or_default()
    }

    fn for_catalog(&self, conn: &Connection, id: &MusicId) -> Result<Vec<DirectResourceFact>> {
        let sources = conn.prepare("SELECT endpoint_id,remote_music_id FROM music_source_locator WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND resource_facts IS NOT NULL")?
            .query_map([id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,MusicId>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut facts = BTreeMap::<FactScope, DirectResourceFact>::new();
        for source in sources {
            if let Some(index) = self.by_source.get(&source) {
                for fact in &self.rows[*index].facts {
                    let key = (fact.issuer.clone(), fact.scope.clone());
                    if facts.get(&key).is_none_or(|old| old.revision < fact.revision) {
                        facts.insert(key, fact.clone());
                    }
                }
            }
        }
        Ok(facts.into_values().collect())
    }

    pub(in crate::db::sqlite_store) fn current(&self, facts: &[DirectResourceFact]) -> Vec<DirectResourceFact> {
        facts
            .iter()
            .map(|fact| {
                self.newest
                    .get(&(fact.issuer.clone(), fact.scope.clone()))
                    .unwrap_or(fact)
                    .clone()
            })
            .collect()
    }

    pub(in crate::db::sqlite_store) fn flush(&self, conn: &Connection) -> Result<()> {
        for &index in &self.dirty {
            let row = &self.rows[index];
            conn.execute(
                &format!(
                    "UPDATE music_source_locator SET {}=?3 WHERE endpoint_id=?1 AND remote_music_id=?2",
                    row.column
                ),
                params![row.source.0, row.source.1, serde_json::to_string(&row.facts)?],
            )?;
        }
        Ok(())
    }
}

pub(in crate::db::sqlite_store) fn remote_decision(
    conn: &Connection,
    batch: &RemoteFactBatch,
    id: &MusicId,
    source: &lianyin_share::structs::sharing::RemoteSource,
    incoming: &[DirectResourceFact],
    issuer: &str,
    key: Option<&FileContentKey>,
) -> Result<RemoteContinuity> {
    let previous = batch.for_source(source);
    let known = batch.for_catalog(conn, id)?;
    let differs = super::content_key_in_conn(conn, id)?
        .as_ref()
        .zip(key)
        .is_some_and(|(a, b)| a != b)
        || super::remote_locator_key_in_conn(conn, source)?
            .as_ref()
            .zip(key)
            .is_some_and(|(a, b)| a != b);
    let mut changed = None;
    for next in incoming
        .iter()
        .filter(|f| f.issuer != issuer && (f.permanent_count == 1) == f.single.is_some())
    {
        if let Some(current) = known
            .iter()
            .find(|f| f.issuer == next.issuer && f.scope == next.scope && f.revision > next.revision)
        {
            if differs
                || (next.issuer == source.endpoint_id
                    && current
                        .single
                        .as_ref()
                        .and_then(|s| s.content_key.as_ref())
                        .zip(key)
                        .is_some_and(|(a, b)| a != b))
            {
                return Ok(RemoteContinuity::Stale);
            }
            // An old optional companion cannot reject independently current metadata.
            continue;
        }
        // Only the serving owner's direct declaration qualifies this summary's
        // key. Forwarded scopes may already describe a newer generation while
        // another locator still binds the old catalog's independent copy.
        // Older optional facts were handled above using already accepted evidence.
        if next.issuer == source.endpoint_id
            && next
                .single
                .as_ref()
                .and_then(|single| single.content_key.as_ref())
                .zip(key)
                .is_some_and(|(declared, selected)| declared != selected)
        {
            return Ok(RemoteContinuity::Stale);
        }
        if let (Some(old), Some(new)) = (
            previous
                .iter()
                .find(|f| f.issuer == next.issuer && f.scope == next.scope)
                .and_then(|f| f.single.as_ref()),
            next.single.as_ref(),
        ) {
            if old.instance_id == new.instance_id && new.revision > old.revision {
                changed = Some((next.issuer.as_str(), old, new));
            }
        }
    }
    let Some((origin, old, new)) = changed else {
        return Ok(if differs {
            RemoteContinuity::Separate
        } else {
            RemoteContinuity::Unchanged
        });
    };
    if old.content_key.is_some() && old.content_key == new.content_key {
        return Ok(RemoteContinuity::Unchanged);
    }
    if old
        .source_basis
        .as_ref()
        .zip(new.source_basis.as_ref())
        .is_some_and(|(a, b)| a.incompatible_with(b))
    {
        return Ok(RemoteContinuity::Separate);
    }
    let own: i64=conn.query_row("SELECT (SELECT COUNT(*) FROM music_resource_instance WHERE retention<>'cache' AND source_retired=0 AND music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1))+(SELECT COUNT(*) FROM external_resource_instance WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1))",[id],|r|r.get(0))?;
    if own > 0 {
        return Ok(RemoteContinuity::Separate);
    }
    let unknown: bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM music_source_locator WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND resource_facts IS NULL AND NOT(endpoint_id=?2 AND remote_music_id=?3))",params![id,source.endpoint_id,source.remote_id],|r|r.get(0))?;
    if unknown {
        return Ok(RemoteContinuity::Separate);
    }
    let mut merged = BTreeMap::new();
    for fact in known.iter().chain(incoming) {
        let k = (fact.issuer.clone(), fact.scope.clone());
        if merged
            .get(&k)
            .is_none_or(|f: &&DirectResourceFact| f.revision < fact.revision)
        {
            merged.insert(k, fact);
        }
    }
    for fact in merged.values().filter(|f| f.issuer != issuer && f.permanent_count > 0) {
        if fact.permanent_count != 1
            || fact
                .single
                .as_ref()
                .is_none_or(|s| fact.issuer != origin || s.instance_id != new.instance_id)
        {
            return Ok(RemoteContinuity::Separate);
        }
    }
    Ok(RemoteContinuity::Continued)
}

pub(in crate::db::sqlite_store) fn save_remote_facts(
    conn: &Connection,
    source: &lianyin_share::structs::sharing::RemoteSource,
    facts: &[DirectResourceFact],
) -> Result<()> {
    if !facts.is_empty() {
        conn.execute(
            "UPDATE music_source_locator SET resource_facts=?3 WHERE endpoint_id=?1 AND remote_music_id=?2",
            params![source.endpoint_id, source.remote_id, serde_json::to_string(facts)?],
        )?;
    }
    Ok(())
}

pub(in crate::db::sqlite_store) fn remember_previous_scope(
    conn: &Connection,
    table: &str,
    instance: ResourceInstanceId,
) -> Result<()> {
    // Table names are exclusively the two resource owners above, never caller input.
    anyhow::ensure!(
        matches!(table, "music_resource_instance" | "external_resource_instance"),
        "invalid resource owner"
    );
    conn.execute(&format!("UPDATE {table} SET previous_scope=music_id,previous_scope_revision=(SELECT resource_revision FROM music WHERE id={table}.music_id) WHERE id=?1"),[instance])?;
    Ok(())
}

pub(in crate::db::sqlite_store) fn scope_updates_in_conn(
    conn: &Connection,
    id: &MusicId,
    issuer: &str,
) -> Result<Vec<DirectResourceFact>> {
    let scopes=conn.prepare_cached("SELECT previous_scope,previous_scope_revision FROM music_resource_instance WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND previous_scope IS NOT NULL UNION SELECT previous_scope,previous_scope_revision FROM external_resource_instance WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND previous_scope IS NOT NULL")?
        .query_map([id],|r|Ok((r.get::<_,MusicId>(0)?,r.get::<_,i64>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut updates = Vec::new();
    for (scope, revision) in scopes {
        let existing = conn
            .prepare_cached("SELECT resource_revision FROM music WHERE id=?1")?
            .query_row([&scope], |r| r.get::<_, i64>(0))
            .optional()?;
        if existing.is_some() {
            updates.extend(
                facts_in_conn(conn, &scope, issuer)?
                    .into_iter()
                    .filter(|f| f.issuer == issuer && f.scope == scope),
            );
        } else {
            updates.push(DirectResourceFact {
                issuer: issuer.to_owned(),
                scope,
                revision: revision as u64,
                permanent_count: 0,
                single: None,
            });
        }
    }
    let forwarded=conn.prepare_cached("SELECT resource_scope_updates FROM music_source_locator WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1) AND resource_scope_updates IS NOT NULL")?
        .query_map([id],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for json in forwarded {
        updates.extend(
            serde_json::from_str::<Vec<DirectResourceFact>>(&json)?
                .into_iter()
                .filter(|f| f.issuer != issuer),
        );
    }
    Ok(updates)
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn music_resource_scope_updates(
        &self,
        ids: &[MusicId],
    ) -> Result<BTreeMap<MusicId, Vec<DirectResourceFact>>> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("SQLite lock poisoned"))?;
        ids.iter()
            .map(|id| {
                Ok((
                    id.clone(),
                    scope_updates_in_conn(&conn, id, &self.auth_public_key.to_string())?,
                ))
            })
            .collect()
    }

    /// Called inside the bounded public query's existing read snapshot.
    pub(in crate::db::sqlite_store) fn attach_resource_facts_in_conn(
        &self,
        conn: &Connection,
        metas: &mut [lianyin_share::structs::music::MusicMeta],
    ) -> Result<()> {
        let issuer = self.auth_public_key.to_string();
        for meta in metas {
            meta.resource_facts = facts_in_conn(conn, &meta.id, &issuer)?;
            meta.resource_scope_updates = scope_updates_in_conn(conn, &meta.id, &issuer)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn attach_resource_facts(&self, metas: &mut [lianyin_share::structs::music::MusicMeta]) -> Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("SQLite lock poisoned"))?;
        let snapshot = conn.unchecked_transaction()?;
        for meta in metas.iter_mut() {
            meta.content_key = super::content_key_in_conn(&snapshot, &meta.id)?;
        }
        self.attach_resource_facts_in_conn(&snapshot, metas)
    }
}

pub(in crate::db::sqlite_store) fn save_remote_scope_updates(
    conn: &Connection,
    source: &lianyin_share::structs::sharing::RemoteSource,
    updates: &[DirectResourceFact],
) -> Result<()> {
    // Missing optional companions do not withdraw an already accepted correction.
    if updates.is_empty() {
        return Ok(());
    }
    conn.execute(
        "UPDATE music_source_locator SET resource_scope_updates=?3 WHERE endpoint_id=?1 AND remote_music_id=?2",
        params![source.endpoint_id, source.remote_id, serde_json::to_string(updates)?],
    )?;
    Ok(())
}
