use super::*;
use crate::music_player::control_authority::project_zone_authority;

pub(super) enum ControlPlaneFinalizeAuthority {
    AlreadyCommitted(crate::music_player::types::AuthorityCommitResult),
    RebuildCommitted,
}

impl Handler {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn authority_lifecycle_phase(snapshot: &ZoneControlAuthoritySnapshot) -> AuthorityLifecyclePhase {
        match &snapshot.authority {
            ZoneControlAuthorityState::Active { .. } => AuthorityLifecyclePhase::Active,
            ZoneControlAuthorityState::Frozen { last_target: Some(_) } => AuthorityLifecyclePhase::Frozen,
            ZoneControlAuthorityState::Frozen { last_target: None } if snapshot.control_authority_revision == 0 => {
                AuthorityLifecyclePhase::Unestablished
            }
            ZoneControlAuthorityState::Frozen { last_target: None } => AuthorityLifecyclePhase::MissingAfterEstablished,
        }
    }

    #[cfg(test)]
    pub(crate) fn resolve_control_authority_revision(
        previous_bundle: Option<&CommittedAuthorityBundle>,
        snapshot: &ZoneControlAuthoritySnapshot,
    ) -> u64 {
        crate::music_player::control_authority::resolve_control_authority_revision(previous_bundle, &snapshot.authority)
    }

    pub(crate) fn stamp_player_state_control_authority_revision(
        &self,
        mut player_state: lianyin_share::structs::player_state::PlayerState,
    ) -> lianyin_share::structs::player_state::PlayerState {
        if player_state.control_authority_revision.is_none() {
            player_state.control_authority_revision = Some(Self::control_authority_revision_from_db(&self.db));
        }
        player_state
    }

    pub(super) fn control_authority_revision_from_db(db: &crate::db::AppDb) -> u64 {
        db.get_committed_authority_bundle()
            .ok()
            .flatten()
            .map(|bundle| bundle.snapshot.control_authority_revision)
            .unwrap_or(0)
    }

    pub(crate) fn zone_summary<'a>(
        summaries: &'a [ZoneAuthoritySummary],
        zone_id: &str,
    ) -> Option<&'a ZoneAuthoritySummary> {
        summaries.iter().find(|summary| summary.zone_id == zone_id)
    }

    pub(crate) fn sanitize_control_authority_state(
        authority: ZoneControlAuthorityState,
        summaries: &[ZoneAuthoritySummary],
        local_endpoint_id: EndpointId,
    ) -> ZoneControlAuthorityState {
        crate::music_player::control_authority::sanitize_control_authority_state(
            authority,
            summaries,
            local_endpoint_id,
        )
    }

    #[cfg(test)]
    pub(super) fn derive_control_authority_state(
        authority_override: Option<ZoneControlAuthorityState>,
        committed_authority: Option<ZoneControlAuthorityState>,
        summaries: &[ZoneAuthoritySummary],
        local_endpoint_id: EndpointId,
    ) -> ZoneControlAuthorityState {
        if let Some(authority_override) = authority_override {
            return Self::sanitize_control_authority_state(authority_override, summaries, local_endpoint_id);
        }

        if let Some(committed_authority) = committed_authority {
            return Self::sanitize_control_authority_state(committed_authority, summaries, local_endpoint_id);
        }

        if let Some(initial_zone) = summaries.first() {
            let zone_id = initial_zone.zone_id.clone();
            debug!(
                zone_id = %zone_id,
                "derive_control_authority_state: unestablished authority, auto-activating first zone in roster"
            );
            ZoneControlAuthorityState::Active {
                target: lianyin_share::structs::zone_control::ZoneTarget {
                    zone_id,
                    host_endpoint_id: local_endpoint_id,
                },
            }
        } else {
            ZoneControlAuthorityState::Frozen { last_target: None }
        }
    }

    #[cfg(test)]
    pub(crate) fn authority_bundle_from_snapshot(snapshot: ZoneControlAuthoritySnapshot) -> CommittedAuthorityBundle {
        let committed_zone_versions = snapshot
            .summaries
            .iter()
            .filter_map(|summary| {
                summary
                    .snapshot_version
                    .map(|snapshot_version| (summary.zone_id.clone(), snapshot_version))
            })
            .collect();

        CommittedAuthorityBundle {
            publication_revision: 0,
            snapshot,
            committed_zone_versions,
        }
    }

    pub(super) async fn persist_zone_control_plane_atomic<F>(
        &self,
        zone_id: &ZoneId,
        committed: CommittedZoneSyncSnapshot,
        authority: Option<ZoneControlAuthorityState>,
        mutate_zone_config: F,
    ) -> Result<(ZoneSyncSnapshot, crate::music_player::types::ZoneOwnerCommit)>
    where
        F: FnOnce(&mut ZoneConfig) -> Result<()>,
    {
        let zone_snapshot = committed.snapshot.clone();
        let local_endpoint_id = self.local_endpoint_id().parse()?;

        let owner_commit = self.db.update_committed_control_plane(
            |zone_configs, committed_authority_bundle, committed_zone_sync_snapshots| {
                // Reuse the owner commit marker: a completed identical commit
                // needs no second Sync publication from this persistence handoff.
                let sync_changed = committed_zone_sync_snapshots.get(zone_id) != Some(&committed)
                    || committed_authority_bundle
                        .as_ref()
                        .and_then(|bundle| bundle.committed_zone_versions.get(zone_id))
                        .copied()
                        != Some(zone_snapshot.snapshot_version);
                let config = zone_configs
                    .iter_mut()
                    .find(|config| config.id == *zone_id)
                    .ok_or_else(|| anyhow::anyhow!("Zone config not found: {}", zone_id))?;
                mutate_zone_config(config)?;
                committed_zone_sync_snapshots.insert(zone_id.clone(), committed);
                let previous_bundle = committed_authority_bundle.clone();
                let mut snapshot = previous_bundle
                    .as_ref()
                    .map(|bundle| bundle.snapshot.clone())
                    .unwrap_or_default();
                snapshot.local_endpoint_id = Some(local_endpoint_id);
                if !snapshot.summaries.iter().any(|summary| summary.zone_id == *zone_id) {
                    snapshot
                        .summaries
                        .push(project_zone_authority(zone_snapshot.clone(), None));
                    snapshot
                        .summaries
                        .sort_by(|left, right| left.zone_id.cmp(&right.zone_id));
                }
                if let Some(authority) = authority {
                    snapshot.authority =
                        Self::sanitize_control_authority_state(authority, &snapshot.summaries, local_endpoint_id);
                } else {
                    snapshot.authority = Self::sanitize_control_authority_state(
                        snapshot.authority,
                        &snapshot.summaries,
                        local_endpoint_id,
                    );
                }
                let (bundle, result) = crate::music_player::control_authority::prepare_authority_commit(
                    previous_bundle.as_ref(),
                    snapshot,
                )?;
                *committed_authority_bundle = Some(bundle);
                Ok(crate::music_player::types::ZoneOwnerCommit {
                    authority: result,
                    sync_changed,
                })
            },
        )?;

        let authority_commit = &owner_commit.authority;
        let committed_summary = authority_commit
            .publication
            .snapshot
            .summaries
            .iter()
            .find(|summary| summary.zone_id == *zone_id);
        tracing::info!(
            event = "zone_control_plane_snapshot_persisted",
            snapshot_version = zone_snapshot.snapshot_version,
            transport_preference = ?zone_snapshot.transport_preference,
            execution_active = zone_snapshot.execution_active,
            sync_state = ?zone_snapshot.sync_state,
            eligible_device_count = zone_snapshot.capability.eligible_device_ids.len(),
            participant_count = zone_snapshot.participants.len(),
            excluded_device_count = zone_snapshot.excluded_devices.len(),
            summary_present = committed_summary.is_some(),
            summary_snapshot_version = committed_summary.and_then(|summary| summary.snapshot_version),
            summary_is_available = committed_summary.map(|summary| summary.is_available),
            summary_can_accept_controls = committed_summary.map(|summary| summary.can_accept_controls),
            authority_changed = authority_commit.changed,
            "persisted Zone control-plane snapshot and retained its authority projection"
        );

        Ok((zone_snapshot, owner_commit))
    }

    pub(crate) async fn build_and_persist_control_authority_snapshot(
        &self,
    ) -> Result<crate::music_player::types::AuthorityCommitResult> {
        self.db
            .get_committed_authority_bundle()?
            .map(|bundle| crate::music_player::types::AuthorityCommitResult {
                publication: bundle.publication(),
                changed: false,
            })
            .ok_or_else(|| anyhow::anyhow!("committed control authority is unavailable"))
    }

    #[cfg(test)]
    pub(crate) async fn build_and_persist_control_authority_snapshot_with_authority(
        &self,
        authority: ZoneControlAuthorityState,
    ) -> Result<crate::music_player::types::AuthorityCommitResult> {
        self.db
            .commit_control_authority_state(self.local_endpoint_id().parse()?, authority)
    }

    pub(super) fn read_committed_zone_control_plane_snapshot(&self) -> Result<ZoneControlPlaneSnapshot> {
        let baseline = self.db.get_committed_control_plane_baseline()?;
        let local_endpoint_id = self.local_endpoint_id().parse()?;
        let mut zone_configs = baseline.zone_configs;
        zone_configs.sort_by_key(|config| config.sort_order);
        let committed_authority_bundle = baseline.authority_bundle;
        let committed_zone_sync_snapshots = baseline.zone_sync_snapshots;

        let zones = zone_configs
            .iter()
            .map(Self::roster_entry_from_config)
            .collect::<Vec<_>>();
        let mut zone_sync_snapshots = Vec::with_capacity(zone_configs.len());
        for config in &zone_configs {
            if let Some(committed) = committed_zone_sync_snapshots.get(&config.id) {
                let mut snapshot = committed.snapshot.clone();
                snapshot.transport_preference = config.transport_preference;
                zone_sync_snapshots.push(snapshot);
            } else {
                let frozen = Self::frozen_zone_sync_snapshot(
                    config.id.clone(),
                    config.transport_preference,
                    config.source_preference,
                );
                zone_sync_snapshots.push(frozen);
            }
        }
        let authority = committed_authority_bundle
            .map(|bundle| bundle.snapshot)
            .unwrap_or_else(|| {
                let summaries = zone_sync_snapshots
                    .iter()
                    .cloned()
                    .map(|snapshot| project_zone_authority(snapshot, None))
                    .collect::<Vec<_>>();
                ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(local_endpoint_id),
                    control_authority_revision: 0,
                    authority: ZoneControlAuthorityState::Frozen { last_target: None },
                    summaries,
                }
            });

        Ok(ZoneControlPlaneSnapshot {
            authority,
            zones,
            zone_sync_snapshots,
        })
    }

    pub(super) async fn emit_control_plane_finalize(
        &self,
        authority_commit: crate::music_player::types::AuthorityCommitResult,
        zone_list: Option<Vec<ZoneInfo>>,
        changed_zone_sync: Option<ZoneSyncSnapshot>,
        _player_state: Option<lianyin_share::structs::player_state::PlayerState>,
    ) {
        if let Some(zone_list) = zone_list {
            self.emit_sender.zone_list_changed(zone_list).await;
        }

        if let Some(zone_sync_snapshot) = changed_zone_sync {
            self.emit_sender
                .zone_sync_changed(lianyin_share::structs::emit::ZoneSyncChangedMsg {
                    snapshot: zone_sync_snapshot,
                })
                .await;
        }

        if authority_commit.changed {
            self.emit_sender
                .control_authority_changed(authority_commit.publication)
                .await;
        }
    }

    pub(super) async fn finalize_control_plane_write(
        &self,
        authority: ControlPlaneFinalizeAuthority,
        emit_zone_list_changed: bool,
        changed_zone_sync: Option<ZoneSyncSnapshot>,
        player_state: Option<PlayerState>,
    ) -> Result<lianyin_share::structs::emit::ControlAuthorityChangedMsg> {
        let authority_commit = match authority {
            ControlPlaneFinalizeAuthority::AlreadyCommitted(commit) => commit,
            ControlPlaneFinalizeAuthority::RebuildCommitted => {
                self.build_and_persist_control_authority_snapshot().await?
            }
        };
        let zone_list = if emit_zone_list_changed {
            Some(self.music_player_controller.get_all_zones().await?)
        } else {
            None
        };

        self.emit_control_plane_finalize(authority_commit.clone(), zone_list, changed_zone_sync, player_state)
            .await;
        Ok(authority_commit.publication)
    }
}
