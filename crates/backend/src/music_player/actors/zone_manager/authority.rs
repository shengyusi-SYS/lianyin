use super::*;
use crate::music_player::control_authority::project_zone_authority;
use lianyin_share::EndpointId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AuthorityRebuildPolicy {
    PreserveSurvivingOwnerSummaries,
    ResetRuntimeSummaries,
}

pub(super) fn rebuild_committed_authority_bundle(
    zone_configs: &[ZoneConfig],
    committed_authority_bundle: Option<&CommittedAuthorityBundle>,
    committed_zone_sync_snapshots: &HashMap<ZoneId, CommittedZoneSyncSnapshot>,
    policy: AuthorityRebuildPolicy,
    local_endpoint_id: EndpointId,
    created_zone_seed: Option<&ZoneStartupPlaybackSeed>,
) -> Result<(
    CommittedAuthorityBundle,
    crate::music_player::types::AuthorityCommitResult,
)> {
    let mut summaries = Vec::with_capacity(zone_configs.len());
    for config in zone_configs {
        if policy == AuthorityRebuildPolicy::ResetRuntimeSummaries {
            summaries.push(ZoneAuthoritySummary {
                zone_id: config.id.clone(),
                sync_state: ZoneSyncState::Frozen,
                snapshot_version: None,
                can_accept_controls: false,
                is_available: false,
            });
        } else if policy == AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries
            && let Some(summary) = committed_authority_bundle.and_then(|bundle| {
                bundle
                    .snapshot
                    .summaries
                    .iter()
                    .find(|summary| summary.zone_id == config.id)
            })
        {
            summaries.push(summary.clone());
        } else if let Some(seed) = created_zone_seed.filter(|seed| seed.committed_sync.snapshot.zone_id == config.id) {
            summaries.push(project_zone_authority(
                seed.committed_sync.snapshot.clone(),
                seed.player_state.playback_state,
            ));
        } else if let Some(committed) = committed_zone_sync_snapshots.get(&config.id) {
            summaries.push(project_zone_authority(committed.snapshot.clone(), None));
        } else {
            summaries.push(project_zone_authority(
                initial_committed_zone_sync_snapshot(
                    config.id.clone(),
                    config.transport_preference,
                    config.source_preference,
                    config.device_ids.clone(),
                )
                .snapshot,
                None,
            ));
        }
    }

    let authority = committed_authority_bundle
        .map(|bundle| {
            sanitize_control_authority_state(bundle.snapshot.authority.clone(), &summaries, local_endpoint_id)
        })
        .unwrap_or_else(|| super::helpers::auto_establish_authority(&summaries, local_endpoint_id));
    let snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local_endpoint_id),
        control_authority_revision: 0,
        authority,
        summaries,
    };
    crate::music_player::control_authority::prepare_authority_commit(committed_authority_bundle, snapshot)
}

pub(super) fn initial_committed_zone_sync_snapshot(
    zone_id: ZoneId,
    transport_preference: ZoneTransportPreference,
    source_preference: lianyin_share::structs::player_state::ZoneSourcePreference,
    device_ids: Vec<DeviceId>,
) -> CommittedZoneSyncSnapshot {
    CommittedZoneSyncSnapshot {
        snapshot: ZoneSyncSnapshot {
            zone_id,
            snapshot_version: 0,
            transport_preference,
            source_preference,
            execution_active: false,
            sync_state: ZoneSyncState::Frozen,
            capability: ZoneCapabilitySnapshot {
                eligible_device_ids: device_ids,
                supports_precise_sync: true,
                has_remote_participants: false,
            },
            ..ZoneSyncSnapshot::default()
        },
        participant_epochs: HashMap::new(),
    }
}
