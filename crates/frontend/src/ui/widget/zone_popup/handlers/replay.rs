use lianyin_share::structs::player_state::PlayerState;
use std::sync::Arc;

use super::*;

pub(crate) fn replay_cached_zone_popup_states(
    world: &mut World,
    zones: &[ZoneInfo],
    current_zone_id: &str,
    fallback: &PlaybackFallbackText,
) {
    if let Some(state) = bootstrap_current_zone_projection_snapshot(world, current_zone_id) {
        if zones
            .iter()
            .find(|zone| zone.id == state.zone_id)
            .is_some_and(|zone| cached_state_matches_zone_info(&state, zone))
        {
            apply_zone_popup_player_state(world, &state, fallback, true);
        }
    }
}

/// Initialize newly mounted detail controls without waiting for another playback event.
pub(crate) fn replay_expanded_zone_popup_state(
    world: &mut World,
    expanded_zone_id: Option<&str>,
    fallback: &PlaybackFallbackText,
) {
    let current = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.authority_zone_id())
        .map(str::to_owned);
    let mut targets = Vec::new();
    if let Some(current) = current {
        targets.push(current);
    }
    if let Some(expanded) = expanded_zone_id
        && !targets.iter().any(|target| target == expanded)
    {
        targets.push(expanded.to_owned());
    }
    for zone_id in targets {
        let state = bootstrap_current_zone_projection_snapshot(world, &zone_id).or_else(|| {
            world
                .get_resource::<PlayerStateCache>()?
                .states_by_zone
                .get(&zone_id)
                .cloned()
                .map(Arc::new)
        });
        if let Some(state) = state {
            // The existing consumer decides current/summary validity; do not force a trusted replay.
            apply_zone_popup_player_state(world, &state, fallback, false);
        }
    }
}

fn bootstrap_current_zone_projection_snapshot(world: &mut World, zone_id: &str) -> Option<Arc<PlayerState>> {
    if let Some(snapshot) = current_zone_projection_snapshot(world, zone_id) {
        return Some(snapshot);
    }
    world.get_resource::<PlayerStateCache>().and_then(|cache| {
        (cache.authority_zone_id() == Some(zone_id))
            .then(|| cache.states_by_zone.get(zone_id).cloned().map(Arc::new))
            .flatten()
    })
}

pub(crate) fn current_zone_projection_snapshot(world: &mut World, zone_id: &str) -> Option<Arc<PlayerState>> {
    let projection = world.get_resource::<CurrentZonePlaybackProjection>()?;
    let cache = world.get_resource::<PlayerStateCache>()?;
    (CurrentPlaybackContextReader::local_zone_id(projection, cache) == Some(zone_id))
        .then(|| CurrentPlaybackContextReader::current_zone_snapshot_shared(projection))
        .flatten()
}

pub(crate) fn read_current_zone_item_summary_from_projection(
    projection_state: &lianyin_share::structs::player_state::PlayerState,
    cache: &PlayerStateCache,
    zone: &ZoneInfo,
) -> ZoneSummaryReadModel {
    let playback_state = match read_zone_transport(cache, &zone.id) {
        ZoneTransportReadState::Trusted(state) => state,
        ZoneTransportReadState::Missing => projection_state.playback_state.unwrap_or(zone.playback_state),
        ZoneTransportReadState::FailClosed => PlaybackState::Error,
    };
    ZoneSummaryReadModel {
        zone_id: zone.id.clone(),
        playback_state,
        playback_control: match read_zone_transport(cache, &zone.id) {
            ZoneTransportReadState::Trusted(_) | ZoneTransportReadState::Missing => projection_state.playback_control,
            ZoneTransportReadState::FailClosed => None,
        },
        volume: projection_state.volume.unwrap_or(zone.volume),
        current_track_title: projection_state
            .title
            .clone()
            .or_else(|| zone.current_track.as_ref().map(|track| track.title.clone())),
        current_track_artist: projection_state
            .artist
            .clone()
            .or_else(|| zone.current_track.as_ref().and_then(|track| track.artist.clone())),
        sync_snapshot: cache.zone_sync_snapshot(&zone.id).cloned(),
        kernel: evaluate_zone_summary_kernel(cache, &zone.id),
    }
}

fn cached_state_matches_zone_info(
    state: &lianyin_share::structs::player_state::PlayerState,
    zone_info: &ZoneInfo,
) -> bool {
    let Some(track) = zone_info.current_track.as_ref() else {
        return false;
    };

    let duration_matches = state.playback_position.as_ref().is_none_or(|position| {
        position.total_ms == 0 || track.duration_ms == 0 || position.total_ms == track.duration_ms
    });

    if track_lacks_display_metadata(track) {
        return duration_matches;
    }

    track_matches_cached_metadata(state, track) && duration_matches
}

fn track_matches_cached_metadata(
    state: &lianyin_share::structs::player_state::PlayerState,
    track: &lianyin_share::structs::player_state::TrackInfo,
) -> bool {
    state.title.as_deref() == Some(track.title.as_str())
        && state.artist.as_deref() == track.artist.as_deref()
        && state.album.as_deref() == track.album.as_deref()
}

fn track_lacks_display_metadata(track: &lianyin_share::structs::player_state::TrackInfo) -> bool {
    track.title.is_empty()
        && track.artist.as_deref().is_none_or(str::is_empty)
        && track.album.as_deref().is_none_or(str::is_empty)
}
