use super::*;

#[cfg(not(feature = "local-preview"))]
mod private;

impl Handler {
    pub(super) fn claim_mutation_terminal_resolution(
        error: &crate::device_access::DeviceAdmissionMutationError,
    ) -> Option<ClaimRequestResolutionKind> {
        matches!(
            error,
            crate::device_access::DeviceAdmissionMutationError::PermissionRevoked { .. }
        )
        .then_some(ClaimRequestResolutionKind::PermissionRevoked)
    }

    pub(super) async fn handle_blocked_device_admission(
        &self,
        claim: PendingDeviceClaim,
        gate: crate::device_access::DeviceAdmissionGate,
    ) -> &'static str {
        match gate {
            crate::device_access::DeviceAdmissionGate::AutoFenceRequired => {
                self.device_access_coordinator.restore_pending_claim(claim).await;
                "device admission requires auto-restore fence before approval"
            }
            crate::device_access::DeviceAdmissionGate::Revoking { .. } => {
                self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::PermissionRevoked)
                    .await;
                "device admission is closed before approval"
            }
            crate::device_access::DeviceAdmissionGate::Open => {
                self.device_access_coordinator.restore_pending_claim(claim).await;
                "device admission was blocked with an open gate before approval"
            }
        }
    }

    pub(super) async fn pending_claim_resolution_before_approval(
        &self,
        claim: &PendingDeviceClaim,
    ) -> Option<ClaimRequestResolutionKind> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or_default();
        if claim.expires_at_ms <= now_ms {
            return Some(ClaimRequestResolutionKind::Expired);
        }
        let Some(endpoint_server) = self.endpoint() else {
            return Some(ClaimRequestResolutionKind::RemoteOffline);
        };
        if endpoint_server
            .request_api()
            .ping_endpoint(claim.requester_endpoint_id)
            .await
            .is_err()
        {
            return Some(ClaimRequestResolutionKind::RemoteOffline);
        }
        match self.current_local_device_instance_id(&claim.device_id).await {
            None => Some(ClaimRequestResolutionKind::DeviceGone),
            Some(current_instance_id)
                if claim.device_instance_id.is_some()
                    && claim.device_instance_id.as_deref() != Some(current_instance_id.as_str()) =>
            {
                Some(ClaimRequestResolutionKind::DeviceGone)
            }
            Some(_) => None,
        }
    }

    pub(super) async fn emit_pending_claims_changed(&self) {
        self.emit_sender
            .pending_hw_occupy_claims_changed(lianyin_share::structs::emit::PendingHwOccupyClaimsChangedMsg {
                count: self.device_access_coordinator.pending_claim_count().await,
            })
            .await;
    }

    pub(super) async fn notify_requester_claim_resolution(
        &self,
        claim: &PendingDeviceClaim,
        resolution: ClaimRequestResolutionKind,
    ) {
        if matches!(resolution, ClaimRequestResolutionKind::RemoteOffline) {
            return;
        }
        let owner_name = self
            .db
            .get_auth_identity()
            .map(|identity| identity.display_name)
            .unwrap_or_else(|_| self.local_endpoint_id().to_string());
        let Some(endpoint_server) = self.endpoint() else {
            return;
        };
        let request_id = claim.request_id;
        let requester_endpoint_id = claim.requester_endpoint_id;
        let notification = ClaimRequestResolutionNotification {
            request_id,
            device_id: claim.device_id.clone(),
            device_name: claim.device_name.clone(),
            owner_name,
            resolution: resolution.clone(),
        };
        #[cfg(test)]
        let coordinator = self.device_access_coordinator.clone();
        tokio::spawn(async move {
            #[cfg(test)]
            coordinator
                .record_claim_resolution_notification_attempt(request_id, resolution)
                .await;
            let succeeded = endpoint_server
                .request_api()
                .notify_claim_request_resolution(requester_endpoint_id, notification)
                .await
                .is_ok();
            #[cfg(test)]
            coordinator
                .record_claim_resolution_notification_result(request_id, succeeded)
                .await;
            if !succeeded {
                tracing::warn!(
                    request_id = %request_id,
                    "best-effort claim resolution notification failed"
                );
            }
        });
    }

    pub async fn finalize_pending_claims_resolution(
        &self,
        claims: Vec<PendingDeviceClaim>,
        resolution: ClaimRequestResolutionKind,
    ) {
        for claim in claims {
            self.finalize_pending_claim_resolution(claim, resolution.clone()).await;
        }
    }

    pub async fn finalize_pending_claim_resolution(
        &self,
        claim: PendingDeviceClaim,
        resolution: ClaimRequestResolutionKind,
    ) {
        self.notify_requester_claim_resolution(&claim, resolution.clone()).await;
        self.device_access_coordinator
            .finish_pending_claim(claim.request_id)
            .await;
        self.emit_pending_claims_changed().await;
    }

    pub async fn reconcile_local_device_access_state(&self) -> bool {
        use std::collections::{HashMap, HashSet};
        let mut changed = false;
        let recovery_stage = "local_device_access_reconcile";
        let mut removed_claim_count = 0usize;

        let devices = match self.get_local_output_devices(None).await {
            Ok(devices) => devices,
            Err(error) => {
                warn!(
                    error = %error,
                    "reconcile_local_device_access_state: failed to list local devices"
                );
                return false;
            }
        };

        let current_instances: HashMap<String, Option<String>> = devices
            .into_iter()
            .map(|device| (device.id, device.device_instance_id))
            .collect();

        let session_references = self.device_access_coordinator.list_remote_session_references().await;
        let mut session_keys = HashSet::new();

        for session in session_references {
            let current_instance_id = current_instances
                .get(&session.device_id)
                .and_then(|instance| instance.as_deref());
            let should_drop = current_instances.get(&session.device_id).is_none()
                || (session.device_instance_id.is_some()
                    && session.device_instance_id.as_deref() != current_instance_id);
            if should_drop {
                changed = true;
                info!(
                    recovery_stage = "remote_reference_resolution",
                    action = "stale_candidate",
                    endpoint_id = %session.endpoint_id,
                    device_id = %session.device_id,
                    device_instance_id = ?session.device_instance_id,
                    current_instance_id = ?current_instance_id,
                    "Owner-side remote reference candidate marked stale during local device access reconcile"
                );
                session_keys.insert((session.device_id, session.device_instance_id));
            }
        }

        for (device_id, device_instance_id) in session_keys {
            self.device_access_coordinator
                .drop_sessions_for_device_instance(
                    &self.music_player_controller,
                    &device_id,
                    device_instance_id.as_deref(),
                )
                .await;
        }

        for pending_claim in self.device_access_coordinator.snapshot_pending_claims().await {
            let resolution = match current_instances.get(&pending_claim.device_id) {
                None => Some(ClaimRequestResolutionKind::DeviceGone),
                Some(current_instance_id)
                    if pending_claim.device_instance_id.is_some()
                        && pending_claim.device_instance_id.as_deref() != current_instance_id.as_deref() =>
                {
                    Some(ClaimRequestResolutionKind::DeviceGone)
                }
                Some(_) => None,
            };

            let Some(resolution) = resolution else {
                continue;
            };

            match self
                .device_access_coordinator
                .acquire_pending_claim(pending_claim.request_id)
                .await
            {
                AcquirePendingClaimResult::Acquired(claim) => {
                    changed = true;
                    removed_claim_count += 1;
                    info!(
                        recovery_stage,
                        action = "resolve_stale_pending_claim",
                        device_id = %claim.device_id,
                        device_instance_id = ?claim.device_instance_id,
                        current_instance_id = ?current_instances
                            .get(&claim.device_id)
                            .and_then(|instance| instance.as_deref()),
                        removed_claim_count,
                        "Resolving pending claim during local device access reconcile"
                    );
                    self.finalize_pending_claim_resolution(claim, resolution).await;
                }
                AcquirePendingClaimResult::Expired(claim) => {
                    changed = true;
                    removed_claim_count += 1;
                    info!(
                        recovery_stage,
                        action = "resolve_expired_pending_claim",
                        device_id = %claim.device_id,
                        device_instance_id = ?claim.device_instance_id,
                        current_instance_id = ?current_instances
                            .get(&claim.device_id)
                            .and_then(|instance| instance.as_deref()),
                        removed_claim_count,
                        "Resolving expired pending claim during local device access reconcile"
                    );
                    self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::Expired)
                        .await;
                }
                AcquirePendingClaimResult::AlreadyResolving | AcquirePendingClaimResult::NotFound => {}
            }
        }

        if changed {
            info!(
                recovery_stage,
                action = "complete",
                removed_claim_count,
                "Local device access reconcile removed stale runtime state"
            );
        }

        changed
    }

    pub async fn list_pending_hw_occupy_claims(&self) -> Result<ListPendingHwOccupyClaimsReturn> {
        Ok(self.device_access_coordinator.list_pending_claims().await)
    }

    pub async fn respond_hw_occupy_claim(&self, params: RespondHwOccupyClaimInvoke) -> Result<()> {
        let claim = match self
            .device_access_coordinator
            .acquire_pending_claim(params.request_id)
            .await
        {
            AcquirePendingClaimResult::Acquired(claim) => claim,
            AcquirePendingClaimResult::Expired(claim) => {
                self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::Expired)
                    .await;
                anyhow::bail!("pending claim expired: {}", params.request_id);
            }
            AcquirePendingClaimResult::AlreadyResolving => {
                anyhow::bail!("pending claim already resolving: {}", params.request_id);
            }
            AcquirePendingClaimResult::NotFound => {
                anyhow::bail!("pending claim not found: {}", params.request_id);
            }
        };

        if params.approve {
            if let Some(resolution) = self.pending_claim_resolution_before_approval(&claim).await {
                self.finalize_pending_claim_resolution(claim, resolution).await;
                anyhow::bail!("pending claim no longer approvable: {}", params.request_id);
            }

            let target_device_id = match self
                .resolve_local_runtime_device_id(&claim.device_id, claim.device_instance_id.as_deref())
                .await
            {
                Ok(device_id) => device_id,
                Err(_) => {
                    self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::DeviceGone)
                        .await;
                    anyhow::bail!("device state changed before approval");
                }
            };

            let next = DeviceOccupancy::OccupiedOther {
                owner_endpoint: claim.requester_endpoint_id,
                owner_display_name: claim.requester_name.clone(),
                claim_request_id: Some(claim.request_id),
                claimed_at_ms: Some(claim.created_at_ms),
            };
            let mutation = self
                .device_access_coordinator
                .claim_device_occupancy(
                    &self.db,
                    &self.music_player_controller,
                    &target_device_id,
                    claim.request_id,
                    claim.requester_endpoint_id,
                    vec![DeviceOccupancy::Free],
                    next,
                )
                .await;
            if let Err(error) = &mutation
                && let Some(resolution) = Self::claim_mutation_terminal_resolution(error)
            {
                self.finalize_pending_claim_resolution(claim, resolution).await;
                anyhow::bail!("requester permission was revoked before approval");
            }
            let compare = match mutation {
                Ok(compare) => compare,
                Err(crate::device_access::DeviceAdmissionMutationError::Blocked(snapshot)) => {
                    let error_message = self.handle_blocked_device_admission(claim, snapshot.gate).await;
                    anyhow::bail!("{error_message}");
                }
                Err(crate::device_access::DeviceAdmissionMutationError::PendingClaimRevoked { .. }) => {
                    anyhow::bail!("pending claim was revoked before approval");
                }
                Err(crate::device_access::DeviceAdmissionMutationError::PermissionRevoked { .. }) => unreachable!(
                    "permission-revoked claim mutations are terminally finalized before generic error handling"
                ),
                Err(error) => {
                    self.device_access_coordinator.restore_pending_claim(claim).await;
                    anyhow::bail!("device occupancy approval could not be committed: {error:?}");
                }
            };
            if !matches!(compare, crate::music_player::types::OccupancyCompareResult::Updated) {
                let resolution = match compare {
                    crate::music_player::types::OccupancyCompareResult::NotFound => {
                        ClaimRequestResolutionKind::DeviceGone
                    }
                    crate::music_player::types::OccupancyCompareResult::Updated
                    | crate::music_player::types::OccupancyCompareResult::Mismatch(_) => {
                        ClaimRequestResolutionKind::Conflict
                    }
                };
                self.finalize_pending_claim_resolution(claim, resolution).await;
                anyhow::bail!("device state changed before approval");
            }

            self.device_access_coordinator
                .drop_sessions_for_device_except_endpoint(
                    &self.music_player_controller,
                    &target_device_id,
                    claim.requester_endpoint_id,
                )
                .await;

            self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::Approved)
                .await;
            return Ok(());
        }

        self.finalize_pending_claim_resolution(claim, ClaimRequestResolutionKind::Rejected)
            .await;
        Ok(())
    }
}
