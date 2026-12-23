use super::*;
use lianyin_share::EndpointId;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ZoneLoadState {
    #[default]
    NotStarted,
    Loading,
    Loaded,
    CleanupBlocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ZoneDeliveryOwner {
    pub(super) zone_lifetime_id: ZoneLifetimeId,
    pub(super) zone_incarnation_id: ZoneIncarnationId,
}

pub(super) struct PendingOutputRouteAcknowledgement {
    pub(super) delivery: PendingZoneOutputRouteDelivery,
    pub(super) acknowledge_to: ActorRef<DeviceManagerMessage>,
    pub(super) ready_commit_granted: bool,
}

/// ZoneManager 状态
pub struct ZoneManagerState {
    pub(super) shared_observations: super::shared_observation::SharedObservations,
    /// Zone ID 到 Zone Actor 引用的映射
    pub(super) zones: HashMap<ZoneId, ActorRef<ZoneMessage>>,
    /// Current delivery identity for each logical Zone owner.
    pub(super) zone_delivery_owners: HashMap<ZoneId, ZoneDeliveryOwner>,
    /// Positive authority for the one logical lifetime currently allowed for
    /// each Zone id. Old lifetimes need no unbounded deny-list.
    pub(super) authorized_zone_lifetimes: HashMap<ZoneId, ZoneLifetimeId>,
    /// Deleted/rolled-back lifetimes awaiting DeviceManager quiescence.
    pub(super) retiring_zone_lifetimes: HashMap<ZoneLifetimeId, ZoneOutputRouteDeliveryTermination>,
    /// Routing-only reply capabilities; never fatal/recovery authority.
    pub(super) pending_output_route_acknowledgements: HashMap<ZoneDeliveryEpoch, PendingOutputRouteAcknowledgement>,
    /// Zone ID 到 ZoneInfo 的映射（用于快速查询）
    pub(super) zone_infos: HashMap<ZoneId, ZoneInfo>,
    /// Identity of the local runtime, independent of its selected control target.
    pub(super) local_endpoint_id: EndpointId,
    /// DeviceManager 引用（传递给新创建的 Zone）
    pub(super) device_manager: Option<ActorRef<DeviceManagerMessage>>,
    /// EmitSender 引用（传递给新创建的 Zone，用于自动切歌时发送通知）
    pub(super) emit_sender: Option<Arc<dyn EmitSenderTrait>>,
    /// EndpointServer 引用（传递给新创建的 Zone，用于远程流式播放）
    pub(super) endpoint_server: Option<Arc<crate::endpoint_server::EndpointServer>>,
    /// EndpointClockRegistry 引用（传递给新创建和恢复的 Zone）
    pub(super) endpoint_clock_registry: Option<ActorRef<EndpointClockRegistryMessage>>,
    /// 下一个可用的 sort_order 值
    pub(super) next_sort_order: u32,
    pub(super) load_state: ZoneLoadState,
    pub(super) startup_abort_fences: HashMap<ZoneId, ZoneStartupAbortFence>,
    pub(super) fatal_cleanup_latch: ZoneStartupFatalCleanupLatch,
    #[cfg(test)]
    pub(super) topology_finalize_delay: Option<Duration>,
    #[cfg(test)]
    pub(super) force_authority_persist_failure: bool,
    #[cfg(test)]
    pub(super) force_startup_finalize_failure: bool,
    #[cfg(test)]
    pub(super) force_startup_failure_after_zone_registration: bool,
    #[cfg(test)]
    pub(super) startup_zone_probe: Option<tokio::sync::mpsc::UnboundedSender<ActorRef<ZoneMessage>>>,
    #[cfg(test)]
    pub(super) force_graceful_stop_timeout: bool,
    #[cfg(test)]
    pub(super) force_kill_timeout: bool,
    #[cfg(test)]
    pub(super) forced_kill_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    #[cfg(test)]
    pub(super) spawn_timeout_race_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    #[cfg(test)]
    pub(super) force_spawn_cleanup_budget_timeout: bool,
    #[cfg(test)]
    pub(super) pending_spawn_cleanup_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

impl ZoneManagerState {
    pub(super) fn new(local_endpoint_id: EndpointId) -> Self {
        Self {
            shared_observations: Default::default(),
            zones: HashMap::new(),
            zone_delivery_owners: HashMap::new(),
            authorized_zone_lifetimes: HashMap::new(),
            retiring_zone_lifetimes: HashMap::new(),
            pending_output_route_acknowledgements: HashMap::new(),
            zone_infos: HashMap::new(),
            local_endpoint_id,
            device_manager: None,
            emit_sender: None,
            endpoint_server: None,
            endpoint_clock_registry: None,
            next_sort_order: 0,
            load_state: ZoneLoadState::NotStarted,
            startup_abort_fences: HashMap::new(),
            fatal_cleanup_latch: ZoneStartupFatalCleanupLatch::default(),
            #[cfg(test)]
            topology_finalize_delay: None,
            #[cfg(test)]
            force_authority_persist_failure: false,
            #[cfg(test)]
            force_startup_finalize_failure: false,
            #[cfg(test)]
            force_startup_failure_after_zone_registration: false,
            #[cfg(test)]
            startup_zone_probe: None,
            #[cfg(test)]
            force_graceful_stop_timeout: false,
            #[cfg(test)]
            force_kill_timeout: false,
            #[cfg(test)]
            forced_kill_gate: None,
            #[cfg(test)]
            spawn_timeout_race_gate: None,
            #[cfg(test)]
            force_spawn_cleanup_budget_timeout: false,
            #[cfg(test)]
            pending_spawn_cleanup_gate: None,
        }
    }
}

#[cfg(test)]
impl Default for ZoneManagerState {
    fn default() -> Self {
        Self::new(crate::test_harness::zone_target("").host_endpoint_id)
    }
}

impl ZoneManagerState {
    pub(super) fn authorize_zone_lifetime(&mut self, zone_id: ZoneId, zone_lifetime_id: ZoneLifetimeId) {
        self.authorized_zone_lifetimes.insert(zone_id, zone_lifetime_id);
    }

    pub(super) fn register_zone_delivery_owner(
        &mut self,
        zone_id: ZoneId,
        zone_lifetime_id: ZoneLifetimeId,
    ) -> Option<ZoneDeliveryOwner> {
        if self.authorized_zone_lifetimes.get(&zone_id) != Some(&zone_lifetime_id)
            || self.retiring_zone_lifetimes.contains_key(&zone_lifetime_id)
        {
            return None;
        }
        let owner = ZoneDeliveryOwner {
            zone_lifetime_id,
            zone_incarnation_id: ZoneIncarnationId::new(),
        };
        self.zone_delivery_owners.insert(zone_id, owner);
        Some(owner)
    }

    pub(super) fn current_zone_delivery_owner(
        &self,
        zone_id: &str,
        zone_lifetime_id: ZoneLifetimeId,
    ) -> Option<ZoneDeliveryOwner> {
        self.zone_delivery_owners
            .get(zone_id)
            .copied()
            .filter(|owner| owner.zone_lifetime_id == zone_lifetime_id)
    }

    pub(super) fn delivery_envelope_is_current(&self, envelope: &ZoneOutputRouteDeliveryEnvelope) -> bool {
        self.current_zone_delivery_owner(&envelope.delivery.zone_id, envelope.delivery.zone_lifetime_id)
            .is_some_and(|owner| owner.zone_incarnation_id == envelope.zone_incarnation_id)
    }

    pub(super) fn seal_zone_delivery_owner(&mut self, zone_id: &str, expected: ZoneDeliveryOwner) -> bool {
        if self.current_zone_delivery_owner(zone_id, expected.zone_lifetime_id) != Some(expected) {
            return false;
        }
        self.zone_delivery_owners.remove(zone_id);
        if self.authorized_zone_lifetimes.get(zone_id) == Some(&expected.zone_lifetime_id) {
            self.authorized_zone_lifetimes.remove(zone_id);
        }
        self.retiring_zone_lifetimes.insert(
            expected.zone_lifetime_id,
            ZoneOutputRouteDeliveryTermination {
                zone_id: zone_id.to_string(),
                zone_lifetime_id: expected.zone_lifetime_id,
                zone_incarnation_id: expected.zone_incarnation_id,
            },
        );
        self.pending_output_route_acknowledgements
            .retain(|_, pending| pending.delivery.zone_lifetime_id != expected.zone_lifetime_id);
        true
    }

    fn external_active_zone_rehydrate_target(
        publication: &lianyin_share::structs::emit::ControlAuthorityChangedMsg,
        changed_zone_id: &str,
    ) -> Option<ZoneId> {
        publication
            .snapshot
            .active_local_zone_id()
            .filter(|zone_id| zone_id.as_str() != changed_zone_id)
            .cloned()
    }

    /// 分配下一个 sort_order 并自增
    pub(super) fn allocate_sort_order(&mut self) -> u32 {
        let order = self.next_sort_order;
        self.next_sort_order += 1;
        order
    }

    /// 发送 ZoneListChanged emit 通知前端
    pub(super) async fn emit_zone_list_changed(&self) {
        if let Some(ref emit_sender) = self.emit_sender {
            let zones = self.sorted_live_zone_infos().await;
            emit_sender.zone_list_changed(zones).await;
        }
    }

    async fn publish_topology_exact_player_state(
        &self,
        publication: &lianyin_share::structs::emit::ControlAuthorityChangedMsg,
    ) -> Result<()> {
        let Some(zone_id) = publication.snapshot.active_local_zone_id() else {
            return Ok(());
        };
        let expected_snapshot_version = publication
            .snapshot
            .summaries
            .iter()
            .find(|summary| summary.zone_id == *zone_id)
            .and_then(|summary| summary.snapshot_version)
            .ok_or_else(|| anyhow::anyhow!("active topology authority summary is missing a snapshot version"))?;
        let zone_ref = self
            .zones
            .get(zone_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("active topology zone actor is unavailable"))?;
        let zone_id = zone_id.clone();
        let actor_zone_id = zone_id.clone();
        let control_authority_revision = publication.snapshot.control_authority_revision;
        let control_authority_publication_revision = publication.publication_revision;

        tokio::time::timeout(STARTUP_RPC_TIMEOUT, async move {
            let seed = call!(zone_ref, ZoneMessage::GetStartupPlaybackSeed)?;
            if seed.player_state.zone_id != actor_zone_id
                || seed.committed_sync.snapshot.zone_id != actor_zone_id
                || seed.committed_sync.snapshot.snapshot_version != expected_snapshot_version
            {
                anyhow::bail!("topology exact player seed no longer matches committed authority");
            }
            let input = ZoneExactPlaybackSeedPublication {
                expected_control_authority_revision: control_authority_revision,
                control_authority_publication_revision,
                expected_snapshot_version,
                expected_music_list_id: seed.player_state.music_list_id,
                order_projection_revision: None,
                active_working_order: None,
                active_queue_playback_state: None,
            };
            call!(zone_ref, |reply| ZoneMessage::PublishExactPlaybackSeed { input, reply })??;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("topology exact player publication timed out"))??;

        tracing::info!(
            event = "zone_topology_exact_player_published",
            %zone_id,
            control_authority_revision,
            control_authority_publication_revision,
            expected_snapshot_version,
            "topology commit rehydrated the active player projection"
        );
        Ok(())
    }

    pub(super) async fn rehydrate_external_active_zone_after_membership_change(&self, changed_zone_id: &str) {
        let publication = match crate::db::AppDb::get().get_committed_authority_bundle() {
            Ok(Some(bundle)) => bundle.publication(),
            Ok(None) => return,
            Err(_) => {
                tracing::warn!(
                    event = "zone_membership_exact_player_rejected",
                    reason = "committed_authority_unavailable",
                    "committed membership change could not rehydrate the active player projection"
                );
                return;
            }
        };

        if Self::external_active_zone_rehydrate_target(&publication, changed_zone_id).is_none() {
            return;
        }

        if self.publish_topology_exact_player_state(&publication).await.is_err() {
            tracing::warn!(
                event = "zone_membership_exact_player_rejected",
                reason = "post_commit_player_publication_failed",
                "committed membership change could not rehydrate the active player projection"
            );
        }
    }

    pub(super) async fn finalize_topology_change<F>(
        &self,
        created_zone_seed: Option<&ZoneStartupPlaybackSeed>,
        mutate_committed_control_plane: F,
    ) -> Result<lianyin_share::structs::emit::ControlAuthorityChangedMsg>
    where
        F: FnOnce(
            &mut Vec<ZoneConfig>,
            &mut Option<CommittedAuthorityBundle>,
            &mut HashMap<ZoneId, CommittedZoneSyncSnapshot>,
        ) -> Result<()>,
    {
        #[cfg(test)]
        if let Some(delay) = self.topology_finalize_delay {
            tokio::time::sleep(delay).await;
        }

        let snapshot = crate::db::AppDb::get().update_committed_control_plane(
            |zone_configs, committed_authority_bundle, committed_zone_sync_snapshots| {
                mutate_committed_control_plane(
                    zone_configs,
                    committed_authority_bundle,
                    committed_zone_sync_snapshots,
                )?;
                zone_configs.sort_by_key(|config| config.sort_order);
                let (rebuilt_bundle, commit) = rebuild_committed_authority_bundle(
                    zone_configs,
                    committed_authority_bundle.as_ref(),
                    committed_zone_sync_snapshots,
                    AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
                    self.local_endpoint_id,
                    created_zone_seed,
                )
                .map_err(|error| {
                    anyhow::anyhow!("failed to rebuild authority bundle for topology finalize: {error}")
                })?;

                #[cfg(test)]
                if self.force_authority_persist_failure {
                    anyhow::bail!("forced authority persist failure for topology finalize");
                }

                *committed_authority_bundle = Some(rebuilt_bundle);
                Ok(commit)
            },
        )?;

        if let Some(emit_sender) = &self.emit_sender {
            let zones = self.sorted_live_zone_infos().await;
            emit_sender.zone_list_changed(zones).await;
            if snapshot.changed {
                emit_sender
                    .control_authority_changed(snapshot.publication.clone())
                    .await;
                if self
                    .publish_topology_exact_player_state(&snapshot.publication)
                    .await
                    .is_err()
                {
                    let active_zone_id = snapshot.publication.snapshot.active_local_zone_id().map(String::as_str);
                    tracing::warn!(
                        event = "zone_topology_exact_player_rejected",
                        reason = "post_commit_player_publication_failed",
                        active_zone_id,
                        control_authority_revision = snapshot.publication.snapshot.control_authority_revision,
                        control_authority_publication_revision = snapshot.publication.publication_revision,
                        "topology commit retained without an exact player projection"
                    );
                }
            }
        }

        Ok(snapshot.publication)
    }

    pub(super) async fn build_live_zone_info_result(&self, zone_id: &ZoneId) -> Option<LiveZoneInfoResult> {
        let static_info = self.zone_infos.get(zone_id)?.clone();
        let Some(zone_ref) = self.zones.get(zone_id).cloned() else {
            return Some(LiveZoneInfoResult {
                info: static_info,
                runtime_fresh: false,
            });
        };

        match tokio::time::timeout(LIVE_ZONE_QUERY_TIMEOUT, async move {
            let playback_state = call!(zone_ref, ZoneMessage::GetPlaybackState)?;
            let current_track = call!(zone_ref, ZoneMessage::GetCurrentTrack)?;
            let volume = call!(zone_ref, ZoneMessage::GetVolume)?;
            let devices = call!(zone_ref, ZoneMessage::ListDevices)?;
            Ok::<_, anyhow::Error>((playback_state, current_track, volume, devices))
        })
        .await
        {
            Ok(Ok((playback_state, current_track, volume, devices))) => Some(LiveZoneInfoResult {
                info: ZoneInfo {
                    playback_state,
                    current_track,
                    volume,
                    devices,
                    ..static_info
                },
                runtime_fresh: true,
            }),
            Ok(Err(error)) => {
                tracing::warn!(zone_id, error = %error, "failed to query live zone info");
                Some(LiveZoneInfoResult {
                    info: static_info,
                    runtime_fresh: false,
                })
            }
            Err(_) => {
                tracing::warn!(
                    zone_id,
                    timeout_ms = LIVE_ZONE_QUERY_TIMEOUT.as_millis(),
                    "timed out querying live zone info"
                );
                Some(LiveZoneInfoResult {
                    info: static_info,
                    runtime_fresh: false,
                })
            }
        }
    }

    pub(super) async fn build_current_zone_snapshot(&self) -> Option<LiveZoneInfoResult> {
        let zone_id = crate::db::AppDb::get()
            .get_committed_authority_bundle()
            .ok()??
            .snapshot
            .authority
            .local_zone_id(self.local_endpoint_id)?
            .clone();
        self.build_live_zone_info_result(&zone_id).await
    }

    pub(super) async fn build_live_zone_info(&self, zone_id: &ZoneId) -> Option<ZoneInfo> {
        self.build_live_zone_info_result(zone_id)
            .await
            .map(|result| result.info)
    }

    pub(super) async fn sorted_live_zone_infos(&self) -> Vec<ZoneInfo> {
        self.sorted_live_zone_info_results()
            .await
            .into_iter()
            .map(|result| result.info)
            .collect()
    }

    pub(super) async fn sorted_live_zone_info_results(&self) -> Vec<LiveZoneInfoResult> {
        let mut zone_ids: Vec<(ZoneId, u32)> = self
            .zone_infos
            .values()
            .map(|info| (info.id.clone(), info.sort_order))
            .collect();
        zone_ids.sort_by_key(|(_, sort_order)| *sort_order);

        let mut zones = Vec::with_capacity(zone_ids.len());
        for (zone_id, _) in zone_ids {
            if let Some(zone) = self.build_live_zone_info_result(&zone_id).await {
                zones.push(zone);
            }
        }
        match crate::db::AppDb::get().get_zone_output_names() {
            Ok(mut names) => {
                for result in &mut zones {
                    let info = &mut result.info;
                    info.output_device_names = names.remove(&info.id).unwrap_or_default();
                    info.output_device_names.retain(|id, _| info.devices.contains(id));
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not read Zone output display names");
                for result in &mut zones {
                    result.info.output_device_names.clear();
                }
            }
        }
        zones
    }

    pub(super) async fn add_device_to_zone(&mut self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        tracing::info!(device_id, zone_id, "Adding device to zone");
        if super::super::parse_remote_device_id(&device_id).is_some() {
            let relation_present = crate::db::AppDb::get()
                .get_zone_config(zone_id.clone())?
                .is_some_and(|config| {
                    config
                        .remote_device_relations
                        .iter()
                        .any(|relation| relation.stable_device_id == device_id)
                });
            anyhow::ensure!(
                relation_present,
                "remote relation no longer belongs to Zone '{zone_id}'"
            );
        }
        let zone = self
            .zones
            .get(&zone_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Zone actor '{}' not found", zone_id))?;

        call!(zone, |reply| ZoneMessage::AddDevice {
            device_id: device_id.clone(),
            reply,
        })??;

        let devices = {
            let zone_info = self
                .zone_infos
                .get_mut(&zone_id)
                .ok_or_else(|| anyhow::anyhow!("Zone info '{}' not found", zone_id))?;
            if !zone_info.devices.contains(&device_id) {
                zone_info.devices.push(device_id.clone());
            }
            zone_info.devices.clone()
        };

        let _ = devices;

        self.rehydrate_external_active_zone_after_membership_change(&zone_id)
            .await;

        Ok(())
    }

    pub(super) async fn reconcile_attached_device(&self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        let Some(zone_info) = self.zone_infos.get(&zone_id) else {
            return Ok(());
        };
        if !zone_info.devices.contains(&device_id) {
            return Ok(());
        }
        let zone = self
            .zones
            .get(&zone_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Zone actor '{}' not found", zone_id))?;

        call!(zone, |reply| ZoneMessage::ReconcileAttachedDevice { device_id, reply })??;

        self.rehydrate_external_active_zone_after_membership_change(&zone_id)
            .await;
        Ok(())
    }

    pub(super) async fn remove_device_from_zone(&mut self, zone_id: ZoneId, device_id: DeviceId) -> Result<()> {
        tracing::info!(device_id, zone_id, "Removing device from zone");
        let is_remote = super::super::parse_remote_device_id(&device_id).is_some();
        let expected_relation = if is_remote {
            crate::db::AppDb::get()
                .get_zone_config(zone_id.clone())?
                .and_then(|config| {
                    config
                        .remote_device_relations
                        .into_iter()
                        .find(|relation| relation.stable_device_id == device_id)
                })
        } else {
            None
        };
        let zone = self
            .zones
            .get(&zone_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Zone actor '{}' not found", zone_id))?;

        match tokio::time::timeout(super::STARTUP_RPC_TIMEOUT, async {
            call!(zone, |reply| ZoneMessage::RemoveDevice {
                device_id: device_id.clone(),
                reply,
            })
        })
        .await
        {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => return Err(anyhow::anyhow!(error)),
            Ok(Err(error)) => {
                return Err(anyhow::anyhow!(
                    "failed to confirm removal of '{device_id}' from Zone '{zone_id}': {error}"
                ));
            }
            Err(_) => {
                return Err(anyhow::anyhow!(
                    "timed out confirming removal of '{device_id}' from Zone '{zone_id}'"
                ));
            }
        }

        if is_remote {
            let device_manager = self
                .device_manager
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("DeviceManager unavailable"))?;
            // Stay in this ZoneManager turn until durable deletion and invalidation
            // finish, so an already queued Add cannot enter the old Handler gap.
            call!(device_manager, |reply| {
                DeviceManagerMessage::CommitRemoteRelationRemoval {
                    zone_id: zone_id.clone(),
                    device_id: device_id.clone(),
                    expected_relation,
                    reply,
                }
            })??;
        }

        let devices = {
            let zone_info = self
                .zone_infos
                .get_mut(&zone_id)
                .ok_or_else(|| anyhow::anyhow!("Zone info '{}' not found", zone_id))?;
            zone_info.devices.retain(|device| *device != device_id);
            zone_info.devices.clone()
        };

        let _ = devices;

        self.rehydrate_external_active_zone_after_membership_change(&zone_id)
            .await;

        Ok(())
    }

    pub(super) async fn retire_terminal_remote_relation_from_zone(
        &mut self,
        zone_id: ZoneId,
        device_id: DeviceId,
    ) -> Result<()> {
        tracing::info!(device_id, zone_id, "Retiring terminal remote relation from zone");
        let Some(zone_info) = self.zone_infos.get(&zone_id) else {
            if self.zones.contains_key(&zone_id) {
                anyhow::bail!("Zone info '{}' not found", zone_id);
            }
            return Ok(());
        };
        if !zone_info.devices.contains(&device_id) {
            return Ok(());
        }
        let zone = self
            .zones
            .get(&zone_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Zone actor '{}' not found", zone_id))?;

        match tokio::time::timeout(super::STARTUP_RPC_TIMEOUT, async {
            call!(zone, |reply| ZoneMessage::RetireTerminalRemoteRelation {
                device_id: device_id.clone(),
                reply,
            })
        })
        .await
        {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => return Err(anyhow::anyhow!(error)),
            Ok(Err(error)) => {
                return Err(anyhow::anyhow!(
                    "failed to commit owner-proven terminal relation retirement for '{device_id}' from Zone '{zone_id}': {error}"
                ));
            }
            Err(_) => {
                return Err(anyhow::anyhow!(
                    "timed out committing owner-proven terminal relation retirement for '{device_id}' from Zone '{zone_id}'"
                ));
            }
        }

        if let Some(zone_info) = self.zone_infos.get_mut(&zone_id) {
            zone_info.devices.retain(|device| *device != device_id);
        }

        self.rehydrate_external_active_zone_after_membership_change(&zone_id)
            .await;

        Ok(())
    }
}

#[cfg(test)]
mod tests {

    use super::ZoneManagerState;
    use lianyin_share::structs::emit::ControlAuthorityChangedMsg;
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

    #[test]
    fn non_current_topology_change_targets_active_zone_for_exact_rehydrate() {
        let publication = ControlAuthorityChangedMsg {
            publication_revision: 7,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::test_harness::zone_target("").host_endpoint_id),
                control_authority_revision: 3,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::test_harness::zone_target("zone-current".to_string()),
                },
                summaries: Vec::new(),
            },
        };

        assert_eq!(
            ZoneManagerState::external_active_zone_rehydrate_target(&publication, "zone-changed"),
            Some("zone-current".to_string()),
        );
    }
}
