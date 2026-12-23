use super::*;
use bevy::ecs::system::InRef;

/// Only a missing playback snapshot clears the bar. A song change projects
/// the complete next state without a separate, transient empty state.
pub(super) fn reset_control_bar_ui(world: &mut World, fallback: &PlaybackFallbackText) {
    let mut cover_state = world.resource_mut::<ControlBarCoverState>();
    if !cover_state.cover_hash.is_empty() {
        cover_state.cover_hash.clear();
    }
    world.remove_resource::<ControlBarDisplayedBackground>();
    if world
        .get_resource::<CurrentPlayingTrack>()
        .is_none_or(|track| track.0.is_some())
    {
        world.insert_resource(CurrentPlayingTrack(None));
    }
    if world
        .get_resource::<CurrentPlayingPlaylistEntry>()
        .is_none_or(|entry| entry.0.is_some())
    {
        world.insert_resource(CurrentPlayingPlaylistEntry(None));
    }
    state_sync::sync_control_bar_play_button(world, None);
    world
        .run_system_cached_with(clear_content, fallback)
        .expect("clearing the playback bar uses disjoint UI queries");
}

fn clear_content(
    InRef(fallback): InRef<PlaybackFallbackText>,
    mut labels: Query<(&mut Text, Has<UiControlBarTitle>), Or<(With<UiControlBarTitle>, With<UiControlBarArtist>)>>,
    covers: Query<Entity, With<UiControlBarCover>>,
    mut progress: Query<(
        Entity,
        &mut UiControlBarProgressTotalMs,
        &mut AccessibilityNode,
        Option<&SliderValue>,
    )>,
    mut caption: Local<state_sync::ProgressCaption>,
    mut commands: Commands,
) {
    for (mut text, is_title) in &mut labels {
        let next = if is_title { &fallback.title } else { &fallback.artist };
        if text.as_str() != next {
            text.0.clone_from(next);
        }
    }
    // Losing the selected Zone does not stop the other Zone cards.
    for entity in &covers {
        commands.queue(move |world: &mut World| crate::ui::widget::playback_cover::clear_cover(world, entity));
    }
    for (entity, mut total, node, value) in &mut progress {
        if total.total_ms != 0 {
            total.total_ms = 0;
        }
        caption.sync(node, 0, 0);
        if value.is_none_or(|value| value.0 != 0.0) {
            commands.entity(entity).insert(SliderValue(0.0));
        }
    }
}
