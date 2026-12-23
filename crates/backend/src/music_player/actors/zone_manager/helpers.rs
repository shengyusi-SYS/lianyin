use super::*;
use lianyin_share::EndpointId;

pub(super) fn repair_illegal_android_default_bindings(zone_configs: &mut [ZoneConfig]) -> Vec<ZoneId> {
    let mut non_default_indices: Vec<usize> = zone_configs
        .iter()
        .enumerate()
        .filter(|(_, config)| {
            config.id != DEFAULT_ZONE_ID && config.device_ids.iter().any(|id| id == DEFAULT_DEVICE_ID)
        })
        .map(|(idx, _)| idx)
        .collect();

    if non_default_indices.len() <= 1 {
        return Vec::new();
    }

    non_default_indices.sort_by_key(|idx| zone_configs[*idx].sort_order);

    let mut repaired_zone_ids = Vec::new();
    for idx in non_default_indices.into_iter().skip(1) {
        zone_configs[idx]
            .device_ids
            .retain(|device_id| device_id != DEFAULT_DEVICE_ID);
        repaired_zone_ids.push(zone_configs[idx].id.clone());
    }

    repaired_zone_ids
}

/// Cutover gate (Task 3): After authority-first replacement, restore no longer reads
/// `PlayerConfig.current_zone_id`. The fallback when no committed authority seed is
/// available now defaults to `DEFAULT_ZONE_ID` instead of the legacy player config field.
#[cfg(test)]
pub(super) fn restored_current_zone_id(
    authority_bundle: Option<&CommittedAuthorityBundle>,
    existing_zone_ids: &HashSet<ZoneId>,
) -> ZoneId {
    let authority_zone_id = authority_bundle.and_then(|bundle| match &bundle.snapshot.authority {
        lianyin_share::structs::player_state::ZoneControlAuthorityState::Active {
            target: lianyin_share::structs::zone_control::ZoneTarget { zone_id, .. },
        } => Some(zone_id.clone()),
        lianyin_share::structs::player_state::ZoneControlAuthorityState::Frozen {
            last_target: last_zone_id,
        } => last_zone_id.as_ref().map(|target| target.zone_id.clone()),
    });

    authority_zone_id
        .filter(|zone_id| existing_zone_ids.contains(zone_id))
        .unwrap_or_else(|| DEFAULT_ZONE_ID.to_string())
}

pub(super) fn sanitize_control_authority_state(
    authority: ZoneControlAuthorityState,
    summaries: &[ZoneAuthoritySummary],
    local_endpoint_id: EndpointId,
) -> ZoneControlAuthorityState {
    let authority = crate::music_player::control_authority::sanitize_control_authority_state(
        authority,
        summaries,
        local_endpoint_id,
    );
    if authority.target().is_some() {
        authority
    } else {
        auto_establish_authority(summaries, local_endpoint_id)
    }
}

pub(super) fn auto_establish_authority(
    summaries: &[ZoneAuthoritySummary],
    local_endpoint_id: EndpointId,
) -> ZoneControlAuthorityState {
    let selected = summaries
        .iter()
        .find(|summary| summary.zone_id == DEFAULT_ZONE_ID)
        .or_else(|| summaries.first());
    match selected {
        Some(summary) => ZoneControlAuthorityState::Active {
            target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: summary.zone_id.clone(),
                host_endpoint_id: local_endpoint_id,
            },
        },
        None => ZoneControlAuthorityState::Frozen { last_target: None },
    }
}
