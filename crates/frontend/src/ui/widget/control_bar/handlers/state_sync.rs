use super::*;
use crate::ui::playback_projection::current_zone::{PlaybackPresentation, playback_text};
use crate::ui::widget::control_bar::PlaybackTimeLabel;
use crate::ui::widget::control_bar::UiControlBarPlayBtnLoading;
use bevy::ecs::system::InRef;
use lianyin_share::structs::{player_state::PlaybackPosition, query::PlayCursor};

pub(super) fn update_control_bar_from_state(
    world: &mut World,
    state: &PlayerState,
    fallback: &PlaybackFallbackText,
    mounted: bool,
) -> bool {
    let zone_id = &state.zone_id;

    // 仅更新当前控制栏关联的 Zone
    let cb_zone_id = &world.resource::<ControlBarZoneId>().0;
    if cb_zone_id.is_empty() || cb_zone_id != zone_id {
        return false;
    }

    let projection = super::matching_projection(world, state);
    let presentation = projection.map_or_else(|| PlaybackPresentation::from_state(state), |p| p.presentation());
    let display = projection.and_then(CurrentZonePlaybackProjection::retained_snapshot_shared);
    let position = projection
        .and_then(|p| p.display_position(world.get_resource::<PlaybackDisplayClock>()))
        .or_else(|| state.playback_position.clone());
    let visual = display.as_deref().unwrap_or(state);
    let requires_reset = mounted
        || (display.is_none()
            && should_reset_playback_metadata(
                world
                    .get_resource::<ControlBarDisplayedBackground>()
                    .map(|source| &source.0),
                world
                    .get_resource::<CurrentPlayingTrack>()
                    .and_then(|track| track.0.as_ref()),
                state,
            ));
    // A replacement projects every field below, including empty values.
    // Clearing the old row first would also discard a shared album cover.
    let reset_details = requires_reset || (presentation.retain_track_details && display.is_none());

    if let Some(source) = &state.playback_source
        && world
            .get_resource::<ControlBarDisplayedBackground>()
            .is_none_or(|shown| shown.0 != source.background)
    {
        world.insert_resource(ControlBarDisplayedBackground(source.background.clone()));
    }
    let progress_visible = state.playback_source.as_ref().map(|_| !presentation.live);

    // 当前播放条目标识需要对增量 patch 保持粘性，否则仅更新时间进度时会丢失列表高亮。
    let retain_entry = !requires_reset && state.selection.is_none();
    if (state.music_id.is_some() || !retain_entry)
        && world
            .get_resource::<CurrentPlayingTrack>()
            .is_none_or(|current| current.0 != state.music_id)
    {
        world.insert_resource(CurrentPlayingTrack(state.music_id.clone()));
    }
    if state.play_cursor.is_some() || !retain_entry {
        let next = match state.play_cursor.as_ref() {
            Some(PlayCursor::ExplicitEntry { entry_id }) => Some(entry_id),
            _ => None,
        };
        if world
            .get_resource::<CurrentPlayingPlaylistEntry>()
            .is_none_or(|current| current.0.as_ref() != next)
        {
            world.insert_resource(CurrentPlayingPlaylistEntry(next.cloned()));
        }
    }

    world
        .run_system_cached_with(
            project_metadata,
            (zone_id.as_str(), visual, fallback, (reset_details, progress_visible)),
        )
        .expect("control bar metadata queries are disjoint");

    if let Some(position) = position {
        sync_control_bar_progress_position(world, zone_id, &position);
    } else if reset_details {
        sync_control_bar_progress_position(world, zone_id, &PlaybackPosition::default());
    }
    requires_reset
}

fn project_metadata(
    (InRef(zone_id), InRef(state), InRef(fallback), In((reset, progress_visible))): (
        InRef<str>,
        InRef<PlayerState>,
        InRef<PlaybackFallbackText>,
        In<(bool, Option<bool>)>,
    ),
    mut labels: Query<
        (&mut Text, &UiZoneId, Has<UiControlBarTitle>),
        Or<(With<UiControlBarTitle>, With<UiControlBarArtist>)>,
    >,
    mut progress: Query<&mut Visibility, With<super::super::UiControlBarProgressRow>>,
) {
    if let Some(visible) = progress_visible {
        let visibility = if visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        for mut row in &mut progress {
            row.set_if_neq(visibility);
        }
    }
    let (title, artist) = playback_text(state, fallback);
    let title = title.as_deref().or(reset.then_some(fallback.title.as_str()));
    let artist = artist.as_deref().or(reset.then_some(fallback.artist.as_str()));
    for (mut text, id, is_title) in &mut labels {
        if id.0 == zone_id
            && let Some(next) = if is_title { title } else { artist }
            && text.as_str() != next
        {
            next.clone_into(&mut text.0);
        }
    }
}

#[derive(SystemParam)]
pub(in crate::ui::widget::control_bar) struct PlayButtonQueries<'w, 's> {
    zone: Option<Res<'w, ControlBarZoneId>>,
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    playing: Query<'w, 's, (Entity, Option<&'static Visibility>), With<UiControlBarPlayBtnPlaying>>,
    paused: Query<'w, 's, (Entity, Option<&'static Visibility>), With<UiControlBarPlayBtnPaused>>,
    loading:
        Query<'w, 's, (Entity, Option<&'static Visibility>, Has<ui_widget::Spinner>), With<UiControlBarPlayBtnLoading>>,
}

/// Keep the next action visible while independently showing playback readiness.
pub(super) fn sync_control_bar_play_button(world: &mut World, playback_state: Option<PlaybackState>) {
    world
        .run_system_cached_with(project_play_button, playback_state)
        .expect("play-button projection has valid cached queries and no recursive callbacks");
}

fn project_play_button(
    In(playback_state): In<Option<PlaybackState>>,
    queries: PlayButtonQueries,
    mut commands: Commands,
) {
    sync_control_bar_play_button_with_queries(&queries, playback_state, &mut commands);
}

pub(super) fn sync_control_bar_play_button_with_queries(
    queries: &PlayButtonQueries,
    playback_state: Option<PlaybackState>,
    commands: &mut Commands,
) {
    let control = queries.zone.as_ref().and_then(|zone| {
        queries
            .projection
            .as_deref()
            .and_then(|projection| zone_binding::current_zone_snapshot_from_projection(Some(projection), &zone.0))
            .and_then(|state| state.playback_control)
    });
    let control = crate::ui::playback_projection::playback_control_for_display(control, playback_state);
    let loading = control.waiting_for_playback;
    let playing = control.next_action == lianyin_share::structs::player_state::PlaybackControlAction::Pause;
    let paused = !playing;

    for (entity, visibility) in &queries.playing {
        set_play_button_icon_visibility(commands, entity, visibility, playing);
    }
    for (entity, visibility) in &queries.paused {
        set_play_button_icon_visibility(commands, entity, visibility, paused);
    }
    for (entity, visibility, spinner) in &queries.loading {
        set_play_button_icon_visibility(commands, entity, visibility, loading);
        if loading && !spinner {
            commands.entity(entity).insert(ui_widget::Spinner);
        } else if !loading && spinner {
            commands.entity(entity).remove::<ui_widget::Spinner>();
        }
    }
}

fn set_play_button_icon_visibility(
    commands: &mut Commands,
    entity: Entity,
    current: Option<&Visibility>,
    visible: bool,
) {
    let visibility = if visible {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
    if current != Some(&visibility) {
        commands.entity(entity).insert(visibility);
    }
}

#[derive(SystemParam)]
pub(in crate::ui::widget::control_bar) struct ControlBarProgressQueries<'w, 's> {
    caption: Local<'s, ProgressCaption>,
    dragging: Query<'w, 's, (), (With<UiControlBarProgress>, With<UiControlBarProgressDragging>)>,
    progress: Query<
        'w,
        's,
        (
            Entity,
            &'static mut UiControlBarProgressTotalMs,
            &'static UiZoneId,
            Option<&'static SliderValue>,
            &'static mut AccessibilityNode,
        ),
    >,
}

pub(super) fn sync_control_bar_progress_from_display_clock(
    clock: Option<&PlaybackDisplayClock>,
    projection: Option<&CurrentZonePlaybackProjection>,
    control_bar_zone: &ControlBarZoneId,
    mut queries: ControlBarProgressQueries,
    mut commands: Commands,
) {
    if let Some(projection) = projection {
        if let Some(zone_id) = projection.zone_id().filter(|zone_id| *zone_id == control_bar_zone.0)
            && let Some(position) = projection.display_position(clock)
        {
            sync_control_bar_progress_position_with_queries(zone_id, &position, &mut queries, &mut commands);
        }
        return;
    }
    let Some((zone_id, position)) = clock.and_then(|clock| {
        let zone_id = clock.zone_id()?;
        let position = clock.cached_effective_position()?;
        Some((zone_id, position))
    }) else {
        return;
    };

    if control_bar_zone.0.is_empty() || control_bar_zone.0 != zone_id {
        return;
    }

    sync_control_bar_progress_position_with_queries(zone_id, &position, &mut queries, &mut commands);
}

pub(super) fn sync_control_bar_progress_position(world: &mut World, zone_id: &str, position: &PlaybackPosition) {
    world
        .run_system_cached_with(project_progress_position, (zone_id, position))
        .expect("progress projection has valid cached queries and no recursive callbacks");
}

fn project_progress_position(
    (InRef(zone_id), InRef(position)): (InRef<str>, InRef<PlaybackPosition>),
    mut queries: ControlBarProgressQueries,
    mut commands: Commands,
    presentation: super::super::ProgressPresentation,
) {
    if !presentation.displayed() {
        return;
    }
    sync_control_bar_progress_position_with_queries(zone_id, position, &mut queries, &mut commands);
}

fn sync_control_bar_progress_position_with_queries(
    zone_id: &str,
    position: &PlaybackPosition,
    queries: &mut ControlBarProgressQueries,
    commands: &mut Commands,
) {
    // 更新进度条和时间（拖拽期间跳过，避免与用户操作冲突）
    if !queries.dragging.is_empty() {
        return;
    }

    let current_ms = position.current_ms;
    let total_ms = position.total_ms;

    let pct = if total_ms > 0 {
        (current_ms as f64 / total_ms as f64 * 100.0) as f32
    } else {
        0.0
    };
    for (entity, mut total_comp, id, value, node) in &mut queries.progress {
        if id.0 != zone_id {
            continue;
        }
        queries.caption.sync(node, current_ms, total_ms);
        if total_comp.total_ms != total_ms {
            total_comp.total_ms = total_ms;
        }
        if value.is_none_or(|value| value.0 != pct) {
            commands.entity(entity).insert(SliderValue(pct));
        }
    }
}

#[derive(Default)]
pub(in crate::ui::widget::control_bar) struct ProgressCaption {
    current: PlaybackTimeLabel,
    total: PlaybackTimeLabel,
}

impl ProgressCaption {
    pub(super) fn sync(&mut self, mut node: Mut<AccessibilityNode>, current_ms: u64, total_ms: u64) {
        self.current.update(current_ms);
        self.total.update_total(total_ms);
        let parts = (self.current.text.as_str(), self.total.text.as_str());
        if node.value().and_then(|value| value.split_once(" / ")) != Some(parts) {
            node.set_value(format!("{} / {}", self.current.text, self.total.text));
        }
    }
}
