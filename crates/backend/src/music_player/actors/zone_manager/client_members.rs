//! Client exit joins the existing topology owner and exact output cleanup path.

use super::*;

impl ZoneManagerState {
    pub(super) async fn retire_client_relationship(
        &mut self,
        client: iroh::EndpointId,
        before_epoch: u64,
    ) -> Result<()> {
        let db = crate::db::AppDb::get();
        db.abort_zone_joins_before_relationship(client, before_epoch)?;
        for zone in db.get_all_zone_configs()? {
            if let Some(member) = zone
                .collaboration
                .members
                .iter()
                .find(|member| member.endpoint_id == client && member.relationship_epoch < before_epoch)
            {
                self.remove_client_member(zone.id, client, member.membership_id).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn remove_client_member(
        &mut self,
        zone_id: ZoneId,
        client: iroh::EndpointId,
        membership_id: Uuid,
    ) -> Result<()> {
        let zone = self
            .zones
            .get(&zone_id)
            .cloned()
            .ok_or(lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone)?;
        let lifetime = self
            .authorized_zone_lifetimes
            .get(&zone_id)
            .copied()
            .ok_or(lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone)?;
        let device_manager = self
            .device_manager
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DeviceManager unavailable"))?;
        let removed = call!(device_manager, |reply| DeviceManagerMessage::RemoveZoneClient {
            zone_id: zone_id.clone(),
            client,
            membership_id,
            reply,
        })??;
        // Publish removal before any physical output cleanup waits.
        let _ = zone.cast(ZoneMessage::PublishSharedState);
        // No-output members also own input preparation. Revoke that exact
        // membership independently of the output-removal loop below.
        call!(zone, |reply| ZoneMessage::RevokeClientPreparation {
            lifetime,
            client,
            membership_id,
            reply
        })?;
        // Remain in this ZoneManager turn through the original local handoff.
        // Later topology attachment cannot replace an actor before RemoveDevice
        // captures the old execution. Physical release continues with its owner.
        let mut first_error = None;
        for relation in removed {
            let device_id = relation.stable_device_id;
            let outcome = call!(zone, |reply| ZoneMessage::RemoveDevice {
                device_id: device_id.clone(),
                reply
            });
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    first_error.get_or_insert(anyhow::anyhow!(error));
                }
                Err(error) => {
                    first_error.get_or_insert(anyhow::anyhow!(error));
                }
            }
            if let Some(info) = self.zone_infos.get_mut(&zone_id) {
                info.devices.retain(|id| id != &device_id);
            }
        }
        self.rehydrate_external_active_zone_after_membership_change(&zone_id)
            .await;
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }
}
