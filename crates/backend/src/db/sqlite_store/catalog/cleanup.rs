//! Bounded ordinary cleanup qualifies the whole identity group before mutation.
use super::SqliteStore;
use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::invoke::{CleanupCatalogInvoke, CleanupCatalogReturn};
use rusqlite::{TransactionBehavior, params};

impl SqliteStore {
    pub(crate) fn cleanup_catalog(&self, request: &CleanupCatalogInvoke) -> Result<CleanupCatalogReturn> {
        self.cleanup_catalog_batch(request, true)
    }

    pub(crate) fn cleanup_catalog_batch(
        &self,
        request: &CleanupCatalogInvoke,
        report_intermediate_skipped: bool,
    ) -> Result<CleanupCatalogReturn> {
        ensure!(
            (1..=500).contains(&request.limit),
            "catalog cleanup limit must be between 1 and 500"
        );
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = &request.library_id {
            let local: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM library WHERE id=?1 AND source IS NULL AND NOT EXISTS(SELECT 1 FROM external_library_scope WHERE library_id=?1))",[id],|row|row.get(0))?;
            ensure!(local, "cleanup scope must be a current local library");
        }
        // Each predicate sees every raw member of the flattened redirect group.
        // Query windows and hidden browse mirrors are intentionally absent.
        // A registered, playable cache needs its catalog row until its separate
        // cleanup action releases it. An unregistered preload owns no such row.
        let sql = format!(
            "WITH RECURSIVE selected_scope(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL SELECT l.id FROM library l JOIN selected_scope parent ON l.parent_id=parent.id), groups AS (SELECT id AS root, id AS member FROM catalog_music UNION ALL SELECT effective_id, previous_id FROM music_identity_redirect), eligible AS (SELECT m.id FROM catalog_music m WHERE (?1 IS NULL OR EXISTS(SELECT 1 FROM catalog_library_scope s JOIN groups g ON g.member=s.music_id WHERE g.root=m.id AND s.library_id IN (SELECT id FROM selected_scope))) AND NOT EXISTS(SELECT 1 FROM groups g WHERE g.root=m.id AND (\
          EXISTS(SELECT 1 FROM list_music lm JOIN music_list ml ON ml.id=lm.list_id WHERE lm.music_id=g.member AND ((ml.kind='queue' AND (ml.source_type<>'remote_library_browse_mirror' OR ml.creator<>'')) OR (ml.kind='collection' AND (ml.is_visible=1 OR ml.source_type='explicit')))) OR \
          {} OR \
          EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id=g.member AND r.source_retired=0 AND (r.retention <> 'cache' OR (r.content_digest IS NOT NULL AND r.continuity_pending=0 AND r.availability IN ('unknown','available')))) OR \
          EXISTS(SELECT 1 FROM catalog_library_scope s JOIN library l ON l.id=s.library_id WHERE s.music_id=g.member AND json_extract(l.source,'$.mode')='Favorited' AND COALESCE(json_extract(l.source,'$.subscription_state'),'Subscribed')='Subscribed') OR \
          EXISTS(SELECT 1 FROM external_resource_instance e JOIN external_source_root root ON root.library_id=e.root_id WHERE e.music_id=g.member)\
        ))) SELECT id FROM eligible ORDER BY id LIMIT ?2",
            super::super::music::adoption::CLEANUP_PROTECTED_MEMBER
        );
        let count_sql = sql.replace("SELECT id FROM eligible ORDER BY id LIMIT ?2", "SELECT (SELECT COUNT(*) FROM catalog_music m WHERE (?1 IS NULL OR EXISTS(SELECT 1 FROM catalog_library_scope s JOIN groups g ON g.member=s.music_id WHERE g.root=m.id AND s.library_id IN (SELECT id FROM selected_scope)))) - COUNT(*) FROM eligible");
        let mut roots = tx
            .prepare(&sql)?
            .query_map(params![request.library_id, request.limit + 1], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = roots.len() > request.limit as usize;
        let skipped: i64 = if report_intermediate_skipped || !has_more {
            tx.query_row(&count_sql, params![request.library_id], |row| row.get(0))?
        } else {
            0
        };
        roots.truncate(request.limit as usize);
        let mut result = CleanupCatalogReturn {
            has_more,
            skipped: u64::try_from(skipped)?,
            ..Default::default()
        };
        for root in roots {
            let ids = tx.prepare_cached("SELECT id FROM music WHERE id=?1 UNION SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1")?.query_map([&root],|row|row.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            // Qualification and deletion share one writer transaction. Only now
            // may unprotected browse/query members be removed.
            let json = serde_json::to_value(&ids)?;
            let affected_lists = tx
                .prepare_cached(
                    "SELECT DISTINCT list_id FROM list_music WHERE music_id IN (SELECT value FROM json_each(?1))",
                )?
                .query_map([&json], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            tx.execute(
                "DELETE FROM list_music WHERE music_id IN (SELECT value FROM json_each(?1))",
                [&json],
            )?;
            for list in affected_lists {
                tx.execute(
                    "UPDATE music_list SET music_count=(SELECT COUNT(*) FROM list_music WHERE list_id=?1) WHERE id=?1",
                    [list],
                )?;
            }
            super::super::resource::delete_catalog_records_in_tx(&tx, &ids)?;
            result.deleted += 1;
        }
        tx.commit()?;
        Ok(result)
    }
}
