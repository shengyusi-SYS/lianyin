use super::*;
use crate::ui::playback_projection::context_reader::CurrentPlaybackContextReader;

pub(super) fn current_zone_snapshot_from_projection<'a>(
    projection: Option<&'a CurrentZonePlaybackProjection>,
    zone_id: &str,
) -> Option<&'a lianyin_share::structs::player_state::PlayerState> {
    projection.and_then(|projection| {
        (projection.zone_id() == Some(zone_id))
            .then(|| CurrentPlaybackContextReader::current_zone_snapshot(projection))
            .flatten()
    })
}

pub(crate) fn control_bar_capabilities(
    cache: &PlayerStateCache,
    zone_id: &str,
) -> Result<lianyin_share::structs::zone_control::ZoneCapabilities, &'static str> {
    if zone_id.is_empty() {
        return Err("missing_zone_binding");
    }
    let snapshot = cache.control_authority_snapshot.as_ref().ok_or("authority_missing")?;
    if snapshot.control_authority_revision == 0 {
        return Err("authority_unestablished");
    }
    let target = cache
        .effective_current_target()
        .filter(|target| target.zone_id == zone_id)
        .ok_or("authority_zone_mismatch")?;
    cache.current_playback_capabilities().ok_or_else(|| {
        if snapshot.local_endpoint_id != Some(target.host_endpoint_id) {
            if cache.shared_target_available(target) {
                "shared_membership_unavailable"
            } else {
                "shared_zone_unavailable"
            }
        } else {
            match cache.zone_authority_summary(zone_id) {
                None => "authority_summary_missing",
                Some(summary) if summary.is_available => "authority_summary_rejects_controls",
                Some(_) => "authority_summary_unavailable",
            }
        }
    })
}

pub(super) fn trace_control_bar_action_gate(cache: &PlayerStateCache, zone_id: &str, action: &'static str) -> bool {
    use lianyin_share::structs::permission::Permissions;
    let capability = match action {
        "seek" => Permissions::ZONE_SEEK,
        _ => Permissions::ZONE_TRANSPORT,
    };
    let reason = match control_bar_capabilities(cache, zone_id) {
        Ok(caps) if caps.allows(capability) => return true,
        Ok(_) => "capability_unavailable",
        Err(reason) => reason,
    };
    let summary = cache.zone_authority_summary(zone_id);
    tracing::info!(
        event = "control_bar_action_gate_rejected",
        action,
        reason,
        zone_id,
        authority_zone_id = ?cache.effective_current_zone_id(),
        authority_revision = cache
            .control_authority_snapshot
            .as_ref()
            .map(|snapshot| snapshot.control_authority_revision),
        summary_present = summary.is_some(),
        can_accept_controls = summary.map(|summary| summary.can_accept_controls),
        is_available = summary.map(|summary| summary.is_available),
        summary_snapshot_version = summary.and_then(|summary| summary.snapshot_version),
        "control bar action rejected by the authority gate"
    );
    false
}

pub(super) fn clear_control_bar_zone_binding(world: &mut World) {
    if world
        .get_resource::<ControlBarZoneId>()
        .is_none_or(|binding| !binding.0.is_empty())
    {
        world.insert_resource(ControlBarZoneId(String::new()));
    }
    if world
        .get_resource::<ControlBarCoverState>()
        .is_none_or(|cover| !cover.zone_id.is_empty() || !cover.cover_hash.is_empty())
    {
        world.insert_resource(ControlBarCoverState {
            zone_id: String::new(),
            cover_hash: String::new(),
        });
    }
    let mut q = world.query_filtered::<&mut UiZoneId, With<UiControlBarMarker>>();
    for mut zone_id in q.iter_mut(world) {
        if !zone_id.0.is_empty() {
            zone_id.0.clear();
        }
    }
}

pub(super) fn set_control_bar_zone_binding(world: &mut World, new_zone_id: &str) {
    let previous_zone_id = &world.resource::<ControlBarZoneId>().0;
    let is_same_zone_refresh = !previous_zone_id.is_empty() && previous_zone_id == new_zone_id;

    if previous_zone_id != new_zone_id {
        new_zone_id.clone_into(&mut world.resource_mut::<ControlBarZoneId>().0);
    }
    if !is_same_zone_refresh {
        world.insert_resource(ControlBarCoverState {
            zone_id: new_zone_id.to_owned(),
            cover_hash: String::new(),
        });
    }

    // Authority can be established before BSN materializes the control-bar children.
    // Rebind every marker even for a same-zone refresh so late UI nodes do not keep an empty UiZoneId.
    let mut q = world.query_filtered::<&mut UiZoneId, With<UiControlBarMarker>>();
    for mut zone_id in q.iter_mut(world) {
        if zone_id.0 != new_zone_id {
            new_zone_id.clone_into(&mut zone_id.0);
        }
    }
}
