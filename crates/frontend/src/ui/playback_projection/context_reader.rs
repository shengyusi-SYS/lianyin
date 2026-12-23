use std::sync::Arc;

use lianyin_share::structs::{
    music_list::MusicListId,
    player_state::{PlayerState, ZoneId},
    playlist_order::ResolvedPlaylistTrackOrderView,
    query::PlayCursor,
    zone_control::ZoneTarget,
};

use crate::ui::{
    playback_projection::current_zone::CurrentZonePlaybackProjection, player_state_cache::PlayerStateHydrationState,
};

/// A seek gesture keeps the track and target shown when dragging began.
#[derive(bevy::prelude::Component, Clone)]
pub(crate) struct PlaybackSeekGesture {
    pub(crate) guard: lianyin_share::structs::invoke::PlaybackAuthorityGuard,
    pub(crate) entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
    pub(crate) total_ms: u64,
}

impl PlaybackSeekGesture {
    pub(crate) fn capture(cache: &crate::ui::player_state_cache::PlayerStateCache, total_ms: u64) -> Option<Self> {
        use lianyin_share::structs::permission::Permissions;
        if total_ms == 0 || !cache.current_action_allowed(Permissions::ZONE_SEEK) {
            return None;
        }
        Some(Self {
            guard: cache.current_playback_guard()?,
            entry: Some(cache.current_entry_intent()?),
            total_ms,
        })
    }

    pub(crate) fn is_current(&self, cache: &crate::ui::player_state_cache::PlayerStateCache) -> bool {
        cache.current_playback_guard().as_ref() == Some(&self.guard)
            && cache.current_entry_intent() == self.entry
            && cache.current_action_allowed(lianyin_share::structs::permission::Permissions::ZONE_SEEK)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CurrentPlaybackContextAvailability {
    pub(crate) target: Option<ZoneTarget>,
    pub(crate) zone_id: Option<ZoneId>,
    pub(crate) queue_id: Option<MusicListId>,
    pub(crate) play_cursor: Option<PlayCursor>,
    pub(crate) active_working_order_view: Option<ResolvedPlaylistTrackOrderView>,
    pub(crate) hydration_state: PlayerStateHydrationState,
}

pub(crate) struct CurrentPlaybackContextReader;

impl CurrentPlaybackContextReader {
    /// Local output cards must not adopt a remote Zone with the same reserved ID.
    pub(crate) fn local_zone_id<'a>(
        projection: &'a CurrentZonePlaybackProjection,
        cache: &crate::ui::player_state_cache::PlayerStateCache,
    ) -> Option<&'a str> {
        let target = projection.target()?;
        (cache.control_authority_snapshot.as_ref()?.local_endpoint_id == Some(target.host_endpoint_id))
            .then_some(target.zone_id.as_str())
    }

    pub(crate) fn current_zone_snapshot(projection: &CurrentZonePlaybackProjection) -> Option<&PlayerState> {
        projection.snapshot()
    }

    pub(crate) fn current_zone_snapshot_shared(projection: &CurrentZonePlaybackProjection) -> Option<Arc<PlayerState>> {
        projection.snapshot_shared()
    }

    pub(crate) fn availability(projection: &CurrentZonePlaybackProjection) -> CurrentPlaybackContextAvailability {
        let snapshot = projection.snapshot();
        CurrentPlaybackContextAvailability {
            target: projection.target().cloned(),
            zone_id: projection.zone_id().map(str::to_string),
            queue_id: snapshot.and_then(|state| state.music_list_id.clone()),
            play_cursor: snapshot.and_then(|state| state.play_cursor.clone()),
            active_working_order_view: snapshot
                .and_then(|state| state.active_working_order.as_ref())
                .map(|_| ResolvedPlaylistTrackOrderView::QueueWorkingOrder),
            hydration_state: projection.hydration_state(),
        }
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::player_state::{PlaybackState, ZoneInfo};

    use super::CurrentPlaybackContextReader;
    use crate::ui::{
        playback_projection::current_zone::project_current_zone_playback, player_state_cache::PlayerStateCache,
    };

    fn zone_info(zone_id: &str) -> ZoneInfo {
        ZoneInfo {
            id: zone_id.to_string(),
            name: format!("Zone {zone_id}"),
            playback_state: PlaybackState::Playing,
            current_track: None,
            volume: 0.5,
            devices: Vec::new(),
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    #[test]
    fn context_reader_marks_zone_info_seed_as_not_hydrated_for_business_usage() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("zone-a"));

        let projection = project_current_zone_playback(&cache);

        assert_ne!(
            CurrentPlaybackContextReader::availability(&projection).hydration_state,
            crate::ui::player_state_cache::PlayerStateHydrationState::PlayerStateHydrated
        );
    }
}
