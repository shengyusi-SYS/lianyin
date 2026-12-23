use super::helpers::row_to_music_list;
use super::*;
use crate::db::MusiclistEntryMutationCommit;

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn replace_queue_sorted_working_order(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        sort_field: &SortField,
        sort_order: &SortOrder,
        baseline_revision: u64,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        Self::replace_queue_sorted_working_order_in_tx(
            &tx,
            queue_id,
            entry_ids,
            sort_field,
            sort_order,
            baseline_revision,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn replace_queue_sorted_working_order_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        sort_field: &SortField,
        sort_order: &SortOrder,
        baseline_revision: u64,
    ) -> Result<()> {
        Self::replace_queue_sorted_baseline_with_entries_in_tx(
            tx,
            queue_id,
            entry_ids,
            sort_field,
            sort_order,
            baseline_revision,
        )?;
        Self::replace_queue_working_order_with_entries_and_base_kind_in_tx(
            tx,
            queue_id,
            entry_ids,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )?;
        Ok(())
    }

    pub(crate) fn move_musiclist_entry_tx(
        &self,
        musiclist_id: &str,
        entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
        default_musiclist_id: &str,
    ) -> Result<MusiclistEntryMutationCommit> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let list = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![musiclist_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {musiclist_id}"))?;
        let ordinary = list.kind == ListKind::Collection
            && list.source_type == SourceType::Explicit
            && list.source_mode.is_none()
            && list.source_data.is_none();
        if !(ordinary || musiclist_id == default_musiclist_id) {
            anyhow::bail!("musiclist_entry_move_forbidden");
        }

        let ordered_entry_ids = if musiclist_id == default_musiclist_id {
            tx.prepare_cached("SELECT entry_id FROM catalog_liked_track WHERE list_id=?1 ORDER BY sort_order,entry_id")?
                .query_map([musiclist_id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Self::default_baseline_entry_ids_in_tx(&tx, musiclist_id)?
        };
        let current_index = ordered_entry_ids
            .iter()
            .position(|candidate| candidate == entry_id)
            .ok_or_else(|| anyhow!("moved entry not found: {entry_id}"))?;
        let current_predecessor = current_index
            .checked_sub(1)
            .and_then(|index| ordered_entry_ids.get(index));
        let current_successor = ordered_entry_ids.get(current_index + 1);
        let (predecessor, successor) = Self::resolve_move_neighbors(&ordered_entry_ids, entry_id, target)?;
        let changed = current_predecessor != predecessor.as_ref() || current_successor != successor.as_ref();
        let publication_meta = if changed {
            if musiclist_id == default_musiclist_id && list.music_count as usize != ordered_entry_ids.len() {
                // The first occurrence owns the visible rank. Move its peers
                // together without changing their original relative order.
                let peers = tx
                    .prepare_cached(
                        "SELECT entry_id FROM catalog_liked_entry WHERE list_id=?1 AND representative=?2
                           ORDER BY sort_order,entry_id",
                    )?
                    .query_map(params![musiclist_id, entry_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<MusicListEntryId>>>()?;
                let mut raw = Self::default_baseline_entry_ids_in_tx(&tx, musiclist_id)?;
                let moved = peers.iter().collect::<std::collections::HashSet<_>>();
                raw.retain(|e| !moved.contains(e));
                let at = successor
                    .as_ref()
                    .and_then(|s| raw.iter().position(|e| e == s))
                    .unwrap_or(raw.len());
                raw.splice(at..at, peers);
                Self::write_list_order(&tx, musiclist_id, &raw)?;
            } else {
                Self::move_default_baseline_entry_between_in_tx(
                    &tx,
                    musiclist_id,
                    entry_id,
                    predecessor.as_ref(),
                    successor.as_ref(),
                )?;
            }
            Self::bump_baseline_revision_in_tx(&tx, musiclist_id)?;
            Self::refresh_musiclist_revision_in_conn(&tx, musiclist_id)?;
            Some(
                self.local_list_display(
                    &tx,
                    tx.prepare_cached("SELECT * FROM music_list WHERE id = ?1")?
                        .query_row(params![musiclist_id], row_to_music_list)?,
                )?,
            )
        } else {
            None
        };
        tx.commit()?;
        Ok(MusiclistEntryMutationCommit {
            changed,
            publication_meta,
        })
    }

    /// 批量重排 sort_order（间隔不足时调用）
    pub fn list_music_rebalance(&self, list_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        let row_ids: Vec<MusicListEntryId> = tx
            .prepare_cached("SELECT entry_id FROM list_music WHERE list_id = ? ORDER BY sort_order ASC")?
            .query_map(params![list_id], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();

        for (i, rid) in row_ids.iter().enumerate() {
            let new_order = (i as i64 + 1) * SORT_ORDER_GAP;
            tx.execute(
                "UPDATE list_music SET sort_order = ?1 WHERE entry_id = ?2",
                params![new_order, rid],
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

    #[cfg(test)]
    pub(crate) fn move_queue_entry_with_authority(
        &self,
        queue_id: &str,
        moved_entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
        authority: QueueMoveWriteAuthority,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::move_queue_entry_with_authority_in_tx(&tx, queue_id, moved_entry_id, target, authority, true)?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn move_queue_entry_with_authority_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        moved_entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
        authority: QueueMoveWriteAuthority,
        bump_default_baseline_revision: bool,
    ) -> Result<()> {
        let ordered_entry_ids = match authority {
            QueueMoveWriteAuthority::DefaultBaseline => Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
            QueueMoveWriteAuthority::SortedBaseline => {
                Self::read_queue_sorted_baseline_entry_ids_in_conn(tx, queue_id)?
            }
            QueueMoveWriteAuthority::WorkingOrderOnly => Self::working_order_entry_ids_in_tx(tx, queue_id)?,
        };
        let (predecessor_entry_id, successor_entry_id) =
            Self::resolve_move_neighbors(&ordered_entry_ids, moved_entry_id, target)?;

        match authority {
            QueueMoveWriteAuthority::DefaultBaseline => {
                Self::move_default_baseline_entry_between_in_tx(
                    tx,
                    queue_id,
                    moved_entry_id,
                    predecessor_entry_id.as_ref(),
                    successor_entry_id.as_ref(),
                )?;
                if bump_default_baseline_revision {
                    Self::bump_baseline_revision_in_tx(tx, queue_id)?;
                }
                Self::move_working_order_entry_between_in_tx(
                    tx,
                    queue_id,
                    moved_entry_id,
                    predecessor_entry_id.as_ref(),
                    successor_entry_id.as_ref(),
                )?;
                let baseline_revision = Self::current_baseline_revision_in_tx(tx, queue_id)?;
                Self::update_working_order_meta_after_local_move_in_tx(
                    tx,
                    queue_id,
                    WorkingOrderOrigin::BaselineMirrored,
                    WorkingBaseKind::DefaultBaseline,
                    baseline_revision,
                )?;
            }
            QueueMoveWriteAuthority::SortedBaseline => {
                Self::move_queue_sorted_baseline_entry_between_in_tx(
                    tx,
                    queue_id,
                    moved_entry_id,
                    predecessor_entry_id.as_ref(),
                    successor_entry_id.as_ref(),
                )?;
                Self::move_working_order_entry_between_in_tx(
                    tx,
                    queue_id,
                    moved_entry_id,
                    predecessor_entry_id.as_ref(),
                    successor_entry_id.as_ref(),
                )?;
                let baseline_revision = Self::current_baseline_revision_in_tx(tx, queue_id)?;
                Self::update_working_order_meta_after_local_move_in_tx(
                    tx,
                    queue_id,
                    WorkingOrderOrigin::Custom,
                    WorkingBaseKind::SortedBaseline,
                    baseline_revision,
                )?;
            }
            QueueMoveWriteAuthority::WorkingOrderOnly => {
                Self::move_working_order_entry_between_in_tx(
                    tx,
                    queue_id,
                    moved_entry_id,
                    predecessor_entry_id.as_ref(),
                    successor_entry_id.as_ref(),
                )?;
                let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
                    anyhow::bail!("queue working order not initialized: {queue_id}");
                };
                Self::update_working_order_meta_after_local_move_in_tx(
                    tx,
                    queue_id,
                    meta.origin,
                    meta.current_base_kind,
                    meta.baseline_revision,
                )?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn insert_queue_music_with_position(
        &self,
        queue_id: &str,
        music_id: &MusicId,
        position: QueueInsertPosition,
    ) -> Result<MusicListEntryId> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let entry_id = Self::insert_queue_music_with_position_in_tx(&tx, queue_id, music_id, position)?;
        tx.commit()?;
        Ok(entry_id)
    }

    pub(in crate::db::sqlite_store) fn insert_queue_music_with_position_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        music_id: &MusicId,
        position: QueueInsertPosition,
    ) -> Result<MusicListEntryId> {
        let queue = tx
            .prepare_cached("SELECT * FROM music_list WHERE id = ?1 AND is_visible = 1")?
            .query_row(params![queue_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("Playlist not found: {queue_id}"))?;
        if queue.kind != ListKind::Queue {
            anyhow::bail!("search_playlist_add_target_is_not_queue");
        }

        Self::ensure_queue_working_order_initialized_in_tx(tx, queue_id)?;
        let meta = Self::get_queue_working_order_meta_in_conn(tx, queue_id)?
            .ok_or_else(|| anyhow!("queue working order not initialized: {queue_id}"))?;
        let playback_state = Self::ensure_queue_playback_state_initialized_in_tx(tx, queue_id)?;
        let authority = match playback_state.order_mode {
            PlaybackOrderMode::Shuffle => QueueMoveWriteAuthority::WorkingOrderOnly,
            PlaybackOrderMode::Sequential => match meta.current_base_kind {
                WorkingBaseKind::DefaultBaseline => QueueMoveWriteAuthority::DefaultBaseline,
                WorkingBaseKind::SortedBaseline => QueueMoveWriteAuthority::SortedBaseline,
            },
        };
        let ordered_entry_ids = match authority {
            QueueMoveWriteAuthority::DefaultBaseline => Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
            QueueMoveWriteAuthority::SortedBaseline => {
                Self::read_queue_sorted_baseline_entry_ids_in_conn(tx, queue_id)?
            }
            QueueMoveWriteAuthority::WorkingOrderOnly => Self::working_order_entry_ids_in_tx(tx, queue_id)?,
        };
        let current_entry_id = playback_state
            .current_entry_id
            .filter(|entry_id| ordered_entry_ids.iter().any(|candidate| candidate == entry_id));
        let max_order = tx
            .prepare_cached("SELECT COALESCE(MAX(sort_order), 0) FROM list_music WHERE list_id = ?1")?
            .query_row(params![queue_id], |row| row.get::<_, i64>(0))?;
        let entry_id = MusicListEntryId::new();
        let affected = tx.execute(
            "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) \
             SELECT ?1, ?2, id, ?4 FROM music WHERE id = ?3",
            params![&entry_id, queue_id, music_id, max_order + SORT_ORDER_GAP],
        )?;
        if affected == 0 {
            anyhow::bail!("search_playlist_add_music_not_found");
        }
        tx.execute(
            "UPDATE music_list SET music_count = (SELECT COUNT(*) FROM list_music WHERE list_id = ?1) WHERE id = ?1",
            params![queue_id],
        )?;
        Self::bump_baseline_revision_in_tx(tx, queue_id)?;
        Self::sync_working_order_after_baseline_change_in_tx(tx, queue_id)?;
        Self::sync_queue_sorted_baseline_after_membership_change_in_tx(tx, queue_id)?;

        let target = match (position, current_entry_id) {
            (QueueInsertPosition::Next, Some(current_entry_id)) => PlaylistMoveTarget::After(current_entry_id),
            (QueueInsertPosition::Next | QueueInsertPosition::End, None) | (QueueInsertPosition::End, Some(_)) => {
                PlaylistMoveTarget::Tail
            }
        };
        Self::move_queue_entry_with_authority_in_tx(tx, queue_id, &entry_id, &target, authority, false)?;

        Ok(entry_id)
    }

    fn write_list_order(tx: &rusqlite::Transaction<'_>, list_id: &str, ids: &[MusicListEntryId]) -> Result<()> {
        let mut stmt = tx.prepare_cached(
            "UPDATE list_music SET sort_order=?1 WHERE list_id=?2 AND entry_id=?3 AND sort_order<>?1",
        )?;
        for (i, id) in ids.iter().enumerate() {
            stmt.execute(params![(i as i64 + 1) * SORT_ORDER_GAP, list_id, id])?;
        }
        Ok(())
    }

    /// 按指定排序重写 list_music.sort_order 序号
    pub fn reorder_list_musics(&self, list_id: &str, sort_field: &SortField, sort_order: &SortOrder) -> Result<()> {
        let entry_ids: Vec<MusicListEntryId> = self
            .query_playlist_tracks_for_sort(list_id, sort_field, sort_order)?
            .into_iter()
            .map(|entry| entry.entry_id)
            .collect();

        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        if Self::list_is_queue_in_tx(&tx, list_id)? {
            if *sort_field == SortField::SortOrder {
                Self::mirror_baseline_to_working_order_in_tx(&tx, list_id, WorkingOrderOrigin::BaselineMirrored)?;
            } else {
                Self::replace_queue_sorted_baseline_with_entries_in_tx(
                    &tx,
                    list_id,
                    &entry_ids,
                    sort_field,
                    sort_order,
                    Self::current_baseline_revision_in_tx(&tx, list_id)?,
                )?;
                Self::replace_queue_working_order_with_entries_in_tx(
                    &tx,
                    list_id,
                    &entry_ids,
                    WorkingOrderOrigin::Custom,
                )?;
                Self::sync_queue_playback_state_after_membership_change_in_tx(&tx, list_id)?;
            }
            tx.commit()?;
            return Ok(());
        }

        if self.local_favorites(list_id) {
            let mut groups = std::collections::HashMap::<MusicListEntryId, Vec<MusicListEntryId>>::new();
            let mut stmt = tx.prepare_cached(
                "SELECT representative,entry_id FROM catalog_liked_entry WHERE list_id=?1 ORDER BY sort_order,entry_id",
            )?;
            let mut raw = stmt.query([list_id])?;
            while let Some(r) = raw.next()? {
                groups.entry(r.get(0)?).or_default().push(r.get(1)?);
            }
            let mut order = Vec::new();
            for id in &entry_ids {
                order.extend(groups.remove(id).ok_or_else(|| anyhow!("musiclist_content_changed"))?);
            }
            anyhow::ensure!(groups.is_empty(), "musiclist_content_changed");
            Self::write_list_order(&tx, list_id, &order)?;
        } else {
            Self::write_list_order(&tx, list_id, &entry_ids)?;
        }
        Self::bump_baseline_revision_in_tx(&tx, list_id)?;
        Self::refresh_musiclist_revision_in_conn(&tx, list_id)?;
        tx.commit()?;
        Ok(())
    }

    /// 替换 explicit 列表的全部曲目（用于批量设置，如播放队列覆盖）
    pub fn list_music_replace_all(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        let started_at = Instant::now();
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        Self::replace_list_content_and_reset_queue_in_tx(&tx, list_id, music_ids)?;

        tx.commit()?;
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if music_ids.len() >= 500 || elapsed_ms > 100 {
            if elapsed_ms > 500 {
                warn!(
                    list_id,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite list_music_replace_all completed slowly"
                );
            } else {
                info!(
                    list_id,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite list_music_replace_all completed"
                );
            }
        }
        Ok(())
    }

    /// The existing whole-list replacement semantics, also used by source-aware
    /// materialization so a rebuild cannot retain stale shuffle/sort metadata.
    pub(in crate::db::sqlite_store) fn replace_list_content_and_reset_queue_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        music_ids: &[MusicId],
    ) -> Result<()> {
        Self::list_music_replace_all_in_tx(tx, list_id, music_ids)?;
        if Self::list_is_queue_in_tx(tx, list_id)? {
            Self::mirror_baseline_to_working_order_in_tx(tx, list_id, WorkingOrderOrigin::BaselineMirrored)?;
            let baseline_revision = Self::current_baseline_revision_in_tx(tx, list_id)?;
            let entry_ids = Self::default_baseline_entry_ids_in_tx(tx, list_id)?;
            Self::replace_queue_sorted_baseline_with_entries_in_tx(
                tx,
                list_id,
                &entry_ids,
                &SortField::SortOrder,
                &SortOrder::Asc,
                baseline_revision,
            )?;
            let queue_playback_state = QueuePlaybackState {
                queue_id: list_id.to_string(),
                order_mode: PlaybackOrderMode::Sequential,
                current_entry_id: entry_ids.first().cloned(),
                last_entry_id: None,
                shuffle_seed: None,
                shuffle_base_kind: None,
            };
            Self::replace_queue_playback_state_in_tx(tx, &queue_playback_state)?;
        }

        Ok(())
    }

    /// 仅替换 explicit list snapshot，不触发 queue runtime / working order / playback state 同步。
    ///
    /// 供 RemoteLibraryBrowseMirror 这类只作为读取缓存的 list 使用，避免把缓存写入放大成完整 Queue 收口。
    pub fn list_music_replace_all_snapshot_only(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        let started_at = Instant::now();
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        Self::list_music_replace_all_in_tx(&tx, list_id, music_ids)?;

        tx.commit()?;
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if music_ids.len() >= 500 || elapsed_ms > 100 {
            if elapsed_ms > 500 {
                warn!(
                    list_id,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite list_music_replace_all_snapshot_only completed slowly"
                );
            } else {
                info!(
                    list_id,
                    music_count = music_ids.len(),
                    elapsed_ms,
                    "sqlite list_music_replace_all_snapshot_only completed"
                );
            }
        }
        Ok(())
    }

    pub(super) fn list_music_replace_all_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        music_ids: &[MusicId],
    ) -> Result<()> {
        Self::replace_occurrences(tx, list_id, music_ids.iter().map(|id| Ok((id, None))))
    }

    pub(super) fn replace_snapshot_entries(
        &self,
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        tracks: &[(MusicId, Option<CatalogEntryOrigin>)],
    ) -> Result<()> {
        let issuer = self.auth_public_key.to_string();
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM catalog_position_member WHERE issuer=?1 AND original_id=?2 AND music_id=
            COALESCE((SELECT effective_id FROM music_identity_redirect WHERE previous_id=?3),?3)",
        )?;
        Self::replace_occurrences(
            tx,
            list_id,
            tracks.iter().map(|(music, origin)| {
                let member = if let Some(o) = origin {
                    anyhow::ensure!(
                        !o.issuer.is_empty() && o.issuer != "legacy",
                        "invalid shared music origin"
                    );
                    Some(
                        stmt.query_row(
                            params![if o.issuer == issuer { "" } else { &o.issuer }, o.entry, music],
                            |r| r.get(0),
                        )
                        .optional()?
                        .ok_or_else(|| anyhow!("catalog_snapshot_member_missing"))?,
                    )
                } else {
                    None
                };
                Ok((music, member))
            }),
        )
    }

    fn replace_occurrences<'a>(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        tracks: impl ExactSizeIterator<Item = Result<(&'a MusicId, Option<i64>)>>,
    ) -> Result<()> {
        tx.execute("DELETE FROM list_music WHERE list_id=?1", [list_id])?;
        Self::insert_occurrences(tx, list_id, tracks, 0, 0)
    }

    /// Add a batch at the end without rebuilding the entire order for each row.
    pub(in crate::db::sqlite_store) fn append_occurrences(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        music_ids: &[MusicId],
    ) -> Result<()> {
        let (count, order) = tx.query_row(
            "SELECT COUNT(*), COALESCE(MAX(sort_order), 0) FROM list_music WHERE list_id=?1",
            [list_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Self::insert_occurrences(tx, list_id, music_ids.iter().map(|id| Ok((id, None))), count, order)
    }

    fn insert_occurrences<'a>(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        tracks: impl ExactSizeIterator<Item = Result<(&'a MusicId, Option<i64>)>>,
        previous: i64,
        last_order: i64,
    ) -> Result<()> {
        let count = previous + i64::try_from(tracks.len())?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO list_music(entry_id,list_id,music_id,sort_order,position_member_id) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for (i, track) in tracks.enumerate() {
            let (mid, member) = track?;
            insert.execute(params![
                MusicListEntryId::new(),
                list_id,
                mid,
                last_order + (i as i64 + 1) * SORT_ORDER_GAP,
                member
            ])?;
        }
        tx.execute(
            "UPDATE music_list SET music_count=?1 WHERE id=?2",
            params![count, list_id],
        )?;
        Self::bump_baseline_revision_in_tx(tx, list_id)?;

        Ok(())
    }

    pub(in crate::db::sqlite_store) fn current_baseline_revision_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
    ) -> Result<u64> {
        tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![list_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|value| value.max(0) as u64)
        .map_err(Into::into)
    }

    pub(in crate::db::sqlite_store) fn resolve_move_neighbors(
        ordered_entry_ids: &[MusicListEntryId],
        moved_entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
    ) -> Result<(Option<MusicListEntryId>, Option<MusicListEntryId>)> {
        if !ordered_entry_ids.iter().any(|entry_id| entry_id == moved_entry_id) {
            anyhow::bail!("moved entry not found: {moved_entry_id}");
        }

        let mut remaining = ordered_entry_ids
            .iter()
            .filter(|entry_id| *entry_id != moved_entry_id)
            .cloned()
            .collect::<Vec<_>>();
        let target_index = match target {
            PlaylistMoveTarget::Head => 0,
            PlaylistMoveTarget::Tail => remaining.len(),
            PlaylistMoveTarget::Before(anchor) => remaining
                .iter()
                .position(|entry_id| entry_id == anchor)
                .ok_or_else(|| anyhow!("target anchor not found: {anchor}"))?,
            PlaylistMoveTarget::After(anchor) => remaining
                .iter()
                .position(|entry_id| entry_id == anchor)
                .map(|index| index + 1)
                .ok_or_else(|| anyhow!("target anchor not found: {anchor}"))?,
        };
        remaining.insert(target_index, moved_entry_id.clone());
        let moved_index = remaining
            .iter()
            .position(|entry_id| entry_id == moved_entry_id)
            .ok_or_else(|| anyhow!("moved entry disappeared during target resolution: {moved_entry_id}"))?;
        let predecessor = moved_index
            .checked_sub(1)
            .and_then(|index| remaining.get(index))
            .cloned();
        let successor = remaining.get(moved_index + 1).cloned();
        Ok((predecessor, successor))
    }

    pub(in crate::db::sqlite_store) fn working_order_entry_ids_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<Vec<MusicListEntryId>> {
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
            anyhow::bail!("queue working order not initialized: {queue_id}");
        };
        tx.prepare_cached(
            "SELECT entry_id FROM queue_working_order_entry \
             WHERE queue_id = ?1 AND epoch = ?2 \
             ORDER BY rank ASC",
        )?
        .query_map(params![queue_id, meta.current_epoch as i64], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    fn move_default_baseline_entry_between_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        entry_id: &MusicListEntryId,
        predecessor_entry_id: Option<&MusicListEntryId>,
        successor_entry_id: Option<&MusicListEntryId>,
    ) -> Result<()> {
        let current_rank = Self::rank_for_default_baseline_entry_in_tx(tx, list_id, entry_id)?
            .ok_or_else(|| anyhow!("default baseline entry not found: {entry_id}"))?;
        let predecessor_rank = Self::default_baseline_anchor_rank_in_tx(tx, list_id, predecessor_entry_id, entry_id)?;
        let successor_rank = Self::default_baseline_anchor_rank_in_tx(tx, list_id, successor_entry_id, entry_id)?;
        let mut new_rank = Self::default_baseline_rank_between(predecessor_rank, successor_rank);
        if new_rank.is_none() {
            let center_rank = predecessor_rank.or(successor_rank).unwrap_or(current_rank);
            Self::rebalance_default_baseline_local_window_tx(tx, list_id, center_rank, 128)?;
            let predecessor_rank =
                Self::default_baseline_anchor_rank_in_tx(tx, list_id, predecessor_entry_id, entry_id)?;
            let successor_rank = Self::default_baseline_anchor_rank_in_tx(tx, list_id, successor_entry_id, entry_id)?;
            new_rank = Self::default_baseline_rank_between(predecessor_rank, successor_rank);
        }
        let Some(new_rank) = new_rank else {
            anyhow::bail!("unable to allocate default baseline rank for {entry_id} near {current_rank}");
        };
        tx.execute(
            "UPDATE list_music SET sort_order = ?3 WHERE list_id = ?1 AND entry_id = ?2",
            params![list_id, entry_id, new_rank],
        )?;
        Ok(())
    }

    fn rank_for_default_baseline_entry_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        tx.prepare_cached("SELECT sort_order FROM list_music WHERE list_id = ?1 AND entry_id = ?2")?
            .query_row(params![list_id, entry_id], |row| row.get("sort_order"))
            .optional()
            .map_err(Into::into)
    }

    fn default_baseline_anchor_rank_in_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        anchor_entry_id: Option<&MusicListEntryId>,
        moved_entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        let Some(anchor_entry_id) = anchor_entry_id.filter(|anchor| anchor.as_str() != moved_entry_id.as_str()) else {
            return Ok(None);
        };
        Self::rank_for_default_baseline_entry_in_tx(tx, list_id, anchor_entry_id)?
            .map(Some)
            .ok_or_else(|| anyhow!("default baseline anchor entry not found: {anchor_entry_id}"))
    }

    fn default_baseline_rank_between(predecessor_rank: Option<i64>, successor_rank: Option<i64>) -> Option<i64> {
        match (predecessor_rank, successor_rank) {
            (Some(predecessor), Some(successor)) if successor - predecessor > 1 => {
                Some(predecessor + (successor - predecessor) / 2)
            }
            (Some(predecessor), None) => Some(predecessor + SORT_ORDER_GAP),
            (None, Some(successor)) => Some(successor - SORT_ORDER_GAP),
            (None, None) => Some(SORT_ORDER_GAP),
            _ => None,
        }
    }

    fn rebalance_default_baseline_local_window_tx(
        tx: &rusqlite::Transaction<'_>,
        list_id: &str,
        center_rank: i64,
        max_window_len: usize,
    ) -> Result<usize> {
        let total_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM list_music WHERE list_id = ?1",
            params![list_id],
            |row| row.get(0),
        )?;
        if total_count <= 0 {
            return Ok(0);
        }

        let mut window_len = max_window_len.clamp(1, total_count as usize);
        loop {
            let mut rows: Vec<(MusicListEntryId, i64)> = tx
                .prepare_cached(
                    "SELECT entry_id, sort_order FROM list_music \
                     WHERE list_id = ?1 \
                     ORDER BY ABS(sort_order - ?2) ASC, sort_order ASC LIMIT ?3",
                )?
                .query_map(params![list_id, center_rank, window_len as i64], |row| {
                    Ok((row.get("entry_id")?, row.get("sort_order")?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                return Ok(0);
            }
            rows.sort_by_key(|(_, rank)| *rank);

            let first_rank = rows.first().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let last_rank = rows.last().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let lower_bound = tx
                .query_row(
                    "SELECT sort_order FROM list_music WHERE list_id = ?1 AND sort_order < ?2 ORDER BY sort_order DESC LIMIT 1",
                    params![list_id, first_rank],
                    |row| row.get(0),
                )
                .optional()?;
            let upper_bound = tx
                .query_row(
                    "SELECT sort_order FROM list_music WHERE list_id = ?1 AND sort_order > ?2 ORDER BY sort_order ASC LIMIT 1",
                    params![list_id, last_rank],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(new_ranks) =
                Self::default_rebalance_window_ranks(lower_bound, upper_bound, rows.len(), SORT_ORDER_GAP)
            {
                for (index, (entry_id, _)) in rows.iter().enumerate() {
                    tx.execute(
                        "UPDATE list_music SET sort_order = ?3 WHERE list_id = ?1 AND entry_id = ?2",
                        params![list_id, entry_id, i64::MIN / 2 + index as i64],
                    )?;
                }
                for ((entry_id, _), sort_order) in rows.iter().zip(new_ranks.into_iter()) {
                    tx.execute(
                        "UPDATE list_music SET sort_order = ?3 WHERE list_id = ?1 AND entry_id = ?2",
                        params![list_id, entry_id, sort_order],
                    )?;
                }
                return Ok(rows.len());
            }

            if window_len >= total_count as usize {
                anyhow::bail!("unable to rebalance default baseline rank window for {list_id}");
            }
            window_len = (window_len.saturating_mul(2)).min(total_count as usize);
        }
    }

    fn default_rebalance_window_ranks(
        lower_bound: Option<i64>,
        upper_bound: Option<i64>,
        len: usize,
        rank_gap: i64,
    ) -> Option<Vec<i64>> {
        if len == 0 {
            return Some(Vec::new());
        }
        match (lower_bound, upper_bound) {
            (Some(lower), Some(upper)) => {
                let span = upper.checked_sub(lower)?;
                let step = span / (len as i64 + 1);
                if step <= 1 {
                    return None;
                }
                Some((0..len).map(|index| lower + step * (index as i64 + 1)).collect())
            }
            (Some(lower), None) => Some((0..len).map(|index| lower + rank_gap * (index as i64 + 1)).collect()),
            (None, Some(upper)) => Some((0..len).map(|index| upper - rank_gap * (len - index) as i64).collect()),
            (None, None) => Some((0..len).map(|index| rank_gap * (index as i64 + 1)).collect()),
        }
    }

    fn update_working_order_meta_after_local_move_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        origin: WorkingOrderOrigin,
        current_base_kind: WorkingBaseKind,
        baseline_revision: u64,
    ) -> Result<()> {
        tx.execute(
            "UPDATE queue_working_order_meta \
             SET authority_revision = authority_revision + 1, origin = ?2, current_base_kind = ?3, baseline_revision = ?4 \
             WHERE queue_id = ?1",
            params![
                queue_id,
                crate::db::sqlite_store::queue_working_order::origin_to_str(&origin),
                crate::db::sqlite_store::queue_working_order::base_kind_to_str(&current_base_kind),
                baseline_revision as i64,
            ],
        )?;
        Ok(())
    }
}
