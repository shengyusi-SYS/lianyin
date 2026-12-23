//! 控制栏事件处理
use image::DynamicImage;

use std::sync::Arc;

use bevy::{
    a11y::AccessibilityNode,
    ecs::{system::SystemParam, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{SliderValue, ValueChange},
};

#[cfg(test)]
mod tests;
use lianyin_share::structs::{
    invoke::{
        CyclePlaybackLoopModeInvoke, GetZoneQueueWindowInvoke, InvokeSenderTrait, NextMusicInvoke, PrevMusicInvoke,
        SetPlaybackOrderModeInvoke, SwitchPlayPauseMusicInvoke,
    },
    player_state::{PlaybackBackgroundIdentity, PlaybackOrderMode, PlaybackState, PlayerState},
    playlist_order::WorkingOrderAuthorityState,
};

use crate::{
    playback_display::{PlaybackFallbackText, should_reset_playback_metadata},
    plugin::AsyncTask,
    ui::{
        observer::playback_failure::{playback_invoke_command, trigger_missing_playback_zone_warning},
        playback_display_clock::PlaybackDisplayClock,
        playback_projection::{
            context_reader::{CurrentPlaybackContextReader, PlaybackSeekGesture},
            current_zone::CurrentZonePlaybackProjection,
        },
        player_state_cache::PlayerStateCache,
        ui_event::{
            ControlAuthorityChanged, MusicMetadataUpdated, PlayerStateChange, RemoteCoversDownloaded, WarningEvent,
        },
        widget::zone_popup::ZonePopupCover,
    },
};

use super::{
    ControlBarCoverState, ControlBarZoneId, CtrlLoopMode, CtrlNext, CtrlOrderMode, CtrlPlay, CtrlPrev,
    CurrentPlayingPlaylistEntry, CurrentPlayingTrack, PlaybackModeInvokeGate, UiControlBarArtist, UiControlBarCover,
    UiControlBarMarker, UiControlBarPlayBtn, UiControlBarPlayBtnPaused, UiControlBarPlayBtnPlaying,
    UiControlBarProgress, UiControlBarProgressDragging, UiControlBarProgressTotalMs, UiControlBarTitle, UiZoneId,
};

/// The bar already retains its rendered song ID for list highlighting. Independent
/// files have no song ID, so also retain the background that produced its widgets.
#[derive(Resource)]
struct ControlBarDisplayedBackground(PlaybackBackgroundIdentity);

fn apply_control_bar_state(world: &mut World, state: &PlayerState, fallback: &PlaybackFallbackText, mounted: bool) {
    let projection = matching_projection(world, state);
    let retained = projection.and_then(CurrentZonePlaybackProjection::retained_cover_state);
    let preparing = projection.is_some_and(|projection| projection.presentation().preparing_source);
    let reset = state_sync::update_control_bar_from_state(world, state, fallback, mounted);
    if let Some(retained) = retained {
        sync_control_bar_cover_from_projected_state(world, &retained, false, true);
    } else {
        sync_control_bar_cover_from_projected_state(world, state, reset, preparing);
    }
}

fn matching_projection<'a>(world: &'a World, state: &PlayerState) -> Option<&'a CurrentZonePlaybackProjection> {
    world
        .get_resource::<CurrentZonePlaybackProjection>()
        .filter(|projection| {
            projection
                .snapshot()
                .is_some_and(|current| std::ptr::eq(current, state))
        })
}

// All entry points, including a late mount and a remote update, render
// the same localized placeholders until the language changes.
fn fallback_text(world: &mut World) -> Arc<PlaybackFallbackText> {
    fn localized(
        i18n: Option<Res<crate::i18n::I18n>>,
        mut cached: Local<Option<Arc<PlaybackFallbackText>>>,
    ) -> Arc<PlaybackFallbackText> {
        if i18n.as_ref().is_some_and(|i| i.is_changed()) {
            *cached = None;
        }
        cached
            .get_or_insert_with(|| {
                Arc::new(
                    i18n.as_deref()
                        .map(crate::playback_display::playback_fallback_text)
                        .unwrap_or_else(|| crate::playback_display::default_playback_fallback_text().clone()),
                )
            })
            .clone()
    }
    world
        .run_system_cached(localized)
        .expect("control bar localization only reads the active language")
}

/// Request feedback changes the display projection without fabricating an Emit.
pub(super) fn on_playback_feedback_changed(
    _event: On<crate::ui::playback_projection::selection_feedback::PlaybackFeedbackChanged>,
    mut commands: Commands,
) {
    commands.queue(|world: &mut World| {
        let Some(state) = world
            .get_resource::<CurrentZonePlaybackProjection>()
            .and_then(CurrentZonePlaybackProjection::snapshot_shared)
        else {
            return;
        };
        if !world.contains_resource::<ControlBarZoneId>() {
            return;
        }
        let fallback = fallback_text(world);
        apply_control_bar_state(world, &state, &fallback, false);
        sync_control_bar_buttons(world);
    });
}

pub(super) fn on_shared_zone_changed(event: On<crate::ui::ui_event::ZoneSharedStateChanged>, mut commands: Commands) {
    let target = event.target.clone();
    commands.queue(move |world: &mut World| {
        let Some(cache) = world.get_resource::<PlayerStateCache>() else {
            return;
        };
        if cache.effective_current_target() != Some(&target) {
            return;
        }
        apply_current_control_bar_projection(world, false);
        sync_control_bar_buttons(world);
    });
}

/// Constructing the retained shell can happen after a paused state was published.
/// Replay it when the bar and its children are mounted, independently of roster updates.
pub(crate) fn hydrate_mounted_control_bars(world: &mut World) {
    if !world.contains_resource::<ControlBarZoneId>() {
        return;
    }
    apply_current_control_bar_projection(world, true);
    sync_control_bar_buttons(world);
}

fn apply_current_control_bar_projection(world: &mut World, mounted: bool) {
    let target = world
        .get_resource::<PlayerStateCache>()
        .and_then(PlayerStateCache::effective_current_target)
        .cloned();
    let fallback = fallback_text(world);
    let Some(target) = target else {
        zone_binding::clear_control_bar_zone_binding(world);
        reset::reset_control_bar_ui(world, &fallback);
        return;
    };
    let state = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .filter(|projection| projection.target() == Some(&target))
        .and_then(|projection| projection.snapshot_shared());
    zone_binding::set_control_bar_zone_binding(world, &target.zone_id);
    if let Some(state) = state {
        apply_control_bar_state(world, &state, &fallback, mounted);
    } else {
        reset::reset_control_bar_ui(world, &fallback);
    }
}

// ─── PlayerStateChange ──────────────────────────────────────────────────────

/// 统一处理播放状态变更事件。
/// 使用 world 访问模式避免 Query 参数过多产生 Without 冲突。
pub(super) fn on_player_state_change(
    ev: On<PlayerStateChange>,
    mut commands: Commands,
    cache: Res<PlayerStateCache>,
    zone_res: Res<ControlBarZoneId>,
) {
    let state = &ev.state;
    if !ev.cache_already_applied && !cache.accepts_player_state_change(state) {
        return;
    }

    if zone_res.0.is_empty() || zone_res.0 != state.zone_id {
        return;
    }

    let bound_zone_id = zone_res.0.clone();
    commands.queue(move |world: &mut World| {
        let fallback = fallback_text(world);
        let Some(projection) = world.get_resource::<CurrentZonePlaybackProjection>() else {
            return;
        };
        let Some(projected_state) = CurrentPlaybackContextReader::current_zone_snapshot_shared(projection) else {
            reset::reset_control_bar_ui(world, &fallback);
            return;
        };
        if projected_state.zone_id != bound_zone_id {
            return;
        }
        apply_control_bar_state(world, &projected_state, &fallback, false);
        sync_control_bar_buttons(world);
    });
}

fn sync_control_bar_cover_from_projected_state(
    world: &mut World,
    state: &lianyin_share::structs::player_state::PlayerState,
    requires_reset: bool,
    preparing: bool,
) {
    if requires_reset && !preparing && state.cover_hash.as_deref().is_none_or(str::is_empty) {
        if let Some(music_id) = state.music_id.clone() {
            let source = crate::playback_media::PlaybackMediaSource::from_world(world);
            world.commands().trigger(AsyncTask::spawn(async move |ivk| {
                source.ensure_cover(&ivk, String::new(), Some(music_id)).await?;
                Ok(CommandQueue::default())
            }));
        }
    }

    let cover_hash = match state.cover_hash.as_deref() {
        Some(hash) => hash,
        None if requires_reset || preparing => "",
        None => return,
    };

    {
        let mut cover_state = world.resource_mut::<ControlBarCoverState>();
        if cover_state.zone_id != state.zone_id {
            cover_state.zone_id.clone_from(&state.zone_id);
        }
        if cover_state.cover_hash != cover_hash {
            cover_state.cover_hash.clear();
            cover_state.cover_hash.push_str(cover_hash);
        }
    }

    if cover_hash.is_empty() {
        update_control_bar_cover_if_current(world, &state.zone_id, cover_hash, || None);
        return;
    }

    let disk_hash = cover_hash.to_owned();
    cover::update_covers(world, &state.zone_id, cover_hash, move || {
        lianyin_share::load_decoded_cover_from_disk(&disk_hash)
    });
}

fn active_cover_matches(world: &World, zone_id: &str, cover_hash: &str) -> bool {
    world
        .get_resource::<ControlBarCoverState>()
        .is_some_and(|state| state.zone_id == zone_id && state.cover_hash == cover_hash)
        && world
            .get_resource::<CurrentZonePlaybackProjection>()
            .is_none_or(|projection| {
                projection.target().is_none()
                    || (projection.zone_id() == Some(zone_id)
                        && projection.displayed_cover() == (!cover_hash.is_empty()).then_some(cover_hash))
            })
}

fn update_control_bar_cover_if_current(
    world: &mut World,
    zone_id: &str,
    cover_hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) -> bool {
    if !active_cover_matches(world, zone_id, cover_hash) {
        return false;
    }
    cover::refresh_covers(world, zone_id, cover_hash, load);
    true
}

mod cover;

mod playback_mode;

mod zone_binding;
pub(crate) use zone_binding::control_bar_capabilities;

#[derive(SystemParam)]
pub(super) struct ControlBarButtonQueries<'w, 's> {
    zone: Res<'w, ControlBarZoneId>,
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    cache: Res<'w, PlayerStateCache>,
    play: Query<'w, 's, (Entity, Has<InteractionDisabled>), With<UiControlBarPlayBtn>>,
    progress: Query<'w, 's, (Entity, Has<InteractionDisabled>), With<UiControlBarProgress>>,
}

pub(super) fn sync_control_bar_buttons(world: &mut World) {
    world
        .run_system_cached(sync_control_bar_buttons_system)
        .expect("control bar projection has valid cached queries and no recursive callbacks");
}

// Mounts and event handlers project immediately. Display-clock ticks alone
// never change button permissions, the next action or the loading indicator.
pub(super) fn button_inputs_changed(
    zone: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
) -> bool {
    zone.is_changed() || cache.is_changed() || projection.is_some_and(|current| current.is_changed())
}

pub(super) fn sync_control_bar_buttons_system(
    queries: ControlBarButtonQueries,
    icons: state_sync::PlayButtonQueries,
    mut commands: Commands,
) {
    let playback_state = sync_control_bar_buttons_with_queries(&queries, &mut commands);
    state_sync::sync_control_bar_play_button_with_queries(&icons, playback_state, &mut commands);
}

fn sync_control_bar_buttons_with_queries(
    queries: &ControlBarButtonQueries,
    commands: &mut Commands,
) -> Option<PlaybackState> {
    use lianyin_share::structs::permission::Permissions;

    let zone = queries.zone.0.as_str();
    let projection = queries.projection.as_deref();
    let snapshot = zone_binding::current_zone_snapshot_from_projection(projection, zone);
    let playback_state = snapshot.and_then(|state| state.playback_state);
    let capabilities = control_bar_capabilities(&queries.cache, zone).unwrap_or_default();
    let pausing = playback_state == Some(PlaybackState::Pausing);
    let toggle = capabilities.allows(Permissions::ZONE_TRANSPORT)
        && (!pausing || snapshot.is_some_and(|state| state.playback_control.is_some()));
    let seek = capabilities.allows(Permissions::ZONE_SEEK) && projection.is_none_or(|p| !p.presentation().seek_blocked);
    for (entity, disabled, enabled) in queries
        .play
        .iter()
        .map(|(e, d)| (e, d, toggle))
        .chain(queries.progress.iter().map(|(e, d)| (e, d, seek)))
    {
        if disabled == enabled {
            if enabled {
                commands.entity(entity).remove::<InteractionDisabled>();
            } else {
                commands.entity(entity).insert(InteractionDisabled);
            }
        }
    }
    playback_state
}

pub(super) fn sync_control_bar_progress_from_display_clock(
    clock: Option<Res<PlaybackDisplayClock>>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    zone: Res<ControlBarZoneId>,
    queries: state_sync::ControlBarProgressQueries,
    commands: Commands,
) {
    state_sync::sync_control_bar_progress_from_display_clock(
        clock.as_deref(),
        projection.as_deref(),
        &zone,
        queries,
        commands,
    );
}

pub(super) fn on_control_authority_changed(ev: On<ControlAuthorityChanged>, mut commands: Commands) {
    let publication_revision = ev.publication_revision;
    let control_authority_revision = ev.snapshot.control_authority_revision;
    let authority_zone_id = ev.snapshot.authority.target().map(|target| target.zone_id.clone());

    commands.queue(move |world: &mut World| {
        let fallback = fallback_text(world);

        match authority_zone_id.as_deref() {
            Some(authority_zone_id) => {
                zone_binding::set_control_bar_zone_binding(world, authority_zone_id);

                let cached_state = world
                    .get_resource::<CurrentZonePlaybackProjection>()
                    .and_then(|projection| {
                        (projection.zone_id() == Some(authority_zone_id))
                            .then(|| projection.snapshot_shared())
                            .flatten()
                    });

                if let Some(cached_state) = cached_state {
                    apply_control_bar_state(world, &cached_state, &fallback, false);
                } else {
                    reset::reset_control_bar_ui(world, &fallback);
                }
                let cache = world.resource::<PlayerStateCache>();
                let controls = control_bar_capabilities(cache, authority_zone_id);
                tracing::info!(
                    event = "control_bar_authority_applied",
                    roster_has_zone = cache.zone_roster.contains_key(authority_zone_id),
                    cached_state_present = cache.effective_current_state().is_some(),
                    publication_revision,
                    control_authority_revision,
                    controls_allowed = controls.is_ok(),
                    controls_rejection_reason = controls.err(),
                    "control bar authority binding applied"
                );
            }
            None => {
                // Frozen authority without a last zone is an explicit clear. Do not
                // retain a stale binding while the authority snapshot is unavailable.
                zone_binding::clear_control_bar_zone_binding(world);
                reset::reset_control_bar_ui(world, &fallback);
            }
        }

        sync_control_bar_buttons(world);
    });
}

mod state_sync;

mod reset;

// ─── 按钮操作 ───────────────────────────────────────────────────────────────

fn control_bar_playback_action_allowed(
    commands: &mut Commands,
    cache: &PlayerStateCache,
    zone_id: &str,
    action: &'static str,
) -> bool {
    if matches!(action, "next" | "previous")
        && cache
            .effective_current_state()
            .is_some_and(|state| !state.can_navigate())
    {
        return false;
    }
    if zone_binding::trace_control_bar_action_gate(cache, zone_id, action) {
        return true;
    }
    if cache.effective_current_zone_id().is_none() {
        trigger_missing_playback_zone_warning(commands);
    }
    false
}

pub(super) fn on_ctrl_play(
    _ev: On<CtrlPlay>,
    mut commands: Commands,
    zone_res: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
    #[cfg(target_os = "ios")] session: Res<crate::plugin::ios_media::SessionRecovery>,
) -> Result {
    let zone_id = zone_res.0.clone();
    #[cfg(target_os = "ios")]
    if session.needs_recovery()
        && !cache
            .effective_current_state()
            .is_some_and(|state| state.playback_state == Some(PlaybackState::Playing))
        && let Some(guard) = cache.current_playback_guard()
        && guard.target.zone_id == zone_id
    {
        let session = (*session).clone();
        commands.trigger(AsyncTask::playback(async move |ivk| {
            let result = crate::plugin::ios_media::play_after_interruption(&session, &ivk, guard).await;
            Ok(playback_invoke_command(
                result,
                "play_after_interruption",
                Some(zone_id),
            ))
        }));
        return Ok(());
    }
    if !control_bar_playback_action_allowed(&mut commands, &cache, zone_id.as_str(), "play_pause") {
        return Ok(());
    }
    let Some(guard) = cache.current_playback_guard() else {
        return Ok(());
    };
    commands.trigger(AsyncTask::playback(async move |ivk| {
        let result = ivk.switch_play_pause_music(SwitchPlayPauseMusicInvoke { guard }).await;
        Ok(finish_control_bar_play_invoke(result, zone_id.as_str()))
    }));
    Ok(())
}

pub(super) fn finish_control_bar_play_invoke(
    invoke_result: anyhow::Result<lianyin_share::structs::invoke::SwitchPlayPauseMusicReturn>,
    zone_id: &str,
) -> CommandQueue {
    // Completion reports a request result, not a new playback or UI intent.
    playback_invoke_command(invoke_result, "switch_play_pause", Some(zone_id.to_string()))
}

pub(super) fn on_ctrl_prev(
    _ev: On<CtrlPrev>,
    mut commands: Commands,
    zone_res: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
) -> Result {
    let zone_id = zone_res.0.clone();
    if !control_bar_playback_action_allowed(&mut commands, &cache, zone_id.as_str(), "previous") {
        return Ok(());
    }
    let Some(guard) = cache.current_playback_guard() else {
        return Ok(());
    };
    let task = crate::ui::playback_projection::selection_feedback::navigation_task(
        &mut commands,
        guard.clone(),
        async move |ivk| ivk.prev_music(PrevMusicInvoke { guard }).await,
    );
    commands.trigger(task);
    Ok(())
}

pub(super) fn on_ctrl_next(
    _ev: On<CtrlNext>,
    mut commands: Commands,
    zone_res: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
) -> Result {
    let zone_id = zone_res.0.clone();
    if !control_bar_playback_action_allowed(&mut commands, &cache, zone_id.as_str(), "next") {
        return Ok(());
    }
    let Some(guard) = cache.current_playback_guard() else {
        return Ok(());
    };
    let task = crate::ui::playback_projection::selection_feedback::navigation_task(
        &mut commands,
        guard.clone(),
        async move |ivk| ivk.next_music(NextMusicInvoke { guard }).await,
    );
    commands.trigger(task);
    Ok(())
}

pub(super) fn on_ctrl_loop_mode(
    _ev: On<CtrlLoopMode>,
    mut commands: Commands,
    zone_res: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    gate: Res<PlaybackModeInvokeGate>,
) -> Result {
    let zone_id = zone_res.0.clone();
    let (loop_enabled, _) = playback_mode::playback_mode_button_availability(
        zone_id.as_str(),
        zone_binding::current_zone_snapshot_from_projection(projection.as_deref(), zone_id.as_str()),
        &cache,
        &gate,
    );
    if !loop_enabled {
        let _ = zone_binding::trace_control_bar_action_gate(&cache, zone_id.as_str(), "loop_mode");
        return Ok(());
    }
    let Some(guard) = cache.current_playback_guard() else {
        return Ok(());
    };

    commands.queue(|world: &mut World| {
        world.resource_mut::<PlaybackModeInvokeGate>().loop_in_flight = true;
    });
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let invoke_result = ivk
            .cycle_playback_loop_mode(CyclePlaybackLoopModeInvoke { guard })
            .await
            .map(|_| ());
        Ok(playback_mode::finish_playback_mode_invoke(
            playback_mode::PlaybackModeGateField::Loop,
            zone_id.as_str(),
            invoke_result,
        ))
    }));
    Ok(())
}

pub(super) fn on_ctrl_order_mode(
    _ev: On<CtrlOrderMode>,
    mut commands: Commands,
    zone_res: Res<ControlBarZoneId>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Res<PlayerStateCache>,
    mut gate: ResMut<PlaybackModeInvokeGate>,
    surfaces: crate::ui::view::playlist::surface::QueueSurfaces,
    mut pages: Query<(
        Entity,
        &mut crate::ui::view::playlist::PlaylistCurrentSort,
        &crate::ui::view::playlist::PlaylistPageSourceContext,
    )>,
) -> Result {
    let zone_id = zone_res.0.clone();
    let (_, order_enabled) = playback_mode::playback_mode_button_availability(
        zone_id.as_str(),
        zone_binding::current_zone_snapshot_from_projection(projection.as_deref(), zone_id.as_str()),
        &cache,
        &gate,
    );
    if !order_enabled {
        let _ = zone_binding::trace_control_bar_action_gate(&cache, zone_id.as_str(), "order_mode");
        return Ok(());
    }

    let Some(guard) = cache.current_playback_guard() else {
        return Ok(());
    };
    let Some(state) = projection.as_ref().and_then(|projection| projection.snapshot()) else {
        return Ok(());
    };
    let Some(queue_id) = state.music_list_id.clone() else {
        return Ok(());
    };
    let mode = match state.playback_order_mode.unwrap_or(PlaybackOrderMode::Sequential) {
        PlaybackOrderMode::Sequential => PlaybackOrderMode::Shuffle,
        PlaybackOrderMode::Shuffle => PlaybackOrderMode::Sequential,
    };
    // A retained page's local gate only participates when that exact page is active.
    let refresh = if let Some((entity, mut page, _)) = surfaces
        .active_container()
        .and_then(|owner| pages.get_mut(owner).ok())
        .filter(|(_, page, context)| page.playlist_id == queue_id && context.source_target == guard.target)
    {
        let Some(generation) = page.write_gate.begin_mutation() else {
            return Ok(());
        };
        Some(crate::ui::view::playlist::mutation_refresh_request(
            page.playlist_id.clone(),
            entity,
            generation,
            None,
            None,
            None,
        ))
    } else {
        None
    };
    let authority_identity = cache
        .control_authority_snapshot
        .as_ref()
        .map(|snapshot| (snapshot.control_authority_revision, snapshot.authority.clone()));
    gate.order_in_flight = true;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let invoke_result = async {
            let window = ivk
                .get_zone_queue_window(GetZoneQueueWindowInvoke {
                    after_entry_id: None,
                    target: guard.target.clone(),
                    queue_id: queue_id.clone(),
                    offset: 0,
                    limit: 1,
                    expected_version: None,
                })
                .await?;
            let outcome = ivk
                .set_playback_order_mode(SetPlaybackOrderModeInvoke {
                    guard,
                    queue_id,
                    expected_version: window.version,
                    mode,
                })
                .await?;
            outcome.receipt.result.map_err(anyhow::Error::new)?;
            if !outcome.issues.is_empty() {
                anyhow::bail!(
                    "{}",
                    outcome
                        .issues
                        .iter()
                        .map(|issue| issue.reason.as_str())
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
            Ok(())
        }
        .await;
        let mut cq = playback_mode::finish_playback_mode_invoke(
            playback_mode::PlaybackModeGateField::Order,
            zone_id.as_str(),
            invoke_result,
        );
        if let Some(refresh) = refresh {
            cq.push(move |world: &mut World| {
                let current_identity = world
                    .resource::<PlayerStateCache>()
                    .control_authority_snapshot
                    .as_ref()
                    .map(|snapshot| (snapshot.control_authority_revision, snapshot.authority.clone()));
                if current_identity != authority_identity {
                    if let Some(mut page) =
                        world.get_mut::<crate::ui::view::playlist::PlaylistCurrentSort>(refresh.container_id)
                    {
                        page.write_gate.block_mutation(refresh.mutation_generation);
                    }
                    return;
                }
                // Also reconcile failed/uncertain commands; keep the existing
                // mode warning and refresh failure handling.
                world.commands().trigger(refresh);
            });
        }
        Ok(cq)
    }));
    Ok(())
}

// ─── Progress Slider ────────────────────────────────────────────────────────

pub(super) fn on_progress_slider_changed(
    event: On<ValueChange<f32>>,
    mut commands: Commands,
    sliders: Query<
        (
            &UiControlBarProgressTotalMs,
            &UiZoneId,
            Option<&PlaybackSeekGesture>,
            Has<UiControlBarProgressDragging>,
            Has<InteractionDisabled>,
        ),
        With<UiControlBarProgress>,
    >,
    mut nodes: Query<&mut AccessibilityNode>,
    mut caption: Local<state_sync::ProgressCaption>,
    zone: Res<ControlBarZoneId>,
    cache: Res<PlayerStateCache>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    mut clock: ResMut<PlaybackDisplayClock>,
    time: Res<Time<Real>>,
) {
    let entity = event.event_target();
    let Ok((total, slider_zone, captured, dragging, disabled)) = sliders.get(entity) else {
        return;
    };
    let disabled = disabled
        || projection
            .as_ref()
            .is_some_and(|projection| projection.presentation().seek_blocked);
    if !event.is_final {
        if disabled || total.total_ms == 0 {
            return;
        }
        // A press can preview a new position without starting a drag. Anchor the
        // gesture to the displayed entry before that first preview is shown.
        if !dragging {
            commands.entity(entity).insert(UiControlBarProgressDragging);
            if let Some(captured) = PlaybackSeekGesture::capture(&cache, total.total_ms) {
                commands.entity(entity).insert(captured);
            }
        }
        let position = ((event.value.clamp(0.0, 100.0) as f64 / 100.0) * total.total_ms as f64) as u64;
        if let Ok(node) = nodes.get_mut(entity) {
            caption.sync(node, position, total.total_ms);
        }
        return;
    }
    commands
        .entity(entity)
        .remove::<(UiControlBarProgressDragging, PlaybackSeekGesture)>();
    if disabled
        || total.total_ms == 0
        || slider_zone.0 != zone.0
        || !control_bar_playback_action_allowed(&mut commands, &cache, &zone.0, "seek")
    {
        return;
    }
    let Some(projection) = projection else { return };
    let keyboard_gesture;
    let gesture = if dragging {
        captured
    } else {
        keyboard_gesture = PlaybackSeekGesture::capture(&cache, total.total_ms);
        keyboard_gesture.as_ref()
    };
    crate::ui::view::player::commit_player_seek(
        &mut commands,
        &projection,
        &cache,
        &mut clock,
        &time,
        gesture,
        event.value,
    );
}

pub(super) fn on_progress_interaction_end(
    event: On<ui_widget::design_system::SliderInteractionEnd>,
    sliders: Query<(), With<UiControlBarProgress>>,
    mut commands: Commands,
) {
    if sliders.contains(event.entity) {
        commands
            .entity(event.entity)
            .remove::<(UiControlBarProgressDragging, PlaybackSeekGesture)>();
    }
}

// ─── RemoteCoversDownloaded ─────────────────────────────────────────────────

/// 远端封面下载完成 → 检查是否匹配当前控制栏，匹配则刷新封面
pub(super) fn on_remote_covers_downloaded_for_control_bar(
    ev: On<RemoteCoversDownloaded>,
    mut commands: Commands,
    cover_state: Res<ControlBarCoverState>,
) {
    if cover_state.cover_hash.is_empty() || !ev.0.cover_hashes.contains(&cover_state.cover_hash) {
        return;
    }

    // 匹配 → 重新从磁盘加载封面（禁止再次调用 ensure_covers 以避免循环）
    let cover_hash = cover_state.cover_hash.clone();
    let zone_id = cover_state.zone_id.clone();
    commands.queue(move |world: &mut World| {
        if active_cover_matches(world, &zone_id, &cover_hash) {
            cover::download_available(world, &zone_id, cover_hash);
        }
    });
}

// ─── MusicMetadataUpdated ───────────────────────────────────────────────────────────

/// 刮削完成后检查是否匹配当前控制栏封面，匹配则刷新（修复本地封面文件删除后重新刮削的场景）
pub(super) fn on_music_metadata_updated_for_control_bar(
    ev: On<MusicMetadataUpdated>,
    projection: Res<CurrentZonePlaybackProjection>,
    mut commands: Commands,
) {
    let Some(target) = projection.target() else { return };
    let Some(music_id) = projection.snapshot().and_then(|state| state.music_id.as_ref()) else {
        return;
    };
    if !ev.0.metas.iter().any(|music| &music.id == music_id) {
        return;
    }
    let (target, music_id) = (target.clone(), music_id.clone());
    commands.queue(move |world: &mut World| {
        let Some(projection) = world
            .get_resource::<CurrentZonePlaybackProjection>()
            .filter(|projection| projection.target() == Some(&target))
        else {
            return;
        };
        let Some(projected_state) = projection
            .snapshot_shared()
            .filter(|state| state.music_id.as_ref() == Some(&music_id))
        else {
            return;
        };
        let cover_is_retained =
            projection.displayed_cover() != projected_state.cover_hash.as_deref().filter(|hash| !hash.is_empty());
        let fallback = fallback_text(world);
        state_sync::update_control_bar_from_state(world, &projected_state, &fallback, false);
        if !cover_is_retained && let Some(hash) = &projected_state.cover_hash {
            let zone = &projected_state.zone_id;
            let mut cover = world.resource_mut::<ControlBarCoverState>();
            if &cover.zone_id != zone {
                cover.zone_id.clone_from(zone);
            }
            if &cover.cover_hash != hash {
                cover.cover_hash.clone_from(hash);
            }
            let disk_hash = hash.clone();
            update_control_bar_cover_if_current(world, zone, hash, move || {
                lianyin_share::load_decoded_cover_from_disk(&disk_hash)
            });
        }
    });
}
