use super::*;
use lianyin_share::structs::invoke::{
    DeleteOtherZoneQueuesInvoke, DeleteOtherZoneQueuesReturn, MoveZoneWorkspaceQueueInvoke,
    MoveZoneWorkspaceQueueReturn, RenamePlaylistInvoke, RenamePlaylistReturn,
};
use lianyin_share::structs::zone_control::ZoneWorkspaceEdit;

impl Handler {
    pub async fn rename_playlist(&self, params: RenamePlaylistInvoke) -> Result<RenamePlaylistReturn> {
        use lianyin_share::structs::zone_control::{ZoneQueueEdit, ZoneQueueRef};
        self.edit_zone_queue(
            ZoneQueueRef {
                target: params.zone_target,
                queue_id: params.playlist_id,
            },
            params.remote,
            ZoneQueueEdit::Rename {
                expected_name: params.expected_name,
                name: params.name,
            },
        )
        .await
    }

    pub async fn move_zone_workspace_queue(
        &self,
        params: MoveZoneWorkspaceQueueInvoke,
    ) -> Result<MoveZoneWorkspaceQueueReturn> {
        self.edit_zone_workspace(
            params.zone_target,
            params.remote,
            params.expected_revision,
            ZoneWorkspaceEdit::Move {
                queue_id: params.playlist_id,
                before_queue_id: params.before_queue_id,
            },
        )
        .await
    }

    pub async fn delete_other_zone_queues(
        &self,
        params: DeleteOtherZoneQueuesInvoke,
    ) -> Result<DeleteOtherZoneQueuesReturn> {
        self.edit_zone_workspace(
            params.zone_target,
            params.remote,
            params.expected_revision,
            ZoneWorkspaceEdit::DeleteOthers {
                keep_queue_id: params.keep_playlist_id,
            },
        )
        .await
    }
}
