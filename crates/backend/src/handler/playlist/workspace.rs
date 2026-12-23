use super::*;
use crate::music_player::types::{PlaybackProjectionChanged, ZoneOrderProjectionPublication};
use crate::queue_working_order::QueueOrderPublicationPermit;
use lianyin_share::structs::playlist_order::QueueWorkingOrderSummary;
impl Handler {
    pub(crate) async fn read_queue_order_projection(
        &self,
        zone_id: &str,
        queue_id: &str,
    ) -> Result<(
        PlayerState,
        Option<QueueWorkingOrderSummary>,
        Option<QueuePlaybackState>,
    )> {
        let state = self
            .music_player_controller
            .get_player_state_snapshot(zone_id.to_string())
            .await?;
        if state.music_list_id.as_deref() != Some(queue_id) {
            anyhow::bail!(PlaybackProjectionChanged::Generation);
        }
        let working_order = if let Some(summary) = self.queue_working_order_runtime.pending_summary(queue_id).await {
            Some(summary)
        } else {
            self.db.get_queue_working_order_meta(queue_id)?.map(summary_from_meta)
        };
        let queue_playback_state = self.db.get_queue_playback_state(queue_id)?;
        Ok((state, working_order, queue_playback_state))
    }

    pub(super) async fn publish_queue_order_projection(
        &self,
        zone_id: &str,
        queue_id: &str,
        permit: &mut QueueOrderPublicationPermit,
    ) -> Result<()> {
        for attempt in 0..2 {
            let (_player_state, active_working_order, active_queue_playback_state) =
                self.read_queue_order_projection(zone_id, queue_id).await?;
            let seed = self
                .music_player_controller
                .get_zone_startup_playback_seed(zone_id.to_string())
                .await?;
            if seed.player_state.music_list_id.as_deref() != Some(queue_id) {
                anyhow::bail!(PlaybackProjectionChanged::Generation);
            }
            let input = ZoneOrderProjectionPublication {
                expected_control_authority_revision: seed.player_state.control_authority_revision.unwrap_or_default(),
                expected_snapshot_version: seed.committed_sync.snapshot.snapshot_version,
                expected_music_list_id: Some(queue_id.to_string()),
                order_projection_revision: permit.next_revision(),
                active_working_order,
                active_queue_playback_state,
            };
            match self
                .music_player_controller
                .publish_order_projection(zone_id.to_string(), input)
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if attempt == 0 && error.is::<PlaybackProjectionChanged>() => {}
                Err(error) => return Err(error),
            }
        }
        unreachable!("bounded publication retry must return")
    }

    pub(crate) async fn best_effort_publish_queue_order_projection(
        &self,
        zone_id: &str,
        queue_id: &str,
        permit: &mut QueueOrderPublicationPermit,
    ) {
        if let Err(error) = self.publish_queue_order_projection(zone_id, queue_id, permit).await {
            let reason = match error.to_string().as_str() {
                "player_state_publication_generation_mismatch" => "player_state_publication_generation_mismatch",
                "player_state_order_projection_stale" => "player_state_order_projection_stale",
                _ => "player_state_publication_rpc_failed",
            };
            warn!(
                zone_id,
                queue_id,
                mutation_committed = true,
                reason,
                error = %error,
                "queue/order mutation committed but owner publication failed"
            );
        }
    }
    pub(crate) async fn persist_zone_workspace_state(&self, zone_id: &str) -> Result<()> {
        self.queue_working_order_runtime
            .persist_workspace(&self.db, zone_id)
            .await
    }
    pub(crate) async fn player_state_with_playlist_order_view(&self, zone_id: String) -> Result<PlayerState> {
        let state = self
            .music_player_controller
            .get_zone_startup_playback_seed(zone_id)
            .await?
            .player_state;
        Ok(self.stamp_player_state_control_authority_revision(state))
    }
    #[cfg(test)]
    pub(crate) async fn refresh_workspace_state_for_zones(
        &self,
        zone_ids: impl IntoIterator<Item = String>,
    ) -> Result<()> {
        let zone_ids: HashSet<_> = zone_ids.into_iter().collect();
        let mut failures = Vec::new();
        for zone_id in zone_ids {
            let state = match self
                .music_player_controller
                .get_player_state_snapshot(zone_id.clone())
                .await
            {
                Ok(state) => state,
                Err(error) => {
                    failures.push(format!("zone {} refresh snapshot failed: {error}", zone_id));
                    continue;
                }
            };
            let result = if let Some(queue_id) = state.music_list_id {
                if !self
                    .queue_working_order_runtime
                    .workspace_contains_queue(&zone_id, &queue_id)
                    .await
                {
                    self.queue_working_order_runtime
                        .add_workspace_queue(zone_id.clone(), queue_id, false)
                        .await;
                }
                self.persist_zone_workspace_state(zone_id.as_str()).await
            } else {
                self.persist_zone_workspace_state(zone_id.as_str()).await
            };
            if let Err(error) = result {
                failures.push(format!("zone {} refresh workspace failed: {error}", zone_id));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(failures.join("; ")))
        }
    }
    #[tracing::instrument(skip_all, fields(zone_id = %params.zone_id))]
    pub async fn get_zone_workspace_snapshot(
        &self,
        params: GetZoneWorkspaceSnapshotInvoke,
    ) -> Result<GetZoneWorkspaceSnapshotReturn> {
        let queues = self.get_playlists_meta().await?;
        let player_state = self
            .player_state_with_playlist_order_view(params.zone_id.clone())
            .await?;
        let mut runtime_snapshot = self
            .queue_working_order_runtime
            .build_zone_workspace_snapshot(&params.zone_id, &queues, player_state.music_list_id.as_deref(), None)
            .await;
        if let Some(queue_id) = runtime_snapshot.current_queue_id.as_deref() {
            runtime_snapshot.working_order =
                if let Some(summary) = self.queue_working_order_runtime.pending_summary(queue_id).await {
                    Some(summary)
                } else {
                    self.db.get_queue_working_order_meta(queue_id)?.map(summary_from_meta)
                };
            runtime_snapshot.queue_playback_state = self.db.get_queue_playback_state(queue_id)?;
        }
        Ok(runtime_snapshot)
    }
    #[tracing::instrument(skip_all, fields(zone_id = %params.zone_id, playlist_id = %params.playlist_id))]
    pub async fn set_zone_workspace_current_queue(
        &self,
        params: SetZoneWorkspaceCurrentQueueInvoke,
    ) -> Result<SetZoneWorkspaceCurrentQueueReturn> {
        let zone_id = params.zone_id.clone();
        let (authority_zone_id, authority_revision) = self.require_current_authority_zone_binding().await?;
        if authority_zone_id != zone_id {
            anyhow::bail!("zone_workspace_current_queue_authority_mismatch");
        }
        if !self
            .queue_working_order_runtime
            .workspace_contains_queue(&zone_id, &params.playlist_id)
            .await
        {
            anyhow::bail!("zone_workspace_queue_not_found");
        }
        let (confirmed_zone_id, confirmed_revision) = self.require_current_authority_zone_binding().await?;
        if confirmed_zone_id != zone_id || confirmed_revision != authority_revision {
            anyhow::bail!("zone_workspace_current_queue_authority_mismatch");
        }
        self.queue_working_order_runtime
            .set_workspace_current_queue(zone_id.clone(), params.playlist_id.clone())
            .await;
        let mut issues = Vec::new();
        if let Err(error) = self.persist_zone_workspace_state(&zone_id).await {
            issues.push(QueueMutationIssue {
                kind: QueueMutationIssueKind::WorkspacePersistence,
                zone_id: Some(zone_id.clone()),
                reason: error.to_string(),
            });
        }
        Ok(QueueWorkspaceMutationOutcome {
            zone_id,
            queue_id: params.playlist_id,
            snapshot: None,
            issues,
        })
    }
}
