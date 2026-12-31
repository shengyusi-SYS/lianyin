use bevy::prelude::*;

use crate::ui::{
    playback_projection::current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection},
    player_state_cache::PlayerStateCache,
};

pub mod bootstrap;
pub mod context_reader;
pub mod current_zone;
pub(crate) mod output_names;
pub(crate) mod outputs;
pub(crate) mod selection_feedback;
mod source;
pub mod zone_summary_reader;
pub(crate) use source::{SourceProblem, can_retry_source, common_source_problem, source_notices};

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
