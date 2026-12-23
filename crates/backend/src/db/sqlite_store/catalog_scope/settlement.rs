//! Subscription membership and its update status commit together.

use crate::db::CatalogLibraryInventory;

use super::*;

fn reconcile_members(
    conn: &Connection,
    library_id: &str,
    endpoint: &str,
    seen: &CatalogLibraryInventory,
) -> Result<bool> {
    // Redirects may appear between pages. Resolve the whole input in one set,
    // while preserving the original error for a genuinely disappeared row.
    let removed = conn
        .prepare_cached(
            "DELETE FROM catalog_position_library WHERE library_id=?1
             AND rowid NOT IN (SELECT value FROM json_each(?2)) RETURNING member_id",
        )?
        .query_map(
            params![library_id, serde_json::to_string(&seen.position_links)?],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !removed.is_empty() {
        super::super::catalog::positions::withdraw(conn, endpoint, &removed)?;
    }
    let seen = serde_json::to_string(&seen.music_ids)?;
    let missing: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM json_each(?1) seen LEFT JOIN music m ON m.id=seen.value WHERE m.id IS NULL)",
        [&seen],
        |r| r.get(0),
    )?;
    ensure!(!missing, "observed catalog disappeared");
    let missing: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM catalog_library_member member LEFT JOIN music m ON m.id=member.music_id WHERE member.library_id=?1 AND m.id IS NULL)", [library_id], |r| r.get(0))?;
    ensure!(!missing, "library member disappeared");
    let changed = conn.execute(
        "WITH seen AS MATERIALIZED (
        SELECT COALESCE(route.effective_id,input.value) AS id FROM json_each(?2) input
        LEFT JOIN music_identity_redirect route ON route.previous_id=input.value
    ) DELETE FROM catalog_library_member WHERE library_id=?1 AND COALESCE(
        (SELECT effective_id FROM music_identity_redirect WHERE previous_id=catalog_library_member.music_id),music_id
    ) NOT IN (SELECT id FROM seen)",
        params![library_id, seen],
    )?;
    if changed != 0 {
        recompute_library_stats(conn, library_id)?;
    }
    Ok(changed != 0 || !removed.is_empty())
}

impl SqliteStore {
    pub(crate) fn settle_catalog_update(&self, source: &ContentSource, view: &CatalogUpdateView) -> Result<()> {
        self.settle_catalog_update_with_inventory(source, view, None)
            .map(|_| ())
    }

    pub(crate) fn settle_catalog_update_with_inventory(
        &self,
        expected: &ContentSource,
        view: &CatalogUpdateView,
        inventory: Option<&CatalogLibraryInventory>,
    ) -> Result<bool> {
        let mut members_changed = false;
        self.update_catalog_source(&view.target, expected, |tx, source| {
            // New Dirty/Deleted or permission publication owns the newer source.
            if source.updated_at != expected.updated_at {
                return Ok(());
            }
            let observed = view.phase == CatalogUpdatePhase::Finished && view.enumeration_complete;
            if observed
                && source.mode == SharedContentMode::Favorited
                && let (CatalogUpdateTarget::Library(id), Some(seen)) = (&view.target, inventory)
            {
                members_changed = reconcile_members(tx, id, &expected.origin_endpoint_id, seen)?;
            }
            let complete = view.phase == CatalogUpdatePhase::Finished
                && view.enumeration_complete
                && view.counts.failed == 0
                && source.updated_at == expected.updated_at
                && (source.mode == SharedContentMode::Cloned
                    || source.subscription_state == SubscriptionState::Subscribed);
            if complete {
                let now = chrono::Utc::now();
                source.content_sync_state = ContentSyncState::Synced;
                source.last_synced = Some(now);
                source.last_successful_sync_at = Some(now);
                source.last_sync_error = None;
                source.next_auto_sync_after = None;
                source.availability_state = AvailabilityState::Reachable;
                source.access_state = FavoriteAccessState::Allowed;
                source.source_state = FavoriteSourceState::Available;
            } else if view.failure == Some(CatalogUpdateFailure::SourceUnavailable) {
                source.content_sync_state = ContentSyncState::SyncFailed;
                source.availability_state = AvailabilityState::SourceOffline;
                source.last_sync_error = Some(SyncErrorKind::SourceOffline);
            } else if view.counts.failed > 0 {
                source.content_sync_state = ContentSyncState::SyncFailed;
                source.last_sync_error = Some(SyncErrorKind::SnapshotFailed);
            } else {
                source.content_sync_state = ContentSyncState::Dirty;
            }
            Ok(())
        })?;
        Ok(members_changed)
    }
}
