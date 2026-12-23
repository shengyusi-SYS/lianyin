//! Workspace membership is committed by SQLite while this lock protects the Zone.
use super::*;
use lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState;

impl JsonStore {
    pub(crate) fn update_zone_workspace_selection(
        &self,
        zone_id: &str,
        commit: impl FnOnce() -> Result<PersistedZoneWorkspaceState>,
    ) -> Result<PersistedZoneWorkspaceState> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut zones: Vec<ZoneConfig> = self.load("zones.json")?.unwrap_or_default();
        let zone = zones
            .iter_mut()
            .find(|zone| zone.id == zone_id)
            .ok_or(ZoneAccessError::ZoneGone)?;
        let committed = commit()?;
        // Preserve all other owners, including membership and output relations.
        // Old items remain migration input only; they no longer grant ownership.
        let selection = zone.workspace_state.get_or_insert_with(|| PersistedZoneWorkspaceState {
            zone_id: zone_id.to_owned(),
            ..Default::default()
        });
        if selection.current_queue_id != committed.current_queue_id
            || selection.last_active_queue_id != committed.last_active_queue_id
        {
            selection.current_queue_id = committed.current_queue_id.clone();
            selection.last_active_queue_id = committed.last_active_queue_id.clone();
            self.save_inner("zones.json", &zones)?;
        }
        Ok(committed)
    }
}
