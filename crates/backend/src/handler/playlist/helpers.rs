use super::*;

impl Handler {
    pub(crate) async fn require_current_authority_zone_binding(&self) -> Result<(String, u64)> {
        if let Some(guard) = self.music_player_controller.selection_guard() {
            return guard.commit(|| Ok((guard.zone_id.clone(), guard.authority.revision())));
        }
        let authority_snapshot = self.get_control_authority_snapshot().await?;
        authority_snapshot
            .snapshot
            .active_local_zone_id()
            .cloned()
            .map(|zone_id| (zone_id, authority_snapshot.control_authority_revision))
            .ok_or_else(|| anyhow!("control_authority_zone_not_available"))
    }
}
