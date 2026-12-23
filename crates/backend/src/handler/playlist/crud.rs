use super::*;
use lianyin_share::structs::invoke::{QueueDeletionOutcome, QueueMutationIssue, QueueMutationIssueKind};

impl Handler {
    pub(crate) async fn emit_playlists_changed_snapshot(&self) -> Result<()> {
        let queues = self.db.get_queues()?;
        self.emit_sender.playlists_changed(queues).await;
        Ok(())
    }
    /// 获取所有播放列表（Queue）
    ///
    /// 过滤掉仅被浏览但未实际播放的 RemoteLibrary Queue（creator 为空表示未播放）。
    #[tracing::instrument(skip_all)]
    pub async fn get_playlists_meta(&self) -> Result<GetPlaylistMetaReturn> {
        debug!("Received get_playlists_meta request");
        let queues = self.db.get_queues()?;
        let queues = queues
            .into_iter()
            .filter(|q| !(q.source_type == SourceType::RemoteLibraryBrowseMirror && q.creator.is_empty()))
            .collect();
        Ok(queues)
    }
    /// 获取指定播放列表（含关联的 music_ids）
    #[tracing::instrument(skip_all, fields(id = %params.id))]
    pub async fn get_playlist(&self, params: GetPlaylistInvoke) -> Result<GetPlaylistReturn> {
        debug!(playlist_id = %params.id, "Received get_playlist request");
        let playlist = self
            .db
            .get_music_list(&params.id)?
            .ok_or_else(|| anyhow!("Playlist with ID {} not found", params.id))?;
        let music_ids = self.get_or_materialize_queue_snapshot_ids(&playlist)?;
        Ok(GetPlaylistReturn {
            music_list: playlist,
            music_ids,
        })
    }
    /// 删除指定播放列表
    #[tracing::instrument(skip_all, fields(playlist_id = %params.playlist_id))]
    pub async fn delete_playlist(&self, params: DeletePlaylistInvoke) -> Result<DeletePlaylistReturn> {
        self.edit_zone_workspace(
            params.zone_target,
            params.remote,
            params.expected_revision,
            lianyin_share::structs::zone_control::ZoneWorkspaceEdit::Delete {
                queue_id: params.playlist_id,
            },
        )
        .await
    }

    pub(super) async fn finish_queue_deletion(
        &self,
        playlist_id: String,
        entry_id: Option<MusicListEntryId>,
        publish: bool,
    ) -> QueueDeletionOutcome {
        let queue_deleted = entry_id.is_none();
        let execution = match entry_id {
            Some(entry_id) => {
                self.music_player_controller
                    .remove_playlist_entry_from_zones(playlist_id, entry_id)
                    .await
            }
            None => {
                self.music_player_controller
                    .clear_deleted_music_list_from_zones(playlist_id)
                    .await
            }
        };
        let mut outcome = execution.unwrap_or_else(|error| QueueDeletionOutcome {
            issues: vec![QueueMutationIssue {
                kind: QueueMutationIssueKind::PlaybackHandoff,
                zone_id: None,
                reason: error.to_string(),
            }],
            superseded_zones: Vec::new(),
            queue_deleted,
        });
        outcome.queue_deleted = queue_deleted;
        // DB is already committed: settle all remaining obligations independently.
        match self.music_player_controller.get_all_zones().await {
            Ok(zones) => {
                for zone in zones {
                    if let Err(error) = self.persist_zone_workspace_state(&zone.id).await {
                        outcome.issues.push(QueueMutationIssue {
                            kind: QueueMutationIssueKind::WorkspacePersistence,
                            zone_id: Some(zone.id),
                            reason: error.to_string(),
                        });
                    }
                }
            }
            Err(error) => outcome.issues.push(QueueMutationIssue {
                kind: QueueMutationIssueKind::WorkspacePersistence,
                zone_id: None,
                reason: error.to_string(),
            }),
        }
        if publish && let Err(error) = self.emit_playlists_changed_snapshot().await {
            outcome.issues.push(QueueMutationIssue {
                kind: QueueMutationIssueKind::ProjectionRefresh,
                zone_id: None,
                reason: error.to_string(),
            });
        }
        outcome
    }
    #[tracing::instrument(skip_all, fields(playlist_id = %params.playlist_id, offset = params.offset, limit = params.limit))]
    pub async fn get_playlist_tracks(&self, params: GetPlaylistTracksInvoke) -> Result<GetPlaylistTracksReturn> {
        let _ = params.view;
        let snapshot = self
            .db
            .query_queue_tracks_snapshot(&params.playlist_id, params.offset, params.limit)?;
        let entries = snapshot.items;
        let total = snapshot.total;
        let ready_meta = snapshot.working_order_meta;
        let queue_playback_state = snapshot.playback_state;
        let resolved_view = ResolvedPlaylistTrackOrderView::QueueWorkingOrder;
        let working_order_summary = self
            .queue_working_order_runtime
            .ready_or_pending_summary(&params.playlist_id, ready_meta.clone())
            .await?;
        let editable_authority = if working_order_summary.state == WorkingOrderAuthorityState::Ready {
            Self::editable_authority_snapshot(&params.playlist_id, ready_meta.as_ref(), queue_playback_state.as_ref())
        } else {
            None
        };
        Ok(GetPlaylistTracksReturn {
            items: entries,
            total,
            has_more: (params.offset as u64).saturating_add(params.limit as u64) < total,
            resolved_view,
            working_order: Some(working_order_summary),
            queue_playback_state,
            editable_authority,
        })
    }
    #[tracing::instrument(skip_all, fields(playlist_id = %params.playlist_id, entry_id = %params.entry_id))]
    pub async fn get_playlist_track_index(
        &self,
        params: GetPlaylistTrackIndexInvoke,
    ) -> Result<GetPlaylistTrackIndexReturn> {
        let _ = params.view;
        self.db.ensure_queue_working_order_initialized(&params.playlist_id)?;
        let resolved_view = ResolvedPlaylistTrackOrderView::QueueWorkingOrder;
        let index = self
            .db
            .get_queue_working_order_track_index(&params.playlist_id, &params.entry_id)?;
        Ok(GetPlaylistTrackIndexReturn { index, resolved_view })
    }
    #[tracing::instrument(skip_all, fields(playlist_id = %params.playlist_id, entry_id = %params.entry_id))]
    pub async fn remove_playlist_track(&self, params: RemovePlaylistTrackInvoke) -> Result<RemovePlaylistTrackReturn> {
        use lianyin_share::structs::zone_control::{ZoneQueueEdit, ZoneQueueRef};
        self.edit_zone_queue(
            ZoneQueueRef {
                target: params.zone_target,
                queue_id: params.playlist_id,
            },
            params.remote,
            ZoneQueueEdit::Remove {
                entry_id: params.entry_id,
            },
        )
        .await
    }
    pub(crate) fn get_or_materialize_queue_snapshot_ids(&self, list: &MusicList) -> Result<Vec<MusicId>> {
        anyhow::ensure!(list.kind == ListKind::Queue, "MusicList {} is not a queue", list.id);
        self.db.resolve_list_ids(list, |snapshot, content| {
            self.music_player_controller
                .commit_selection(|| self.db.install_queue_snapshot(snapshot, content))
        })
    }
}
