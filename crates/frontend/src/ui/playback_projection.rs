use bevy::prelude::*;

use crate::ui::{
    playback_projection::current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection},
    player_state_cache::PlayerStateCache,
};

pub mod bootstrap;
pub mod context_reader;
pub mod current_zone;
pub(crate) mod selection_feedback;
pub mod zone_summary_reader;

pub struct PlaybackProjectionPlugin;

impl Plugin for PlaybackProjectionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CurrentZonePlaybackProjection>()
            .add_systems(Startup, seed_projection_from_cache);
    }
}

fn seed_projection_from_cache(cache: Res<PlayerStateCache>, mut projection: ResMut<CurrentZonePlaybackProjection>) {
    refresh_current_zone_projection(&mut projection, &cache);
}

/// Empty notices acknowledge a previous failure without blocking the new execution.
pub(crate) fn source_notices(
    state: &lianyin_share::structs::player_state::PlayerState,
) -> &[lianyin_share::structs::player_state::SourceFailureNotice] {
    state.source_failure.as_ref().map_or(&[], |failure| &failure.notices)
}

/// Retry only when the zone accepts Play. Other outputs may still be playing.
pub(crate) fn can_retry_source(state: &lianyin_share::structs::player_state::PlayerState) -> bool {
    use lianyin_share::structs::player_state::{PlaybackControlAction, PlaybackState};
    playback_control_for_display(state.playback_control, state.playback_state).next_action
        == PlaybackControlAction::Play
        && (state.playback_state == Some(PlaybackState::Error) || !source_notices(state).is_empty())
}

/// Compatibility display when an older snapshot has no owner control projection.
/// Commands still go to the Zone; this fallback never chooses an execution action.
pub(crate) fn playback_control_for_display(
    control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
    playback_state: Option<lianyin_share::structs::player_state::PlaybackState>,
) -> lianyin_share::structs::player_state::PlaybackControlProjection {
    use lianyin_share::structs::player_state::{PlaybackControlAction, PlaybackControlProjection, PlaybackState};
    control.unwrap_or(PlaybackControlProjection {
        next_action: if matches!(playback_state, Some(PlaybackState::Playing | PlaybackState::Buffering)) {
            PlaybackControlAction::Pause
        } else {
            PlaybackControlAction::Play
        },
        waiting_for_playback: playback_state == Some(PlaybackState::Buffering),
    })
}
