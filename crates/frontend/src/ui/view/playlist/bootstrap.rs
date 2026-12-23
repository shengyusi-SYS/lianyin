use super::*;

pub(crate) fn apply_playlist_bootstrap_cache_update(
    world: &mut World,
    apply_guard: &PlaylistApplyGuard,
    update: &PlaylistBootstrapCacheUpdate,
) -> bool {
    if let Some(request) = update.bootstrap_request.as_ref() {
        let current_guard = surface::bootstrap_guard(apply_guard.host_page, apply_guard.request_generation);
        return matches!(
            apply_shared_playback_bootstrap_payload_to_world(
                world,
                request,
                &current_guard,
                update.live_zone.as_ref(),
                &update.player_state,
            ),
            SharedPlaybackBootstrapApplyResult::Applied
        );
    }

    if let Some(live_zone) = update.live_zone.as_ref() {
        apply_realtime_player_state_to_world(world, live_zone, &update.player_state);
    } else {
        if let Some(mut cache) = world.get_resource_mut::<PlayerStateCache>() {
            cache.apply_player_state_change(&update.player_state);
        }
        refresh_current_zone_projection_resource(world);
    }
    true
}

pub(crate) fn playlist_entry_from_state(state: &PlayerState, playlist_id: &str) -> Option<MusicListEntryId> {
    if state.music_list_id.as_deref() != Some(playlist_id) {
        return None;
    }
    match state.play_cursor.as_ref() {
        Some(PlayCursor::ExplicitEntry { entry_id }) => Some(entry_id.clone()),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn cached_playlist_selection(
    playlists: &[MusicList],
    current_zone_id: Option<&str>,
    cached_state: Option<&PlayerState>,
) -> Option<PlaylistSelection> {
    let state = cached_state?;
    if current_zone_id != Some(state.zone_id.as_str()) {
        return None;
    }
    let playlist_id = state.music_list_id.clone()?;
    playlists
        .iter()
        .any(|playlist| playlist.id == playlist_id)
        .then(|| PlaylistSelection {
            scroll_to_entry_id: None,
            playlist_id,
        })
}

#[cfg(test)]
pub(super) fn bootstrap_playlist_selection(
    playlists: &[MusicList],
    player_state: &PlayerState,
) -> Option<PlaylistSelection> {
    let playlist_id = player_state.music_list_id.clone()?;
    playlists
        .iter()
        .any(|playlist| playlist.id == playlist_id)
        .then(|| PlaylistSelection {
            scroll_to_entry_id: None,
            playlist_id,
        })
}

#[cfg(test)]
pub(super) fn resolve_root_playlist_selection(
    playlists: &[MusicList],
    player_state: &PlayerState,
) -> Option<PlaylistSelection> {
    bootstrap_playlist_selection(playlists, player_state)
}

pub(crate) fn warning_event(key: &str) -> WarningEvent {
    WarningEvent {
        i18n_key: key.to_string(),
        args: std::collections::HashMap::new(),
    }
}

pub(crate) fn next_playlist_page_request_generation(sequence: &mut PlaylistPageRequestSequence) -> u64 {
    sequence.0 = sequence.0.saturating_add(1);
    sequence.0
}
