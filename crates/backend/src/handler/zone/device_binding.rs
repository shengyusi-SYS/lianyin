use super::authority::ControlPlaneFinalizeAuthority;
use super::helpers::extract_supported_qualities;
use super::*;
use lianyin_share::structs::emit::{DeviceRestoreChangeScope, DeviceRestoreChangedMsg};
use lianyin_share::structs::invoke::{ReportLocalAudioSessionInvoke, ResumeZoneOutputInvoke};
use lianyin_share::structs::player_state::RemoteZoneDeviceRelation;
use lianyin_share::structs::request::DevicesChangedNotificationReason;

impl Handler {
    pub(super) async fn persist_and_publish_zone_output_names(
        &self,
        provider: Option<EndpointId>,
        names: &[(String, String)],
    ) -> bool {
        match self.db.refresh_zone_output_names(provider, names) {
            Ok(zones) => {
                let changed = !zones.is_empty();
                for zone_id in zones {
                    if let Err(error) = self.music_player_controller.publish_zone_shared_state(zone_id).await {
                        tracing::warn!(%error, "updated Zone output names could not be published");
                    }
                }
                changed
            }
            Err(error) => {
                tracing::warn!(%error, "could not persist Zone output names");
                false
            }
        }
    }

    pub(super) async fn refresh_visible_zone_output_names(&self, devices: &[AudioDeviceInfoSerializable]) -> bool {
        let mut by_provider: HashMap<Option<EndpointId>, Vec<(String, String)>> = HashMap::new();
        for device in devices {
            let name = device
                .nickname
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&device.name);
            let remote_id = device
                .id
                .strip_prefix("remote:")
                .and_then(|id| id.split_once(':'))
                .map(|(_, id)| id);
            if name == device.id || remote_id == Some(name) {
                continue;
            }
            by_provider
                .entry(device.endpoint_id)
                .or_default()
                .push((device.id.clone(), name.to_string()));
        }
        let mut changed = false;
        for (provider, names) in by_provider {
            changed |= self.persist_and_publish_zone_output_names(provider, &names).await;
        }
        changed
    }
    pub(super) fn compose_remote_relation_restore_authority(
        relation: Option<RemoteRelationRestoreAuthority>,
        terminal_delete_pending: bool,
    ) -> GetRemoteRelationRestoreAuthorityReturn {
        GetRemoteRelationRestoreAuthorityReturn {
            relation,
            terminal_delete_pending,
        }
    }

    pub(super) fn remote_relation_restore_authority_from_relations(
        relations: &[lianyin_share::structs::player_state::RemoteZoneDeviceRelation],
        owner_endpoint_id: EndpointId,
        stable_device_id: &str,
    ) -> Option<RemoteRelationRestoreAuthority> {
        relations
            .iter()
            .find(|relation| {
                relation.owner_endpoint_id == owner_endpoint_id && relation.stable_device_id == stable_device_id
            })
            .map(|relation| RemoteRelationRestoreAuthority {
                share_revision: relation.share_revision,
            })
    }

    pub async fn get_remote_relation_restore_authority(
        &self,
        params: GetRemoteRelationRestoreAuthorityInvoke,
    ) -> Result<GetRemoteRelationRestoreAuthorityReturn> {
        let terminal_delete_pending = self
            .music_player_controller
            .remote_relation_delete_pending(params.owner_endpoint_id, params.stable_device_id.clone())
            .await?;
        if terminal_delete_pending {
            return Ok(Self::compose_remote_relation_restore_authority(None, true));
        }
        let zones = self.db.get_all_zone_configs()?;
        let relation = zones.iter().find_map(|zone| {
            Self::remote_relation_restore_authority_from_relations(
                &zone.remote_device_relations,
                params.owner_endpoint_id,
                &params.stable_device_id,
            )
        });
        Ok(Self::compose_remote_relation_restore_authority(relation, false))
    }

    const PROVISIONAL_RELEASE_RETRY_ATTEMPTS: usize = 4;
    const PROVISIONAL_RELEASE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);

    async fn publish_owner_device_restore_changed(&self, device_id: &str, share_revision: u64) {
        self.emit_sender
            .device_restore_changed(DeviceRestoreChangedMsg {
                scope: DeviceRestoreChangeScope::LocalDevice {
                    stable_device_id: device_id.to_string(),
                },
                share_revision,
            })
            .await;
        if let Some(endpoint) = self.endpoint() {
            endpoint
                .broadcast_visible_devices_changed(DevicesChangedNotificationReason::RemoteDeviceGone)
                .await;
        }
    }

    async fn compensate_provisional_remote_session<F, Fut, E>(provisional_session_id: String, release_session: F)
    where
        F: Fn(String) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::result::Result<(), E>> + Send + 'static,
        E: Send + 'static,
    {
        if release_session(provisional_session_id.clone()).await.is_ok() {
            return;
        }
        tokio::spawn(async move {
            for attempt in 1..=Self::PROVISIONAL_RELEASE_RETRY_ATTEMPTS {
                tokio::time::sleep(Self::PROVISIONAL_RELEASE_RETRY_DELAY).await;
                if release_session(provisional_session_id.clone()).await.is_ok() {
                    tracing::info!(attempt, "provisional remote device session compensation completed");
                    return;
                }
            }
            tracing::warn!(
                attempts = Self::PROVISIONAL_RELEASE_RETRY_ATTEMPTS,
                "provisional remote device session compensation exhausted"
            );
        });
    }

    pub(super) async fn complete_explicit_binding<F, Fut, E>(
        &self,
        zone_id: ZoneId,
        expected_relation: Option<RemoteZoneDeviceRelation>,
        relation: RemoteZoneDeviceRelation,
        device_instance_id: String,
        prepared_default: Option<lianyin_share::structs::request::PreparedDefaultOutput>,
        provisional_session_id: String,
        release_capability: crate::endpoint_server::DeviceSessionReleaseCapability,
        mutation_token: uuid::Uuid,
        join_request_id: Option<uuid::Uuid>,
        release_session: F,
    ) -> Result<()>
    where
        F: Fn(String) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::result::Result<(), E>> + Send + 'static,
        E: Send + 'static,
    {
        let registered = self
            .music_player_controller
            .register_committed_remote_device_session(
                zone_id.clone(),
                expected_relation,
                relation.clone(),
                device_instance_id,
                prepared_default,
                provisional_session_id.clone(),
                release_capability,
                mutation_token,
                join_request_id,
            )
            .await;
        match registered {
            Ok(true) => Ok(()),
            Ok(false) => {
                Self::compensate_provisional_remote_session(provisional_session_id, release_session).await;
                let _ = self
                    .music_player_controller
                    .ensure_committed_remote_relation(zone_id, relation)
                    .await?;
                anyhow::bail!("committed remote relation is pending typed resume convergence")
            }
            Err(error) => {
                Self::compensate_provisional_remote_session(provisional_session_id, release_session).await;
                Err(error)
            }
        }
    }

    pub(super) async fn prepare_existing_explicit_remote_relation(
        &self,
        zone_id: ZoneId,
        relation: RemoteZoneDeviceRelation,
    ) -> Result<Option<crate::music_player::RemoteRelationMutationGuard>> {
        self.music_player_controller
            .prepare_existing_explicit_remote_relation(zone_id, relation)
            .await
    }

    fn owner_retryable_reason(
        error: &crate::device_access::DeviceAdmissionMutationError,
    ) -> DeviceOwnerRetryableReason {
        match error {
            crate::device_access::DeviceAdmissionMutationError::Blocked(_)
            | crate::device_access::DeviceAdmissionMutationError::PendingClaimRevoked { .. }
            | crate::device_access::DeviceAdmissionMutationError::PermissionRevoked { .. } => {
                DeviceOwnerRetryableReason::StateTransitionInProgress
            }
            crate::device_access::DeviceAdmissionMutationError::LocalDeviceInstanceChanged { .. }
            | crate::device_access::DeviceAdmissionMutationError::RuntimeUnavailable { .. } => {
                DeviceOwnerRetryableReason::RuntimeUnavailable
            }
            crate::device_access::DeviceAdmissionMutationError::Retryable { .. }
            | crate::device_access::DeviceAdmissionMutationError::Conflict { .. } => {
                DeviceOwnerRetryableReason::BackendUnavailable
            }
        }
    }

    async fn owner_device_runtime_projection(&self, device_id: &str) -> Result<AudioDeviceInfoSerializable> {
        self.get_local_output_devices(None)
            .await?
            .into_iter()
            .find(|device| device.id == device_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown local device: {device_id}"))
    }

    async fn committed_owner_device_projection(
        &self,
        committed: &DeviceConfigPersist,
    ) -> Result<AudioDeviceInfoSerializable> {
        let mut device = self.owner_device_runtime_projection(&committed.id).await?;
        device.nickname = committed.nickname.clone();
        device.enabled = committed.enabled;
        device.delay_ms = committed.delay_ms;
        device.volume_mode = committed.volume_mode;
        device.selected_quality = committed
            .selected_quality
            .clone()
            .filter(|quality| device.supported_qualities.contains(quality));
        device.direct = committed.direct;
        device.share_intent = committed.share_intent;
        device.allow_auto_restore = committed.allow_auto_restore;
        device.auto_restore_disable_pending = committed.auto_restore_disable_pending;
        device.share_revision = committed.share_revision;
        device.revocation_state = if committed.runtime_cleanup_pending.is_some() {
            DeviceRevocationState::Revoking
        } else {
            DeviceRevocationState::Idle
        };
        device.restore_state = Some(committed.restore_state);
        Ok(device)
    }

    pub async fn set_device_auto_restore(
        &self,
        params: SetDeviceAutoRestoreInvoke,
    ) -> Result<DeviceOwnerMutationOutcome> {
        match self
            .device_access_coordinator
            .set_device_auto_restore(
                &self.db,
                &params.device_id,
                params.expected_share_revision,
                params.allow_auto_restore,
            )
            .await
        {
            Ok(committed) => {
                #[cfg(test)]
                self.device_access_coordinator
                    .wait_owner_projection_after_commit_if_configured()
                    .await;
                match self.committed_owner_device_projection(&committed).await {
                    Ok(device) => Ok(DeviceOwnerMutationOutcome::Committed { device }),
                    Err(_) => Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                        reason: DeviceOwnerRetryableReason::RuntimeUnavailable,
                    }),
                }
            }
            Err(crate::device_access::DeviceAdmissionMutationError::Conflict { current_share_revision }) => {
                Ok(DeviceOwnerMutationOutcome::Conflict { current_share_revision })
            }
            Err(error) => Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                reason: Self::owner_retryable_reason(&error),
            }),
        }
    }

    pub async fn force_revoke_device_sharing(
        &self,
        params: ForceRevokeDeviceSharingInvoke,
    ) -> Result<DeviceOwnerMutationOutcome> {
        let committed = match self
            .device_access_coordinator
            .begin_force_revoke_guarded(
                &self.music_player_controller,
                &self.db,
                &params.device_id,
                params.device_instance_id.as_deref(),
                params.expected_share_revision,
            )
            .await
        {
            Ok(committed) => committed,
            Err(crate::device_access::DeviceAdmissionMutationError::Conflict { current_share_revision }) => {
                return Ok(DeviceOwnerMutationOutcome::Conflict { current_share_revision });
            }
            Err(crate::device_access::DeviceAdmissionMutationError::LocalDeviceInstanceChanged { .. }) => {
                return Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                    reason: DeviceOwnerRetryableReason::RuntimeUnavailable,
                });
            }
            Err(error) => {
                return Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                    reason: Self::owner_retryable_reason(&error),
                });
            }
        };
        let cleanup_generation = committed
            .runtime_cleanup_pending
            .ok_or_else(|| anyhow::anyhow!("force revoke commit omitted cleanup generation"))?;
        self.publish_owner_device_restore_changed(&committed.id, committed.share_revision)
            .await;
        let cleanup_report = self
            .continue_force_revoke_device_sharing(&params.device_id, cleanup_generation)
            .await;
        match cleanup_report {
            crate::music_player::types::DeviceRuntimeCleanupReport::Complete { .. } => {
                let mut committed = committed;
                committed.runtime_cleanup_pending = None;
                #[cfg(test)]
                self.device_access_coordinator
                    .wait_owner_projection_after_commit_if_configured()
                    .await;
                match self.committed_owner_device_projection(&committed).await {
                    Ok(device) => Ok(DeviceOwnerMutationOutcome::Committed { device }),
                    Err(_) => Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                        reason: DeviceOwnerRetryableReason::RuntimeUnavailable,
                    }),
                }
            }
            _ => Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                reason: DeviceOwnerRetryableReason::StateTransitionInProgress,
            }),
        }
    }

    pub(crate) async fn continue_force_revoke_device_sharing(
        &self,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> crate::music_player::types::DeviceRuntimeCleanupReport {
        self.device_access_coordinator
            .revoke_device_runtime_with_pending_claims(
                &self.music_player_controller,
                &self.db,
                device_id,
                cleanup_generation,
                |claims| async move {
                    self.finalize_pending_claims_resolution(claims, ClaimRequestResolutionKind::PermissionRevoked)
                        .await;
                },
            )
            .await
    }

    pub(crate) const ZONE_REMOTE_SYS_GROUPING_DENIED: &'static str = "zone_remote_sys_grouping_denied";
    pub(crate) const ZONE_REMOTE_HW_CONTROL_DENIED: &'static str = "zone_remote_hw_control_denied";

    pub(super) fn remote_zone_device_endpoint(device_id: &str) -> Option<&str> {
        let stripped = device_id.strip_prefix("remote:")?;
        let (endpoint_id, _) = stripped.split_once(':')?;
        Some(endpoint_id)
    }

    pub(super) fn validate_remote_zone_grouping_permission(&self, device_id: &str) -> Result<()> {
        let Some(endpoint_id) = Self::remote_zone_device_endpoint(device_id) else {
            return Ok(());
        };

        self.check_permission(endpoint_id, Permissions::SYS_GROUPING)
            .map_err(|_| anyhow::anyhow!(Self::ZONE_REMOTE_SYS_GROUPING_DENIED))
    }

    pub(super) fn validate_remote_zone_playback_permission(&self, device_id: &str) -> Result<()> {
        let Some(endpoint_id) = Self::remote_zone_device_endpoint(device_id) else {
            return Ok(());
        };

        self.check_permission(endpoint_id, Permissions::HW_CONTROL)
            .map_err(|_| anyhow::anyhow!(Self::ZONE_REMOTE_HW_CONTROL_DENIED))
    }

    pub(super) fn bindable_zone_device<'a>(
        device_id: &str,
        devices: &'a [AudioDeviceInfoSerializable],
    ) -> Result<&'a AudioDeviceInfoSerializable> {
        let device = devices
            .iter()
            .find(|device| device.id == device_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown or reserved device id: {device_id}"))?;
        if !device.enabled {
            anyhow::bail!("Device {device_id} is disabled");
        }
        Ok(device)
    }

    pub(super) fn validate_bindable_zone_device_ids(
        device_ids: &[String],
        devices: &[AudioDeviceInfoSerializable],
    ) -> Result<()> {
        for device_id in device_ids {
            Self::bindable_zone_device(device_id, devices)?;
        }
        Ok(())
    }

    pub(super) fn validate_create_zone_device_membership(
        zone_id: &ZoneId,
        device_ids: &[DeviceId],
        devices: &[AudioDeviceInfoSerializable],
        zones: &[ZoneInfo],
    ) -> Result<()> {
        Self::validate_bindable_zone_device_ids(device_ids, devices)?;

        for device_id in device_ids {
            // Remote members need the session and relation established by add_device_to_zone.
            if Self::remote_zone_device_endpoint(device_id).is_some() {
                anyhow::bail!("Remote outputs must be added after the zone is created");
            }
            if devices
                .iter()
                .find(|device| device.id == *device_id)
                .is_some_and(|device| matches!(device.occupancy, DeviceOccupancy::OccupiedOther { .. }))
            {
                anyhow::bail!("Device {} is occupied by another owner", device_id);
            }

            if let Some(existing_zone_id) = Self::find_conflicting_zone_binding(zones, device_id, zone_id) {
                anyhow::bail!("Device {} already bound to zone {}", device_id, existing_zone_id);
            }
        }

        Ok(())
    }

    pub(super) fn find_conflicting_zone_binding(
        zones: &[ZoneInfo],
        device_id: &DeviceId,
        target_zone: &ZoneId,
    ) -> Option<ZoneId> {
        if device_id == DEFAULT_DEVICE_ID {
            if target_zone == DEFAULT_ZONE_ID {
                return None;
            }

            return zones
                .iter()
                .find(|zone| zone.id != *target_zone && zone.id != DEFAULT_ZONE_ID && zone.devices.contains(device_id))
                .map(|zone| zone.id.clone());
        }

        zones
            .iter()
            .find(|zone| zone.id != *target_zone && zone.devices.contains(device_id))
            .map(|zone| zone.id.clone())
    }

    #[cfg(test)]
    pub(super) fn is_local_device_visible_to_caller(caller: Option<&EndpointId>, occupancy: &DeviceOccupancy) -> bool {
        match caller {
            None => true,
            Some(_) if matches!(occupancy, DeviceOccupancy::Free) => true,
            Some(_) if matches!(occupancy, DeviceOccupancy::OccupiedSelf) => false,
            Some(endpoint_id) => matches!(
                occupancy,
                DeviceOccupancy::OccupiedOther {
                    owner_endpoint, ..
                } if owner_endpoint == endpoint_id
            ),
        }
    }

    pub(super) fn is_local_device_projection_visible_to_caller(
        caller: Option<&EndpointId>,
        occupancy: &DeviceOccupancy,
        share_intent: LocalShareIntent,
        revocation_state: DeviceRevocationState,
    ) -> bool {
        match caller {
            None => true,
            Some(_) if share_intent != LocalShareIntent::Shared => false,
            Some(_) if revocation_state == DeviceRevocationState::Revoking => false,
            Some(_) if matches!(occupancy, DeviceOccupancy::Free) => true,
            Some(_) if matches!(occupancy, DeviceOccupancy::OccupiedSelf) => false,
            Some(endpoint_id) => matches!(
                occupancy,
                DeviceOccupancy::OccupiedOther {
                    owner_endpoint, ..
                } if owner_endpoint == endpoint_id
            ),
        }
    }

    pub(super) fn project_local_device_for_caller(
        caller: Option<&EndpointId>,
        mut device: AudioDeviceInfoSerializable,
    ) -> AudioDeviceInfoSerializable {
        if caller.is_some() {
            device.allow_auto_restore = false;
            device.auto_restore_disable_pending = false;
            device.restore_state = None;
        }
        device
    }

    pub(super) fn local_device_remote_owner(occupancy: &DeviceOccupancy) -> Option<String> {
        match occupancy {
            DeviceOccupancy::OccupiedOther { owner_display_name, .. } => Some(owner_display_name.clone()),
            DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf => None,
        }
    }

    fn hw_occupy_claim_allowed_by_facts(
        peer: Option<&lianyin_share::structs::identity::PeerProfile>,
        policy: &lianyin_share::structs::network_policy::NetworkPolicy,
    ) -> bool {
        peer.map(|peer| peer.relationship_facts(policy).effective_outbound_permissions)
            .unwrap_or_else(|| policy.normalized_unknown_default_permissions())
            .contains(Permissions::HW_OCCUPY)
    }

    pub(super) async fn current_local_device_instance_id(&self, device_id: &str) -> Option<String> {
        self.get_local_output_devices(None)
            .await
            .ok()?
            .into_iter()
            .find(|device| device.id == device_id)
            .and_then(|device| device.device_instance_id)
    }

    pub(crate) async fn resolve_local_runtime_device_id(
        &self,
        requested_device_id: &str,
        expected_instance_id: Option<&str>,
    ) -> Result<DeviceId> {
        let _default_snapshot = self
            .music_player_controller
            .get_default_device_projection_snapshot()
            .await?;

        #[cfg(target_os = "android")]
        if requested_device_id == DEFAULT_DEVICE_ID {
            let target = Self::resolve_local_control_target(
                requested_device_id,
                expected_instance_id,
                _default_snapshot.projection_instance_id.as_deref(),
                _default_snapshot.occupancy_device_id.as_deref(),
                true,
            )?;
            return Ok(target.occupancy_device_id);
        }

        let current_instance_id = self.current_local_device_instance_id(requested_device_id).await;
        let target = Self::resolve_local_control_target(
            requested_device_id,
            expected_instance_id,
            current_instance_id.as_deref(),
            None,
            false,
        )?;
        Ok(target.occupancy_device_id)
    }

    pub(super) fn resolve_local_control_target(
        requested_device_id: &str,
        expected_instance_id: Option<&str>,
        current_instance_id: Option<&str>,
        resolved_device_id: Option<&str>,
        default_actor: bool,
    ) -> Result<ResolvedControlTarget> {
        let occupancy_device_id = Self::resolve_local_control_target_device_id(
            requested_device_id,
            expected_instance_id,
            current_instance_id,
            resolved_device_id,
        )?;
        let actor_device_id = if default_actor {
            DEFAULT_DEVICE_ID.to_string()
        } else {
            occupancy_device_id.clone()
        };
        Ok(ResolvedControlTarget {
            occupancy_device_id,
            actor_device_id,
        })
    }

    #[cfg(test)]
    pub(super) fn persist_local_share_intent(
        db: &crate::db::AppDb,
        requested_device_id: &str,
        share_intent: LocalShareIntent,
    ) -> Result<()> {
        db.mutate_local_device_share_intent(requested_device_id.to_string(), share_intent)?;
        Ok(())
    }

    /// 枚举所有可用的音频输出设备
    pub async fn enum_output_devices(&self) -> Result<()> {
        let devices = self.music_player_controller.get_output_devices().await?;
        for device in devices.iter() {
            debug!(device_id = %device.id, device_name = %device.name, "Device");
        }
        Ok(())
    }

    /// 刷新设备列表（响应 Android 原生设备变化回调）
    pub async fn refresh_devices(&self) -> Result<()> {
        self.music_player_controller.refresh_devices().await
    }

    pub async fn audio_output_became_noisy(&self) -> Result<()> {
        self.music_player_controller.audio_output_became_noisy().await
    }

    pub async fn report_local_audio_session(&self, params: ReportLocalAudioSessionInvoke) -> Result<()> {
        #[cfg(target_os = "ios")]
        return self.music_player_controller.report_local_audio_session(params).await;
        #[cfg(not(target_os = "ios"))]
        {
            let _ = params;
            anyhow::bail!("Local audio-session observations are only provided by the iOS host")
        }
    }

    /// Mobile devices expose a single logical output to both local and remote callers.
    pub(super) fn project_logical_default(
        snapshot: &crate::music_player::types::CommittedLocalDeviceSnapshot,
        config: &DeviceConfigPersist,
        ios_logical_default: bool,
        caller: Option<&EndpointId>,
        caller_can_claim: bool,
        owner_epoch: u64,
    ) -> Option<AudioDeviceInfoSerializable> {
        let route = &snapshot.default_projection;
        let display = route.default_device.as_ref();
        let ready = route.projection_instance_id.is_some();
        // Android can open the system route without a physical display label.
        // An iOS peer may also see a shared output before session activation.
        let listed = if ios_logical_default {
            display.is_some() || caller.is_some()
        } else {
            ready
        };
        let occupancy = &snapshot.default_occupancy;
        let revocation_state = if config.runtime_cleanup_pending.is_some() {
            DeviceRevocationState::Revoking
        } else {
            DeviceRevocationState::Idle
        };
        if !listed
            || !Self::is_local_device_projection_visible_to_caller(
                caller,
                occupancy,
                config.share_intent,
                revocation_state,
            )
        {
            return None;
        }

        let (name, device_type) = match display.filter(|_| !route.display_device_is_inferred) {
            Some(device) => (device.name.clone(), format!("{:?}", device.device_type)),
            None => {
                let name = match config.name.as_str() {
                    "" | DEFAULT_DEVICE_ID => "System Default",
                    name => name,
                };
                (name.to_owned(), "DefaultOutput".to_owned())
            }
        };
        let device = AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: snapshot.output_route_policies.get(DEFAULT_DEVICE_ID).copied(),
            id: DEFAULT_DEVICE_ID.to_owned(),
            name,
            nickname: config.nickname.clone(),
            device_type,
            sample_rate: None,
            channels: snapshot.default_output_channels,
            is_default: true,
            enabled: config.enabled,
            status: if ready {
                lianyin_share::structs::player_state::DeviceStatus::Connected
            } else {
                lianyin_share::structs::player_state::DeviceStatus::Disconnected
            },
            occupancy: occupancy.clone(),
            direct_capable: display.is_some_and(|device| device.direct_capable),
            delay_ms: config.delay_ms,
            volume_mode: config.volume_mode,
            current_zone_id: route.current_holder_zone_id.clone().unwrap_or_default(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: route.projection_instance_id.clone(),
            endpoint_id: None,
            client_name: None,
            owner_epoch: Some(owner_epoch),
            remote_owner: Self::local_device_remote_owner(occupancy),
            claim_allowed: caller_can_claim && ready,
            share_intent: config.share_intent,
            allow_auto_restore: config.allow_auto_restore,
            auto_restore_disable_pending: config.auto_restore_disable_pending,
            share_revision: config.share_revision,
            revocation_state,
            restore_state: Some(config.restore_state),
        };
        Some(Self::project_local_device_for_caller(caller, device))
    }

    /// 获取本机可见输出，移动端只公开系统默认路由。
    pub async fn get_local_output_devices(
        &self,
        caller: Option<EndpointId>,
    ) -> Result<Vec<AudioDeviceInfoSerializable>> {
        let committed_snapshot = self
            .music_player_controller
            .get_committed_local_device_snapshot()
            .await?;
        let device_configs = self.db.get_all_device_configs().unwrap_or_default();
        let mut config_map: HashMap<String, DeviceConfigPersist> =
            device_configs.into_iter().map(|c| (c.id.clone(), c)).collect();
        let caller_can_claim = match caller {
            Some(endpoint_id) => match (self.db.get_peers(), self.db.get_network_policy()) {
                (Ok(peers), Ok(policy)) => {
                    let peer = peers.iter().find(|peer| peer.public_key == endpoint_id);
                    Self::hw_occupy_claim_allowed_by_facts(peer, &policy)
                }
                (Err(error), _) => {
                    warn!(
                        endpoint_id = %endpoint_id,
                        error = %error,
                        "failed to read peers for local device claim gate"
                    );
                    false
                }
                (_, Err(error)) => {
                    warn!(
                        endpoint_id = %endpoint_id,
                        error = %error,
                        "failed to read network policy for local device claim gate"
                    );
                    false
                }
            },
            None => true,
        };

        let ios_logical_default = cfg!(target_os = "ios");
        #[cfg(test)]
        let ios_logical_default = ios_logical_default || committed_snapshot.test_ios_logical_default;
        if cfg!(target_os = "android") || ios_logical_default {
            let config = config_map
                .remove(DEFAULT_DEVICE_ID)
                .unwrap_or_else(|| DeviceConfigPersist::default_for_device(DEFAULT_DEVICE_ID.to_owned()));
            let output = Self::project_logical_default(
                &committed_snapshot,
                &config,
                ios_logical_default,
                caller.as_ref(),
                caller_can_claim,
                self.owner_epoch(),
            );
            return Ok(output.into_iter().collect());
        }

        let devices = committed_snapshot.devices;
        let route_policies = committed_snapshot.output_route_policies;
        let occupancies = committed_snapshot.occupancies;
        let default_snapshot = committed_snapshot.default_projection;
        let all_zones = self.music_player_controller.get_all_zones().await?;
        let default_device_id = default_snapshot
            .default_device
            .as_ref()
            .map(|d| d.id.clone())
            .or_else(|| devices.first().map(|d| d.id.clone()));

        let mut serializable_devices: Vec<AudioDeviceInfoSerializable> = Vec::new();

        for device in devices.iter() {
            let occupancy = occupancies.get(&device.id).cloned().unwrap_or_default();
            let current_zone_id = all_zones
                .iter()
                .find(|z| z.devices.contains(&device.id))
                .map(|z| z.id.clone())
                .unwrap_or_default();

            let default_config = device.default_output_config.as_ref();

            let is_default = default_device_id.as_ref().map(|id| *id == device.id).unwrap_or(false);

            let fallback_config;
            let cfg = if let Some(config) = config_map.get(&device.id) {
                config
            } else {
                fallback_config = DeviceConfigPersist::default_for_device(device.id.clone());
                &fallback_config
            };
            let share_intent = cfg.share_intent;
            let revocation_state = if cfg.runtime_cleanup_pending.is_some() {
                DeviceRevocationState::Revoking
            } else {
                DeviceRevocationState::Idle
            };
            if !Self::is_local_device_projection_visible_to_caller(
                caller.as_ref(),
                &occupancy,
                share_intent,
                revocation_state,
            ) {
                continue;
            }

            let supported_qualities = extract_supported_qualities(device);
            let selected_quality = cfg.selected_quality.clone().filter(|q| supported_qualities.contains(q));

            let projected_device = AudioDeviceInfoSerializable {
                candidate_online: None,
                output_route_policy: route_policies.get(&device.id).copied(),
                id: device.id.clone(),
                name: device.name.clone(),
                nickname: cfg.nickname.clone(),
                device_type: format!("{:?}", device.device_type),
                sample_rate: None,
                channels: default_config.map(|c| c.channels()),
                is_default,
                enabled: cfg.enabled,
                status: lianyin_share::structs::player_state::DeviceStatus::Connected,
                occupancy: occupancy.clone(),
                direct_capable: device.direct_capable,
                delay_ms: cfg.delay_ms,
                volume_mode: cfg.volume_mode,
                current_zone_id,
                supported_qualities,
                selected_quality,
                direct: cfg.direct,
                device_instance_id: Some(device.device_instance_id.clone()),
                endpoint_id: None,
                client_name: None,
                owner_epoch: Some(self.owner_epoch()),
                remote_owner: Self::local_device_remote_owner(&occupancy),
                claim_allowed: caller_can_claim,
                share_intent,
                allow_auto_restore: cfg.allow_auto_restore,
                auto_restore_disable_pending: cfg.auto_restore_disable_pending,
                share_revision: cfg.share_revision,
                revocation_state,
                restore_state: Some(cfg.restore_state),
            };
            serializable_devices.push(Self::project_local_device_for_caller(caller.as_ref(), projected_device));
        }

        serializable_devices.sort_by(|a, b| a.id.cmp(&b.id));

        debug!(
            caller = ?caller,
            count = serializable_devices.len(),
            "Returning local output devices"
        );
        Ok(serializable_devices)
    }

    /// 获取所有可用的输出设备（本地 + 远程）
    pub async fn get_output_devices(&self) -> Result<Vec<AudioDeviceInfoSerializable>> {
        let mut serializable_devices = self.get_local_output_devices(None).await?;
        let all_zones = self.music_player_controller.get_all_zones().await?;

        let remote_devices = self.music_player_controller.list_remote_devices().await?;
        let online_endpoints: std::collections::HashSet<_> = match self.endpoint() {
            Some(endpoint) => endpoint.connected_peers(),
            None => Default::default(),
        };
        for remote_dev in remote_devices {
            let current_zone_id = all_zones
                .iter()
                .find(|z| z.devices.contains(&remote_dev.id))
                .map(|z| z.id.clone())
                .unwrap_or_default();

            serializable_devices.push(AudioDeviceInfoSerializable {
                candidate_online: Some(remote_dev.endpoint_id.is_some_and(|id| online_endpoints.contains(&id))),
                current_zone_id,
                ..remote_dev
            });
        }

        serializable_devices.sort_by(|a, b| a.id.cmp(&b.id));

        debug!(count = serializable_devices.len(), "Returning all output devices");
        Ok(serializable_devices)
    }

    pub async fn claim_device(&self, params: ClaimDeviceInvoke) -> Result<()> {
        let device_id = self
            .resolve_local_runtime_device_id(&params.device_id, params.device_instance_id.as_deref())
            .await?;
        match self
            .device_access_coordinator
            .claim_owner_device(&self.db, &self.music_player_controller, &params.device_id, &device_id)
            .await
            .map_err(|error| anyhow::anyhow!("owner device claim did not commit: {error:?}"))?
        {
            crate::music_player::types::OccupancyCompareResult::Updated => {}
            crate::music_player::types::OccupancyCompareResult::Mismatch(DeviceOccupancy::OccupiedSelf) => {
                return Ok(());
            }
            crate::music_player::types::OccupancyCompareResult::Mismatch(DeviceOccupancy::OccupiedOther {
                owner_display_name,
                ..
            }) => {
                anyhow::bail!("Device is occupied by remote peer: {}", owner_display_name)
            }
            crate::music_player::types::OccupancyCompareResult::Mismatch(DeviceOccupancy::Free)
            | crate::music_player::types::OccupancyCompareResult::NotFound => {
                anyhow::bail!("Failed to claim device due to concurrent occupancy change")
            }
        }

        self.device_access_coordinator
            .drop_sessions_for_device(&self.music_player_controller, &device_id)
            .await;
        Ok(())
    }

    pub async fn release_device(&self, params: ReleaseDeviceInvoke) -> Result<()> {
        let device_id = self
            .resolve_local_runtime_device_id(&params.device_id, params.device_instance_id.as_deref())
            .await?;
        match self
            .device_access_coordinator
            .release_owner_device(&self.db, &self.music_player_controller, &params.device_id, &device_id)
            .await
            .map_err(|error| anyhow::anyhow!("owner device release did not commit: {error:?}"))?
        {
            crate::music_player::types::OccupancyCompareResult::Updated => Ok(()),
            crate::music_player::types::OccupancyCompareResult::Mismatch(DeviceOccupancy::OccupiedOther {
                owner_display_name,
                ..
            }) => {
                anyhow::bail!("Device is occupied by remote peer: {}", owner_display_name)
            }
            crate::music_player::types::OccupancyCompareResult::Mismatch(_)
            | crate::music_player::types::OccupancyCompareResult::NotFound => {
                anyhow::bail!("Failed to release device due to concurrent occupancy change")
            }
        }
    }

    pub async fn force_release_device(&self, params: ForceReleaseDeviceInvoke) -> Result<DeviceOwnerMutationOutcome> {
        let committed = match self
            .device_access_coordinator
            .force_release_remote_occupant(
                &self.music_player_controller,
                &self.db,
                &params.device_id,
                params.device_instance_id.as_deref(),
                params.expected_share_revision,
                params.occupant_endpoint_id,
                params.occupant_claim_request_id,
            )
            .await
        {
            Ok(committed) => committed,
            Err(crate::device_access::DeviceAdmissionMutationError::Conflict { current_share_revision }) => {
                return Ok(DeviceOwnerMutationOutcome::Conflict { current_share_revision });
            }
            Err(error) => {
                return Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                    reason: Self::owner_retryable_reason(&error),
                });
            }
        };
        self.publish_owner_device_restore_changed(&committed.id, committed.share_revision)
            .await;
        #[cfg(test)]
        self.device_access_coordinator
            .wait_owner_projection_after_commit_if_configured()
            .await;
        match self.committed_owner_device_projection(&committed).await {
            Ok(device) => Ok(DeviceOwnerMutationOutcome::Committed { device }),
            Err(_) => Ok(DeviceOwnerMutationOutcome::SuspendedRetryable {
                reason: DeviceOwnerRetryableReason::RuntimeUnavailable,
            }),
        }
    }

    pub(super) async fn validate_zone_output_add(
        &self,
        params: &AddDeviceToZoneInvoke,
    ) -> Result<AudioDeviceInfoSerializable> {
        let zone_id = &params.zone_id;
        let device_id = &params.device_id;
        if zone_id == lianyin_share::structs::player_state::DEFAULT_ZONE_ID {
            anyhow::bail!("Cannot modify devices of default zone");
        }

        let devices = self.get_output_devices().await?;
        let device = Self::bindable_zone_device(&device_id, &devices)?;
        self.validate_remote_zone_grouping_permission(&device_id)?;
        self.validate_remote_zone_playback_permission(&device_id)?;
        let viewer: EndpointId = self.local_endpoint_id().parse()?;
        if device
            .occupancy
            .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
        {
            anyhow::bail!("Device {} is occupied by another owner", device_id);
        }

        let zones = self.music_player_controller.get_all_zones().await?;
        anyhow::ensure!(
            zones.iter().any(|zone| &zone.id == zone_id),
            lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone
        );
        if let Some(existing_zone_id) = Self::find_conflicting_zone_binding(&zones, &device_id, &zone_id) {
            anyhow::bail!("Device {} already bound to zone {}", device_id, existing_zone_id);
        }
        Ok(device.clone())
    }

    /// 向区域添加设备。审批前和提交前共用同一准入检查。
    #[tracing::instrument(skip_all, fields(zone_id, device_id))]
    pub(super) async fn attach_device_to_zone(
        &self,
        params: AddDeviceToZoneInvoke,
        join_request_id: Option<uuid::Uuid>,
    ) -> Result<()> {
        let device = self.validate_zone_output_add(&params).await?;
        let zone_id = params.zone_id;
        let device_id = params.device_id;
        let viewer: EndpointId = self.local_endpoint_id().parse()?;
        tracing::Span::current().record("zone_id", &zone_id.as_str());
        tracing::Span::current().record("device_id", &device_id.as_str());

        info!(device_id, zone_id, "Adding device to zone");

        if let Some(endpoint_id_str) = Self::remote_zone_device_endpoint(&device_id) {
            let endpoint_id = endpoint_id_str
                .parse::<lianyin_share::EndpointId>()
                .map_err(|_| anyhow::anyhow!("invalid remote endpoint identity"))?;
            let remote_device_id = device_id
                .strip_prefix("remote:")
                .and_then(|value| value.split_once(':'))
                .map(|(_, remote_device_id)| remote_device_id)
                .filter(|remote_device_id| !remote_device_id.is_empty())
                .ok_or_else(|| anyhow::anyhow!("invalid remote device identity"))?;
            let device_instance_id = match device.device_instance_id.clone() {
                Some(instance) => instance,
                None if device.is_unavailable_remote_default_output() => String::new(),
                None => anyhow::bail!("remote device instance is unavailable"),
            };
            let existing_relation = self.db.get_zone_config(zone_id.clone())?.and_then(|zone| {
                zone.remote_device_relations
                    .into_iter()
                    .find(|relation| relation.stable_device_id == device_id)
            });
            let mut prepared_guard = None;
            if let Some(existing_relation) = existing_relation.clone() {
                if existing_relation.owner_endpoint_id != endpoint_id {
                    anyhow::bail!("existing remote device relation requires authority convergence")
                }
                if existing_relation.share_revision == device.share_revision {
                    prepared_guard = self
                        .prepare_existing_explicit_remote_relation(zone_id.clone(), existing_relation.clone())
                        .await?;
                    if prepared_guard.is_none() {
                        if let Some(request_id) = join_request_id {
                            let relation = existing_relation.clone();
                            anyhow::ensure!(
                                self.music_player_controller
                                    .commit_existing_remote_zone_membership(zone_id.clone(), relation, request_id,)
                                    .await?,
                                "output relation changed during membership repair"
                            );
                        }
                        self.music_player_controller
                            .ensure_remote_relation_attached(zone_id.clone(), device_id.clone())
                            .await?;
                        self.music_player_controller
                            .resume_zone_output(zone_id.clone(), device_id.clone(), None)
                            .await?;
                        if self
                            .refresh_visible_zone_output_names(std::slice::from_ref(&device))
                            .await
                        {
                            self.emit_sender.devices_changed(()).await;
                        }
                        info!(device_id, zone_id, "Existing live remote device relation reused");
                        return Ok(());
                    }
                }
            }
            let mut mutation_guard = match prepared_guard {
                Some(guard) => guard,
                None => self
                    .music_player_controller
                    .reserve_remote_relation_mutation(device_id.clone())
                    .await?
                    .ok_or(lianyin_share::structs::zone_control::ZoneAccessError::Conflict)?,
            };
            let request_api = self.endpoint_or_err()?.request_api();
            let response = request_api
                .request_device_session(
                    endpoint_id_str,
                    lianyin_share::structs::request::DeviceSessionRequest {
                        zone_target: Some(lianyin_share::structs::zone_control::ZoneTarget {
                            zone_id: zone_id.clone(),
                            host_endpoint_id: viewer,
                        }),
                        zone_join: join_request_id.map(|request_id| {
                            lianyin_share::structs::zone_control::ZoneDeviceJoinContext {
                                target: lianyin_share::structs::zone_control::ZoneTarget {
                                    zone_id: zone_id.clone(),
                                    host_endpoint_id: viewer,
                                },
                                request_id,
                            }
                        }),
                        mode: lianyin_share::structs::request::DeviceSessionRequestMode::ExplicitBind {
                            observed_share_revision: device.share_revision,
                        },
                        stable_device_id: remote_device_id.to_string(),
                        device_instance_id: device_instance_id.clone(),
                    },
                )
                .await
                .map_err(|error| {
                    tracing::warn!(
                        event = "explicit_device_session_request_failed",
                        endpoint_id = %endpoint_id_str,
                        device_id = %remote_device_id,
                        requested_instance_id = %device_instance_id,
                        observed_share_revision = device.share_revision,
                        error = %error,
                        "explicit device binding request failed"
                    );
                    let message = format!("remote device session request failed: {error}");
                    anyhow::Error::new(error).context(message)
                })?;
            let (provisional_session_id, share_revision, resume_epoch_token, grant_epoch, prepared_default) =
                match response {
                    lianyin_share::structs::request::DeviceSessionResponse::ExplicitEstablished {
                        provisional_session_id,
                        share_revision,
                        resume_epoch_token,
                        grant_epoch,
                        prepared_output,
                    } => (
                        provisional_session_id,
                        share_revision,
                        resume_epoch_token,
                        grant_epoch,
                        prepared_output,
                    ),
                    lianyin_share::structs::request::DeviceSessionResponse::Rejected(rejected) => {
                        return Err(crate::endpoint_client::DeviceSessionRequestError::Rejected(rejected).into());
                    }
                    _ => {
                        anyhow::bail!("remote device session returned a mismatched success mode")
                    }
                };
            let device_instance_id = prepared_default
                .as_ref()
                .map_or(device_instance_id, |output| output.device_instance_id.clone());
            let release_endpoint = endpoint_id_str.to_string();
            let release_api = request_api.clone();
            let release_session = move |session_id: String| {
                let request_api = release_api.clone();
                let endpoint_id = release_endpoint.clone();
                async move { request_api.release_device_session(&endpoint_id, &session_id).await }
            };
            let membership = match join_request_id {
                Some(request_id) => lianyin_share::structs::player_state::RemoteOutputMembership::Member {
                    membership_id: self
                        .db
                        .zone_control_member(&zone_id, endpoint_id)
                        .map(|member| member.membership_id)
                        .unwrap_or(request_id),
                },
                None => lianyin_share::structs::player_state::RemoteOutputMembership::Independent,
            };
            let committed_relation = RemoteZoneDeviceRelation {
                membership,
                stable_device_id: device_id.clone(),
                owner_endpoint_id: endpoint_id,
                share_revision,
                resume_epoch_token,
                captured_grant_epoch: grant_epoch,
            };
            let mutation_token = mutation_guard.token();
            let register_result = self
                .complete_explicit_binding(
                    zone_id.clone(),
                    existing_relation,
                    committed_relation,
                    device_instance_id,
                    prepared_default,
                    provisional_session_id,
                    crate::endpoint_server::DeviceSessionReleaseCapability::new(request_api, endpoint_id),
                    mutation_token,
                    join_request_id,
                    release_session,
                )
                .await;
            if register_result.is_ok() {
                mutation_guard.disarm();
            }
            register_result?;

            self.music_player_controller
                .ensure_remote_relation_attached(zone_id.clone(), device_id.clone())
                .await?;
            self.music_player_controller
                .resume_zone_output(zone_id.clone(), device_id.clone(), None)
                .await?;
            let committed = self
                .music_player_controller
                .get_zone_sync_snapshot(zone_id.clone())
                .await?;
            let (zone_sync_snapshot, owner_commit) = self
                .persist_zone_control_plane_atomic(&zone_id, committed, None, |_| Ok(()))
                .await?;
            self.finalize_control_plane_write(
                ControlPlaneFinalizeAuthority::AlreadyCommitted(owner_commit.authority),
                true,
                owner_commit.sync_changed.then_some(zone_sync_snapshot),
                None,
            )
            .await?;
            if self
                .refresh_visible_zone_output_names(std::slice::from_ref(&device))
                .await
            {
                self.emit_sender.devices_changed(()).await;
            }
            info!(device_id, zone_id, "Remote device relation committed and attached");
            return Ok(());
        }

        self.music_player_controller
            .add_device_to_zone(zone_id.clone(), device_id.clone())
            .await?;
        let committed = self
            .music_player_controller
            .get_zone_sync_snapshot(zone_id.clone())
            .await?;
        let (zone_sync_snapshot, owner_commit) = self
            .persist_zone_control_plane_atomic(&zone_id, committed, None, |config| {
                if !config.device_ids.contains(&device_id) {
                    config.device_ids.push(device_id.clone());
                }
                Ok(())
            })
            .await?;
        self.finalize_control_plane_write(
            ControlPlaneFinalizeAuthority::AlreadyCommitted(owner_commit.authority),
            true,
            owner_commit.sync_changed.then_some(zone_sync_snapshot),
            None,
        )
        .await?;

        self.music_player_controller
            .resume_zone_output(zone_id.clone(), device_id.clone(), None)
            .await?;

        if self
            .refresh_visible_zone_output_names(std::slice::from_ref(&device))
            .await
        {
            self.emit_sender.devices_changed(()).await;
        } else if let Err(error) = self
            .music_player_controller
            .publish_zone_shared_state(zone_id.clone())
            .await
        {
            tracing::warn!(%zone_id, %error, "updated Zone output roster could not be published");
        }

        info!(device_id, zone_id, "Device added to zone");
        Ok(())
    }

    /// Release the selected route only. The sync snapshot reports actual participation.
    pub async fn resume_zone_output(&self, params: ResumeZoneOutputInvoke) -> Result<()> {
        anyhow::ensure!(
            self.music_player_controller
                .resume_zone_output(params.zone_id, params.device_id, Some(params.observed_version))
                .await?,
            "output route could not be resumed"
        );
        Ok(())
    }

    /// 从区域移除设备
    pub async fn remove_device_from_zone(&self, params: RemoveDeviceFromZoneInvoke) -> Result<()> {
        let zone_id = params.zone_id;
        let device_id = params.device_id;

        if zone_id == lianyin_share::structs::player_state::DEFAULT_ZONE_ID {
            anyhow::bail!("Cannot modify devices of default zone");
        }

        debug!(device_id, zone_id, "Removing device from zone");

        self.music_player_controller
            .remove_device_from_zone(zone_id.clone(), device_id.clone())
            .await?;

        let committed = self
            .music_player_controller
            .get_zone_sync_snapshot(zone_id.clone())
            .await?;
        let (zone_sync_snapshot, owner_commit) = self
            .persist_zone_control_plane_atomic(&zone_id, committed, None, |config| {
                config
                    .device_ids
                    .retain(|configured_device_id| configured_device_id != &device_id);
                config.remove_output_metadata(&device_id);
                Ok(())
            })
            .await?;
        self.finalize_control_plane_write(
            ControlPlaneFinalizeAuthority::AlreadyCommitted(owner_commit.authority),
            true,
            owner_commit.sync_changed.then_some(zone_sync_snapshot),
            None,
        )
        .await?;

        // The shared view reads membership from the saved configuration.
        if Self::remote_zone_device_endpoint(&device_id).is_none()
            && let Err(error) = self
                .music_player_controller
                .publish_zone_shared_state(zone_id.clone())
                .await
        {
            tracing::warn!(%zone_id, %error, "updated Zone output roster could not be published");
        }
        debug!(device_id, zone_id, "Device removed from zone");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;
    use lianyin_share::structs::{
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        network_policy::NetworkPolicy,
    };

    use super::*;

    fn peer(outbound_trust: OutboundTrust, inbound_trust: InboundTrust, permissions: Permissions) -> PeerProfile {
        PeerProfile {
            public_key: SecretKey::generate().public(),
            display_name: "peer".to_string(),
            alias: String::new(),
            device_type: DeviceType::Desktop,
            outbound_trust,
            permissions,
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust,
            remote_permissions: None,
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: None,
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        }
    }

    #[test]
    fn device_binding_claim_allowed_bound_unknown_is_fail_closed() {
        let peer = peer(OutboundTrust::Bound, InboundTrust::Unknown, Permissions::all());

        assert!(!Handler::hw_occupy_claim_allowed_by_facts(
            Some(&peer),
            &NetworkPolicy::public_jukebox()
        ));
    }

    #[test]
    fn device_binding_claim_allowed_bound_authorized_is_fail_closed_before_normalization() {
        let peer = peer(OutboundTrust::Bound, InboundTrust::Authorized, Permissions::all());

        assert!(!Handler::hw_occupy_claim_allowed_by_facts(
            Some(&peer),
            &NetworkPolicy::public_jukebox()
        ));
    }

    #[test]
    fn device_binding_claim_allowed_authorized_with_hw_occupy_still_claims() {
        let peer = peer(
            OutboundTrust::Authorized,
            InboundTrust::Unknown,
            Permissions::HW_ENUMERATE | Permissions::HW_CONTROL | Permissions::HW_OCCUPY,
        );

        assert!(Handler::hw_occupy_claim_allowed_by_facts(
            Some(&peer),
            &NetworkPolicy::private()
        ));
    }

    #[test]
    fn owner_projection_includes_private_and_revoking_device() {
        let occupancy = DeviceOccupancy::OccupiedOther {
            owner_endpoint: SecretKey::generate().public(),
            owner_display_name: "remote owner".to_string(),
            claim_request_id: None,
            claimed_at_ms: None,
        };

        assert!(Handler::is_local_device_projection_visible_to_caller(
            None,
            &occupancy,
            LocalShareIntent::Private,
            DeviceRevocationState::Revoking,
        ));
        assert_eq!(
            Handler::local_device_remote_owner(&occupancy).as_deref(),
            Some("remote owner")
        );
    }

    #[test]
    fn third_party_projection_hides_occupied_device_and_owner() {
        let occupying_endpoint = SecretKey::generate().public();
        let third_party = SecretKey::generate().public();
        let occupancy = DeviceOccupancy::OccupiedOther {
            owner_endpoint: occupying_endpoint,
            owner_display_name: "private owner".to_string(),
            claim_request_id: None,
            claimed_at_ms: None,
        };

        assert!(!Handler::is_local_device_projection_visible_to_caller(
            Some(&third_party),
            &occupancy,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));
        assert!(Handler::is_local_device_projection_visible_to_caller(
            Some(&occupying_endpoint),
            &occupancy,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));
    }

    #[test]
    fn third_party_projection_requires_shared_idle_and_free_or_self_occupancy() {
        let caller = SecretKey::generate().public();

        assert!(!Handler::is_local_device_projection_visible_to_caller(
            Some(&caller),
            &DeviceOccupancy::Free,
            LocalShareIntent::Private,
            DeviceRevocationState::Idle,
        ));
        assert!(!Handler::is_local_device_projection_visible_to_caller(
            Some(&caller),
            &DeviceOccupancy::Free,
            LocalShareIntent::Shared,
            DeviceRevocationState::Revoking,
        ));
        assert!(Handler::is_local_device_projection_visible_to_caller(
            Some(&caller),
            &DeviceOccupancy::Free,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));
    }

    #[test]
    fn owner_force_release_refresh_projects_owner_holder_and_third_party_views() {
        let holder = SecretKey::generate().public();
        let third_party = SecretKey::generate().public();
        let occupied = DeviceOccupancy::OccupiedOther {
            owner_endpoint: holder,
            owner_display_name: "holder".to_string(),
            claim_request_id: Some(uuid::Uuid::now_v7()),
            claimed_at_ms: Some(7),
        };

        assert!(Handler::is_local_device_projection_visible_to_caller(
            None,
            &occupied,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));
        assert!(Handler::is_local_device_projection_visible_to_caller(
            Some(&holder),
            &occupied,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));
        assert!(!Handler::is_local_device_projection_visible_to_caller(
            Some(&third_party),
            &occupied,
            LocalShareIntent::Shared,
            DeviceRevocationState::Idle,
        ));

        for caller in [None, Some(&holder), Some(&third_party)] {
            assert!(Handler::is_local_device_projection_visible_to_caller(
                caller,
                &DeviceOccupancy::Free,
                LocalShareIntent::Shared,
                DeviceRevocationState::Idle,
            ));
        }
    }

    #[test]
    fn third_party_projection_redacts_owner_only_restore_fields_on_wire() {
        let caller = SecretKey::generate().public();
        let device = AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: "speaker-a".to_string(),
            name: "Speaker A".to_string(),
            nickname: None,
            device_type: "Speaker".to_string(),
            sample_rate: None,
            channels: Some(2),
            is_default: false,
            enabled: true,
            status: lianyin_share::structs::player_state::DeviceStatus::Connected,
            occupancy: DeviceOccupancy::Free,
            direct_capable: true,
            delay_ms: 0.0,
            volume_mode: VolumeMode::Level,
            current_zone_id: String::new(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: Some("instance-1".to_string()),
            endpoint_id: None,
            client_name: None,
            owner_epoch: Some(4),
            remote_owner: None,
            claim_allowed: true,
            share_intent: LocalShareIntent::Shared,
            allow_auto_restore: true,
            auto_restore_disable_pending: true,
            share_revision: 9,
            revocation_state: DeviceRevocationState::Idle,
            restore_state: Some(lianyin_share::structs::player_state::DeviceRestoreState::Valid),
        };

        let owner_wire = serde_json::to_value(Handler::project_local_device_for_caller(None, device.clone()))
            .expect("serialize owner projection");
        let wire = serde_json::to_value(Handler::project_local_device_for_caller(Some(&caller), device))
            .expect("serialize third-party projection");

        assert_eq!(owner_wire["allow_auto_restore"], true);
        assert_eq!(owner_wire["auto_restore_disable_pending"], true);
        assert_eq!(owner_wire["restore_state"], "Valid");
        assert_eq!(wire["allow_auto_restore"], false);
        assert_eq!(wire["auto_restore_disable_pending"], false);
        assert!(wire["restore_state"].is_null());
        assert_eq!(wire["share_revision"], 9);
        assert_eq!(wire["device_instance_id"], "instance-1");
        assert_eq!(wire["share_intent"], "Shared");
    }

    #[test]
    fn durable_remote_relation_authority_matches_owner_and_stable_device() {
        let owner = SecretKey::generate().public();
        let other_owner = SecretKey::generate().public();
        let relations = vec![
            lianyin_share::structs::player_state::RemoteZoneDeviceRelation {
                membership: Default::default(),
                stable_device_id: "speaker-a".to_string(),
                owner_endpoint_id: other_owner,
                share_revision: 3,
                resume_epoch_token: lianyin_share::structs::player_state::ResumeEpochToken::generate(),
                captured_grant_epoch: 1,
            },
            lianyin_share::structs::player_state::RemoteZoneDeviceRelation {
                membership: Default::default(),
                stable_device_id: "speaker-a".to_string(),
                owner_endpoint_id: owner,
                share_revision: 7,
                resume_epoch_token: lianyin_share::structs::player_state::ResumeEpochToken::generate(),
                captured_grant_epoch: 2,
            },
        ];

        assert_eq!(
            Handler::remote_relation_restore_authority_from_relations(&relations, owner, "speaker-a")
                .map(|authority| authority.share_revision),
            Some(7)
        );
        assert!(Handler::remote_relation_restore_authority_from_relations(&relations, owner, "speaker-b").is_none());
    }

    #[test]
    fn terminal_delete_pending_short_circuits_durable_relation_authority() {
        let authority = Handler::compose_remote_relation_restore_authority(None, true);

        assert!(authority.relation.is_none());
        assert!(authority.terminal_delete_pending);
    }
}
