use super::*;

impl Handler {
    pub async fn get_zone_sync_snapshot(&self, params: GetZoneSyncSnapshotInvoke) -> Result<GetZoneSyncSnapshotReturn> {
        let zone_id = params.zone_id.clone();
        let committed = self
            .music_player_controller
            .get_zone_sync_snapshot(params.zone_id)
            .await
            .or_else(|runtime_error| {
                let mut committed = self
                    .db
                    .get_committed_zone_sync_snapshot(zone_id.clone())?
                    .ok_or(runtime_error)?;
                if let Some(config) = self.db.get_zone_config(zone_id)? {
                    committed.snapshot.transport_preference = config.transport_preference;
                }
                Ok::<_, anyhow::Error>(committed)
            })?;
        Ok(committed.snapshot)
    }

    pub async fn get_control_authority_snapshot(&self) -> Result<GetControlAuthoritySnapshotReturn> {
        self.db
            .get_committed_authority_bundle()?
            .map(|bundle| bundle.publication())
            .ok_or_else(|| anyhow::anyhow!("committed control authority is unavailable"))
    }

    pub async fn get_zone_control_plane_snapshot(
        &self,
        _params: GetZoneControlPlaneSnapshotInvoke,
    ) -> Result<GetZoneControlPlaneSnapshotReturn> {
        self.read_committed_zone_control_plane_snapshot()
    }
}
