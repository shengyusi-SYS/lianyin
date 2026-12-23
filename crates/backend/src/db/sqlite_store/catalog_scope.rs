//! Adopted library membership. Physical resource facts remain with instances.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::{
    catalog_metadata::{
        CatalogMetadata, CatalogMetadataDifference, CatalogUpdateDecision, CatalogUpdateFailure, CatalogUpdatePhase,
        CatalogUpdateTarget, CatalogUpdateView,
    },
    music::MusicId,
    request::SharedMusicSummary,
    resource::{CatalogEntryOrigin, ResourceInstanceId},
    sharing::{
        AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState, RemoteSource,
        SharedContentMode, SubscriptionState, SyncErrorKind,
    },
};
use rusqlite::{Connection, OptionalExtension, params};

use super::{SqliteStore, music::adoption, resource};
use crate::db::{CatalogPageCommit, CatalogReviewCommit, CatalogSourceChanged, RemoteMusicLocalizationInput};

// Outer alias `m` is a catalog row. Expand the indexed raw reference direction,
// rather than scanning every resolved relationship for each displayed song.
pub(super) const LIBRARY_CATALOG_SCOPE: &str = "EXISTS(SELECT 1 FROM catalog_library_scope scope WHERE scope.library_id = ?1 \
     AND scope.music_id IN (SELECT m.id UNION ALL \
       SELECT previous_id FROM music_identity_redirect WHERE effective_id = m.id))";

// Keep inherited sharing in one place; batch reads consume canonical rows,
// while exact requests retain both requested and resolved qualification.
macro_rules! public_scope {
    ($tail:literal) => {
        concat!(
            "\
WITH RECURSIVE shared_library_scope(id, shared_seen) AS ( \
    SELECT id, shared FROM library WHERE parent_id IS NULL \
    UNION ALL \
    SELECT child.id, shared_library_scope.shared_seen OR child.shared \
      FROM library child JOIN shared_library_scope ON child.parent_id = shared_library_scope.id \
), \
",
            $tail
        )
    };
}

pub(super) const PUBLIC_SHARED_SCOPE_CTE: &str = public_scope!(
    "catalog_library_resources(music_id, library_id) AS ( \
    SELECT music_id, library_id FROM catalog_library_scope \
    UNION ALL \
    SELECT route.effective_id, scope.library_id \
      FROM catalog_library_scope scope \
      JOIN music_identity_redirect route ON route.previous_id = scope.music_id AND route.basis = 'content' \
), \
public_shared_music_rows(rowid) AS ( \
    SELECT requested.rowid FROM music requested \
      LEFT JOIN music_identity_redirect route ON route.previous_id = requested.id \
     WHERE EXISTS ( \
         SELECT 1 FROM catalog_library_resources scope \
         JOIN shared_library_scope library ON library.id = scope.library_id AND library.shared_seen = 1 \
         WHERE scope.music_id = requested.id \
     ) AND EXISTS ( \
         SELECT 1 FROM catalog_library_resources scope \
         JOIN shared_library_scope library ON library.id = scope.library_id AND library.shared_seen = 1 \
         WHERE scope.music_id = COALESCE(route.effective_id, requested.id) \
     ) \
)"
);

/// Restrict original observations to the caller's actual library or list.
/// Select via the file index, not by expanding a local position or display
/// redirect. A list with an ambiguous old reference grants no sibling tags.
pub(super) const PUBLIC_POSITION_SOURCES: &str = public_scope!(
    "requests(id) AS (SELECT DISTINCT value FROM json_each(?1)),
     entries(id,member_id) AS MATERIALIZED (
       SELECT q.id,p.id FROM requests q LEFT JOIN music_identity_redirect route
         ON route.previous_id=q.id AND route.basis='content'
       CROSS JOIN catalog_position_member p
        WHERE p.music_id=COALESCE(route.effective_id,q.id) AND p.issuer<>'legacy'
          AND (p.music_id=q.id OR p.reference_id=q.id)
     ), allowed(member_id) AS (
       SELECT a.member_id FROM catalog_position_scope a JOIN shared_library_scope l ON l.id=a.library_id
        WHERE a.member_id IN (SELECT member_id FROM entries)
          AND l.shared_seen=1 AND (?2 IS NULL OR a.library_id=?2)
     )
     SELECT e.id,p.issuer,p.original_id,p.revision,p.evidence,p.id,p.music_id,ek.id FROM entries e
       JOIN catalog_position_member p ON p.id=e.member_id
       LEFT JOIN catalog_edition_index ek ON ek.id=COALESCE(p.edition_id,p.id)
      WHERE e.member_id IN allowed OR
         (e.id IN (SELECT value FROM json_each(?3)) AND EXISTS (
              SELECT 1 FROM list_music lm JOIN music_list l ON l.id=lm.list_id
              WHERE lm.music_id=e.id AND lm.position_member_id=p.id
                AND l.kind='collection' AND l.shared AND l.is_visible AND l.source_type='explicit'
                AND l.source_mode IS NULL AND l.source_data IS NULL)) OR
         (p.reference_id=e.id AND e.id IN (SELECT value FROM json_each(?3))
          AND NOT EXISTS (SELECT 1 FROM catalog_position_member sibling
                       WHERE sibling.reference_id=e.id AND sibling.id<>p.id))
      ORDER BY e.id,p.issuer,p.original_id"
);

#[cfg(not(feature = "local-preview"))]
pub(super) use public_scope;

/// Batch catalog scope. The optional parameter is a SQL placeholder supplied
/// by these queries, never user input. Restrict membership before expansion.
/// A public row can carry multiple grants for the same file description.
/// Different files and independently indexed releases keep their own slots.
pub(super) fn public_catalog_scope_cte(library_parameter: Option<&str>) -> String {
    let predicate = library_parameter.map_or_else(|| "1=1".to_owned(), |p| format!("scope.library_id={p}"));
    format!(
        public_scope!(
            "scoped(music_id,member_id,track,raw_music_id) AS NOT MATERIALIZED (
        SELECT COALESCE(route.effective_id,scope.music_id),p.id,COALESCE(ek.id,route.effective_id,scope.music_id),scope.music_id
        FROM catalog_library_entry scope
        JOIN shared_library_scope library ON library.id=scope.library_id AND library.shared_seen=1
        LEFT JOIN music_identity_redirect route ON route.previous_id=scope.music_id AND route.basis='content'
        LEFT JOIN catalog_position_member p ON p.id=scope.member_id AND p.music_id=COALESCE(route.effective_id,scope.music_id)
        LEFT JOIN catalog_edition_index ek ON ek.id=COALESCE(p.edition_id,p.id)
        WHERE {predicate}
    )"
        ),
        predicate = predicate
    )
}

pub(super) fn contains(
    conn: &Connection,
    library_id: &str,
    effective_id: &MusicId,
    exclude_instance: Option<ResourceInstanceId>,
) -> Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM catalog_library_member WHERE library_id = ?1 \
           AND NOT EXISTS(SELECT 1 FROM external_library_scope WHERE library_id=?1) \
           AND music_id IN (SELECT ?2 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id = ?2)) \
         OR EXISTS(SELECT 1 FROM current_local_resource WHERE library_id = ?1 \
           AND (?3 IS NULL OR id <> ?3) AND music_id IN (\
             SELECT ?2 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id = ?2)) \
         OR EXISTS(SELECT 1 FROM current_external_resource WHERE COALESCE(library_id,root_id)=?1 \
           AND music_id IN (SELECT ?2 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?2))",
    )?
    .query_row(params![library_id, effective_id, exclude_instance], |row| row.get(0))
    .map_err(Into::into)
}

pub(super) fn recompute_library_stats(conn: &Connection, library_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE library SET \
           total_size = (SELECT COALESCE(SUM(observed_size), 0) FROM current_local_resource WHERE library_id = ?1) + (SELECT COALESCE(SUM(size),0) FROM current_external_resource WHERE COALESCE(library_id,root_id)=?1) \
         WHERE id = ?1",
        [library_id],
    )?;
    Ok(())
}

fn target_source_in_conn(conn: &Connection, target: &CatalogUpdateTarget) -> Result<Option<ContentSource>> {
    let (sql, id) = match target {
        CatalogUpdateTarget::ZoneExact { .. } => anyhow::bail!("Zone metadata has no catalog subscription"),
        CatalogUpdateTarget::Library(id) => ("SELECT source FROM library WHERE id = ?1", id),
        CatalogUpdateTarget::Musiclist(id) => (
            "SELECT source_data FROM music_list WHERE id = ?1 AND is_visible = 1 AND source_mode = 'Favorited'",
            id,
        ),
    };
    let stored = conn
        .query_row(sql, [id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .flatten();
    stored
        .map(|json| serde_json::from_str(&json).context("invalid catalog source"))
        .transpose()
}

pub(super) fn ensure_target_source(
    conn: &Connection,
    target: &CatalogUpdateTarget,
    expected: &ContentSource,
) -> Result<()> {
    let current = target_source_in_conn(conn, target)?.ok_or(CatalogSourceChanged)?;
    ensure!(
        current.origin_endpoint_id == expected.origin_endpoint_id
            && current.origin_id == expected.origin_id
            && current.mode == expected.mode
            && (current.source_state != FavoriteSourceState::SourceDeleted
                || expected.source_state == FavoriteSourceState::SourceDeleted),
        CatalogSourceChanged
    );
    Ok(())
}

fn admit_library_members(conn: &Connection, library_id: &str, music_ids: &[MusicId]) -> Result<bool> {
    let mut changed = false;
    let mut insert = conn.prepare_cached(
        "INSERT INTO catalog_library_member(library_id,music_id) VALUES(?1,?2) ON CONFLICT DO NOTHING",
    )?;
    for id in music_ids {
        changed |= insert.execute(params![library_id, id])? > 0;
    }
    Ok(changed)
}

mod exact;
mod settlement;

impl SqliteStore {
    fn update_catalog_source(
        &self,
        target: &CatalogUpdateTarget,
        expected: &ContentSource,
        update: impl FnOnce(&Connection, &mut ContentSource) -> Result<()>,
    ) -> Result<()> {
        let mut conn = self.query_connection("update_catalog_source")?;
        let tx = conn.transaction()?;
        ensure_target_source(&tx, target, expected)?;
        let mut current = target_source_in_conn(&tx, target)?.ok_or(CatalogSourceChanged)?;
        update(&tx, &mut current)?;
        let (sql, id) = match target {
            CatalogUpdateTarget::ZoneExact { .. } => anyhow::bail!("Zone metadata has no catalog subscription"),
            CatalogUpdateTarget::Library(id) => ("UPDATE library SET source = ?2 WHERE id = ?1", id),
            CatalogUpdateTarget::Musiclist(id) => ("UPDATE music_list SET source_data = ?2 WHERE id = ?1", id),
        };
        tx.execute(sql, params![id, serde_json::to_string(&current)?])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn set_catalog_subscription_auto_update(
        &self,
        target: &CatalogUpdateTarget,
        enabled: bool,
    ) -> Result<()> {
        let source = self.get_catalog_update_source(target)?.ok_or(CatalogSourceChanged)?;
        self.update_catalog_source(target, &source, |_, source| {
            ensure!(source.mode == SharedContentMode::Favorited, "target is not subscribed");
            source.auto_update = enabled;
            Ok(())
        })
    }

    pub(crate) fn mark_catalog_update_attempt(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
    ) -> Result<()> {
        self.update_catalog_source(target, source, |_, source| {
            source.content_sync_state = ContentSyncState::Dirty;
            source.last_sync_attempt_at = Some(chrono::Utc::now());
            Ok(())
        })
    }

    pub(crate) fn confirm_catalog_subscription(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
    ) -> Result<()> {
        let expected = source;
        self.update_catalog_source(target, source, |_, source| {
            ensure!(source.updated_at == expected.updated_at, CatalogSourceChanged);
            source.subscription_state = SubscriptionState::Subscribed;
            source.availability_state = AvailabilityState::Reachable;
            source.access_state = FavoriteAccessState::Allowed;
            source.source_state = FavoriteSourceState::Available;
            if matches!(
                source.last_sync_error,
                Some(
                    SyncErrorKind::SubscribeFailed
                        | SyncErrorKind::SourceOffline
                        | SyncErrorKind::AccessRevoked
                        | SyncErrorKind::PermissionDenied
                )
            ) {
                source.last_sync_error = None;
            }
            Ok(())
        })
    }

    pub(crate) fn observe_catalog_source_reachable(
        &self,
        target: &CatalogUpdateTarget,
        expected: &ContentSource,
    ) -> Result<()> {
        self.update_catalog_source(target, expected, |_, source| {
            source.availability_state = AvailabilityState::Reachable;
            if source.last_sync_error == Some(SyncErrorKind::SourceOffline) {
                source.last_sync_error = None;
            }
            Ok(())
        })
    }

    pub(crate) fn get_catalog_update_source(&self, target: &CatalogUpdateTarget) -> Result<Option<ContentSource>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        target_source_in_conn(&conn, target)
    }

    /// Alias localization, compatible adoption and membership form one committed
    /// page. A removed/changed relationship rolls back every part of this page.
    /// A retry has no inventory page. Recover the last admitted originals
    /// for this library and locator in one read, without retaining page data.
    pub(crate) fn catalog_retry_origins(
        &self,
        library: &str,
        endpoint: &str,
        ids: &[MusicId],
    ) -> Result<BTreeMap<MusicId, Vec<CatalogEntryOrigin>>> {
        let conn = self.query_connection("catalog_retry_origins")?;
        let mut stmt = conn.prepare_cached(
            "SELECT r.remote_music_id,p.issuer,p.original_id,p.revision
             FROM catalog_position_remote r
             JOIN catalog_position_member p ON p.id=r.member_id
             WHERE r.endpoint_id=?2 AND r.remote_music_id IN (SELECT value FROM json_each(?3))
               AND EXISTS(SELECT 1 FROM catalog_position_library l INDEXED BY idx_position_library_member
                          WHERE l.member_id=p.id AND l.library_id=?1)",
        )?;
        let mut origins = BTreeMap::<_, Vec<_>>::new();
        let mut rows = stmt.query(params![library, endpoint, serde_json::to_string(ids)?])?;
        while let Some(row) = rows.next()? {
            let issuer: String = row.get(1)?;
            origins
                .entry(row.get::<_, MusicId>(0)?)
                .or_default()
                .push(CatalogEntryOrigin {
                    issuer: if issuer.is_empty() {
                        self.auth_public_key.to_string()
                    } else {
                        issuer
                    },
                    entry: row.get(2)?,
                    revision: u64::try_from(row.get::<_, i64>(3)?)?,
                });
        }
        Ok(origins)
    }

    pub(crate) fn prepare_catalog_update_page(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
        summaries: &[SharedMusicSummary],
    ) -> Result<CatalogPageCommit> {
        let library_id = match target {
            CatalogUpdateTarget::Library(id) => Some(id.as_str()),
            _ => None,
        };
        self.prepare_catalog_adoption_page(
            &source.origin_endpoint_id,
            summaries,
            |tx| ensure_target_source(tx, target, source),
            library_id,
        )
    }

    pub(crate) fn decide_catalog_update_page(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
        previews: &[CatalogMetadataDifference],
        decision: &CatalogUpdateDecision,
    ) -> Result<CatalogReviewCommit> {
        self.decide_catalog_adoption_page(&source.origin_endpoint_id, previews, decision, |tx| {
            ensure_target_source(tx, target, source)
        })
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod contention_tests;
