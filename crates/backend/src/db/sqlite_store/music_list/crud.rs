use super::helpers::*;
use super::*;
use crate::db::sqlite_store::catalog::rows;
use crate::db::sqlite_store::resource::resolve_identity_in_conn;
use crate::db::{
    DeletedLocalMusiclist, MusiclistDeletePolicy, MusiclistEntryMutationCommit, MusiclistPublicationMutationError,
    MusiclistSubscribeError, MusiclistUserEditCommit, PlaylistImportCandidateSnapshot,
    PlaylistImportDraftCommitOutcome, RemoveQueueEntryOutcome, SetMusicLikedDbResult, musiclist_delete_policy,
};
use lianyin_share::structs::music::TrackSelection;

#[derive(Default)]
struct LikedGroup {
    entries: Vec<String>,
    needs_selection: bool,
}

// SQLite allocates positive member ids. An unbound reference has no
// member to borrow, even when its file is known. The transient confirmation
// covers only the old entries that would be removed, never a saved origin.
const UNBOUND_FAVORITE: i64 = 0;

impl LikedGroup {
    fn action_target(&self, original: Option<TrackSelection>) -> Result<Option<TrackSelection>> {
        if original.is_some() || !self.needs_selection {
            return Ok(original);
        }
        Ok(Some(TrackSelection {
            member_id: UNBOUND_FAVORITE,
            members: serde_json::to_string(&self.entries)?,
        }))
    }
}

const FAVORITED_MUSICLISTS_VISIBLE_SQL: &str =
    "SELECT * FROM music_list WHERE source_mode = 'Favorited' AND is_visible = 1";
const LOCAL_MUSICLISTS_VISIBLE_SQL: &str = "SELECT * FROM music_list \
     WHERE kind = 'collection' \
       AND is_visible = 1 \
       AND source_type = 'explicit' \
       AND source_mode IS NULL \
       AND source_data IS NULL";

impl SqliteStore {
    // ========== MusicList CRUD ==========

    /// 查找匹配来源的 Queue MusicList（按 source_type + source_filter 精确匹配）
    pub fn find_queue_by_source(
        &self,
        source_type: &SourceType,
        source_filter: &serde_json::Value,
    ) -> Result<Option<MusicList>> {
        Ok(self
            .find_queues_by_source(source_type, source_filter)?
            .into_iter()
            .next())
    }

    pub fn find_queues_by_source(
        &self,
        source_type: &SourceType,
        source_filter: &serde_json::Value,
    ) -> Result<Vec<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let filter_str = serde_json::to_string(source_filter)?;
        conn.prepare_cached(
            "SELECT * FROM music_list WHERE kind = 'queue' AND source_type = ? AND source_filter = ? ORDER BY id ASC",
        )?
        .query_map(params![source_type_to_str(source_type), &filter_str], row_to_music_list)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    pub(crate) fn find_zone_source_queue(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        source: &lianyin_share::structs::zone_control::ZoneQueueSource,
    ) -> Result<Option<MusicList>> {
        let (source_type, source_filter) = source.queue_scope(target.host_endpoint_id)?;
        let conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        Self::find_zone_source_queue_in_conn(&conn, &target.zone_id, &source_type, &source_filter)
    }

    pub(in crate::db::sqlite_store) fn find_zone_source_queue_in_conn(
        conn: &Connection,
        zone_id: &str,
        source_type: &SourceType,
        source_filter: &serde_json::Value,
    ) -> Result<Option<MusicList>> {
        conn.query_row(
            "SELECT q.* FROM music_list q JOIN zone_workspace_queue w ON w.queue_id = q.id \
             WHERE w.zone_id = ?1 AND q.kind = 'queue' AND q.is_visible = 1 \
             AND q.source_type = ?2 AND q.source_filter = ?3 \
             AND NOT EXISTS(SELECT 1 FROM zone_workspace_queue other WHERE other.queue_id = q.id AND other.zone_id <> ?1) \
             ORDER BY q.id LIMIT 1",
            params![zone_id, source_type_to_str(source_type), serde_json::to_string(source_filter)?],
            row_to_music_list,
        ).optional().map_err(Into::into)
    }

    pub(in crate::db::sqlite_store) fn bump_baseline_revision_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
    ) -> Result<()> {
        tx.execute(
            "UPDATE music_list SET baseline_revision = baseline_revision + 1 WHERE id = ?1",
            params![list_id],
        )?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn list_is_queue_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
    ) -> Result<bool> {
        let kind: Option<String> = tx
            .query_row("SELECT kind FROM music_list WHERE id = ?1", params![list_id], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(kind.as_deref() == Some("queue"))
    }

    /// 创建 MusicList
    pub fn create_music_list(&self, list: &MusicList) -> Result<()> {
        let started_at = Instant::now();
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::upsert_music_list_row(&tx, list)?;
        if list.kind == ListKind::Queue {
            Self::ensure_queue_working_order_initialized_in_tx(&tx, &list.id)?;
            Self::ensure_queue_sorted_baseline_initialized_in_tx(&tx, &list.id)?;
            Self::ensure_queue_playback_state_initialized_in_tx(&tx, &list.id)?;
        }
        tx.commit()?;
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if list.kind == ListKind::Queue || elapsed_ms > 100 {
            info!(
                list_id = %list.id,
                kind = ?list.kind,
                source_type = ?list.source_type,
                elapsed_ms,
                "sqlite create_music_list completed"
            );
        }
        Ok(())
    }

    pub(crate) fn ensure_music_list_insert_only(&self, list: &MusicList) -> Result<MusicList> {
        let source_filter_json = list.source_filter.as_ref().map(serde_json::to_string).transpose()?;
        let source_data_json = list.source_data.as_ref().map(serde_json::to_string).transpose()?;
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO music_list \
             (id, kind, name, description, note, cover, creator, source_type, source_filter, \
              sort_by, sort_order_dir, baseline_revision, shared, source_mode, source_data, music_count, is_visible) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
             ON CONFLICT(id) DO NOTHING",
            params![
                &list.id,
                kind_to_str(&list.kind),
                &list.name,
                &list.description,
                &list.note,
                &list.cover,
                &list.creator,
                source_type_to_str(&list.source_type),
                &source_filter_json,
                sort_field_to_str(&list.sort_by),
                sort_order_to_str(&list.sort_order),
                list.baseline_revision as i64,
                list.shared,
                &list.source_mode,
                &source_data_json,
                list.music_count,
                list.is_visible,
            ],
        )?;
        let stored = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![&list.id], row_to_music_list)?;
        tx.commit()?;
        Ok(stored)
    }

    /// 在单个事务内创建 MusicList 并写入全部 explicit 曲目
    pub fn create_music_list_tx(&self, list: &MusicList, music_ids: &[MusicId]) -> Result<()> {
        self.create_music_list_tx_inner(list, music_ids, false)
    }

    /// Materialize prepared local content into a Queue or saved Collection.
    /// Membership, orders and per-occurrence sources share the same commit.
    pub(crate) fn install_queue_snapshot(
        &self,
        list: &MusicList,
        content: &lianyin_share::structs::zone_control::ZoneQueueSubmission,
    ) -> Result<()> {
        self.replace_list_submission_tx(list, content, self.auth_public_key)
    }

    pub(crate) fn replace_list_submission_tx(
        &self,
        list: &MusicList,
        content: &lianyin_share::structs::zone_control::ZoneQueueSubmission,
        local_endpoint: lianyin_share::EndpointId,
    ) -> Result<()> {
        self.store_submission_tx(list, content, local_endpoint, None)
    }

    pub(crate) fn store_submission_tx(
        &self,
        list: &MusicList,
        content: &lianyin_share::structs::zone_control::ZoneQueueSubmission,
        local_endpoint: lianyin_share::EndpointId,
        reuse: Option<lianyin_share::structs::zone_control::SourceQueueReusePolicy>,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        let caller = local_endpoint.to_string();
        if let Some(policy) = reuse
            && Self::reuse_queue_in_tx(
                &tx,
                &list.id,
                &caller,
                content.entries.iter().map(|e| &e.music_id),
                &content.entries,
                policy,
            )?
            .is_some()
        {
            tx.execute(
                "UPDATE music_list SET name=?2 WHERE id=?1 AND name<>?2",
                params![list.id, list.name],
            )?;
            tx.commit()?;
            return Ok(());
        }
        let mut localization = None;
        let (music_ids, selections) = self
            .localize_zone_submission_in_tx(&tx, &caller, local_endpoint, content, &mut localization)?
            .map_err(anyhow::Error::new)?;
        Self::upsert_music_list_row(&tx, list)?;
        Self::replace_list_content_and_reset_queue_in_tx(&tx, &list.id, &music_ids)?;
        let entries = Self::default_baseline_entry_ids_in_tx(&tx, &list.id)?;
        Self::write_zone_entry_sources_in_tx(&tx, &caller, &entries, &selections)?;
        tx.commit()?;
        Ok(())
    }

    /// Copy membership, both orders and the entry cursor under one SQLite commit.
    pub(crate) fn copy_queue_tx(
        &self,
        source_queue_id: &str,
        target: &MusicList,
        expected_visible_entry_ids: &[MusicListEntryId],
    ) -> Result<crate::db::QueueCopyCommit> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        anyhow::ensure!(
            Self::list_is_queue_in_tx(&tx, source_queue_id)? && target.kind == ListKind::Queue,
            "queue copy requires source and target queues"
        );
        let source_meta = Self::get_queue_working_order_meta_in_conn(&tx, source_queue_id)?
            .ok_or_else(|| anyhow!("queue working order not initialized: {source_queue_id}"))?;
        let visible_entries =
            Self::query_queue_working_order_tracks_in_conn(&tx, source_queue_id, 0, u32::MAX, Some(&source_meta))?.0;
        anyhow::ensure!(
            visible_entries
                .iter()
                .map(|entry| &entry.entry_id)
                .eq(expected_visible_entry_ids),
            "copy_to_zone_snapshot_stale"
        );
        let copy_state = Self::read_queue_copy_state_in_tx(&tx, source_queue_id)?;
        let source_entries = tx
            .prepare_cached(
                "SELECT entry_id, music_id FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC",
            )?
            .query_map(params![source_queue_id], |row| {
                Ok((row.get::<_, MusicListEntryId>(0)?, row.get::<_, MusicId>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let music_ids = source_entries.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
        Self::upsert_music_list_row(&tx, target)?;
        Self::list_music_replace_all_in_tx(&tx, &target.id, &music_ids)?;
        let target_ids = Self::default_baseline_entry_ids_in_tx(&tx, &target.id)?;
        let entry_id_map: std::collections::HashMap<_, _> = source_entries
            .into_iter()
            .map(|(entry, _)| entry)
            .zip(target_ids)
            .collect();
        Self::copy_list_entry_sources_in_tx(&tx, source_queue_id, &entry_id_map)?;
        Self::install_queue_copy_state_in_tx(&tx, &target.id, &copy_state, &entry_id_map, None)?;
        let playlist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![&target.id], row_to_music_list)?;
        tx.commit()?;
        Ok(crate::db::QueueCopyCommit { playlist, entry_id_map })
    }

    pub(in crate::db::sqlite_store) fn copy_list_entry_sources_in_tx(
        tx: &rusqlite::Transaction<'_>,
        source_list_id: &str,
        entry_id_map: &std::collections::HashMap<MusicListEntryId, MusicListEntryId>,
    ) -> Result<()> {
        let mut statement = tx.prepare_cached(
            "INSERT INTO zone_queue_entry_sources (entry_id, sources) \
             SELECT ?1, s.sources FROM zone_queue_entry_sources s JOIN list_music lm ON lm.entry_id = s.entry_id \
             WHERE lm.list_id = ?2 AND s.entry_id = ?3",
        )?;
        let mut selection = tx.prepare_cached(
            "UPDATE list_music SET position_member_id=
             (SELECT position_member_id FROM list_music WHERE entry_id=?2 AND list_id=?3)
             WHERE entry_id=?1",
        )?;
        for (old, new) in entry_id_map {
            selection.execute(params![new, old, source_list_id])?;
            statement.execute(params![new, source_list_id, old])?;
        }
        Ok(())
    }

    pub(crate) fn create_import_draft_if_candidates_unchanged(
        &self,
        list: &MusicList,
        music_ids: &[MusicId],
        expected: &PlaylistImportCandidateSnapshot,
    ) -> Result<PlaylistImportDraftCommitOutcome> {
        self.create_import_draft_if_candidates_unchanged_inner(list, music_ids, expected, false)
    }

    fn create_import_draft_if_candidates_unchanged_inner(
        &self,
        list: &MusicList,
        music_ids: &[MusicId],
        expected: &PlaylistImportCandidateSnapshot,
        fail_after_upsert: bool,
    ) -> Result<PlaylistImportDraftCommitOutcome> {
        if list.kind != ListKind::Collection || list.source_type != SourceType::Explicit || list.is_visible {
            anyhow::bail!("playlist import draft must be a hidden explicit collection");
        }

        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let current = Self::playlist_import_candidate_snapshot_in_conn(&tx)?;
        if current != *expected {
            return Ok(PlaylistImportDraftCommitOutcome::CandidateSnapshotChanged);
        }
        Self::upsert_music_list_row(&tx, list)?;
        if fail_after_upsert {
            let first_music_id = music_ids
                .first()
                .ok_or_else(|| anyhow!("playlist import failure injection requires one member"))?;
            tx.execute(
                "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) VALUES (?1, ?2, ?3, ?4)",
                params![MusicListEntryId::new(), &list.id, first_music_id, 1024_i64],
            )?;
            anyhow::bail!("injected playlist import member write failure after first member");
        }
        Self::list_music_replace_all_in_tx(&tx, &list.id, music_ids)?;
        tx.commit()?;
        Ok(PlaylistImportDraftCommitOutcome::Created)
    }

    #[cfg(test)]
    pub(crate) fn create_import_draft_if_candidates_unchanged_fail_after_upsert(
        &self,
        list: &MusicList,
        music_ids: &[MusicId],
        expected: &PlaylistImportCandidateSnapshot,
    ) -> Result<PlaylistImportDraftCommitOutcome> {
        self.create_import_draft_if_candidates_unchanged_inner(list, music_ids, expected, true)
    }

    #[cfg(test)]
    pub fn upsert_remote_musiclist_snapshot_tx(&self, list: &MusicList, music_ids: &[MusicId]) -> Result<()> {
        self.store_snapshot(list, &music_ids.iter().map(|id| (id.clone(), None)).collect::<Vec<_>>())
    }

    pub(crate) fn store_snapshot(
        &self,
        list: &MusicList,
        tracks: &[(MusicId, Option<CatalogEntryOrigin>)],
    ) -> Result<()> {
        if list.source_type != SourceType::RemoteMusiclistSnapshot {
            anyhow::ensure!(
                list.kind == ListKind::Collection && list.source_type == SourceType::Explicit,
                "invalid snapshot type"
            );
            let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
            let tx = conn.transaction()?;
            Self::upsert_music_list_row(&tx, list)?;
            self.replace_snapshot_entries(&tx, &list.id, tracks)?;
            Self::refresh_musiclist_revision_in_conn(&tx, &list.id)?;
            return Ok(tx.commit()?);
        }
        if list.kind != ListKind::Collection
            || list.source_type != SourceType::RemoteMusiclistSnapshot
            || list.shared
            || list.source_mode.is_some()
            || list.source_data.is_some()
        {
            anyhow::bail!(
                "upsert_remote_musiclist_snapshot_tx requires a hidden non-favorited RemoteMusiclistSnapshot collection"
            );
        }

        let mut snapshot = list.clone();
        snapshot.is_visible = false;
        snapshot.music_count = tracks.len() as i64;
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        if let Some(existing) = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![&snapshot.id], row_to_music_list)
            .optional()?
        {
            if existing.source_type != SourceType::RemoteMusiclistSnapshot {
                anyhow::bail!("remote musiclist snapshot id is owned by another source type");
            }
            if remote_musiclist_snapshot_identity(&existing)? != remote_musiclist_snapshot_identity(&snapshot)? {
                anyhow::bail!("remote musiclist snapshot id is owned by another source identity");
            }
        } else {
            remote_musiclist_snapshot_identity(&snapshot)?;
        }
        Self::upsert_music_list_row(&tx, &snapshot)?;
        tx.execute(
            "UPDATE music_list SET is_visible = 0 WHERE id = ?1",
            params![&snapshot.id],
        )?;
        self.replace_snapshot_entries(&tx, &snapshot.id, tracks)?;
        tx.commit()?;
        Ok(())
    }

    pub fn replace_favorited_musiclist_snapshot_tx(&self, input: &FavoritedMusiclistSnapshotInput) -> Result<()> {
        if input.musiclist.source_mode.as_deref() != Some("Favorited") {
            anyhow::bail!("replace_favorited_musiclist_snapshot_tx requires source_mode = Favorited");
        }

        let mut musiclist = input.musiclist.clone();
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let current_note = tx
            .query_row(
                "SELECT note FROM music_list WHERE id = ?1 AND is_visible = 1",
                params![&musiclist.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        musiclist.note = current_note.unwrap_or_default();
        musiclist.music_count = input.tracks.len() as i64;
        Self::upsert_music_list_row(&tx, &musiclist)?;
        self.replace_snapshot_entries(&tx, &musiclist.id, &input.tracks)?;
        tx.commit()?;
        Ok(())
    }

    pub fn replace_favorited_musiclist_snapshot_guarded_tx(
        &self,
        persist: &GuardedFavoriteSnapshotPersist,
    ) -> Result<ContentSource> {
        if persist.input.musiclist.source_mode.as_deref() != Some("Favorited") {
            anyhow::bail!("replace_favorited_musiclist_snapshot_guarded_tx requires source_mode = Favorited");
        }
        let input_source = persist
            .input
            .musiclist
            .source_data
            .clone()
            .filter(|source| source.mode == SharedContentMode::Favorited)
            .ok_or_else(|| anyhow!("replace_favorited_musiclist_snapshot_guarded_tx requires favorited source_data"))?;

        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let current_musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![&persist.input.musiclist.id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("replace_favorited_musiclist_snapshot_guarded_tx requires existing musiclist"))?;
        let current_source = current_musiclist
            .source_data
            .as_ref()
            .filter(|source| source.mode == SharedContentMode::Favorited)
            .ok_or_else(|| {
                anyhow!("replace_favorited_musiclist_snapshot_guarded_tx requires current favorited source_data")
            })?;
        let persisted_source =
            Self::merge_guarded_favorited_source(current_source, input_source, &persist.attempt_baseline_source);
        let mut musiclist = persist.input.musiclist.clone();
        musiclist.source_mode = Some("Favorited".to_string());
        musiclist.source_data = Some(persisted_source.clone());
        musiclist.note = current_musiclist.note;
        musiclist.music_count = persist.input.tracks.len() as i64;

        Self::update_music_list_row(&tx, &musiclist)?;
        self.replace_snapshot_entries(&tx, &musiclist.id, &persist.input.tracks)?;
        tx.commit()?;
        Ok(persisted_source)
    }

    pub fn update_favorited_musiclist_source_guarded(
        &self,
        list: &MusicList,
        attempt_baseline_source: &ContentSource,
    ) -> Result<ContentSource> {
        if list.source_mode.as_deref() != Some("Favorited") {
            anyhow::bail!("update_favorited_musiclist_source_guarded requires source_mode = Favorited");
        }
        let input_source = list
            .source_data
            .clone()
            .filter(|source| source.mode == SharedContentMode::Favorited)
            .ok_or_else(|| anyhow!("update_favorited_musiclist_source_guarded requires favorited source_data"))?;

        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let current_musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![&list.id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("update_favorited_musiclist_source_guarded requires existing musiclist"))?;
        let current_source = current_musiclist
            .source_data
            .as_ref()
            .filter(|source| source.mode == SharedContentMode::Favorited)
            .ok_or_else(|| {
                anyhow!("update_favorited_musiclist_source_guarded requires current favorited source_data")
            })?;
        let persisted_source =
            Self::merge_guarded_favorited_source(current_source, input_source, attempt_baseline_source);
        let source_data_json = serde_json::to_string(&persisted_source)?;
        let affected = tx.execute(
            "UPDATE music_list SET source_mode = ?2, source_data = ?3 WHERE id = ?1 AND is_visible = 1",
            params![&list.id, "Favorited", &source_data_json],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {}", list.id);
        }
        tx.commit()?;
        Ok(persisted_source)
    }

    pub fn apply_favorited_musiclist_notification_guarded(
        &self,
        list_id: &str,
        sender_id: &str,
        content_id: &str,
        mark_source_deleted: bool,
        updated_at: DateTime<Utc>,
    ) -> Result<Option<ContentSource>> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let Some(current_musiclist) = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
        else {
            return Ok(None);
        };
        let Some(current_source) = current_musiclist
            .source_data
            .as_ref()
            .filter(|source| source.mode == SharedContentMode::Favorited)
        else {
            return Ok(None);
        };
        if current_source.origin_id != content_id || current_source.origin_endpoint_id != sender_id {
            return Ok(None);
        }
        if updated_at < current_source.updated_at {
            return Ok(None);
        }

        let mut persisted_source = current_source.clone();
        persisted_source.content_sync_state = ContentSyncState::Dirty;
        persisted_source.updated_at = updated_at;
        if mark_source_deleted {
            persisted_source.source_state = FavoriteSourceState::SourceDeleted;
        }
        let source_data_json = serde_json::to_string(&persisted_source)?;
        let affected = tx.execute(
            "UPDATE music_list SET source_mode = ?2, source_data = ?3 WHERE id = ?1 AND is_visible = 1",
            params![list_id, "Favorited", &source_data_json],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {}", list_id);
        }
        tx.commit()?;
        Ok(Some(persisted_source))
    }

    fn merge_guarded_favorited_source(
        current_source: &ContentSource,
        mut input_source: ContentSource,
        attempt_baseline_source: &ContentSource,
    ) -> ContentSource {
        // This is a local preference, never part of an in-flight remote result.
        input_source.auto_update = current_source.auto_update;
        let has_newer_dirty = current_source.content_sync_state == ContentSyncState::Dirty
            && (attempt_baseline_source.content_sync_state != ContentSyncState::Dirty
                || current_source.updated_at != attempt_baseline_source.updated_at);
        let has_newer_source_deleted = current_source.source_state == FavoriteSourceState::SourceDeleted
            && (attempt_baseline_source.source_state != FavoriteSourceState::SourceDeleted
                || current_source.updated_at != attempt_baseline_source.updated_at);
        if !has_newer_dirty && !has_newer_source_deleted {
            return input_source;
        }

        if has_newer_dirty {
            input_source.content_sync_state = ContentSyncState::Dirty;
        }
        if has_newer_source_deleted {
            input_source.source_state = FavoriteSourceState::SourceDeleted;
        }
        input_source.updated_at = current_source.updated_at;
        input_source.last_successful_sync_at = None;
        input_source
    }

    fn create_music_list_tx_inner(
        &self,
        list: &MusicList,
        music_ids: &[MusicId],
        fail_after_upsert: bool,
    ) -> Result<()> {
        let started_at = Instant::now();
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::upsert_music_list_row(&tx, list)?;
        if fail_after_upsert {
            anyhow::bail!("injected failure after musiclist upsert");
        }
        Self::replace_music_list_entries_in_tx(&tx, list, music_ids)?;
        tx.commit()?;
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if music_ids.len() >= 500 || elapsed_ms > 100 {
            if elapsed_ms > 500 {
                warn!(
                    list_id = %list.id,
                    kind = ?list.kind,
                    source_type = ?list.source_type,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite create_music_list_tx completed slowly"
                );
            } else {
                info!(
                    list_id = %list.id,
                    kind = ?list.kind,
                    source_type = ?list.source_type,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite create_music_list_tx completed"
                );
            }
        }
        Ok(())
    }

    /// 获取单个 MusicList
    pub fn get_music_list(&self, list_id: &str) -> Result<Option<MusicList>> {
        self.get_music_list_visible(list_id)
    }

    /// 获取播放入口允许读取的 MusicList。
    ///
    /// 普通可见列表沿用原有读取语义；隐藏列表只允许来源身份完整的
    /// `RemoteMusiclistSnapshot` 穿过该窄边界。
    pub fn get_music_list_for_playback(&self, list_id: &str) -> Result<Option<MusicList>> {
        let Some(list) = self.get_music_list_including_hidden(list_id)? else {
            return Ok(None);
        };
        if list.is_visible {
            return Ok(Some(list));
        }
        if list.source_type != SourceType::RemoteMusiclistSnapshot {
            return Ok(None);
        }
        remote_musiclist_snapshot_identity(&list)?;
        Ok(Some(list))
    }

    /// 获取单个可见 MusicList
    pub fn get_music_list_visible(&self, list_id: &str) -> Result<Option<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.prepare_cached("SELECT * FROM music_list WHERE id = ? AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()
            .map_err(Into::into)
    }

    /// 获取单个 MusicList（包含隐藏草稿）
    pub fn get_music_list_including_hidden(&self, list_id: &str) -> Result<Option<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.prepare_cached("SELECT * FROM music_list WHERE id = ?")?
            .query_row(params![list_id], row_to_music_list)
            .optional()
            .map_err(Into::into)
    }

    pub fn get_hidden_import_draft(&self, list_id: &str) -> Result<Option<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.prepare_cached(
            "SELECT * FROM music_list WHERE id = ?1 AND is_visible = 0 AND kind = ?2 AND source_type = ?3",
        )?
        .query_row(
            params![
                list_id,
                kind_to_str(&ListKind::Collection),
                source_type_to_str(&SourceType::Explicit),
            ],
            row_to_music_list,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 获取所有 MusicList（按 kind 过滤）
    pub fn get_music_lists_by_kind(&self, kind: &ListKind) -> Result<Vec<MusicList>> {
        self.get_music_lists_by_kind_visible(kind)
    }

    /// 获取所有可见 MusicList（按 kind 过滤）
    pub fn get_music_lists_by_kind_visible(&self, kind: &ListKind) -> Result<Vec<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached("SELECT * FROM music_list WHERE kind = ? AND is_visible = 1")?;
        let lists = stmt
            .query_map(params![kind_to_str(kind)], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(lists)
    }

    /// 获取所有 MusicList（按 kind 过滤，包含隐藏草稿）
    pub fn get_music_lists_by_kind_including_hidden(&self, kind: &ListKind) -> Result<Vec<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached("SELECT * FROM music_list WHERE kind = ?")?;
        let lists = stmt
            .query_map(params![kind_to_str(kind)], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(lists)
    }

    /// 获取所有收藏的歌单（source_mode = 'Favorited'）
    pub fn get_favorited_music_lists(&self) -> Result<Vec<MusicList>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached(FAVORITED_MUSICLISTS_VISIBLE_SQL)?;
        let lists = stmt
            .query_map([], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(lists)
    }

    pub(super) fn local_list_display(&self, conn: &Connection, mut list: MusicList) -> Result<MusicListDisplayMeta> {
        if self.local_favorites(&list.id) {
            list.music_count = conn
                .prepare_cached("SELECT COUNT(*) FROM catalog_liked_track WHERE list_id=?1")?
                .query_row([&list.id], |r| r.get(0))?;
        }
        resolve_music_list_display_meta_in_conn(conn, list)
    }

    pub fn get_music_list_display_meta(&self, list_id: &str) -> Result<Option<MusicListDisplayMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let music_list = conn
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?;
        music_list
            .map(|music_list| self.local_list_display(&conn, music_list))
            .transpose()
    }

    pub fn get_music_list_display_meta_for_detail(&self, list_id: &str) -> Result<Option<MusicListDisplayMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let music_list = conn
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?;
        let Some(music_list) = music_list else {
            return Ok(None);
        };
        if !musiclist_detail_read_allowed(&music_list)? {
            return Ok(None);
        }
        self.local_list_display(&conn, music_list).map(Some)
    }

    pub(crate) fn get_shared_collection_display_metas(&self) -> Result<Vec<MusicListDisplayMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let music_lists = conn
            .prepare_cached("SELECT * FROM music_list WHERE kind = 'collection' AND is_visible = 1 AND shared = 1")?
            .query_map([], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        music_lists
            .into_iter()
            .filter(MusicList::can_be_shared)
            .map(|music_list| resolve_music_list_display_meta_in_conn(&conn, music_list))
            .collect()
    }

    pub(crate) fn read_shared_musiclist(
        &self,
        id: &str,
        expected_revision: Option<&str>,
    ) -> Result<SharedMusiclistRead> {
        let conn = self.query_connection("read_shared_musiclist")?;
        let snapshot = conn.unchecked_transaction()?;
        let list = snapshot
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1 AND shared = 1")?
            .query_row(params![id], row_to_music_list)
            .optional()?;
        let Some(list) = list.filter(MusicList::can_be_shared) else {
            return Ok(SharedMusiclistRead::Unavailable);
        };
        let revision = Self::get_musiclist_revision_in_conn(&snapshot, id)?;
        if let (Some(expected), Some(revision)) = (expected_revision, revision.as_ref())
            && expected != revision.revision_id
        {
            return Ok(SharedMusiclistRead::RevisionChanged);
        }

        let meta = resolve_music_list_display_meta_in_conn(&snapshot, list)?;
        let mut tracks = Self::list_snapshot_in_conn(&snapshot, id)?;
        let revision_id = if let Some(revision) = revision {
            revision.revision_id
        } else {
            // Older shared lists may not have a persisted revision yet.
            let digest = compute_musiclist_revision_digest(
                &meta.music_list.name,
                &meta.music_list.description,
                &meta.music_list.cover,
                &meta.resolved_cover_hash,
                &meta.music_list.sort_by,
                &meta.music_list.sort_order,
                &tracks,
            )?;
            format!("sha256:{digest}")
        };
        if expected_revision.is_some_and(|expected| expected != revision_id) {
            return Ok(SharedMusiclistRead::RevisionChanged);
        }
        for origin in tracks.iter_mut().filter_map(|track| track.origin.as_mut()) {
            if origin.issuer.is_empty() {
                origin.issuer = self.auth_public_key.to_string();
            }
        }
        Ok(SharedMusiclistRead::Available {
            meta,
            tracks,
            revision_id,
        })
    }

    pub fn get_local_music_list_display_metas(&self) -> Result<Vec<MusicListDisplayMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let music_lists = conn
            .prepare_cached(LOCAL_MUSICLISTS_VISIBLE_SQL)?
            .query_map([], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        music_lists
            .into_iter()
            .map(|music_list| self.local_list_display(&conn, music_list))
            .collect()
    }

    pub fn get_favorited_music_list_display_meta(&self) -> Result<Vec<MusicListDisplayMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let music_lists = conn
            .prepare_cached(FAVORITED_MUSICLISTS_VISIBLE_SQL)?
            .query_map([], row_to_music_list)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        music_lists
            .into_iter()
            .map(|music_list| resolve_music_list_display_meta_in_conn(&conn, music_list))
            .collect()
    }

    fn upsert_musiclist_revision_in_conn(conn: &Connection, record: &MusiclistRevisionRecord) -> Result<()> {
        conn.execute(
            "INSERT INTO musiclist_revision (musiclist_id, revision_id, digest, updated_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(musiclist_id) DO UPDATE SET \
              revision_id = excluded.revision_id, \
              digest = excluded.digest, \
              updated_at = excluded.updated_at",
            params![
                &record.musiclist_id,
                &record.revision_id,
                &record.digest,
                record.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn upsert_musiclist_revision(&self, record: &MusiclistRevisionRecord) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::upsert_musiclist_revision_in_conn(&conn, record)
    }

    pub fn get_musiclist_revision(&self, musiclist_id: &str) -> Result<Option<MusiclistRevisionRecord>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::get_musiclist_revision_in_conn(&conn, musiclist_id)
    }

    fn get_musiclist_revision_in_conn(
        conn: &Connection,
        musiclist_id: &str,
    ) -> Result<Option<MusiclistRevisionRecord>> {
        conn.prepare_cached(
            "SELECT musiclist_id, revision_id, digest, updated_at FROM musiclist_revision WHERE musiclist_id = ?1",
        )?
        .query_row(params![musiclist_id], |row| {
            Ok(MusiclistRevisionRecord {
                musiclist_id: row.get(0)?,
                revision_id: row.get(1)?,
                digest: row.get(2)?,
                updated_at: row.get(3)?,
            })
        })
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_musiclist_revision(&self, musiclist_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::delete_musiclist_revision_in_conn(&conn, musiclist_id)
    }

    fn delete_musiclist_revision_in_conn(conn: &Connection, musiclist_id: &str) -> Result<()> {
        conn.execute(
            "DELETE FROM musiclist_revision WHERE musiclist_id = ?1",
            params![musiclist_id],
        )?;
        Ok(())
    }

    pub(crate) fn refresh_musiclist_revision(
        &self,
        list_id: &str,
    ) -> Result<crate::favorite_sync::revision_store::MusiclistRevisionStatus> {
        use crate::favorite_sync::revision_store::MusiclistRevisionStatus;
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::refresh_musiclist_revision_in_conn(&tx, list_id)?;
        let status = if let Some(record) = Self::get_musiclist_revision_in_conn(&tx, list_id)? {
            MusiclistRevisionStatus::Available(record)
        } else if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_list WHERE id=?1 AND is_visible=1)",
            [list_id],
            |r| r.get::<_, bool>(0),
        )? {
            MusiclistRevisionStatus::NotShareable
        } else {
            MusiclistRevisionStatus::NotFound
        };
        tx.commit()?;
        Ok(status)
    }

    pub(in crate::db::sqlite_store) fn refresh_musiclist_revision_in_conn(
        conn: &Connection,
        musiclist_id: &str,
    ) -> Result<()> {
        let music_list = conn
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![musiclist_id], row_to_music_list)
            .optional()?;
        let Some(music_list) = music_list else {
            return Self::delete_musiclist_revision_in_conn(conn, musiclist_id);
        };
        if !(music_list.kind == ListKind::Collection && music_list.shared && music_list.can_be_shared()) {
            return Self::delete_musiclist_revision_in_conn(conn, musiclist_id);
        }

        let display_meta = resolve_music_list_display_meta_in_conn(conn, music_list)?;
        let tracks = Self::list_snapshot_in_conn(conn, musiclist_id)?;
        let digest = compute_musiclist_revision_digest(
            &display_meta.music_list.name,
            &display_meta.music_list.description,
            &display_meta.music_list.cover,
            &display_meta.resolved_cover_hash,
            &display_meta.music_list.sort_by,
            &display_meta.music_list.sort_order,
            &tracks,
        )?;
        Self::upsert_musiclist_revision_in_conn(
            conn,
            &MusiclistRevisionRecord {
                musiclist_id: display_meta.music_list.id,
                revision_id: format!("sha256:{digest}"),
                digest,
                updated_at: chrono::Utc::now().timestamp_millis(),
            },
        )
    }

    fn update_music_list_row(conn: &Connection, list: &MusicList) -> Result<()> {
        let source_filter_json = list
            .source_filter
            .as_ref()
            .map(|v| serde_json::to_string(v))
            .transpose()?;
        let source_data_json = list
            .source_data
            .as_ref()
            .map(|v| serde_json::to_string(v))
            .transpose()?;

        let affected = conn.execute(
            "UPDATE music_list SET kind = ?2, name = ?3, description = ?4, note = ?5, cover = ?6, creator = ?7, \
             source_type = ?8, source_filter = ?9, sort_by = ?10, sort_order_dir = ?11, \
             shared = ?12, source_mode = ?13, source_data = ?14, music_count = ?15 \
             WHERE id = ?1 AND is_visible = 1",
            params![
                &list.id,
                kind_to_str(&list.kind),
                &list.name,
                &list.description,
                &list.note,
                &list.cover,
                &list.creator,
                source_type_to_str(&list.source_type),
                &source_filter_json,
                sort_field_to_str(&list.sort_by),
                sort_order_to_str(&list.sort_order),
                list.shared,
                &list.source_mode,
                &source_data_json,
                list.music_count,
            ],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {}", list.id);
        }
        Ok(())
    }

    /// 更新 MusicList 元数据（不修改 list_music junction）
    pub fn update_music_list(&self, list: &MusicList) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::update_music_list_row(&conn, list)
    }

    pub fn update_shared_musiclist_and_refresh_revision(&self, list: &MusicList) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let current = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![&list.id], row_to_music_list)
            .optional()?;
        if !current.is_some_and(|musiclist| musiclist.shared && musiclist.can_be_shared()) {
            return Err(MusiclistPublicationMutationError::NotPublic.into());
        }
        let affected = tx.execute(
            "UPDATE music_list
             SET name = ?2, cover = ?3, description = ?4,
                 sort_by = ?5, sort_order_dir = ?6
             WHERE id = ?1 AND is_visible = 1",
            params![
                &list.id,
                &list.name,
                &list.cover,
                &list.description,
                sort_field_to_str(&list.sort_by),
                sort_order_to_str(&list.sort_order),
            ],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {}", list.id);
        }
        Self::refresh_musiclist_revision_in_conn(&tx, &list.id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_musiclist_shared_and_refresh_revision(&self, musiclist_id: &str, shared: bool) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        if shared {
            let current = tx
                .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
                .query_row(params![musiclist_id], row_to_music_list)
                .optional()?;
            if !current.is_some_and(|musiclist| musiclist.can_be_shared()) {
                return Err(MusiclistPublicationMutationError::NotPublic.into());
            }
        }
        let affected = tx.execute(
            "UPDATE music_list SET shared = ?2 WHERE id = ?1 AND is_visible = 1 AND kind = ?3",
            params![musiclist_id, shared, kind_to_str(&ListKind::Collection)],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {musiclist_id}");
        }
        Self::refresh_musiclist_revision_in_conn(&tx, musiclist_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Resolve editable fields against the same row used for publication and revision checks.
    pub(crate) fn update_music_list_user_edit(
        &self,
        list_id: &str,
        edit: impl FnOnce(&MusicList) -> Result<MusicList>,
    ) -> Result<MusiclistUserEditCommit> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let before = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {list_id}"))?;
        if before.kind != ListKind::Collection {
            anyhow::bail!("expected a playlist, got a playback queue");
        }
        let edited = edit(&before)?;
        let public_fields_changed = before.name != edited.name
            || before.cover != edited.cover
            || before.description != edited.description
            || before.sort_by != edited.sort_by
            || before.sort_order != edited.sort_order;
        let affected = tx.execute(
            "UPDATE music_list SET name = ?2, cover = ?3, description = ?4, note = ?5, sort_by = ?6, sort_order_dir = ?7 \
             WHERE id = ?1 AND is_visible = 1",
            params![
                list_id,
                edited.name,
                edited.cover,
                edited.description,
                edited.note,
                sort_field_to_str(&edited.sort_by),
                sort_order_to_str(&edited.sort_order),
            ],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {list_id}");
        }
        if public_fields_changed {
            Self::refresh_musiclist_revision_in_conn(&tx, list_id)?;
        }
        let musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)?;
        tx.commit()?;
        Ok(MusiclistUserEditCommit {
            public_fields_changed,
            musiclist,
        })
    }

    pub fn set_music_list_visibility(&self, list_id: &str, is_visible: bool) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let affected = conn.execute(
            "UPDATE music_list SET is_visible = ?2 WHERE id = ?1",
            params![list_id, is_visible],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {list_id}");
        }
        Ok(())
    }

    pub fn delete_hidden_music_list(&self, list_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let affected = conn.execute(
            "DELETE FROM music_list WHERE id = ?1 AND is_visible = 0",
            params![list_id],
        )?;
        if affected == 0 {
            anyhow::bail!("Hidden MusicList not found: {list_id}");
        }
        Ok(())
    }

    pub fn delete_all_hidden_music_lists(&self) -> Result<usize> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let deleted = conn.execute("DELETE FROM music_list WHERE is_visible = 0", [])?;
        Ok(deleted)
    }

    pub fn promote_hidden_import_draft(&self, list_id: &str, override_name: Option<&str>) -> Result<MusicList> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let override_name = override_name.map(str::trim).filter(|name| !name.is_empty());
        let affected = conn.execute(
            "UPDATE music_list
             SET name = COALESCE(NULLIF(?2, ''), name), is_visible = 1
             WHERE id = ?1 AND is_visible = 0 AND kind = ?3 AND source_type = ?4",
            params![
                list_id,
                override_name,
                kind_to_str(&ListKind::Collection),
                source_type_to_str(&SourceType::Explicit),
            ],
        )?;
        if affected == 0 {
            anyhow::bail!("Hidden import draft not found: {list_id}");
        }

        conn.prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![list_id], row_to_music_list)
            .map_err(Into::into)
    }

    pub fn delete_hidden_import_draft(&self, list_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let affected = conn.execute(
            "DELETE FROM music_list WHERE id = ?1 AND is_visible = 0 AND kind = ?2 AND source_type = ?3",
            params![
                list_id,
                kind_to_str(&ListKind::Collection),
                source_type_to_str(&SourceType::Explicit),
            ],
        )?;
        if affected == 0 {
            anyhow::bail!("Hidden import draft not found: {list_id}");
        }
        Ok(())
    }

    pub fn delete_all_hidden_import_drafts(&self) -> Result<usize> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let deleted = conn.execute(
            "DELETE FROM music_list WHERE is_visible = 0 AND kind = ?1 AND source_type = ?2",
            params![
                kind_to_str(&ListKind::Collection),
                source_type_to_str(&SourceType::Explicit),
            ],
        )?;
        Ok(deleted)
    }

    /// 删除 MusicList（CASCADE 自动清理 list_music）
    pub fn delete_music_list(&self, list_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let affected = conn.execute(
            "DELETE FROM music_list WHERE id = ?1 AND is_visible = 1",
            params![list_id],
        )?;
        if affected == 0 {
            anyhow::bail!("MusicList not found: {list_id}");
        }
        Ok(())
    }

    pub(crate) fn delete_local_musiclist_tx(
        &self,
        list_id: &str,
        default_musiclist_id: &str,
    ) -> Result<DeletedLocalMusiclist> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {list_id}"))?;

        match musiclist_delete_policy(&musiclist, default_musiclist_id) {
            MusiclistDeletePolicy::Allowed => {}
            MusiclistDeletePolicy::DefaultProtected => anyhow::bail!("default_musiclist_delete_forbidden"),
            MusiclistDeletePolicy::FavoritedRequiresUnfavorite => {
                anyhow::bail!("favorited_musiclist_requires_unfavorite")
            }
            MusiclistDeletePolicy::Unsupported => anyhow::bail!("musiclist_delete_unsupported"),
        }

        let mut subscriber_endpoint_ids = tx
            .prepare_cached(
                "SELECT subscriber_endpoint_id FROM content_subscribers \
                 WHERE content_type = 'musiclist' AND content_id = ?1 \
                 ORDER BY subscriber_endpoint_id",
            )?
            .query_map(params![list_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        subscriber_endpoint_ids.dedup();

        tx.execute(
            "DELETE FROM musiclist_revision WHERE musiclist_id = ?1",
            params![list_id],
        )?;
        tx.execute("DELETE FROM list_music WHERE list_id = ?1", params![list_id])?;
        tx.execute(
            "DELETE FROM content_subscribers WHERE content_type = 'musiclist' AND content_id = ?1",
            params![list_id],
        )?;
        let affected = tx.execute("DELETE FROM music_list WHERE id = ?1", params![list_id])?;
        if affected != 1 {
            anyhow::bail!("MusicList not found: {list_id}");
        }
        tx.commit()?;

        Ok(DeletedLocalMusiclist {
            musiclist,
            subscriber_endpoint_ids,
        })
    }

    fn require_visible_queue_in_tx(tx: &rusqlite::Transaction<'_>, list_id: &str) -> Result<MusicList> {
        let musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("Playlist not found: {list_id}"))?;
        if musiclist.kind != ListKind::Queue || !musiclist.is_visible {
            anyhow::bail!("playlist_delete_requires_visible_queue");
        }
        Ok(musiclist)
    }

    #[cfg(test)]
    pub(crate) fn rename_visible_queue(&self, list_id: &str, name: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::rename_visible_queue_in_tx(&tx, list_id, name)?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn rename_visible_queue_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        name: &str,
    ) -> Result<()> {
        Self::require_visible_queue_in_tx(tx, list_id)?;
        tx.execute("UPDATE music_list SET name = ?2 WHERE id = ?1", params![list_id, name])?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn delete_visible_queue_tx(&self, list_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::delete_visible_queue_in_tx(&tx, list_id)?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn delete_visible_queue_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
    ) -> Result<()> {
        Self::require_visible_queue_in_tx(tx, list_id)?;
        let affected = tx.execute("DELETE FROM music_list WHERE id = ?1", params![list_id])?;
        if affected != 1 {
            anyhow::bail!("Playlist not found: {list_id}");
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn remove_visible_queue_entry_tx(
        &self,
        list_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<RemoveQueueEntryOutcome> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let outcome = Self::remove_visible_queue_entry_in_tx(&tx, list_id, entry_id)?;
        tx.commit()?;
        Ok(outcome)
    }

    pub(in crate::db::sqlite_store) fn remove_visible_queue_entry_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<RemoveQueueEntryOutcome> {
        Self::require_visible_queue_in_tx(tx, list_id)?;
        let affected = tx.execute(
            "DELETE FROM list_music WHERE list_id = ?1 AND entry_id = ?2",
            params![list_id, entry_id],
        )?;
        if affected != 1 {
            anyhow::bail!("playlist_track_entry_not_owned");
        }

        let remaining_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM list_music WHERE list_id = ?1",
            params![list_id],
            |row| row.get(0),
        )?;
        if remaining_count == 0 {
            tx.execute("DELETE FROM music_list WHERE id = ?1", params![list_id])?;
            return Ok(RemoveQueueEntryOutcome::QueueDeleted);
        }

        let entry_ids = tx
            .prepare_cached("SELECT entry_id FROM list_music WHERE list_id = ?1 ORDER BY sort_order, entry_id")?
            .query_map(params![list_id], |row| row.get::<_, MusicListEntryId>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (index, entry_id) in entry_ids.iter().enumerate() {
            tx.execute(
                "UPDATE list_music SET sort_order = ?1 WHERE list_id = ?2 AND entry_id = ?3",
                params![((index as i64) + 1) * SORT_ORDER_GAP, list_id, entry_id],
            )?;
        }
        tx.execute(
            "UPDATE music_list SET music_count = ?2 WHERE id = ?1",
            params![list_id, remaining_count],
        )?;
        Self::bump_baseline_revision_in_tx(tx, list_id)?;
        Self::sync_working_order_after_baseline_change_in_tx(tx, list_id)?;
        Self::sync_queue_sorted_baseline_after_membership_change_in_tx(tx, list_id)?;
        Self::sync_queue_playback_state_after_membership_change_in_tx(tx, list_id)?;
        Ok(RemoveQueueEntryOutcome::QueueUpdated { remaining_count })
    }

    pub(crate) fn delete_favorited_musiclist_tx(&self, list_id: &str, expected_source: &ContentSource) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("musiclist not found: {list_id}"))?;
        let is_favorited = musiclist
            .source_data
            .as_ref()
            .is_some_and(|source| source.mode == SharedContentMode::Favorited);
        if !is_favorited {
            anyhow::bail!("musiclist_unfavorite_requires_favorited");
        }
        let stored_source = musiclist
            .source_data
            .as_ref()
            .expect("is_favorited checked source_data");
        if stored_source.origin_endpoint_id != expected_source.origin_endpoint_id
            || stored_source.origin_id != expected_source.origin_id
            || stored_source.mode != expected_source.mode
        {
            anyhow::bail!("musiclist_unfavorite_source_changed");
        }
        tx.execute(
            "DELETE FROM content_subscribers WHERE content_type = 'musiclist' AND content_id = ?1",
            params![list_id],
        )?;
        tx.execute(
            "DELETE FROM musiclist_revision WHERE musiclist_id = ?1",
            params![list_id],
        )?;
        tx.execute("DELETE FROM music_list WHERE id = ?1", params![list_id])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn subscribe_shared_musiclist_tx(
        &self,
        list_id: &str,
        subscriber_endpoint_id: &str,
    ) -> std::result::Result<(), MusiclistSubscribeError> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|error| MusiclistSubscribeError::Storage(format!("Lock error: {error}")))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| MusiclistSubscribeError::Storage(error.to_string()))?;
        let musiclist = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1")
            .and_then(|mut statement| statement.query_row(params![list_id], row_to_music_list).optional())
            .map_err(|error| MusiclistSubscribeError::Storage(error.to_string()))?
            .ok_or(MusiclistSubscribeError::NotSubscribable)?;
        if !musiclist.shared || !musiclist.can_be_shared() {
            return Err(MusiclistSubscribeError::NotSubscribable);
        }
        tx.execute(
            "INSERT OR IGNORE INTO content_subscribers \
             (content_type, content_id, subscriber_endpoint_id, subscribed_at) \
             VALUES ('musiclist', ?1, ?2, ?3)",
            params![list_id, subscriber_endpoint_id, Utc::now().timestamp()],
        )
        .map_err(|error| MusiclistSubscribeError::Storage(error.to_string()))?;
        tx.commit()
            .map_err(|error| MusiclistSubscribeError::Storage(error.to_string()))?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn replace_music_list_entries_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list: &MusicList,
        music_ids: &[MusicId],
    ) -> Result<()> {
        Self::list_music_replace_all_in_tx(tx, &list.id, music_ids)?;
        if list.kind == ListKind::Queue {
            Self::ensure_queue_sorted_baseline_initialized_in_tx(tx, &list.id)?;
            Self::mirror_baseline_to_working_order_in_tx(tx, &list.id, WorkingOrderOrigin::BaselineMirrored)?;
            Self::sync_queue_sorted_baseline_after_membership_change_in_tx(tx, &list.id)?;
            Self::sync_queue_playback_state_after_membership_change_in_tx(tx, &list.id)?;
        }
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn upsert_music_list_row(conn: &Connection, list: &MusicList) -> Result<()> {
        let source_filter_json = list
            .source_filter
            .as_ref()
            .map(|v| serde_json::to_string(v))
            .transpose()?;
        let source_data_json = list
            .source_data
            .as_ref()
            .map(|v| serde_json::to_string(v))
            .transpose()?;

        conn.execute(
            "INSERT INTO music_list \
             (id, kind, name, description, note, cover, creator, source_type, source_filter, \
              sort_by, sort_order_dir, baseline_revision, shared, source_mode, source_data, music_count, is_visible) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
             ON CONFLICT(id) DO UPDATE SET \
              kind = excluded.kind, \
              name = excluded.name, \
              description = excluded.description, \
              note = excluded.note, \
              cover = excluded.cover, \
              creator = excluded.creator, \
              source_type = excluded.source_type, \
              source_filter = excluded.source_filter, \
              sort_by = excluded.sort_by, \
              sort_order_dir = excluded.sort_order_dir, \
              shared = excluded.shared, \
              source_mode = excluded.source_mode, \
              source_data = excluded.source_data, \
              music_count = excluded.music_count",
            params![
                &list.id,
                kind_to_str(&list.kind),
                &list.name,
                &list.description,
                &list.note,
                &list.cover,
                &list.creator,
                source_type_to_str(&list.source_type),
                &source_filter_json,
                sort_field_to_str(&list.sort_by),
                sort_order_to_str(&list.sort_order),
                list.baseline_revision as i64,
                list.shared,
                &list.source_mode,
                &source_data_json,
                list.music_count,
                list.is_visible,
            ],
        )?;
        Ok(())
    }

    pub fn get_list_first_music_id(&self, list_id: &str) -> Result<Option<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.query_row(
            "SELECT music_id FROM list_music WHERE list_id = ? ORDER BY sort_order ASC, entry_id ASC LIMIT 1",
            params![list_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    /// 获取 explicit 列表的所有曲目 ID（按 sort_order、entry_id 稳定排序）
    pub fn get_list_music_ids(&self, list_id: &str) -> Result<Vec<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::list_music_ids_in_conn(&conn, list_id)
    }

    // Publish the original choice for each occurrence, in baseline order.
    // A missing legacy choice stays missing, even if there is a representative.
    fn list_snapshot_in_conn(conn: &Connection, list: &str) -> Result<Vec<RemoteMusicSnapshot>> {
        Ok(conn
            .prepare_cached(
                "SELECT e.music_id,p.issuer,p.original_id,p.revision
              FROM list_music e LEFT JOIN catalog_position_member p
                ON p.id=e.position_member_id AND p.issuer<>'legacy'
             WHERE e.list_id=?1 ORDER BY e.sort_order,e.entry_id",
            )?
            .query_map([list], |r| {
                Ok(RemoteMusicSnapshot {
                    remote_music_id: r.get(0)?,
                    origin: match r.get(1)? {
                        Some(issuer) => Some(CatalogEntryOrigin {
                            issuer,
                            entry: r.get(2)?,
                            revision: r.get::<_, i64>(3)? as u64,
                        }),
                        None => None,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn list_music_ids_in_conn(conn: &Connection, list_id: &str) -> Result<Vec<MusicId>> {
        let mut stmt = conn.prepare_cached(
            "SELECT music_id FROM list_music WHERE list_id = ? ORDER BY sort_order ASC, entry_id ASC",
        )?;
        let ids = stmt
            .query_map(params![list_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    pub(crate) fn get_list_entries(&self, list_id: &str) -> Result<Vec<(MusicListEntryId, MusicId)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.prepare_cached(&format!(
            "SELECT entry_id,music_id FROM {} WHERE list_id=? ORDER BY sort_order,entry_id",
            self.list_view(list_id)
        ))?
        .query_map(params![list_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    pub fn get_list_entry_ids(&self, list_id: &str) -> Result<Vec<MusicListEntryId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached(
            "SELECT entry_id FROM list_music WHERE list_id = ? ORDER BY sort_order ASC, entry_id ASC",
        )?;
        let ids = stmt
            .query_map(params![list_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    // ========== list_music 曲目管理（explicit 类型） ==========

    fn default_musiclist_is_available(conn: &Connection, list_id: &str) -> Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_list
             WHERE id = ?1 AND kind = 'collection' AND source_type = 'explicit'
               AND is_visible = 1 AND source_mode IS NULL AND source_data IS NULL)",
            params![list_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
    }

    fn liked_group(
        conn: &Connection,
        list_id: &str,
        raw: &MusicId,
        selection: Option<&TrackSelection>,
    ) -> Result<LikedGroup> {
        // Resolve the requested group once. Only its files and their raw
        // aliases can match, even in a large Favorites list.
        let files = rows::candidate_files(
            "SELECT music_id FROM target UNION SELECT p.music_id FROM target t
               CROSS JOIN catalog_position_member p ON p.position_id=t.track",
        );
        let mut stmt = conn.prepare_cached(&format!(
            "WITH target AS MATERIALIZED (
                SELECT r.raw_music_id,r.music_id,r.basis,COALESCE(
                    (SELECT position_id FROM catalog_position_member WHERE id=?3),r.track) AS track
                FROM catalog_reference r WHERE r.raw_music_id=?2){files}
             SELECT e.entry_id,e.position_member_id IS NOT NULL,
                    (CASE WHEN e.route_basis='legacy' THEN e.effective_id ELSE e.music_id END)
                     <> (CASE WHEN r.basis='legacy' THEN r.music_id ELSE r.raw_music_id END)
               FROM target r CROSS JOIN catalog_list_entry e ON e.list_id=?1
              WHERE e.music_id IN candidate_files AND e.track=r.track ORDER BY e.entry_id",
        ))?;
        let mut rows = stmt.query(params![list_id, raw, selection.map(|s| s.member_id)])?;
        let mut group = LikedGroup::default();
        let mut bound = false;
        while let Some(row) = rows.next()? {
            group.entries.push(row.get(0)?);
            bound |= row.get::<_, bool>(1)?;
            group.needs_selection |= row.get::<_, bool>(2)?;
        }
        // Do not widen an unbound request to other files or to a group
        // which now includes explicitly selected occurrences.
        group.needs_selection |= bound && group.entries.len() > 1;
        Ok(group)
    }

    fn insert_default_baseline_entry_at_head_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        music_id: &MusicId,
        member: Option<i64>,
    ) -> Result<()> {
        let first_rank = tx
            .prepare_cached(
                "SELECT sort_order FROM list_music \
                 WHERE list_id = ?1 \
                 ORDER BY sort_order ASC, entry_id ASC \
                 LIMIT 1",
            )?
            .query_row(params![list_id], |row| row.get::<_, i64>(0))
            .optional()?;
        let mut head_rank = first_rank.and_then(|rank| rank.checked_sub(SORT_ORDER_GAP));
        if head_rank.is_none() && first_rank.is_some() {
            Self::rebalance_default_baseline_ranks_in_tx(tx, list_id)?;
            let normalized_first_rank = tx
                .prepare_cached(
                    "SELECT sort_order FROM list_music \
                     WHERE list_id = ?1 \
                     ORDER BY sort_order ASC, entry_id ASC \
                     LIMIT 1",
                )?
                .query_row(params![list_id], |row| row.get::<_, i64>(0))?;
            head_rank = normalized_first_rank.checked_sub(SORT_ORDER_GAP);
        }
        let head_rank = head_rank.unwrap_or(SORT_ORDER_GAP);
        tx.execute(
            "INSERT INTO list_music (entry_id, list_id, music_id, sort_order, position_member_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![MusicListEntryId::new(), list_id, music_id, head_rank, member],
        )?;
        Ok(())
    }

    fn rebalance_default_baseline_ranks_in_tx(tx: &rusqlite::Transaction<'_>, list_id: &str) -> Result<()> {
        let entry_ids: Vec<MusicListEntryId> = tx
            .prepare_cached(
                "SELECT entry_id FROM list_music \
                 WHERE list_id = ?1 \
                 ORDER BY sort_order ASC, entry_id ASC",
            )?
            .query_map(params![list_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let normalized_ranks = entry_ids
            .iter()
            .enumerate()
            .map(|(index, _)| {
                i64::try_from(index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    .and_then(|ordinal| ordinal.checked_mul(SORT_ORDER_GAP))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow!("unable to normalize default baseline ranks"))?;
        for (entry_id, sort_order) in entry_ids.iter().zip(normalized_ranks) {
            tx.execute(
                "UPDATE list_music SET sort_order = ?1 WHERE list_id = ?2 AND entry_id = ?3",
                params![sort_order, list_id, entry_id],
            )?;
        }
        Ok(())
    }

    fn music_like_state(
        conn: &Connection,
        list_id: &str,
        requested_music_id: &MusicId,
        resolved_music_id: MusicId,
        selection: Option<TrackSelection>,
        is_liked: bool,
    ) -> Result<MusicLikeState> {
        let musiclist_revision = conn.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![list_id],
            |row| row.get::<_, i64>(0),
        )?;
        let musiclist_revision = u64::try_from(musiclist_revision)
            .map_err(|_| anyhow!("negative baseline revision for default Favorites music list"))?;
        Ok(MusicLikeState {
            selection,
            requested_music_id: requested_music_id.clone(),
            resolved_music_id,
            musiclist_id: list_id.to_string(),
            musiclist_revision,
            is_liked,
        })
    }

    #[cfg(test)]
    pub(crate) fn get_music_like_state(&self, list: &str, music: &MusicId) -> Result<GetMusicLikeStateReturn> {
        self.selected_like_state(list, music, None)
    }

    pub(crate) fn selected_like_state(
        &self,
        default_musiclist_id: &str,
        requested_music_id: &MusicId,
        selected: Option<&TrackSelection>,
    ) -> Result<GetMusicLikeStateReturn> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let result = if !Self::default_musiclist_is_available(&tx, default_musiclist_id)? {
            GetMusicLikeStateReturn::Unavailable(MusicLikeUnavailableReason::DefaultMusiclistUnavailable)
        } else if let Some(resolved_music_id) = resolve_identity_in_conn(&tx, requested_music_id)? {
            // Reads refresh the same original member. Only a write needs to
            // match the exact group that was presented to the user.
            let selection = if let Some(choice) = selected.filter(|s| s.member_id != UNBOUND_FAVORITE) {
                let Some(current) = rows::current_selection(&tx, &resolved_music_id, choice.member_id)? else {
                    return Ok(GetMusicLikeStateReturn::Unavailable(
                        MusicLikeUnavailableReason::SelectionChanged,
                    ));
                };
                Some(current)
            } else {
                rows::resolve(&tx, &resolved_music_id, requested_music_id, None)?
            };
            let group = Self::liked_group(&tx, default_musiclist_id, requested_music_id, selection.as_ref())?;
            GetMusicLikeStateReturn::Available(Self::music_like_state(
                &tx,
                default_musiclist_id,
                requested_music_id,
                resolved_music_id,
                group.action_target(selection)?,
                !group.entries.is_empty(),
            )?)
        } else {
            GetMusicLikeStateReturn::Unavailable(MusicLikeUnavailableReason::MusicNotLocalized)
        };
        tx.commit()?;
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn set_music_liked(&self, list: &str, music: &MusicId, liked: bool) -> Result<SetMusicLikedDbResult> {
        self.set_selected_liked(list, music, liked, None)
    }

    pub(crate) fn set_selected_liked(
        &self,
        default_musiclist_id: &str,
        requested_music_id: &MusicId,
        is_liked: bool,
        selected: Option<&TrackSelection>,
    ) -> Result<SetMusicLikedDbResult> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        if !Self::default_musiclist_is_available(&tx, default_musiclist_id)? {
            return Ok(SetMusicLikedDbResult {
                outcome: SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::DefaultMusiclistUnavailable),
                publication_meta: None,
            });
        }
        let Some(resolved_music_id) = resolve_identity_in_conn(&tx, requested_music_id)? else {
            return Ok(SetMusicLikedDbResult {
                outcome: SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::MusicNotLocalized),
                publication_meta: None,
            });
        };
        let selection = match selected.filter(|s| s.member_id != UNBOUND_FAVORITE) {
            Some(s) if !rows::check(&tx, &resolved_music_id, s)? => {
                return Ok(SetMusicLikedDbResult {
                    outcome: SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged),
                    publication_meta: None,
                });
            }
            Some(selection) => Some(selection.clone()),
            None => rows::resolve(&tx, &resolved_music_id, requested_music_id, None)?,
        };
        let group = Self::liked_group(&tx, default_musiclist_id, requested_music_id, selection.as_ref())?;
        if !is_liked
            && !group.entries.is_empty()
            && match selected {
                None => group.needs_selection,
                Some(s) if s.member_id == UNBOUND_FAVORITE => {
                    group.action_target(selection.clone())?.as_ref() != selected
                }
                Some(_) => false,
            }
        {
            return Ok(SetMusicLikedDbResult {
                outcome: SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged),
                publication_meta: None,
            });
        }
        let changed = is_liked == group.entries.is_empty();
        if changed && is_liked {
            Self::insert_default_baseline_entry_at_head_in_tx(
                &tx,
                default_musiclist_id,
                requested_music_id,
                selection.as_ref().map(|s| s.member_id),
            )?;
        } else if changed {
            for entry_id in &group.entries {
                tx.execute("DELETE FROM list_music WHERE entry_id = ?1", params![entry_id])?;
            }
        }

        if changed {
            let exact_count = tx.query_row(
                "SELECT COUNT(*) FROM list_music WHERE list_id = ?1",
                params![default_musiclist_id],
                |row| row.get::<_, i64>(0),
            )?;
            tx.execute(
                "UPDATE music_list
                 SET music_count = ?1, baseline_revision = baseline_revision + 1
                 WHERE id = ?2",
                params![exact_count, default_musiclist_id],
            )?;
        }

        let state = Self::music_like_state(
            &tx,
            default_musiclist_id,
            requested_music_id,
            resolved_music_id,
            if is_liked {
                group.action_target(selection)?
            } else {
                selection
            },
            is_liked,
        )?;
        let publication_meta = if changed {
            let music_list = tx
                .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
                .query_row(params![default_musiclist_id], row_to_music_list)?;
            let meta = self.local_list_display(&tx, music_list)?;
            if meta.music_list.baseline_revision != state.musiclist_revision {
                return Err(anyhow!("liked-state publication revision mismatch"));
            }
            Some(meta)
        } else {
            None
        };
        if changed
            && publication_meta
                .as_ref()
                .is_some_and(|meta| meta.music_list.shared && meta.music_list.can_be_shared())
        {
            Self::refresh_musiclist_revision_in_conn(&tx, default_musiclist_id)?;
        }
        tx.commit()?;
        Ok(SetMusicLikedDbResult {
            outcome: SetMusicLikedReturn::Applied { state, changed },
            publication_meta,
        })
    }

    /// 向 explicit 列表追加曲目（自动分配 sort_order）
    pub fn list_music_append(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        if music_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        // 获取当前最大 sort_order
        let max_order: i64 = tx
            .prepare_cached("SELECT COALESCE(MAX(sort_order), 0) FROM list_music WHERE list_id = ?")?
            .query_row(params![list_id], |row| row.get(0))?;

        let mut order = max_order;
        for mid in music_ids {
            order += SORT_ORDER_GAP;
            tx.execute(
                "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) VALUES (?1, ?2, ?3, ?4)",
                params![MusicListEntryId::new(), list_id, mid, order],
            )?;
        }

        Self::bump_baseline_revision_in_tx(&tx, list_id)?;
        if Self::list_is_queue_in_tx(&tx, list_id)? {
            Self::sync_working_order_after_baseline_change_in_tx(&tx, list_id)?;
            Self::sync_queue_sorted_baseline_after_membership_change_in_tx(&tx, list_id)?;
            Self::sync_queue_playback_state_after_membership_change_in_tx(&tx, list_id)?;
        }

        tx.commit()?;
        Ok(())
    }

    /// 从 explicit 列表移除指定条目（通过 entry_id）
    pub fn list_music_remove(&self, entry_ids: &[MusicListEntryId]) -> Result<()> {
        if entry_ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let mut affected_list_ids = HashSet::new();
        for chunk in entry_ids.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let query = format!(
                "SELECT DISTINCT list_id FROM list_music WHERE entry_id IN ({})",
                placeholders
            );
            let list_ids: Vec<String> = tx
                .prepare(&query)?
                .query_map(rusqlite::params_from_iter(chunk.iter()), |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            affected_list_ids.extend(list_ids);

            tx.execute(
                &format!("DELETE FROM list_music WHERE entry_id IN ({})", placeholders),
                rusqlite::params_from_iter(chunk.iter()),
            )?;
        }
        for list_id in affected_list_ids {
            Self::bump_baseline_revision_in_tx(&tx, &list_id)?;
            if Self::list_is_queue_in_tx(&tx, &list_id)? {
                Self::sync_working_order_after_baseline_change_in_tx(&tx, &list_id)?;
                Self::sync_queue_sorted_baseline_after_membership_change_in_tx(&tx, &list_id)?;
                Self::sync_queue_playback_state_after_membership_change_in_tx(&tx, &list_id)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove_list_entry_from_playlist(&self, list_id: &str, entry_id: &MusicListEntryId) -> Result<bool> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let affected = tx.execute(
            "DELETE FROM list_music WHERE list_id = ?1 AND entry_id = ?2",
            params![list_id, entry_id],
        )?;
        if affected > 0 {
            Self::bump_baseline_revision_in_tx(&tx, list_id)?;
            if Self::list_is_queue_in_tx(&tx, list_id)? {
                Self::sync_working_order_after_baseline_change_in_tx(&tx, list_id)?;
                Self::sync_queue_sorted_baseline_after_membership_change_in_tx(&tx, list_id)?;
                Self::sync_queue_playback_state_after_membership_change_in_tx(&tx, list_id)?;
            }
        }
        tx.commit()?;
        Ok(affected > 0)
    }

    pub(crate) fn append_musiclist_entry_tx(
        &self,
        musiclist_id: &str,
        music_id: &MusicId,
        default_musiclist_id: &str,
        selection: Option<&TrackSelection>,
    ) -> Result<MusiclistEntryMutationCommit> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let list = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![musiclist_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {musiclist_id}"))?;
        if musiclist_id == default_musiclist_id || !ordinary_collection_entry_edit_allowed(&list) {
            anyhow::bail!("musiclist_entry_append_forbidden");
        }
        let effective =
            resolve_identity_in_conn(&tx, music_id)?.ok_or_else(|| anyhow!("musiclist_entry_music_not_found"))?;
        let selected = rows::resolve(&tx, &effective, music_id, selection)?;
        let max_order = tx
            .prepare_cached("SELECT COALESCE(MAX(sort_order), 0) FROM list_music WHERE list_id = ?1")?
            .query_row(params![musiclist_id], |row| row.get::<_, i64>(0))?;
        tx.execute(
            "INSERT INTO list_music(entry_id,list_id,music_id,sort_order,position_member_id)
                 VALUES(?1,?2,?3,?4,?5)",
            params![
                MusicListEntryId::new(),
                musiclist_id,
                music_id,
                max_order + SORT_ORDER_GAP,
                selected.map(|s| s.member_id)
            ],
        )?;
        Self::finish_musiclist_membership_change_in_tx(&tx, musiclist_id)?;
        let publication_meta = Some(resolve_music_list_display_meta_in_conn(
            &tx,
            tx.prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
                .query_row(params![musiclist_id], row_to_music_list)?,
        )?);
        tx.commit()?;
        Ok(MusiclistEntryMutationCommit {
            changed: true,
            publication_meta,
        })
    }

    pub(crate) fn remove_musiclist_entry_tx(
        &self,
        musiclist_id: &str,
        entry_id: &MusicListEntryId,
        default_musiclist_id: &str,
    ) -> Result<MusiclistEntryMutationCommit> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let list = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![musiclist_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {musiclist_id}"))?;
        if musiclist_id == default_musiclist_id || !ordinary_collection_entry_edit_allowed(&list) {
            anyhow::bail!("musiclist_entry_remove_forbidden");
        }
        let changed = tx.execute(
            "DELETE FROM list_music WHERE list_id = ?1 AND entry_id = ?2",
            params![musiclist_id, entry_id],
        )? > 0;
        let publication_meta = if changed {
            Self::finish_musiclist_membership_change_in_tx(&tx, musiclist_id)?;
            Some(resolve_music_list_display_meta_in_conn(
                &tx,
                tx.prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
                    .query_row(params![musiclist_id], row_to_music_list)?,
            )?)
        } else {
            None
        };
        tx.commit()?;
        Ok(MusiclistEntryMutationCommit {
            changed,
            publication_meta,
        })
    }

    fn finish_musiclist_membership_change_in_tx(tx: &rusqlite::Transaction<'_>, musiclist_id: &str) -> Result<()> {
        tx.execute(
            "UPDATE music_list SET music_count = (SELECT COUNT(*) FROM list_music WHERE list_id = ?1) WHERE id = ?1",
            params![musiclist_id],
        )?;
        Self::bump_baseline_revision_in_tx(tx, musiclist_id)?;
        Self::refresh_musiclist_revision_in_conn(tx, musiclist_id)
    }
}

fn ordinary_collection_entry_edit_allowed(list: &MusicList) -> bool {
    list.kind == ListKind::Collection
        && list.is_visible
        && list.source_type == SourceType::Explicit
        && list.source_mode.is_none()
        && list.source_data.is_none()
}
