//! Local output configuration and its projection/publication handoff.
use super::*;
use crate::db::LocalDeviceConfigMutation;
use lianyin_share::structs::{
    invoke::{OutputConfigIssue, OutputConfigMutationOutcome, SavedOutputConfig},
    request::DevicesChangedNotificationReason,
};

impl Handler {
    fn validate_device_delay_ms(delay_ms: f32) -> Result<f32> {
        if !delay_ms.is_finite() {
            anyhow::bail!("device delay must be finite");
        }
        if !(0.0..=5000.0).contains(&delay_ms) {
            anyhow::bail!("device delay must be in 0..=5000ms");
        }
        Ok(delay_ms)
    }

    pub async fn set_device_delay(&self, params: SetDeviceDelayInvoke) -> Result<OutputConfigMutationOutcome> {
        let delay_ms = Self::validate_device_delay_ms(params.delay_ms)?;
        self.save_output_config(params.device_id, LocalDeviceConfigMutation::SetDelayMs(delay_ms))
            .await
    }

    pub async fn set_device_enabled(&self, params: SetDeviceEnabledInvoke) -> Result<OutputConfigMutationOutcome> {
        self.save_output_config(params.device_id, LocalDeviceConfigMutation::SetEnabled(params.enabled))
            .await
    }

    pub async fn rename_device(&self, params: RenameDeviceInvoke) -> Result<OutputConfigMutationOutcome> {
        let nickname = params
            .nickname
            .as_deref()
            .map(lianyin_share::user_text::normalize_required_name)
            .transpose()?;
        self.save_output_config(params.device_id, LocalDeviceConfigMutation::SetNickname(nickname))
            .await
    }

    async fn save_output_config(
        &self,
        device_id: DeviceId,
        mutation: LocalDeviceConfigMutation,
    ) -> Result<OutputConfigMutationOutcome> {
        let update_delay = matches!(mutation, LocalDeviceConfigMutation::SetDelayMs(_));
        let update_nickname = matches!(mutation, LocalDeviceConfigMutation::SetNickname(_));
        let saved = self.db.mutate_local_device_config(device_id.clone(), mutation)?;
        if update_nickname {
            if let Some(name) = saved.nickname.as_ref() {
                self.persist_and_publish_zone_output_names(None, &[(device_id.clone(), name.clone())])
                    .await;
            } else if let Ok(devices) = self.get_local_output_devices(None).await {
                self.refresh_visible_zone_output_names(&devices).await;
            }
        }
        let mut issues = Vec::new();
        self.emit_sender.devices_changed(()).await;
        match self.music_player_controller.get_all_zones().await {
            Ok(zones) => {
                if update_delay {
                    for zone in zones.iter().filter(|zone| zone.devices.contains(&device_id)) {
                        if let Err(error) = self
                            .music_player_controller
                            .set_device_delay(zone.id.clone(), device_id.clone(), saved.delay_ms)
                            .await
                        {
                            issues.push(OutputConfigIssue::DelayHandoff {
                                zone_id: zone.id.clone(),
                                message: error.to_string(),
                            });
                        }
                    }
                }
                self.emit_sender.zone_list_changed(zones).await;
            }
            Err(error) => issues.push(OutputConfigIssue::ZoneProjection {
                message: error.to_string(),
            }),
        }
        if let Some(endpoint) = self.endpoint() {
            match endpoint
                .try_broadcast_visible_devices_changed(DevicesChangedNotificationReason::RemoteDeviceGone)
                .await
            {
                Ok(failures) => issues.extend(failures.into_iter().map(|(endpoint_id, error)| {
                    OutputConfigIssue::PeerNotification {
                        endpoint_id,
                        message: error.to_string(),
                    }
                })),
                Err(error) => issues.push(OutputConfigIssue::Publication {
                    message: error.to_string(),
                }),
            }
        }
        Ok(OutputConfigMutationOutcome {
            saved: SavedOutputConfig {
                device_id,
                enabled: saved.enabled,
                nickname: saved.nickname,
                delay_ms: saved.delay_ms,
            },
            issues,
        })
    }

    /// 设置设备音量模式
    pub async fn set_device_volume_mode(&self, params: SetDeviceVolumeModeInvoke) -> Result<()> {
        let device_id = params.device_id;
        let volume_mode = params.volume_mode;
        debug!(
            device_id,
            volume_mode = ?volume_mode,
            "Setting device volume mode"
        );

        self.db.mutate_local_device_config(
            device_id.clone(),
            crate::db::LocalDeviceConfigMutation::SetVolumeMode(volume_mode),
        )?;

        self.emit_sender.devices_changed(()).await;
        let zones = self.music_player_controller.get_all_zones().await?;
        self.emit_sender.zone_list_changed(zones).await;

        debug!(
            device_id,
            volume_mode = ?volume_mode,
            "Device volume mode set"
        );
        Ok(())
    }

    /// 设置设备音质
    #[tracing::instrument(skip_all, fields(device_id = %params.device_id))]
    pub async fn set_device_quality(&self, params: SetDeviceQualityInvoke) -> Result<()> {
        let device_id = params.device_id;
        let quality = params.quality;
        debug!(?quality, "Setting device quality");

        self.db.mutate_local_device_config(
            device_id.clone(),
            crate::db::LocalDeviceConfigMutation::SetSelectedQuality(quality),
        )?;

        self.emit_sender.devices_changed(()).await;
        let zones = self.music_player_controller.get_all_zones().await?;
        self.emit_sender.zone_list_changed(zones).await;

        debug!(device_id, "Device quality set");
        Ok(())
    }
}

#[cfg(test)]
mod gate0_delay_tests {
    use super::Handler;

    #[test]
    fn delay_validation_rejects_without_clamping() {
        assert_eq!(Handler::validate_device_delay_ms(0.0).unwrap(), 0.0);
        assert_eq!(Handler::validate_device_delay_ms(5000.0).unwrap(), 5000.0);
        for invalid in [-0.1, 5000.1, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(Handler::validate_device_delay_ms(invalid).is_err());
        }
    }
}
