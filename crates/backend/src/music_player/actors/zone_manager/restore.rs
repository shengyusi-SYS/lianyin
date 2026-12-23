use super::*;
use lianyin_share::structs::player_state::PlaybackPosition;

pub(super) fn restore_play_cursor(
    persisted_queue_playback_state: Option<&QueuePlaybackState>,
    fallback_play_cursor: Option<&PlayCursor>,
) -> Option<PlayCursor> {
    persisted_queue_playback_state
        .and_then(|state| {
            state
                .current_entry_id
                .clone()
                .map(|entry_id| PlayCursor::ExplicitEntry { entry_id })
        })
        .or_else(|| fallback_play_cursor.cloned())
}

pub(super) fn restore_playback_progress(
    restored_cursor: Option<&PlayCursor>,
    saved_cursor: Option<&PlayCursor>,
    saved_position: Option<&PlaybackPosition>,
    saved_state: PlaybackState,
) -> (PlaybackState, Option<PlaybackPosition>) {
    if restored_cursor.is_some() && restored_cursor == saved_cursor {
        (normalized_restored_playback_state(saved_state), saved_position.cloned())
    } else {
        (PlaybackState::Stopped, None)
    }
}

pub(super) fn normalized_restored_playback_state(playback_state: PlaybackState) -> PlaybackState {
    match playback_state {
        PlaybackState::Paused => PlaybackState::Paused,
        PlaybackState::Stopped
        | PlaybackState::Playing
        | PlaybackState::Buffering
        | PlaybackState::Pausing
        | PlaybackState::Error => PlaybackState::Stopped,
    }
}

pub(super) async fn emit_repaired_default_binding_warnings(
    state: &ZoneManagerState,
    zone_configs: &[ZoneConfig],
    repaired_zone_ids: &[ZoneId],
) {
    for repaired_zone_id in repaired_zone_ids {
        tracing::warn!(zone_id = %repaired_zone_id, "Removed illegal duplicate non-default __default__ binding during restore");
        if let Some(config) = zone_configs.iter().find(|config| &config.id == repaired_zone_id) {
            if let Some(emit) = &state.emit_sender {
                let mut args = std::collections::HashMap::new();
                args.insert("zone".to_string(), config.name.clone());
                emit.warning(lianyin_share::structs::emit::WarningMsg {
                    i18n_key: "settings-audio-zone-default-binding-repaired".to_string(),
                    args,
                })
                .await;
            }
        }
    }
}

pub(super) fn select_workspace_restore_queue(
    workspace_state: Option<&PersistedZoneWorkspaceState>,
    mut is_valid_queue: impl FnMut(&str) -> anyhow::Result<bool>,
) -> anyhow::Result<Option<ZoneId>> {
    let Some(workspace_state) = workspace_state else {
        return Ok(None);
    };

    let selected = if let Some(queue_id) = workspace_state.current_queue_id.as_deref()
        && is_valid_queue(queue_id)?
    {
        Some(queue_id)
    } else if let Some(queue_id) = workspace_state.last_active_queue_id.as_deref()
        && is_valid_queue(queue_id)?
    {
        Some(queue_id)
    } else {
        None
    };
    let selected = selected.map(str::to_string);
    Ok(selected)
}

pub(super) fn select_playback_restore_queue(config: &ZoneConfig) -> anyhow::Result<Option<ZoneId>> {
    let db = crate::db::AppDb::get();
    if let Some(PlayCursor::ExplicitEntry { entry_id }) = config.play_cursor.as_ref()
        && let Some(queue_id) = db.find_zone_queue_for_entry(&config.id, entry_id)?
    {
        return Ok(Some(queue_id));
    }
    select_workspace_restore_queue(config.workspace_state.as_ref(), |queue_id| {
        db.get_music_list(queue_id).map(|music_list| music_list.is_some())
    })
}
