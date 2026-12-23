use super::*;
impl Handler {
    fn queue_playback_order_mode_for_guard(queue_playback_state: Option<&QueuePlaybackState>) -> PlaybackOrderMode {
        queue_playback_state
            .map(|state| state.order_mode)
            .unwrap_or(PlaybackOrderMode::Sequential)
    }
    pub(crate) fn editable_authority_snapshot(
        queue_id: &str,
        meta: Option<&QueueWorkingOrderMeta>,
        queue_playback_state: Option<&QueuePlaybackState>,
    ) -> Option<PlaylistEditableAuthoritySnapshot> {
        let meta = meta?;
        let guard = PlaylistMoveAuthorityGuard {
            queue_id: queue_id.to_string(),
            working_order_epoch: meta.current_epoch,
            authority_revision: meta.authority_revision,
            order_mode: Self::queue_playback_order_mode_for_guard(queue_playback_state),
            working_state: WorkingOrderAuthorityState::Ready,
            current_base_kind: meta.current_base_kind,
            shuffle_base_kind: queue_playback_state.and_then(|state| state.shuffle_base_kind),
        };
        guard
            .is_ready_move_authority_binding_valid()
            .then_some(PlaylistEditableAuthoritySnapshot { guard })
    }
    /// 按指定排序重写播放列表的曲目顺序
    #[tracing::instrument(skip_all, fields(playlist_id = %params.playlist_id))]
    pub async fn reorder_playlist(&self, params: ReorderPlaylistInvoke) -> Result<ReorderPlaylistReturn> {
        use lianyin_share::structs::zone_control::{ZoneQueueEdit, ZoneQueueRef};
        self.edit_zone_queue(
            ZoneQueueRef {
                target: params.zone_target,
                queue_id: params.playlist_id,
            },
            params.remote,
            ZoneQueueEdit::Sort {
                expected_version: params.expected_version,
                sort_field: params.sort_field,
                sort_order: params.sort_order,
            },
        )
        .await
    }

    pub(super) async fn refresh_committed_queue_order(
        &self,
        zone_id: &str,
        list: MusicList,
        permit: &mut crate::queue_working_order::QueueOrderPublicationPermit,
    ) -> Vec<QueueMutationIssue> {
        let issue = |kind, error: anyhow::Error| {
            vec![QueueMutationIssue {
                kind,
                zone_id: Some(zone_id.to_string()),
                reason: error.to_string(),
            }]
        };
        let entries = match self
            .ordered_entries_for_view(&list.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
            .await
        {
            Ok(entries) => entries,
            Err(error) => return issue(QueueMutationIssueKind::ProjectionRefresh, error),
        };
        let queue_id = list.id.clone();
        if let Err(error) = self.reload_zone_playlist_order(zone_id, list, &entries).await {
            return issue(QueueMutationIssueKind::PlaybackHandoff, error);
        }
        if let Err(error) = self.publish_queue_order_projection(zone_id, &queue_id, permit).await {
            return issue(QueueMutationIssueKind::ProjectionRefresh, error);
        }
        Vec::new()
    }

    pub async fn move_playlist_entry(&self, params: MovePlaylistEntryInvoke) -> Result<MovePlaylistEntryReturn> {
        use lianyin_share::structs::zone_control::{ZoneQueueEdit, ZoneQueueRef};
        self.edit_zone_queue(
            ZoneQueueRef {
                target: params.zone_target,
                queue_id: params.queue_id,
            },
            params.remote,
            ZoneQueueEdit::Move {
                entry_id: params.moved_entry_id,
                target: params.target,
                context: params.authority_guard,
            },
        )
        .await
    }
}
