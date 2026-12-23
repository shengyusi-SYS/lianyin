use lianyin_share::EndpointId;
use lianyin_share::structs::player_state::{
    PlaybackState, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncSnapshot,
    ZoneSyncState,
};

use crate::music_player::types::{AuthorityCommitResult, CommittedAuthorityBundle};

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
    if authority
        .target()
        .is_some_and(|target| target.host_endpoint_id != local_endpoint_id)
    {
        return authority;
    }
    match authority {
        ZoneControlAuthorityState::Active { target } => {
            if zone_summary(summaries, &target.zone_id).is_some() {
                ZoneControlAuthorityState::Active { target }
            } else {
                ZoneControlAuthorityState::Frozen { last_target: None }
            }
        }
        ZoneControlAuthorityState::Frozen { last_target } => ZoneControlAuthorityState::Frozen {
            last_target: last_target.filter(|target| zone_summary(summaries, &target.zone_id).is_some()),
        },
    }
}

pub(crate) fn resolve_control_authority_revision(
    previous_bundle: Option<&CommittedAuthorityBundle>,
    authority: &ZoneControlAuthorityState,
) -> u64 {
    let Some(previous_bundle) = previous_bundle else {
        return 1;
    };

    if &previous_bundle.snapshot.authority == authority {
        previous_bundle.snapshot.control_authority_revision
    } else {
        previous_bundle.snapshot.control_authority_revision.saturating_add(1)
    }
}

pub(crate) fn prepare_authority_commit(
    previous_bundle: Option<&CommittedAuthorityBundle>,
    mut snapshot: ZoneControlAuthoritySnapshot,
) -> anyhow::Result<(CommittedAuthorityBundle, AuthorityCommitResult)> {
    snapshot.control_authority_revision = resolve_control_authority_revision(previous_bundle, &snapshot.authority);
    let committed_zone_versions = snapshot
        .summaries
        .iter()
        .filter_map(|summary| {
            summary
                .snapshot_version
                .map(|snapshot_version| (summary.zone_id.clone(), snapshot_version))
        })
        .collect();

    if let Some(previous_bundle) = previous_bundle
        && previous_bundle.snapshot == snapshot
        && previous_bundle.committed_zone_versions == committed_zone_versions
    {
        return Ok((
            previous_bundle.clone(),
            AuthorityCommitResult {
                publication: previous_bundle.publication(),
                changed: false,
            },
        ));
    }

    let publication_revision = match previous_bundle {
        Some(previous_bundle) => previous_bundle
            .publication_revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("control authority publication revision overflow"))?,
        None => 1,
    };
    let bundle = CommittedAuthorityBundle {
        publication_revision,
        snapshot,
        committed_zone_versions,
    };
    let result = AuthorityCommitResult {
        publication: bundle.publication(),
        changed: true,
    };
    Ok((bundle, result))
}

pub(crate) fn project_zone_authority(
    snapshot: ZoneSyncSnapshot,
    playback_state: Option<PlaybackState>,
) -> ZoneAuthoritySummary {
    project_zone_authority_with_pending_intent(snapshot, playback_state, false)
}

pub(crate) fn project_zone_authority_with_pending_intent(
    snapshot: ZoneSyncSnapshot,
    playback_state: Option<PlaybackState>,
    accepts_pending_intent: bool,
) -> ZoneAuthoritySummary {
    let has_eligible_devices = !snapshot.capability.eligible_device_ids.is_empty();
    let is_available = playback_state.is_some()
        && match snapshot.sync_state {
            ZoneSyncState::Locked | ZoneSyncState::Degraded => !snapshot.participants.is_empty(),
            ZoneSyncState::Frozen => has_eligible_devices,
            ZoneSyncState::Disabled => {
                has_eligible_devices && matches!(playback_state, Some(PlaybackState::Stopped | PlaybackState::Paused))
            }
        };
    let can_accept_controls = is_available
        && snapshot.sync_failure.is_none()
        && match playback_state {
            Some(PlaybackState::Stopped | PlaybackState::Paused) => !snapshot.execution_active,
            Some(PlaybackState::Playing | PlaybackState::Buffering) => {
                snapshot.execution_active && {
                    !matches!(snapshot.sync_state, ZoneSyncState::Disabled | ZoneSyncState::Frozen)
                }
            }
            Some(PlaybackState::Pausing | PlaybackState::Error) | None => false,
        };
    // This permits an explicit attempt. The Zone still checks the current grant
    // and the original resource owners before establishing another execution.
    let recovery_attempt = playback_state == Some(PlaybackState::Error)
        && snapshot.sync_state == ZoneSyncState::Frozen
        && has_eligible_devices;

    // The Zone can receive new user intent while it prepares or replaces an execution.
    let pending_controls = accepts_pending_intent && playback_state.is_some();
    let explicit_output_preparation = matches!(
        playback_state,
        Some(PlaybackState::Stopped | PlaybackState::Paused | PlaybackState::Error)
    ) && snapshot.excluded_devices.iter().any(|device| {
        device.reason == lianyin_share::structs::player_state::ExclusionReason::RemoteDefaultOutputUnavailable
    });

    ZoneAuthoritySummary {
        zone_id: snapshot.zone_id,
        sync_state: snapshot.sync_state,
        snapshot_version: Some(snapshot.snapshot_version),
        can_accept_controls: can_accept_controls || recovery_attempt || pending_controls || explicit_output_preparation,
        is_available: is_available || pending_controls || explicit_output_preparation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::player_state::{ZoneCapabilitySnapshot, ZoneTransportPreference};
    fn snapshot(preference: ZoneTransportPreference, active: bool, sync_state: ZoneSyncState) -> ZoneSyncSnapshot {
        ZoneSyncSnapshot {
            zone_id: "zone".into(),
            transport_preference: preference,
            source_preference: Default::default(),
            execution_active: active,
            sync_state,
            participants: vec!["output".into()],
            capability: ZoneCapabilitySnapshot {
                eligible_device_ids: vec!["output".into()],
                supports_precise_sync: true,
                has_remote_participants: false,
            },
            ..Default::default()
        }
    }
    #[test]
    fn quiet_transport_preferences_share_the_same_control_contract() {
        for preference in [
            ZoneTransportPreference::Raw,
            ZoneTransportPreference::Pcm,
            ZoneTransportPreference::Opus,
        ] {
            let summary = project_zone_authority(
                snapshot(preference, false, ZoneSyncState::Frozen),
                Some(PlaybackState::Paused),
            );
            assert!(summary.is_available && summary.can_accept_controls);
        }
    }
    #[test]
    fn playing_controls_require_actual_execution() {
        for active in [false, true] {
            let summary = project_zone_authority(
                snapshot(ZoneTransportPreference::Raw, active, ZoneSyncState::Locked),
                Some(PlaybackState::Playing),
            );
            assert_eq!(summary.can_accept_controls, active);
        }
    }
    #[test]
    fn retirement_does_not_accept_new_playback_controls() {
        let summary = project_zone_authority(
            snapshot(ZoneTransportPreference::Opus, true, ZoneSyncState::Degraded),
            Some(PlaybackState::Pausing),
        );
        assert!(!summary.can_accept_controls);
    }
    #[test]
    fn failed_execution_retains_explicit_recovery_entry() {
        let summary = project_zone_authority(
            snapshot(ZoneTransportPreference::Pcm, false, ZoneSyncState::Frozen),
            Some(PlaybackState::Error),
        );
        assert!(summary.is_available && summary.can_accept_controls);
    }
}
