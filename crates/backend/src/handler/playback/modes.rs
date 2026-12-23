//! Playback order is a transport capability with a durable Queue edit result.
use anyhow::Result;
use lianyin_share::structs::{
    invoke::{SetPlaybackOrderModeInvoke, SetPlaybackOrderModeReturn},
    zone_control::{ZoneQueueEdit, ZoneQueueRef},
};

use super::Handler;
use crate::music_player::types::ZoneQueueEditInput;

impl Handler {
    #[tracing::instrument(skip_all, fields(zone_id = %params.guard.target.zone_id))]
    pub async fn set_playback_order_mode(
        &self,
        params: SetPlaybackOrderModeInvoke,
    ) -> Result<SetPlaybackOrderModeReturn> {
        let guard = params.guard;
        let queue = ZoneQueueRef {
            target: guard.target.clone(),
            queue_id: params.queue_id,
        };
        let local = queue.target.host_endpoint_id.to_string() == self.local_endpoint_id();
        Self::check_zone_input_target(local, guard.remote)?;
        let edit = ZoneQueueEdit::SetPlaybackOrder {
            expected_version: params.expected_version,
            mode: params.mode,
        };
        self.db.with_current_playback_selection(&guard, || Ok(()))?;
        #[cfg(not(feature = "local-preview"))]
        if let Some(remote) = guard.remote {
            let api = self.endpoint_or_err()?.request_api();
            let ticket = self.db.with_current_playback_selection(&guard, || {
                api.register_zone_queue_edit(queue, remote.host_runtime_epoch, remote.membership_id, edit)
            })?;
            self.music_player_controller.finish_dispatch_admission();
            return api
                .send_zone_queue_edit(ticket, &self.db, Some(&guard))
                .await
                .map_err(Into::into);
        }
        self.ensure_zone_exists_and_controllable(&queue.target.zone_id).await?;
        let mut scoped = self.clone();
        scoped.music_player_controller = self
            .music_player_controller
            .with_playback_guard(self.db.clone(), guard, None);
        scoped
            .commit_hosted_queue_edit(ZoneQueueEditInput::Local { queue, edit })
            .await
    }
}
