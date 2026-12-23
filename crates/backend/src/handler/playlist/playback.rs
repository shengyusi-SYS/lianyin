use super::*;
impl Handler {
    /// 播放指定播放列表
    #[tracing::instrument(skip_all, fields(playlist_id = %params.source.queue_id))]
    pub(crate) async fn prepare_play_playlist(&self, params: PlayPlaylistInvoke) -> Result<()> {
        anyhow::ensure!(
            params.source.target == params.guard.target,
            lianyin_share::structs::zone_control::ZoneAccessError::InvalidRequest
        );
        let playlist_id = params.source.queue_id;
        let mut selected_entry = params.entry_id;
        self.db
            .query_zone_queue_window(&playlist_id, 0, 0, params.expected_version.as_ref())?;
        let started_at = Instant::now();
        debug!(playlist_id, "Received play_playlist request");

        let authority_zone_id = params.guard.target.zone_id.clone();
        let authority_revision = params.guard.control_authority_revision;
        self.db.with_current_playback_selection(&params.guard, || Ok(()))?;
        let playlist = self
            .db
            .get_music_list(&playlist_id)?
            .ok_or(anyhow!("Playlist with ID {} not found", playlist_id))?;
        if matches!(playlist.source_type, SourceType::RemoteLibraryBrowseMirror) {
            anyhow::bail!("remote_library_snapshot_not_ready");
        }
        debug!(name = %playlist.name, "Playlist found");

        let (entries, _resolved_view, current_zone_id) =
            self.resolve_playlist_entries_for_write(&playlist_id, None).await?;
        if current_zone_id != authority_zone_id {
            anyhow::bail!("player_state_publication_generation_mismatch");
        }

        let holders_by_music_list = self.queue_holders_by_music_list().await?;
        let held_by_other_zone = holders_by_music_list
            .get(&playlist_id)
            .is_some_and(|holders| holders.iter().any(|zone_id| zone_id != &current_zone_id));
        let (playlist, entries, publication_permit) = if matches!(playlist.kind, ListKind::Queue) && held_by_other_zone
        {
            if entries.is_empty() {
                anyhow::bail!("Playlist with ID {} is empty", playlist_id);
            }
            self.db
                .query_zone_queue_window(&playlist_id, 0, 0, params.expected_version.as_ref())?;
            let (forked_queue, entry_map) = self.fork_queue_from_source_queue(&playlist, &entries)?;
            if let Some(entry_id) = selected_entry.as_mut() {
                *entry_id = entry_map
                    .get(entry_id)
                    .cloned()
                    .ok_or_else(|| anyhow!(lianyin_share::structs::zone_control::ZoneCommandError::StaleEntry))?;
            }
            let forked_entries = self
                .ordered_entries_for_view(&forked_queue.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
                .await?;
            let permit = self
                .queue_working_order_runtime
                .acquire_publication_permit(&forked_queue.id)
                .await;
            self.emit_playlists_changed_snapshot().await?;
            (forked_queue, forked_entries, permit)
        } else {
            let permit = self
                .queue_working_order_runtime
                .acquire_publication_permit(&playlist_id)
                .await;
            let (confirmed_zone_id, confirmed_revision) = self.require_current_authority_zone_binding().await?;
            if confirmed_zone_id != authority_zone_id || confirmed_revision != authority_revision {
                anyhow::bail!("player_state_publication_generation_mismatch");
            }
            let playlist = self
                .db
                .get_music_list(&playlist_id)?
                .ok_or(anyhow!("Playlist with ID {} not found", playlist_id))?;
            if matches!(playlist.source_type, SourceType::RemoteLibraryBrowseMirror) {
                anyhow::bail!("remote_library_snapshot_not_ready");
            }
            let (entries, _, resolved_zone_id) = self.resolve_playlist_entries_for_write(&playlist_id, None).await?;
            if resolved_zone_id != authority_zone_id {
                anyhow::bail!("player_state_publication_generation_mismatch");
            }
            if entries.is_empty() {
                anyhow::bail!("Playlist with ID {} is empty", playlist_id);
            }
            self.db
                .query_zone_queue_window(&playlist_id, 0, 0, params.expected_version.as_ref())?;
            (playlist, entries, permit)
        };
        let queue_id = playlist.id.clone();
        let (confirmed_zone_id, confirmed_revision) = self.require_current_authority_zone_binding().await?;
        if confirmed_zone_id != authority_zone_id || confirmed_revision != authority_revision {
            anyhow::bail!("player_state_publication_generation_mismatch");
        }

        let queue_playback_state = self.db.get_queue_playback_state(&queue_id)?;
        let resume_entry = match selected_entry.as_ref() {
            Some(id) => Some(
                entries
                    .iter()
                    .find(|entry| &entry.entry_id == id)
                    .ok_or_else(|| anyhow!(lianyin_share::structs::zone_control::ZoneCommandError::StaleEntry))?,
            ),
            None => Self::queue_resume_entry(&entries, queue_playback_state.as_ref()),
        };
        let start_music_id = resume_entry.map(|entry| entry.music_id.clone());
        let start_play_cursor = resume_entry.map(|entry| PlayCursor::ExplicitEntry {
            entry_id: entry.entry_id.clone(),
        });

        // The Zone releases publication after staging, before slow source preparation.
        self.load_queue_playlist_order_into_zone(
            current_zone_id.as_str(),
            playlist.clone(),
            &entries,
            start_music_id,
            start_play_cursor,
            publication_permit,
        )
        .await?;

        let registration_permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue_id)
            .await;
        if self.db.get_music_list(&queue_id)?.is_none() {
            anyhow::bail!("Playlist with ID {} was deleted during preparation", queue_id);
        }
        self.queue_working_order_runtime
            .set_workspace_current_queue_for_selection(
                current_zone_id.clone(),
                playlist.id.clone(),
                self.music_player_controller.selection_guard(),
            )
            .await?;
        self.persist_zone_workspace_state(current_zone_id.as_str()).await?;
        drop(registration_permit);
        self.play_with_operation_gate(current_zone_id.clone(), PreciseGrantEntryPoint::PlaylistPlay)
            .await
            .map_err(|error| {
                warn!(
                    playlist_id,
                    zone_id = %current_zone_id,
                    elapsed_ms = started_at.elapsed().as_millis() as u64,
                    error = %error,
                    "play_playlist failed while dispatching play"
                );
                error
            })?;

        let mut publication_permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue_id)
            .await;
        if self.db.get_music_list(&queue_id)?.is_some() {
            self.best_effort_publish_queue_order_projection(&current_zone_id, &queue_id, &mut publication_permit)
                .await;
        }

        debug!(name = %playlist.name, "Playlist playback started on zone");
        Ok(())
    }
    #[tracing::instrument(skip_all, fields(source_queue_id = %params.source.queue_id))]
    pub async fn copy_playlist_visible_order_to_zone(
        &self,
        params: CopyPlaylistVisibleOrderToZoneInvoke,
    ) -> Result<CopyPlaylistVisibleOrderToZoneReturn> {
        use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneWorkspaceEdit};
        anyhow::ensure!(params.source.target != params.target, ZoneAccessError::InvalidRequest);
        let (content, copy_state) = self.queue_copy_snapshot(params.source, params.expected_version).await?;
        let name = params.name.unwrap_or_else(|| copy_state.name.clone());
        let submission = self.prepare_zone_queue_content(content).await?;
        self.edit_zone_workspace(
            params.target,
            params.remote,
            params.expected_revision,
            ZoneWorkspaceEdit::Create {
                source: None,
                name,
                content: submission,
                copy_state: Some(copy_state),
            },
        )
        .await
    }
}
