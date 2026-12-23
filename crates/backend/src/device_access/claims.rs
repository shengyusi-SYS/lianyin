use super::*;

#[cfg(not(feature = "local-preview"))]
mod admission;

impl DeviceAccessCoordinator {
    #[cfg(test)]
    pub(crate) async fn take_pending_claims_for_revoke(
        &self,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> Result<Vec<PendingDeviceClaim>, DeviceAdmissionMutationError> {
        let mutation_lock = self.admission_mutation_lock(device_id);
        let _lease = mutation_lock.lock().await;
        let snapshot = self.admission_snapshot(device_id);
        if !matches!(
            snapshot.gate,
            DeviceAdmissionGate::Revoking {
                cleanup_generation: current,
                ..
            } if current == cleanup_generation
        ) {
            return Err(DeviceAdmissionMutationError::Blocked(snapshot));
        }
        Ok(self
            .take_pending_claims_for_physical_device_terminal(device_id, cleanup_generation)
            .await)
    }

    pub async fn list_pending_claims(&self) -> Vec<PendingHwOccupyClaimInfo> {
        let now_ms = now_unix_ms();
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_ms);
        let mut output: Vec<_> = state
            .claims
            .values()
            .filter(|claim| claim.expires_at_ms > now_ms)
            .map(|claim| PendingHwOccupyClaimInfo {
                request_id: claim.request_id,
                requester_endpoint_id: claim.requester_endpoint_id.to_string(),
                requester_name: claim.requester_name.clone(),
                device_id: claim.device_id.clone(),
                device_name: claim.device_name.clone(),
                device_instance_id: claim.device_instance_id.clone(),
                created_at_ms: claim.created_at_ms,
                expires_at_ms: claim.expires_at_ms,
            })
            .collect();
        output.sort_by_key(|claim| claim.created_at_ms);
        output
    }

    pub async fn pending_claim_count(&self) -> usize {
        let now_ms = now_unix_ms();
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_ms);
        state
            .claims
            .values()
            .filter(|claim| claim.expires_at_ms > now_ms)
            .count()
    }

    pub async fn snapshot_pending_claims(&self) -> Vec<PendingDeviceClaim> {
        let now_ms = now_unix_ms();
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_ms);
        state
            .claims
            .values()
            .filter(|claim| claim.expires_at_ms > now_ms)
            .cloned()
            .collect()
    }

    pub async fn acquire_pending_claim(&self, request_id: Uuid) -> AcquirePendingClaimResult {
        let now_ms = now_unix_ms();
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_ms);
        if let Some(claim) = state.claims.remove(&request_id) {
            state.resolving.insert(request_id, claim.clone());
            if claim.expires_at_ms <= now_ms {
                AcquirePendingClaimResult::Expired(claim)
            } else {
                AcquirePendingClaimResult::Acquired(claim)
            }
        } else if state.resolving.contains_key(&request_id) {
            AcquirePendingClaimResult::AlreadyResolving
        } else {
            AcquirePendingClaimResult::NotFound
        }
    }

    pub async fn cancel_pending_claim(
        &self,
        request_id: Uuid,
        requester_endpoint_id: EndpointId,
    ) -> CancelPendingClaimResult {
        let now_ms = now_unix_ms();
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_ms);
        if state
            .claims
            .get(&request_id)
            .is_some_and(|claim| claim.requester_endpoint_id == requester_endpoint_id)
        {
            let claim = state
                .claims
                .remove(&request_id)
                .expect("claim must exist after predicate");
            state.resolving.insert(request_id, claim.clone());
            if claim.expires_at_ms <= now_ms {
                CancelPendingClaimResult::Expired(claim)
            } else {
                CancelPendingClaimResult::Cancelled(claim)
            }
        } else if state.resolving.contains_key(&request_id) {
            CancelPendingClaimResult::AlreadyResolving
        } else {
            CancelPendingClaimResult::NotFound
        }
    }

    pub async fn take_expired_pending_claims(&self) -> Vec<PendingDeviceClaim> {
        let now_ms = now_unix_ms();
        self.take_pending_claims_matching(|claim| claim.expires_at_ms <= now_ms)
            .await
    }

    pub async fn take_pending_claims_of_endpoint(&self, requester_endpoint_id: EndpointId) -> Vec<PendingDeviceClaim> {
        self.take_pending_claims_matching(|claim| claim.requester_endpoint_id == requester_endpoint_id)
            .await
    }

    pub async fn take_pending_claims_of_endpoint_created_no_later(
        &self,
        requester_endpoint_id: EndpointId,
        max_created_at_ms: i64,
        max_request_id: Uuid,
    ) -> Vec<PendingDeviceClaim> {
        self.take_pending_claims_matching(|claim| {
            claim.requester_endpoint_id == requester_endpoint_id
                && claim_created_no_later(claim.created_at_ms, claim.request_id, max_created_at_ms, max_request_id)
        })
        .await
    }

    pub async fn take_pending_claims_for_device(
        &self,
        device_id: &str,
        device_instance_id: Option<&str>,
    ) -> Vec<PendingDeviceClaim> {
        self.take_pending_claims_matching(|claim| {
            claim.device_id == device_id
                && (claim.device_instance_id.as_deref() == device_instance_id || claim.device_instance_id.is_none())
        })
        .await
    }

    pub(super) async fn take_pending_claims_for_physical_device_terminal(
        &self,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> Vec<PendingDeviceClaim> {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        let resolving_claims: Vec<PendingDeviceClaim> = state
            .resolving
            .values()
            .filter(|claim| claim.device_id == device_id)
            .cloned()
            .collect();
        for claim in &resolving_claims {
            state.terminal_resolutions.insert(claim.request_id, cleanup_generation);
        }
        let request_ids: Vec<Uuid> = state
            .claims
            .iter()
            .filter(|(_, claim)| claim.device_id == device_id)
            .map(|(request_id, _)| *request_id)
            .collect();
        let mut terminal_claims = resolving_claims;
        for request_id in request_ids {
            if let Some(claim) = state.claims.remove(&request_id) {
                state.resolving.insert(request_id, claim.clone());
                state.terminal_resolutions.insert(request_id, cleanup_generation);
                terminal_claims.push(claim);
            }
        }
        terminal_claims
    }

    pub(crate) async fn pending_claim_count_for_device(&self, device_id: &str) -> usize {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        state
            .claims
            .values()
            .filter(|claim| claim.device_id == device_id)
            .count()
            + state
                .resolving
                .values()
                .filter(|claim| {
                    claim.device_id == device_id && !state.terminal_resolutions.contains_key(&claim.request_id)
                })
                .count()
    }

    pub async fn finish_pending_claim(&self, request_id: Uuid) {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        state.resolving.remove(&request_id);
        state.terminal_resolutions.remove(&request_id);
    }

    pub(super) async fn remove_pending_claim(&self, request_id: Uuid) {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        state.claims.remove(&request_id);
        state.resolving.remove(&request_id);
        state.terminal_resolutions.remove(&request_id);
    }

    pub(super) async fn pending_claim_approval_is_current(&self, request_id: Uuid, device_id: &str) -> bool {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        state
            .resolving
            .get(&request_id)
            .is_some_and(|claim| claim.device_id == device_id)
            && !state.terminal_resolutions.contains_key(&request_id)
    }

    #[cfg(test)]
    pub(crate) async fn insert_pending_claim_for_test(&self, claim: PendingDeviceClaim) {
        self.pending_claims.lock().await.claims.insert(claim.request_id, claim);
    }

    pub async fn restore_pending_claim(&self, claim: PendingDeviceClaim) {
        let mut state = self.pending_claims.lock().await;
        Self::purge_expired_resolving_claims(&mut state, now_unix_ms());
        let request_id = claim.request_id;
        let Some(resolving_claim) = state.resolving.remove(&request_id) else {
            state.terminal_resolutions.remove(&request_id);
            return;
        };
        if state.terminal_resolutions.remove(&request_id).is_none() {
            state.claims.insert(request_id, resolving_claim);
        }
    }

    pub async fn record_outgoing_claim_request(&self, request: OutgoingDeviceClaimRequest) {
        self.outgoing_claim_requests
            .lock()
            .await
            .insert(request.request_id, request);
    }

    pub async fn get_outgoing_claim_request(&self, request_id: Uuid) -> Option<OutgoingDeviceClaimRequest> {
        self.outgoing_claim_requests.lock().await.get(&request_id).cloned()
    }

    pub async fn take_outgoing_claim_request_if_matches(
        &self,
        request_id: Uuid,
        endpoint_id: EndpointId,
        device_id: &str,
    ) -> Option<OutgoingDeviceClaimRequest> {
        let mut claims = self.outgoing_claim_requests.lock().await;
        if claims
            .get(&request_id)
            .is_some_and(|claim| claim.endpoint_id == endpoint_id && claim.device_id == device_id)
        {
            claims.remove(&request_id)
        } else {
            None
        }
    }

    pub async fn take_outgoing_claim_request_for_endpoint(
        &self,
        request_id: Uuid,
        endpoint_id: EndpointId,
    ) -> Option<OutgoingDeviceClaimRequest> {
        let mut claims = self.outgoing_claim_requests.lock().await;
        if claims
            .get(&request_id)
            .is_some_and(|claim| claim.endpoint_id == endpoint_id)
        {
            claims.remove(&request_id)
        } else {
            None
        }
    }

    pub async fn take_outgoing_claims_of_endpoint(&self, endpoint_id: EndpointId) -> Vec<OutgoingDeviceClaimRequest> {
        self.take_outgoing_claims_matching(|claim| claim.endpoint_id == endpoint_id)
            .await
    }

    pub async fn take_outgoing_claims_of_endpoint_created_no_later(
        &self,
        endpoint_id: EndpointId,
        max_created_at_ms: i64,
        max_request_id: Uuid,
    ) -> Vec<OutgoingDeviceClaimRequest> {
        self.take_outgoing_claims_matching(|claim| {
            claim.endpoint_id == endpoint_id
                && claim_created_no_later(claim.created_at_ms, claim.request_id, max_created_at_ms, max_request_id)
        })
        .await
    }

    pub async fn take_outgoing_claims_of_endpoint_created_before(
        &self,
        endpoint_id: EndpointId,
        max_created_at_ms: i64,
    ) -> Vec<OutgoingDeviceClaimRequest> {
        self.take_outgoing_claims_matching(|claim| {
            claim.endpoint_id == endpoint_id && claim.created_at_ms < max_created_at_ms
        })
        .await
    }

    pub async fn take_expired_outgoing_claim_requests(&self, now_ms: i64) -> Vec<OutgoingDeviceClaimRequest> {
        self.take_outgoing_claims_matching(|claim| claim.expires_at_ms <= now_ms)
            .await
    }

    pub async fn outgoing_claim_endpoint_ids(&self) -> HashSet<EndpointId> {
        self.outgoing_claim_requests
            .lock()
            .await
            .values()
            .map(|claim| claim.endpoint_id)
            .collect()
    }

    async fn take_outgoing_claims_matching<F>(&self, mut predicate: F) -> Vec<OutgoingDeviceClaimRequest>
    where
        F: FnMut(&OutgoingDeviceClaimRequest) -> bool,
    {
        let mut claims = self.outgoing_claim_requests.lock().await;
        let ids: Vec<Uuid> = claims
            .iter()
            .filter(|(_, claim)| predicate(claim))
            .map(|(request_id, _)| *request_id)
            .collect();

        let mut removed = Vec::with_capacity(ids.len());
        for request_id in ids {
            if let Some(claim) = claims.remove(&request_id) {
                removed.push(claim);
            }
        }
        removed
    }

    async fn take_pending_claims_matching<F>(&self, mut predicate: F) -> Vec<PendingDeviceClaim>
    where
        F: FnMut(&PendingDeviceClaim) -> bool,
    {
        let mut state = self.pending_claims.lock().await;
        let ids: Vec<Uuid> = state
            .claims
            .iter()
            .filter(|(_, claim)| predicate(claim))
            .map(|(request_id, _)| *request_id)
            .collect();

        let mut removed = Vec::with_capacity(ids.len());
        for request_id in ids {
            if let Some(claim) = state.claims.remove(&request_id) {
                state.resolving.insert(request_id, claim.clone());
                removed.push(claim);
            }
        }
        removed
    }

    fn purge_expired_resolving_claims(state: &mut PendingClaimState, now_ms: i64) {
        let expired_request_ids: Vec<Uuid> = state
            .resolving
            .iter()
            .filter(|(_, claim)| claim.expires_at_ms <= now_ms)
            .map(|(request_id, _)| *request_id)
            .collect();
        for request_id in expired_request_ids {
            state.resolving.remove(&request_id);
            state.terminal_resolutions.remove(&request_id);
        }
    }

    /// 释放指定远端节点持有的所有 occupancy 锁，不影响仍被允许的播放 session。
    pub async fn release_claims_of(&self, music_player_controller: &MusicPlayerController, endpoint_id: EndpointId) {
        let occupancies = match music_player_controller.get_local_device_occupancies().await {
            Ok(occupancies) => occupancies,
            Err(error) => {
                tracing::warn!(error = %error, endpoint_id = %endpoint_id, "release_claims_of: failed to get occupancies");
                return;
            }
        };

        let claimed_devices = Self::claimed_devices_for_release(occupancies, endpoint_id);

        if claimed_devices.is_empty() {
            return;
        }

        tracing::info!(endpoint_id = %endpoint_id, count = claimed_devices.len(), "release_claims_of: clearing occupancies");
        for (device_id, current) in claimed_devices {
            match music_player_controller
                .compare_and_set_device_occupancy(device_id.clone(), vec![current], DeviceOccupancy::Free)
                .await
            {
                Ok(crate::music_player::types::OccupancyCompareResult::Updated)
                | Ok(crate::music_player::types::OccupancyCompareResult::Mismatch(_))
                | Ok(crate::music_player::types::OccupancyCompareResult::NotFound) => {}
                Err(error) => {
                    tracing::warn!(error = %error, device_id, "release_claims_of: compare_and_set_device_occupancy failed");
                }
            }
        }
    }

    pub async fn release_claims_of_endpoint_created_no_later(
        &self,
        music_player_controller: &MusicPlayerController,
        endpoint_id: EndpointId,
        max_claimed_at_ms: i64,
        max_claim_request_id: Uuid,
    ) {
        let occupancies = match music_player_controller.get_local_device_occupancies().await {
            Ok(occupancies) => occupancies,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    endpoint_id = %endpoint_id,
                    "release_claims_of_endpoint_created_no_later: failed to get occupancies"
                );
                return;
            }
        };

        let claimed_devices = Self::claimed_devices_for_release_created_no_later(
            occupancies,
            endpoint_id,
            max_claimed_at_ms,
            max_claim_request_id,
        );

        if claimed_devices.is_empty() {
            return;
        }

        tracing::info!(
            endpoint_id = %endpoint_id,
            count = claimed_devices.len(),
            max_claimed_at_ms,
            max_claim_request_id = %max_claim_request_id,
            "runtime cleanup: clearing fenced occupancies"
        );
        for (device_id, current) in claimed_devices {
            match music_player_controller
                .compare_and_set_device_occupancy(device_id.clone(), vec![current], DeviceOccupancy::Free)
                .await
            {
                Ok(crate::music_player::types::OccupancyCompareResult::Updated)
                | Ok(crate::music_player::types::OccupancyCompareResult::Mismatch(_))
                | Ok(crate::music_player::types::OccupancyCompareResult::NotFound) => {}
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        device_id,
                        "release_claims_of_endpoint_created_no_later: compare_and_set_device_occupancy failed"
                    );
                }
            }
        }
    }

    pub(super) fn claimed_devices_for_release(
        occupancies: HashMap<String, DeviceOccupancy>,
        endpoint_id: EndpointId,
    ) -> Vec<(String, DeviceOccupancy)> {
        occupancies
            .into_iter()
            .filter_map(|(device_id, occupancy)| match occupancy {
                DeviceOccupancy::OccupiedOther { owner_endpoint, .. } if owner_endpoint == endpoint_id => {
                    Some((device_id, occupancy))
                }
                DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf | DeviceOccupancy::OccupiedOther { .. } => None,
            })
            .collect()
    }

    pub(super) fn claimed_devices_for_release_created_no_later(
        occupancies: HashMap<String, DeviceOccupancy>,
        endpoint_id: EndpointId,
        max_claimed_at_ms: i64,
        max_claim_request_id: Uuid,
    ) -> Vec<(String, DeviceOccupancy)> {
        occupancies
            .into_iter()
            .filter_map(|(device_id, occupancy)| match occupancy {
                DeviceOccupancy::OccupiedOther {
                    owner_endpoint,
                    claim_request_id: Some(claim_request_id),
                    claimed_at_ms: Some(claimed_at_ms),
                    ..
                } if owner_endpoint == endpoint_id
                    && claim_created_no_later(
                        claimed_at_ms,
                        claim_request_id,
                        max_claimed_at_ms,
                        max_claim_request_id,
                    ) =>
                {
                    Some((device_id, occupancy))
                }
                DeviceOccupancy::Free | DeviceOccupancy::OccupiedSelf | DeviceOccupancy::OccupiedOther { .. } => None,
            })
            .collect()
    }
}

fn claim_created_no_later(created_at_ms: i64, request_id: Uuid, max_created_at_ms: i64, max_request_id: Uuid) -> bool {
    created_at_ms < max_created_at_ms || (created_at_ms == max_created_at_ms && request_id <= max_request_id)
}

#[cfg(test)]
mod outgoing_claim_tests {
    use iroh::SecretKey;
    use uuid::Uuid;

    use super::*;
    use crate::device_access::OutgoingDeviceClaimRequest;

    fn endpoint_id() -> EndpointId {
        SecretKey::generate().public()
    }

    fn outgoing_claim(
        endpoint_id: EndpointId,
        request_id: Uuid,
        device_id: &str,
        created_at_ms: i64,
        expires_at_ms: i64,
    ) -> OutgoingDeviceClaimRequest {
        OutgoingDeviceClaimRequest {
            request_id,
            endpoint_id,
            device_id: device_id.to_string(),
            created_at_ms,
            expires_at_ms,
        }
    }

    #[tokio::test]
    async fn outgoing_claim_request_take_if_matches_is_atomic_even_after_expiry() {
        let coordinator = DeviceAccessCoordinator::new();
        let endpoint_id = endpoint_id();
        let request_id = Uuid::now_v7();
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_id, request_id, "device-a", 0, 1))
            .await;

        assert!(
            coordinator
                .take_outgoing_claim_request_if_matches(request_id, endpoint_id, "device-b")
                .await
                .is_none()
        );
        assert!(coordinator.get_outgoing_claim_request(request_id).await.is_some());

        let taken = coordinator
            .take_outgoing_claim_request_if_matches(request_id, endpoint_id, "device-a")
            .await
            .expect("matching outgoing claim");
        assert_eq!(taken.request_id, request_id);
        assert!(coordinator.get_outgoing_claim_request(request_id).await.is_none());
    }

    #[tokio::test]
    async fn outgoing_claim_request_endpoint_and_expiry_cleanup_are_scoped() {
        let coordinator = DeviceAccessCoordinator::new();
        let endpoint_a = endpoint_id();
        let endpoint_b = endpoint_id();
        let expired_id = Uuid::now_v7();
        let active_a_id = Uuid::now_v7();
        let active_b_id = Uuid::now_v7();
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_a, expired_id, "expired", 10, 20))
            .await;
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_a, active_a_id, "active-a", 10, 200))
            .await;
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_b, active_b_id, "active-b", 10, 200))
            .await;

        let expired = coordinator.take_expired_outgoing_claim_requests(20).await;
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].request_id, expired_id);
        assert!(coordinator.get_outgoing_claim_request(active_a_id).await.is_some());

        let endpoint_claims = coordinator.take_outgoing_claims_of_endpoint(endpoint_a).await;
        assert_eq!(endpoint_claims.len(), 1);
        assert_eq!(endpoint_claims[0].request_id, active_a_id);
        assert!(coordinator.get_outgoing_claim_request(active_b_id).await.is_some());
    }

    #[tokio::test]
    async fn outgoing_claim_request_strict_cutoff_keeps_same_millisecond_claims() {
        let coordinator = DeviceAccessCoordinator::new();
        let endpoint_id = endpoint_id();
        let older_id = Uuid::now_v7();
        let same_ms_id = Uuid::now_v7();
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_id, older_id, "older", 9, i64::MAX))
            .await;
        coordinator
            .record_outgoing_claim_request(outgoing_claim(endpoint_id, same_ms_id, "same-ms", 10, i64::MAX))
            .await;

        let taken = coordinator
            .take_outgoing_claims_of_endpoint_created_before(endpoint_id, 10)
            .await;

        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].request_id, older_id);
        assert!(coordinator.get_outgoing_claim_request(same_ms_id).await.is_some());
    }
}
