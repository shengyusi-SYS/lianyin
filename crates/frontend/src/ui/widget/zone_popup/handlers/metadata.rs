use super::*;
use crate::ui::volume::gain_to_percent;
use image::DynamicImage;
use lianyin_share::structs::player_state::PlaybackBackgroundIdentity;

fn ensure_zone_popup_cover_state(world: &mut World) {
    if world.get_resource::<ZonePopupCoverState>().is_none() {
        world.insert_resource(ZonePopupCoverState::default());
    }
}

fn set_zone_popup_active_cover_hash(world: &mut World, zone_id: &str, cover_hash: &str) {
    ensure_zone_popup_cover_state(world);
    if world
        .resource::<ZonePopupCoverState>()
        .hashes_by_zone
        .get(zone_id)
        .map(String::as_str)
        != Some(cover_hash)
    {
        world
            .resource_mut::<ZonePopupCoverState>()
            .hashes_by_zone
            .insert(zone_id.to_owned(), cover_hash.to_owned());
    }
}

fn update_zone_popup_cover_if_current(
    world: &mut World,
    zone_id: &str,
    cover_hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) -> bool {
    ensure_zone_popup_cover_state(world);
    let active_cover_matches = world
        .resource::<ZonePopupCoverState>()
        .hashes_by_zone
        .get(zone_id)
        .is_some_and(|active_hash| active_hash == cover_hash);
    if active_cover_matches {
        update_zone_popup_cover(world, zone_id, cover_hash, load);
    }
    active_cover_matches
}

pub(crate) fn sync_zone_popup_metadata_snapshot(
    world: &mut World,
    zone_id: &str,
    title: Option<&str>,
    artist: Option<&str>,
    cover_hash: Option<&str>,
    fallback: &PlaybackFallbackText,
) {
    let title_text = display_title(title, fallback);
    let artist_text = display_artist(artist, fallback);

    set_zone_popup_text::<ZonePopupSongTitle>(world, zone_id, &title_text);
    set_zone_popup_text::<ZonePopupArtist>(world, zone_id, &artist_text);
    helpers::set_zone_popup_visibility::<ZonePopupArtist>(world, zone_id, Visibility::Visible);

    let cover_hash = cover_hash.unwrap_or_default();
    set_zone_popup_active_cover_hash(world, zone_id, cover_hash);
    let disk_hash = cover_hash.to_owned();
    update_zone_popup_cover_if_current(world, zone_id, cover_hash, move || {
        lianyin_share::load_decoded_cover_from_disk(&disk_hash)
    });
}

pub(crate) fn apply_zone_popup_player_state(
    world: &mut World,
    state: &lianyin_share::structs::player_state::PlayerState,
    fallback: &PlaybackFallbackText,
    replay_full_state: bool,
) {
    let shown = world
        .query_filtered::<Entity, With<super::super::ZonePopupItem>>()
        .iter(world)
        .filter(|entity| world.get::<UiZoneId>(*entity).is_some_and(|id| id.0 == state.zone_id))
        .any(|entity| super::super::surface::shown(world, entity));
    // Isolated field consumers may have no card root; only mounted hidden cards pause.
    let mounted = world
        .query_filtered::<&UiZoneId, With<super::super::ZonePopupItem>>()
        .iter(world)
        .any(|id| id.0 == state.zone_id);
    if mounted && !shown {
        return;
    }
    let zone_id = &state.zone_id;
    sync_zone_popup_transport_from_cache(world, zone_id);
    let cache = world.resource::<PlayerStateCache>();
    let (has_projection, is_projection_current_zone, current_zone_state) = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .map(|projection| {
            let is_current = CurrentPlaybackContextReader::local_zone_id(projection, cache) == Some(zone_id.as_str());
            let snapshot = is_current
                .then(|| CurrentPlaybackContextReader::current_zone_snapshot_shared(projection))
                .flatten();
            (true, is_current, snapshot)
        })
        .unwrap_or((false, false, None));
    let summary_ready = cache.zone_summary_projection_ready(zone_id);
    let bootstrap_effective_current = !has_projection && cache.authority_zone_id() == Some(zone_id);
    let allow_summary_fields = replay_full_state
        || current_zone_state.is_some()
        || bootstrap_effective_current
        || (!is_projection_current_zone && summary_ready);
    let cached_non_current_state = (!is_projection_current_zone && summary_ready)
        .then(|| cache.states_by_zone.get(zone_id))
        .flatten();
    let cached = current_zone_state.as_deref().or(cached_non_current_state);
    let cached_source = cached.and_then(|state| state.playback_source.as_ref());
    let source = state.playback_source.as_ref().or(cached_source);
    let can_seek = source.is_none_or(|source| source.can_seek);
    let force_empty_track_state = !replay_full_state
        && allow_summary_fields
        && match source.map(|source| &source.background) {
            Some(PlaybackBackgroundIdentity::Idle) => true,
            Some(PlaybackBackgroundIdentity::Input { .. }) => false,
            _ => should_reset_playback_metadata(
                cached_source.map(|source| &source.background),
                cached.and_then(|state| state.music_id.as_ref()),
                state,
            ),
        };
    let cached_metadata = (!replay_full_state
        && !force_empty_track_state
        && allow_summary_fields
        && (state.music_id.is_some() || state.title.is_some() || state.artist.is_some() || state.cover_hash.is_some()))
    .then(|| {
        cached_non_current_state.map(|cached| (cached.title.clone(), cached.artist.clone(), cached.cover_hash.clone()))
    })
    .flatten();

    let volume_preview = world
        .get_resource::<crate::ui::widget::zone_volume::ZoneVolumeRequests>()
        .and_then(|requests| requests.local_preview(zone_id));
    if let Some(preview) = volume_preview {
        set_zone_popup_slider::<ZonePopupVolumeSlider>(world, zone_id, preview);
        set_zone_popup_text::<ZonePopupVolumeText>(world, zone_id, &format!("{}", preview.round() as u8));
    } else if !replay_full_state
        && allow_summary_fields
        && let Some(volume) = state.volume
    {
        let volume_percent = gain_to_percent(volume);
        set_zone_popup_slider::<ZonePopupVolumeSlider>(world, zone_id, volume_percent);
        set_zone_popup_text::<ZonePopupVolumeText>(world, zone_id, &format!("{}", volume_percent.round() as u8));
    }

    if force_empty_track_state {
        sync_zone_popup_metadata_snapshot(world, zone_id, None, None, None, fallback);
        set_progress_row_display(world, zone_id, Visibility::Hidden);
        return;
    }

    if !replay_full_state && !allow_summary_fields && state.music_id.is_some() {
        reset_zone_popup_detail_state(world, zone_id, fallback);
        return;
    }

    if replay_full_state {
        sync_zone_popup_metadata_snapshot(
            world,
            zone_id,
            state.title.as_deref(),
            state.artist.as_deref(),
            state.cover_hash.as_deref(),
            fallback,
        );
    } else if allow_summary_fields
        && (state.music_id.is_some() || state.title.is_some() || state.artist.is_some() || state.cover_hash.is_some())
    {
        if let Some(cached) = current_zone_state.as_deref() {
            sync_zone_popup_metadata_snapshot(
                world,
                zone_id,
                cached.title.as_deref(),
                cached.artist.as_deref(),
                cached.cover_hash.as_deref(),
                fallback,
            );
        } else if let Some((title, artist, cover)) = cached_metadata {
            sync_zone_popup_metadata_snapshot(
                world,
                zone_id,
                title.as_deref(),
                artist.as_deref(),
                cover.as_deref(),
                fallback,
            );
        }
    }

    if !is_projection_current_zone
        && allow_summary_fields
        && let Some(ref cover_hash) = state.cover_hash
    {
        set_zone_popup_active_cover_hash(world, zone_id, cover_hash);
        let disk_hash = cover_hash.to_owned();
        update_zone_popup_cover_if_current(world, zone_id, cover_hash, move || {
            lianyin_share::load_decoded_cover_from_disk(&disk_hash)
        });
    }

    if !is_projection_current_zone
        && allow_summary_fields
        && let Some(ref title) = state.title
    {
        let title_text = display_title(Some(title.as_str()), fallback);
        set_zone_popup_text::<ZonePopupSongTitle>(world, zone_id, &title_text);
    }

    if !is_projection_current_zone
        && allow_summary_fields
        && let Some(ref artist) = state.artist
    {
        let artist_text = display_artist(Some(artist.as_str()), fallback);
        set_zone_popup_text::<ZonePopupArtist>(world, zone_id, &artist_text);
        helpers::set_zone_popup_visibility::<ZonePopupArtist>(world, zone_id, Visibility::Visible);
    }

    if allow_summary_fields && let Some(playback_state) = state.playback_state {
        if matches!(playback_state, PlaybackState::Stopped | PlaybackState::Error) {
            set_progress_row_display(world, zone_id, Visibility::Hidden);
        }
    }

    if !can_seek || (replay_full_state && state.playback_position.is_none()) {
        set_progress_row_display(world, zone_id, Visibility::Hidden);
        return;
    }
    if allow_summary_fields && let Some(ref position) = state.playback_position {
        let is_dragging = {
            let mut q =
                world.query_filtered::<&UiZoneId, (With<ZonePopupProgressSlider>, With<ZonePopupProgressDragging>)>();
            q.iter(world).any(|id| id.0 == *zone_id)
        };
        if is_dragging {
            return;
        }

        let current_ms = position.current_ms;
        let total_ms = position.total_ms;
        set_progress_row_display(
            world,
            zone_id,
            if total_ms > 0 {
                Visibility::Visible
            } else {
                Visibility::Hidden
            },
        );
        {
            let mut q = world.query::<(&mut ZonePopupProgressTotalMs, &UiZoneId)>();
            for (mut total, id) in q.iter_mut(world) {
                if id.0 == *zone_id && total.total_ms != total_ms {
                    total.total_ms = total_ms;
                }
            }
        }
        let percent = if total_ms > 0 {
            (current_ms as f64 / total_ms as f64 * 100.0) as f32
        } else {
            0.0
        };
        set_zone_popup_slider::<ZonePopupProgressTotalMs>(world, zone_id, percent);
        set_zone_popup_text::<ZonePopupCurrentTime>(world, zone_id, &format_time_ms(current_ms));
        set_zone_popup_text::<ZonePopupTotalTime>(world, zone_id, &format_time_ms(total_ms));
    }
}

pub(super) fn set_zone_popup_text<C: Component>(world: &mut World, zone_id: &str, value: &str) {
    let mut query = world.query_filtered::<(&mut Text, &UiZoneId), With<C>>();
    for (mut text, id) in query.iter_mut(world) {
        if id.0 == zone_id && text.0 != value {
            text.0.clear();
            text.0.push_str(value);
        }
    }
}

pub(super) fn set_zone_popup_slider<C: Component>(world: &mut World, zone_id: &str, value: f32) {
    let mut query = world.query_filtered::<(Entity, &UiZoneId, Option<&SliderValue>), With<C>>();
    let changed: Vec<_> = query
        .iter(world)
        .filter(|(_, id, current)| id.0 == zone_id && current.is_none_or(|current| current.0 != value))
        .map(|(entity, _, _)| entity)
        .collect();
    for entity in changed {
        world.entity_mut(entity).insert(SliderValue(value));
    }
}

/// 通用播放/暂停按钮 display 更新
pub(crate) fn update_play_btn_display<C: Component>(
    world: &mut World,
    zone_id: &str,
    playback_state: PlaybackState,
    playback_control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
    is_playing_icon: bool,
) {
    let (pause_display, play_display) = zone_popup_play_control_displays(playback_state, playback_control);
    let display = if is_playing_icon { pause_display } else { play_display };
    let mut query = world.query_filtered::<(Entity, &UiZoneId), With<C>>();
    let targets = query
        .iter(world)
        .filter_map(|(entity, id)| (id.0 == zone_id).then_some(entity))
        .collect::<Vec<_>>();
    for entity in targets {
        if display != Display::None || !ui_widget::focus::contains_focus(world, entity) {
            ui_widget::focus::set_display(world, entity, display, entity);
            continue;
        }
        let parent = world.get::<ChildOf>(entity).map(ChildOf::parent);
        let destination = parent
            .and_then(|parent| world.get::<Children>(parent))
            .and_then(|children| {
                children
                    .iter()
                    .filter(|sibling| *sibling != entity)
                    .filter(|sibling| {
                        world
                            .get::<Node>(*sibling)
                            .is_some_and(|node| node.display != Display::None)
                    })
                    .find_map(|sibling| {
                        world.get::<Children>(sibling).and_then(|children| {
                            children.iter().find(|child| {
                                world
                                    .get::<bevy::input_focus::tab_navigation::TabIndex>(*child)
                                    .is_some()
                            })
                        })
                    })
            })
            .or(parent)
            .unwrap_or(entity);
        ui_widget::focus::set_display(world, entity, display, destination);
    }
}

fn sync_transport_pair<Playing: Component, Paused: Component>(
    world: &mut World,
    zone_id: &str,
    state: PlaybackState,
    control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
) {
    let (pause, _) = zone_popup_play_control_displays(state, control);
    if pause != Display::None {
        update_play_btn_display::<Playing>(world, zone_id, state, control, true);
        update_play_btn_display::<Paused>(world, zone_id, state, control, false);
    } else {
        update_play_btn_display::<Paused>(world, zone_id, state, control, false);
        update_play_btn_display::<Playing>(world, zone_id, state, control, true);
    }
}

pub(crate) fn sync_zone_popup_transport_from_cache(world: &mut World, zone_id: &str) {
    let observed = world.get_resource::<PlayerStateCache>().and_then(|cache| {
        let viewer = cache.control_authority_snapshot.as_ref()?.local_endpoint_id?;
        crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(
            cache,
            &lianyin_share::structs::zone_control::ZoneTarget {
                host_endpoint_id: viewer,
                zone_id: zone_id.to_owned(),
            },
        )
        .snapshot
        .map(|snapshot| (snapshot.playback_intent, snapshot.player.playback_control))
    });
    if let Some((state, control)) = observed {
        sync_zone_popup_transport(world, zone_id, state, control);
        return;
    }
    let transport = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| read_zone_transport(cache, zone_id));
    let playback_state = match transport {
        Some(ZoneTransportReadState::Trusted(state)) => state,
        Some(ZoneTransportReadState::FailClosed) => PlaybackState::Error,
        Some(ZoneTransportReadState::Missing) | None => return,
    };

    let playback_control = match transport {
        Some(ZoneTransportReadState::Trusted(_)) => world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.states_by_zone.get(zone_id))
            .and_then(|state| state.playback_control),
        _ => None,
    };
    sync_zone_popup_transport(world, zone_id, playback_state, playback_control);
}

pub(super) fn sync_zone_popup_transport(
    world: &mut World,
    zone_id: &str,
    playback_state: PlaybackState,
    playback_control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
) {
    let waiting = crate::ui::playback_projection::playback_control_for_display(playback_control, Some(playback_state))
        .waiting_for_playback;
    let mut query = world.query_filtered::<(Entity, &UiZoneId), With<ZonePopupPlayWaiting>>();
    let icons: Vec<_> = query
        .iter(world)
        .filter(|(_, id)| id.0 == zone_id)
        .map(|(entity, _)| entity)
        .collect();
    for entity in icons {
        let mut icon = world.entity_mut(entity);
        let visibility = if waiting {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        if icon.get::<Visibility>() != Some(&visibility) {
            icon.insert(visibility);
        }
        if waiting && !icon.contains::<ui_widget::Spinner>() {
            icon.insert(ui_widget::Spinner);
        } else if !waiting && icon.contains::<ui_widget::Spinner>() {
            icon.remove::<ui_widget::Spinner>();
        }
    }
    sync_transport_pair::<ZoneHeaderPlayBtnPlaying, ZoneHeaderPlayBtnPaused>(
        world,
        zone_id,
        playback_state,
        playback_control,
    );
    sync_transport_pair::<ZonePopupPlayBtnPlaying, ZonePopupPlayBtnPaused>(
        world,
        zone_id,
        playback_state,
        playback_control,
    );
}
