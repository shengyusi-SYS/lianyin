use super::authority::ControlPlaneFinalizeAuthority;
use super::*;
use lianyin_share::structs::invoke::{SetZoneViewInterestsInvoke, ZonePreferenceIssue};

impl Handler {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn zone_liveness_state(summaries: &[ZoneAuthoritySummary], zone_id: &str) -> ZoneLivenessState {
        if summaries.is_empty() {
            return ZoneLivenessState::Unknown;
        }

        if Self::zone_summary(summaries, zone_id).is_some() {
            ZoneLivenessState::Alive
        } else {
            ZoneLivenessState::Tombstoned
        }
    }

    pub(super) fn roster_entry_from_config(
        config: &lianyin_share::structs::player_state::ZoneConfig,
    ) -> ZoneRosterEntry {
        ZoneRosterEntry {
            id: config.id.clone(),
            name: config.name.clone(),
            devices: config.member_device_ids(),
            sort_order: config.sort_order,
        }
    }

    pub(super) fn frozen_zone_sync_snapshot(
        zone_id: ZoneId,
        transport_preference: ZoneTransportPreference,
        source_preference: lianyin_share::structs::player_state::ZoneSourcePreference,
    ) -> ZoneSyncSnapshot {
        ZoneSyncSnapshot {
            zone_id,
            snapshot_version: 0,
            transport_preference,
            source_preference,
            sync_state: ZoneSyncState::Frozen,
            ..ZoneSyncSnapshot::default()
        }
    }

    pub(super) fn logical_default_projection_public_name(
        default_device_name: &str,
        config: Option<&DeviceConfigPersist>,
        display_device_is_inferred: bool,
    ) -> String {
        if display_device_is_inferred {
            return config
                .map(|cfg| cfg.name.as_str())
                .filter(|name| !name.is_empty() && *name != DEFAULT_DEVICE_ID)
                .unwrap_or("System Default")
                .to_string();
        }

        default_device_name.to_string()
    }

    pub(super) fn logical_default_projection_public_type(
        default_device_type: &str,
        display_device_is_inferred: bool,
    ) -> String {
        if display_device_is_inferred {
            return "DefaultOutput".to_string();
        }

        default_device_type.to_string()
    }

    pub(super) fn build_logical_default_device_projection(
        default_device_name: &str,
        default_device_type: &str,
        channels: Option<u16>,
        occupancy: DeviceOccupancy,
        current_zone_id: Option<&str>,
        config: Option<&DeviceConfigPersist>,
        projection_instance_id: Option<&str>,
        owner_epoch: u64,
        claim_allowed: bool,
        direct_capable: bool,
    ) -> AudioDeviceInfoSerializable {
        AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: DEFAULT_DEVICE_ID.to_string(),
            name: default_device_name.to_string(),
            nickname: config.and_then(|cfg| cfg.nickname.clone()),
            device_type: default_device_type.to_string(),
            sample_rate: None,
            channels,
            is_default: true,
            enabled: config.map(|cfg| cfg.enabled).unwrap_or(true),
            status: if projection_instance_id.is_some() {
                lianyin_share::structs::player_state::DeviceStatus::Connected
            } else {
                lianyin_share::structs::player_state::DeviceStatus::Disconnected
            },
            occupancy: occupancy.clone(),
            direct_capable,
            delay_ms: config.map(|cfg| cfg.delay_ms).unwrap_or(0.0),
            volume_mode: config.map(|cfg| cfg.volume_mode).unwrap_or(VolumeMode::Level),
            current_zone_id: current_zone_id.unwrap_or_default().to_string(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: projection_instance_id.map(ToOwned::to_owned),
            endpoint_id: None,
            client_name: None,
            owner_epoch: Some(owner_epoch),
            remote_owner: Self::local_device_remote_owner(&occupancy),
            claim_allowed,
            share_intent: config.map(|config| config.share_intent).unwrap_or_default(),
            allow_auto_restore: config.is_some_and(|config| config.allow_auto_restore),
            auto_restore_disable_pending: config.is_some_and(|config| config.auto_restore_disable_pending),
            share_revision: config.map(|config| config.share_revision).unwrap_or_default(),
            revocation_state: if config.is_some_and(|config| config.runtime_cleanup_pending.is_some()) {
                DeviceRevocationState::Revoking
            } else {
                DeviceRevocationState::Idle
            },
            restore_state: config.map(|config| config.restore_state),
        }
    }

    pub(super) fn resolve_local_control_target_device_id(
        requested_device_id: &str,
        expected_instance_id: Option<&str>,
        current_instance_id: Option<&str>,
        resolved_device_id: Option<&str>,
    ) -> Result<DeviceId> {
        let Some(current_instance_id) = current_instance_id else {
            anyhow::bail!("Unknown local device: {}", requested_device_id);
        };

        if let Some(expected_instance_id) = expected_instance_id
            && expected_instance_id != current_instance_id
        {
            anyhow::bail!("Local device instance changed: {}", requested_device_id);
        }

        Ok(resolved_device_id.unwrap_or(requested_device_id).to_string())
    }

    /// 获取所有播放区域信息
    pub async fn get_all_zones(&self) -> Result<Vec<ZoneInfo>> {
        let mut zones = self.music_player_controller.get_all_zones().await?;
        zones.sort_by_key(|z| z.sort_order);
        Ok(zones)
    }

    pub async fn set_zone_preference(&self, params: SetZonePreferenceInvoke) -> Result<SetZonePreferenceOutcome> {
        let zone_id = params.zone_id;
        let grant = self.issue_precise_operation_grant(
            &zone_id,
            params.control_authority_revision,
            PreciseGrantEntryPoint::ZoneLifecycleModeReplacement,
        )?;
        let replacement = match self
            .music_player_controller
            .set_zone_preference_with_grant(zone_id.clone(), params.preference, grant)
            .await
        {
            Ok(replacement) => replacement,
            Err(error)
                if matches!(
                    error.downcast_ref::<crate::music_player::types::PreciseCommitError>(),
                    Some(crate::music_player::types::PreciseCommitError::StaleExecution)
                ) =>
            {
                return Ok(SetZonePreferenceOutcome::Rejected {
                    reason: SetZonePreferenceRejectReason::StaleRevision,
                });
            }
            Err(error) => return Err(error),
        };
        let mut issues = Vec::new();
        if let Some(error) = replacement.execution_error {
            issues.push(ZonePreferenceIssue::Execution {
                message: error.to_string(),
            });
        }
        if let Some(message) = replacement.publication_error {
            issues.push(ZonePreferenceIssue::Publication { message });
        }
        Ok(SetZonePreferenceOutcome::Accepted {
            snapshot: replacement.committed_snapshot.snapshot,
            issues,
        })
    }

    /// Change this client's selection; remote observation stays with ZoneManager.
    pub async fn set_current_zone(&self, params: SetCurrentZoneInvoke) -> Result<()> {
        let target = params.target;
        let local = target.host_endpoint_id.to_string() == self.local_endpoint_id();
        self.music_player_controller
            .select_control_target(target.clone())
            .await?;
        if local {
            self.best_effort_publish_current_zone_player_state(
                &target.zone_id,
                "selected local Zone state unavailable",
            )
            .await;
        }
        Ok(())
    }

    /// Replace this GUI's interests; the selected playback target stays independent.
    #[tracing::instrument(skip_all)]
    pub async fn set_zone_view_interests(&self, params: SetZoneViewInterestsInvoke) -> Result<()> {
        self.music_player_controller.set_zone_view_interests(params).await
    }

    /// 创建新的播放区域
    #[tracing::instrument(skip_all)]
    pub async fn create_zone(&self, params: CreateZoneInvoke) -> Result<ZoneId> {
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;
        let device_ids = params.device_ids;
        let device_count = device_ids.len();
        debug!(device_count, "Creating zone");

        let zone_id = Uuid::new_v4().to_string();
        let devices = if device_ids.is_empty() {
            Vec::new()
        } else {
            let devices = self.get_output_devices().await?;
            let zones = self.music_player_controller.get_all_zones().await?;
            Self::validate_create_zone_device_membership(&zone_id, &device_ids, &devices, &zones)?;
            devices
        };

        let zone_id = self
            .music_player_controller
            .create_zone(Some(&zone_id), &name, device_ids)
            .await?;

        if !devices.is_empty() && self.refresh_visible_zone_output_names(&devices).await {
            self.emit_sender.devices_changed(()).await;
        }

        info!(zone_id, device_count, "Zone created");
        Ok(zone_id)
    }

    /// 删除播放区域
    #[tracing::instrument(skip_all, fields(zone_id))]
    pub async fn delete_zone(&self, params: DeleteZoneInvoke) -> Result<()> {
        let zone_id = params.zone_id;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        debug!("Deleting zone");

        let target = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: self.zone_local_endpoint()?,
            zone_id: zone_id.clone(),
        };
        let mut receivers = self.local_audio_receivers.lock().await;
        self.music_player_controller.delete_zone(zone_id.clone()).await?;
        receivers.forget(&target);
        drop(receivers);
        if let Err(error) = self.cancel_zone_catalog_updates(&target) {
            tracing::warn!(%error, zone_id, "Zone deleted but catalog review cleanup was unavailable");
        }

        debug!(zone_id, "Zone deleted");
        Ok(())
    }

    /// 重命名播放区域
    pub async fn rename_zone(&self, params: RenameZoneInvoke) -> Result<()> {
        let zone_id = params.zone_id;
        anyhow::ensure!(zone_id != DEFAULT_ZONE_ID, "Cannot rename default zone");
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;
        debug!(zone_id, "Renaming zone");

        self.music_player_controller
            .rename_zone(zone_id.clone(), name.clone())
            .await?;

        // 触发 ZoneListChanged 使前端 zone roster 和 zone popup 更新名称
        self.finalize_control_plane_write(ControlPlaneFinalizeAuthority::RebuildCommitted, true, None, None)
            .await?;

        debug!(zone_id, "Zone renamed");
        Ok(())
    }
}
