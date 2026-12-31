#[cfg(any(test, target_os = "windows"))]
use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
mod runtime;
pub mod session;

use bevy::prelude::*;
use lianyin_share::structs::{
    invoke::{GetPlayerStateInvoke, InvokeSenderTrait},
    player_state::{PlaybackState, PlayerState},
};

use crate::FrontendStartupOptions;
use crate::ResourceClientCtx;
use crate::lifecycle::GuiLifecycleState;
use crate::playback_display::retains_system_media_track;
use crate::playback_media::PlaybackMediaSource;
use crate::plugin::desktop_wake::{
    DesktopWakeBus, DesktopWakeContextSnapshot, DesktopWakeContextStore, DesktopWakeSource,
};
use crate::plugin::window_power::DesktopWindowPowerState;
use crate::runtime_assets::FatalAssetShortCircuit;
#[cfg(target_os = "windows")]
use crate::ui::playback_display_clock::DesktopMediaClockBindingKey;
use crate::ui::playback_display_clock::{PlaybackDisplayClock, PlaybackDisplayClockSet};
use crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection;
use crate::ui::player_state_cache::PlayerStateCache;
use crate::ui::ui_event::{ControlAuthorityChanged, MusicMetadataUpdated, PlayerStateChange, RemoteCoversDownloaded};

use self::runtime::{
    DesktopMediaControlState, DesktopMediaRawEvent, DesktopMediaRuntime, EventMapping, create_desktop_media_runtime,
    dispatch_context_for_event, map_media_control_event, platform_event_log_category,
};
#[cfg(target_os = "windows")]
use self::runtime::{DesktopMediaRetryDeadline, DesktopMediaRetryStage, StageRetry, desktop_window_handle_diagnostics};
use self::session::cover_path_from_hash;
#[cfg(target_os = "windows")]
use self::session::{BuilderUpdate, DesktopMediaSnapshotBuilder, MvpDesktopMediaAttemptKey};
#[cfg(not(target_os = "windows"))]
use self::session::{DesktopMediaPlayback, DesktopMediaSessionModel, SessionUpdate, file_url_from_path};
#[cfg(target_os = "windows")]
use crate::plugin::system_media::{
    MvpDesktopMediaCommandEnvelope, PositionContext, dispatch_guarded_system_media_command, resolve_guarded_command,
};
use crate::plugin::system_media::{SystemMediaCommand, dispatch_system_media_command};

pub struct DesktopMediaPlugin;

impl Plugin for DesktopMediaPlugin {
    fn build(&self, app: &mut App) {
        if app.world().contains_resource::<FatalAssetShortCircuit>() {
            return;
        }

        app.init_resource::<DesktopMediaSyncState>()
            .add_observer(on_player_state_change)
            .add_observer(on_control_authority_changed)
            .add_observer(on_shared_state_changed)
            .add_observer(on_music_metadata_updated)
            .add_observer(on_remote_covers_downloaded)
            .add_systems(
                Update,
                (
                    ensure_desktop_media_runtime,
                    process_desktop_media_events,
                    request_unknown_desktop_artwork,
                    sync_desktop_media_from_cache,
                    refresh_desktop_media_wake_context,
                )
                    .chain()
                    .in_set(PlaybackDisplayClockSet::Consumers),
            );
    }
}

#[derive(Resource, Default)]
struct DesktopMediaSyncState {
    auxiliary_target: Option<(PlaybackMediaSource, lianyin_share::structs::music::MusicId)>,
    #[cfg(not(target_os = "windows"))]
    model: DesktopMediaSessionModel,
    #[cfg(target_os = "windows")]
    builder: DesktopMediaSnapshotBuilder,
    dirty: bool,
    #[cfg(not(target_os = "windows"))]
    bootstrap_in_flight: bool,
    #[cfg(target_os = "windows")]
    bootstrap_in_flight: Option<MvpDesktopMediaAttemptKey>,
    bootstrap_needed: bool,
    #[cfg(not(target_os = "windows"))]
    last_authority_zone_id: Option<lianyin_share::structs::zone_control::ZoneTarget>,
    #[cfg(not(target_os = "windows"))]
    last_control_guard: Option<lianyin_share::structs::invoke::PlaybackAuthorityGuard>,
    #[cfg(target_os = "windows")]
    raw_patches: Vec<PlayerState>,
    #[cfg(target_os = "windows")]
    full_read_retry: Option<AttemptScopedFullReadRetry>,
    pending_window_handle_retry_count: u32,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug)]
struct AttemptScopedFullReadRetry {
    attempt_key: MvpDesktopMediaAttemptKey,
    active_request: bool,
    pending_refresh: bool,
    retry: StageRetry,
    scheduled_deadline: Option<DesktopMediaRetryDeadline>,
}

#[cfg(target_os = "windows")]
impl AttemptScopedFullReadRetry {
    fn new(attempt_key: MvpDesktopMediaAttemptKey) -> Self {
        Self {
            attempt_key,
            active_request: false,
            pending_refresh: false,
            retry: StageRetry::default(),
            scheduled_deadline: None,
        }
    }

    fn begin_attempt(&mut self, attempt_key: MvpDesktopMediaAttemptKey) {
        *self = Self::new(attempt_key);
    }

    fn request_refresh(&mut self, attempt_key: &MvpDesktopMediaAttemptKey) -> bool {
        if &self.attempt_key != attempt_key {
            return false;
        }
        if self.active_request {
            self.pending_refresh = true;
            return false;
        }
        self.active_request = true;
        true
    }

    fn resolve_success(&mut self, attempt_key: &MvpDesktopMediaAttemptKey) -> bool {
        if &self.attempt_key != attempt_key || !self.active_request {
            return false;
        }
        self.active_request = false;
        self.retry.record_success();
        self.scheduled_deadline = None;
        if self.pending_refresh {
            self.pending_refresh = false;
            self.active_request = true;
            true
        } else {
            false
        }
    }

    fn resolve_failure(
        &mut self,
        attempt_key: &MvpDesktopMediaAttemptKey,
        now: std::time::Instant,
    ) -> Option<DesktopMediaRetryDeadline> {
        if &self.attempt_key != attempt_key || !self.active_request {
            return None;
        }
        self.active_request = false;
        self.retry.record_failure(now);
        let token = DesktopMediaRetryDeadline {
            owner_generation: attempt_key.local_generation,
            stage: DesktopMediaRetryStage::FullRead,
            attempt: self.retry.attempt(),
            next_at: self.retry.next_at()?,
            attempt_key: Some(attempt_key.clone()),
        };
        self.scheduled_deadline = Some(token.clone());
        Some(token)
    }

    fn handle_deadline(&mut self, token: &DesktopMediaRetryDeadline, now: std::time::Instant) -> bool {
        if token.stage != DesktopMediaRetryStage::FullRead
            || token.attempt_key.as_ref() != Some(&self.attempt_key)
            || self.scheduled_deadline.as_ref() != Some(token)
            || token.next_at > now
            || self.retry.attempt() != token.attempt
            || self.retry.next_at() != Some(token.next_at)
        {
            return false;
        }
        self.scheduled_deadline = None;
        self.active_request = true;
        true
    }

    #[cfg(test)]
    fn scheduled_deadline(&self) -> Option<&DesktopMediaRetryDeadline> {
        self.scheduled_deadline.as_ref()
    }

    #[cfg(test)]
    fn active_request(&self) -> bool {
        self.active_request
    }

    fn attempt_key(&self) -> &MvpDesktopMediaAttemptKey {
        &self.attempt_key
    }
}

fn on_shared_state_changed(
    _ev: On<crate::ui::ui_event::ZoneSharedStateChanged>,
    mut state: ResMut<DesktopMediaSyncState>,
) {
    state.dirty = true;
    state.bootstrap_needed = true;
}

#[cfg(not(target_os = "windows"))]
fn on_player_state_change(_ev: On<PlayerStateChange>, mut state: ResMut<DesktopMediaSyncState>) {
    state.dirty = true;
}

#[cfg(target_os = "windows")]
fn on_player_state_change(ev: On<PlayerStateChange>, mut state: ResMut<DesktopMediaSyncState>) {
    state.raw_patches.push(ev.state.clone());
    state.dirty = true;
}

#[cfg(not(target_os = "windows"))]
fn on_control_authority_changed(ev: On<ControlAuthorityChanged>, mut state: ResMut<DesktopMediaSyncState>) {
    state.dirty = true;

    let new_zone_id = ev.snapshot.authority.target().cloned();

    if state.last_authority_zone_id != new_zone_id {
        state.last_authority_zone_id = new_zone_id;
        state.model.clear_current_session();
        state.bootstrap_in_flight = false;
        state.bootstrap_needed = true;
    }
}

#[cfg(target_os = "windows")]
fn on_control_authority_changed(
    ev: On<ControlAuthorityChanged>,
    mut state: ResMut<DesktopMediaSyncState>,
    mut clock: Option<ResMut<PlaybackDisplayClock>>,
    cache: Option<Res<PlayerStateCache>>,
) {
    let previous_attempt = state.builder.attempt_key().cloned();
    if let Some(cache) = cache.as_deref() {
        let guard = cache.current_playback_guard();
        let retained = cache
            .effective_current_target()
            .is_some_and(|target| cache.shared_snapshot(target).is_some());
        if guard.is_some() || !retained {
            state.builder.begin_guarded_attempt(guard.as_ref());
        }
    } else {
        state.builder.begin_attempt(&ev.snapshot, authority_phase(&ev.snapshot));
    }
    if previous_attempt.as_ref() != state.builder.attempt_key()
        && let Some(clock) = clock.as_deref_mut()
    {
        clock.clear_desktop_media_session_binding();
    }
    if let Some(attempt) = state.builder.attempt_key().cloned() {
        match state.full_read_retry.as_mut() {
            Some(retry) if retry.attempt_key() != &attempt => retry.begin_attempt(attempt),
            None => state.full_read_retry = Some(AttemptScopedFullReadRetry::new(attempt)),
            Some(_) => {}
        }
    } else {
        state.full_read_retry = None;
    }
    state.bootstrap_in_flight = None;
    state.bootstrap_needed = true;
    state.dirty = true;
}

fn on_music_metadata_updated(ev: On<MusicMetadataUpdated>, mut state: ResMut<DesktopMediaSyncState>) {
    if ev.0.covers_only {
        #[cfg(not(target_os = "windows"))]
        let music_id = state
            .model
            .current_snapshot()
            .and_then(|snapshot| snapshot.music_id.as_ref());
        #[cfg(target_os = "windows")]
        let music_id = state
            .builder
            .ready_session_key()
            .and_then(|key| key.content_identity.music_id());
        if music_id.is_some_and(|id| !ev.0.affects(id)) {
            return;
        }
    }
    state.dirty = true;
    #[cfg(target_os = "windows")]
    {
        state.bootstrap_needed = true;
    }
}

#[cfg(not(target_os = "windows"))]
fn on_remote_covers_downloaded(ev: On<RemoteCoversDownloaded>, mut state: ResMut<DesktopMediaSyncState>) {
    if state
        .model
        .current_snapshot()
        .and_then(|snapshot| snapshot.cover_hash.as_ref())
        .is_some_and(|hash| ev.0.cover_hashes.contains(hash))
    {
        state.dirty = true;
    }
}

#[cfg(target_os = "windows")]
fn on_remote_covers_downloaded(
    ev: On<RemoteCoversDownloaded>,
    mut state: ResMut<DesktopMediaSyncState>,
    mut runtime: Option<NonSendMut<DesktopMediaRuntime>>,
) {
    let released = runtime
        .as_deref_mut()
        .is_some_and(|runtime| runtime.release_suppressed_artwork_for_downloaded(&ev.0.cover_hashes));
    let matches_ready_cover = state.builder.ready_cover_hash().is_some_and(|ready_cover_hash| {
        ev.0.cover_hashes
            .iter()
            .any(|cover_hash| cover_hash == ready_cover_hash)
    });
    if released || matches_ready_cover {
        state.dirty = true;
        state.bootstrap_needed = true;
    }
}

#[cfg(target_os = "windows")]
fn authority_phase(
    snapshot: &ZoneControlAuthoritySnapshot,
) -> lianyin_share::structs::player_state::AuthorityLifecyclePhase {
    match &snapshot.authority {
        ZoneControlAuthorityState::Active { .. } => {
            lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active
        }
        ZoneControlAuthorityState::Frozen { last_target: Some(_) } => {
            lianyin_share::structs::player_state::AuthorityLifecyclePhase::Frozen
        }
        ZoneControlAuthorityState::Frozen { last_target: None } => {
            lianyin_share::structs::player_state::AuthorityLifecyclePhase::MissingAfterEstablished
        }
    }
}

#[allow(dead_code)]
pub(crate) fn mark_desktop_media_dirty(world: &mut World, reason: &'static str) {
    let Some(mut state) = world.get_resource_mut::<DesktopMediaSyncState>() else {
        tracing::debug!(reason, "desktop_media: dirty mark skipped because sync state is absent");
        return;
    };
    state.dirty = true;
    tracing::debug!(reason, "desktop_media: marked dirty");
}

fn ensure_desktop_media_runtime(world: &mut World) {
    let existing_state = world
        .get_non_send::<DesktopMediaRuntime>()
        .map(DesktopMediaRuntime::state);
    if matches!(
        existing_state,
        Some(DesktopMediaControlState::Ready | DesktopMediaControlState::Disabled)
    ) {
        return;
    }

    let runtime = create_desktop_media_runtime(world);
    if runtime.state() == DesktopMediaControlState::PendingWindowHandle {
        let pending_retry_count = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.pending_window_handle_retry_count =
                sync_state.pending_window_handle_retry_count.saturating_add(1);
            sync_state.pending_window_handle_retry_count
        };
        if pending_retry_count == 1 || pending_retry_count % 60 == 0 {
            log_pending_desktop_media_runtime(world, pending_retry_count);
        }
        world.insert_non_send(runtime);
        return;
    }

    let state = runtime.state();
    let init_error = runtime.init_error().unwrap_or("").to_string();
    world.insert_non_send(runtime);
    let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
    sync_state.dirty = true;
    #[cfg(not(target_os = "windows"))]
    {
        sync_state.bootstrap_in_flight = false;
    }
    #[cfg(target_os = "windows")]
    {
        sync_state.bootstrap_in_flight = None;
    }
    sync_state.bootstrap_needed = true;
    sync_state.pending_window_handle_retry_count = 0;

    match state {
        DesktopMediaControlState::Ready => {
            tracing::info!(
                platform = std::env::consts::OS,
                state = "ready",
                event = "init_success",
                mapped_action = "init_runtime",
                zone_id = "",
                music_id = "",
                cover_hash = "",
                reason = "",
                error = "",
                "desktop_media: runtime ready"
            );
        }
        DesktopMediaControlState::Disabled => {
            tracing::warn!(
                platform = std::env::consts::OS,
                state = "disabled",
                event = "init_failure",
                mapped_action = "init_runtime",
                zone_id = "",
                music_id = "",
                cover_hash = "",
                reason = "runtime_init_failed",
                error = %init_error,
                "desktop_media: runtime disabled after init error"
            );
        }
        DesktopMediaControlState::PendingWindowHandle => {}
    }
}

fn log_pending_desktop_media_runtime(world: &mut World, pending_retry_count: u32) {
    #[cfg(target_os = "windows")]
    {
        let diagnostics = desktop_window_handle_diagnostics(world);
        tracing::warn!(
            platform = std::env::consts::OS,
            state = "pending_window_handle",
            event = "init_waiting",
            mapped_action = "init_runtime",
            reason = "primary_window_handle_unavailable",
            error = "",
            pending_retry_count,
            primary_window_entity_present = diagnostics.primary_window_entity_present,
            fallback_window_entity_present = diagnostics.fallback_window_entity_present,
            winit_window_count = diagnostics.winit_window_count,
            entity_map_count = diagnostics.entity_map_count,
            matched_winit_window = diagnostics.matched_winit_window,
            "desktop_media: waiting for primary window handle"
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = world;
        tracing::warn!(
            platform = std::env::consts::OS,
            state = "pending_window_handle",
            event = "init_waiting",
            mapped_action = "init_runtime",
            reason = "primary_window_handle_unavailable",
            error = "",
            pending_retry_count,
            "desktop_media: waiting for primary window handle"
        );
    }
}

fn process_desktop_media_events(world: &mut World) {
    let mut runtime = match world.get_non_send_mut::<DesktopMediaRuntime>() {
        Some(runtime) if runtime.state() == DesktopMediaControlState::Ready => runtime,
        _ => return,
    };

    let events = runtime.drain_raw_events();
    drop(runtime);

    for event in events {
        match event {
            DesktopMediaRawEvent::Platform(event) => handle_platform_event(world, event),
            #[cfg(not(target_os = "windows"))]
            DesktopMediaRawEvent::Captured {
                event,
                identity: (guard, entry),
            } => {
                handle_captured_platform_event(world, event, Some((guard, entry)));
            }
            #[cfg(target_os = "windows")]
            DesktopMediaRawEvent::Guarded(envelope) => handle_guarded_platform_envelope(world, envelope),
            #[cfg(target_os = "windows")]
            DesktopMediaRawEvent::RetryDeadline(token) => handle_desktop_media_retry_deadline(world, token),
            #[cfg(not(target_os = "windows"))]
            DesktopMediaRawEvent::BootstrapResolved {
                key,
                resolved_zone_id,
                state,
            } => handle_bootstrap_result(world, key, resolved_zone_id, state),
            #[cfg(target_os = "windows")]
            DesktopMediaRawEvent::BootstrapResolved { key, result } => handle_bootstrap_result(world, key, result),
        }
    }
}

#[cfg(target_os = "windows")]
fn handle_guarded_platform_envelope(world: &mut World, envelope: MvpDesktopMediaCommandEnvelope) {
    if !world
        .get_non_send::<DesktopMediaRuntime>()
        .and_then(DesktopMediaRuntime::accepted_session_key)
        .is_some_and(|key| key == envelope.session_key)
    {
        tracing::warn!(command_id = %envelope.command_id, reason = "stale_session", "frontend_dropped");
        return;
    }
    let Some(cache) = world.get_resource::<PlayerStateCache>() else {
        tracing::warn!(command_id = %envelope.command_id, reason = "missing_authority", "frontend_dropped");
        return;
    };
    let Some(_snapshot) = cache.control_authority_snapshot.as_ref() else {
        tracing::warn!(command_id = %envelope.command_id, reason = "missing_authority", "frontend_dropped");
        return;
    };
    let Some(current_guard) = cache.current_playback_guard() else {
        return;
    };
    let transport_allowed = if matches!(
        envelope.command,
        SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. }
    ) {
        crate::plugin::system_media::types::SystemMediaCapabilities::from_facts(cache).seek
            && envelope.session_key.entry == cache.current_entry_intent()
    } else {
        cache.current_action_allowed(lianyin_share::structs::permission::Permissions::ZONE_TRANSPORT)
    };
    let position_ctx = world
        .get_resource::<PlaybackDisplayClock>()
        .and_then(PlaybackDisplayClock::desktop_media_position_context)
        .filter(|context| {
            let key = &envelope.session_key;
            context.control_authority_revision == key.attempt_key.control_authority_revision
                && context.local_generation == key.attempt_key.local_generation
                && context.target == key.attempt_key.target
                && context.content_identity == key.content_identity
                && context.play_cursor == key.play_cursor
        })
        .map(|context| PositionContext {
            can_seek: true,
            current_ms: context.position_ms,
            total_ms: (context.total_ms > 0).then_some(context.total_ms),
        });
    let (guard, command) = match resolve_guarded_command(&envelope, &current_guard, transport_allowed, position_ctx) {
        Ok(resolved) => resolved,
        Err(reason) => {
            tracing::warn!(command_id = %envelope.command_id, reason = %reason, "frontend_dropped");
            return;
        }
    };
    let ctx = world.resource::<ResourceClientCtx>();
    let ivk = ctx.invoke_sender.clone();
    let command_id = envelope.command_id;
    let ticket = crate::invoke_sender::reserve_playback_request();
    ctx.rt.spawn(crate::invoke_sender::ordered_playback(ticket, async move {
        match dispatch_guarded_system_media_command(&ivk, command_id, guard, command).await {
            Ok(crate::plugin::system_media::DispatchOutcome::Sent { .. }) => {
                tracing::info!(command_id = %command_id, "frontend_dispatched");
            }
            Ok(crate::plugin::system_media::DispatchOutcome::Dropped { reason, .. }) => {
                tracing::warn!(command_id = %command_id, reason = %reason, "frontend_dropped");
            }
            Err(_) => tracing::warn!(command_id = %command_id, reason = "dispatch_failed", "frontend_dropped"),
        }
    }));
}

#[cfg(target_os = "windows")]
fn handle_desktop_media_retry_deadline(world: &mut World, token: DesktopMediaRetryDeadline) {
    if token.stage == DesktopMediaRetryStage::FullRead {
        let should_launch = {
            let mut sync = world.resource_mut::<DesktopMediaSyncState>();
            sync.full_read_retry
                .as_mut()
                .is_some_and(|retry| retry.handle_deadline(&token, std::time::Instant::now()))
        };
        if should_launch && let Some(key) = token.attempt_key {
            world.resource_mut::<DesktopMediaSyncState>().bootstrap_in_flight = Some(key.clone());
            launch_full_read_request(world, key);
        }
        return;
    }
    let ready_key = world
        .resource::<DesktopMediaSyncState>()
        .builder
        .ready_session_key()
        .cloned();
    let fully_applied = if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
        runtime.handle_retry_deadline(token);
        ready_key
            .as_ref()
            .is_some_and(|key| runtime.ready_session_fully_applied(key))
    } else {
        false
    };
    if fully_applied && let Some(ready_key) = ready_key {
        world
            .resource_mut::<DesktopMediaSyncState>()
            .builder
            .mark_published(&ready_key);
    }
    schedule_desktop_media_retry_deadlines(world);
}

#[cfg(target_os = "windows")]
fn schedule_desktop_media_retry_deadlines(world: &mut World) {
    let (deadlines, event_tx, wake_handle) = {
        let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() else {
            return;
        };
        (
            runtime.take_retry_deadlines_to_schedule(),
            runtime.event_sender(),
            runtime.event_wake_handle(),
        )
    };
    if deadlines.is_empty() {
        return;
    }
    let rt = world.resource::<ResourceClientCtx>().rt.clone();
    for token in deadlines {
        let event_tx = event_tx.clone();
        let wake_handle = wake_handle.clone();
        rt.spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(token.next_at)).await;
            if event_tx.send(DesktopMediaRawEvent::RetryDeadline(token)).is_ok()
                && let Some(wake) = wake_handle
            {
                wake.request_wake(DesktopWakeSource::DesktopMediaEvent);
            }
        });
    }
}

fn sync_desktop_media_capabilities(world: &mut World) {
    let capabilities = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| crate::plugin::system_media::types::SystemMediaCapabilities::from_facts(cache))
        .unwrap_or_default();
    if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
        if runtime.set_capabilities(capabilities).is_err() {
            tracing::warn!(
                reason = "platform_capabilities_failed",
                "desktop_media: capability update failed"
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn sync_desktop_media_from_cache(world: &mut World) {
    let runtime_state = world
        .get_non_send::<DesktopMediaRuntime>()
        .map(DesktopMediaRuntime::state);
    if runtime_state != Some(DesktopMediaControlState::Ready) {
        return;
    }

    let identity = world.get_resource::<PlayerStateCache>().and_then(|cache| {
        cache
            .current_playback_guard()
            .map(|guard| (guard, cache.current_entry_intent()))
    });
    let guard = identity.as_ref().map(|(guard, _)| guard.clone());
    {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        if sync.last_control_guard != guard {
            sync.last_control_guard = guard;
            sync.model.clear_current_session();
            sync.bootstrap_in_flight = false;
            sync.dirty = true;
        }
    }
    if let Some(runtime) = world.get_non_send::<DesktopMediaRuntime>() {
        runtime.set_control_identity(identity);
    }

    let should_sync = world.resource::<DesktopMediaSyncState>().dirty;
    if !should_sync {
        return;
    }
    sync_desktop_media_capabilities(world);

    let (had_active_session, bootstrap_needed) = {
        let sync_state = world.resource::<DesktopMediaSyncState>();
        (
            sync_state.model.current_snapshot().is_some(),
            sync_state.bootstrap_needed,
        )
    };
    world.resource_mut::<DesktopMediaSyncState>().dirty = false;

    let projection = current_playback_projection(world);
    let cached_state = projection.confirmed_snapshot(world.get_resource::<PlayerStateCache>());
    let has_known_zone = projection.zone_id().is_some();

    if had_active_session && let Some(state) = cached_state.filter(|state| retains_system_media_track(state)) {
        let state = crate::playback_display::system_media_transport_patch(state);
        let update = {
            let mut sync = world.resource_mut::<DesktopMediaSyncState>();
            sync.bootstrap_needed = false;
            sync.model.apply_preparing_selection(&state)
        };
        apply_session_update(world, update);
        return;
    }

    tracing::debug!(
        had_active_session,
        bootstrap_needed,
        has_known_zone,
        authority_zone_id = projection.zone_id().unwrap_or(""),
        action = "sync_decision",
        recovery_stage = "sync_from_cache",
        "desktop_media: sync_from_cache decision"
    );

    match cached_state.and_then(DesktopMediaPlayback::from_player_state) {
        Some(mut playback) => {
            if projection.host_runtime_epoch().is_some() && !projection.transport_available() {
                playback.playback_state = Some(PlaybackState::Paused);
            }
            let cover_path = playback.cover_hash.as_deref().map(cover_path_from_hash).filter(|_| {
                playback
                    .cover_hash
                    .as_deref()
                    .is_some_and(|hash| lianyin_share::load_cover_from_disk(hash).is_some())
            });
            let update = {
                let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
                sync_state.bootstrap_needed = false;
                sync_state.model.apply_playback(playback, cover_path)
            };
            apply_session_update(world, update);
        }
        None if bootstrap_needed && has_known_zone => spawn_bootstrap_if_needed(world),
        None => {
            let update = {
                let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
                sync_state.bootstrap_needed = false;
                sync_state.model.apply_player_state(None)
            };
            apply_session_update(world, update);
        }
    }
}

#[cfg(target_os = "windows")]
fn sync_desktop_media_from_cache(world: &mut World) {
    let runtime_ready = world
        .get_non_send::<DesktopMediaRuntime>()
        .is_some_and(|runtime| runtime.state() == DesktopMediaControlState::Ready);
    if !runtime_ready || !world.resource::<DesktopMediaSyncState>().dirty {
        return;
    }
    sync_desktop_media_capabilities(world);

    let authority = world.resource::<PlayerStateCache>().control_authority_snapshot.clone();
    let playback_guard = world.resource::<PlayerStateCache>().current_playback_guard();
    if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
        runtime.set_commands_enabled(playback_guard.is_some());
    }
    if playback_guard.is_none() {
        let retained = world
            .resource::<PlayerStateCache>()
            .effective_current_target()
            .cloned()
            .filter(|target| world.resource::<PlayerStateCache>().shared_snapshot(target).is_some());
        if let (Some(target), Some(authority)) = (retained, authority.as_ref()) {
            let mut sync = world.resource_mut::<DesktopMediaSyncState>();
            if sync
                .builder
                .suspend_display(&target, authority.control_authority_revision)
            {
                sync.dirty = false;
                sync.full_read_retry = None;
                sync.bootstrap_in_flight = None;
                sync.bootstrap_needed = false;
                sync.raw_patches.clear();
                drop(sync);
                if let Some(mut clock) = world.get_resource_mut::<PlaybackDisplayClock>() {
                    clock.clear_desktop_media_session_binding();
                }
                apply_builder_update(world, BuilderUpdate::DesiredChanged);
                return;
            }
        }
    }
    let remote_state = playback_guard
        .as_ref()
        .filter(|guard| guard.remote.is_some())
        .and_then(|guard| world.resource::<PlayerStateCache>().state_for_target(&guard.target))
        .cloned();
    let mut updates = Vec::new();
    let request_full_read = {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        sync.dirty = false;
        let Some(authority) = authority.as_ref() else {
            sync.builder.begin_attempt(
                &ZoneControlAuthoritySnapshot::default(),
                lianyin_share::structs::player_state::AuthorityLifecyclePhase::MissingAfterEstablished,
            );
            sync.full_read_retry = None;
            updates.push(BuilderUpdate::ClearDesired);
            drop(sync);
            for update in updates {
                apply_builder_update(world, update);
            }
            return;
        };
        let phase = authority_phase(authority);
        sync.builder.begin_guarded_attempt(playback_guard.as_ref());
        if sync.builder.attempt_key().is_none() {
            sync.full_read_retry = None;
            sync.bootstrap_needed = false;
            sync.raw_patches.clear();
            updates.push(BuilderUpdate::ClearDesired);
            false
        } else {
            if let Some(attempt) = sync.builder.attempt_key().cloned() {
                match sync.full_read_retry.as_mut() {
                    Some(retry) if retry.attempt_key() != &attempt => retry.begin_attempt(attempt.clone()),
                    None => sync.full_read_retry = Some(AttemptScopedFullReadRetry::new(attempt)),
                    Some(_) => {}
                }
            }

            for patch in std::mem::take(&mut sync.raw_patches) {
                if playback_guard.as_ref().is_some_and(|guard| guard.remote.is_none()) {
                    updates.push(sync.builder.apply_partial_patch(&patch));
                }
            }
            if let (Some(mut player), Some(key)) = (remote_state, sync.builder.attempt_key().cloned()) {
                player.control_authority_revision = Some(key.control_authority_revision);
                updates.push(sync.builder.apply_exact_full_read(&key, player));
            }
            if phase == lianyin_share::structs::player_state::AuthorityLifecyclePhase::Frozen
                && sync.builder.ready_session_key().is_none()
            {
                updates.push(sync.builder.inherit_active_to_frozen(authority));
            }
            let clear_desired = updates.contains(&BuilderUpdate::ClearDesired);
            let request_full_read =
                sync.bootstrap_needed || (!clear_desired && sync.builder.ready_session_key().is_none());
            sync.bootstrap_needed = false;
            request_full_read
        }
    };
    for update in updates {
        apply_builder_update(world, update);
    }
    if request_full_read {
        spawn_bootstrap_if_needed(world);
    }
}

fn refresh_desktop_media_wake_context(world: &mut World) {
    let Some(store) = world.get_resource::<DesktopWakeContextStore>().cloned() else {
        return;
    };
    let snapshot = desktop_media_wake_context_snapshot(world);
    store.update_snapshot(snapshot);
}

fn desktop_media_wake_context_snapshot(world: &World) -> DesktopWakeContextSnapshot {
    let projection = current_playback_projection(world);
    let projection_state = projection.snapshot();
    let cache = world.get_resource::<PlayerStateCache>();
    let authority_revision = cache
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .map(|snapshot| snapshot.control_authority_revision)
        .unwrap_or(0);
    let effective_zone_id = projection.zone_id().map(str::to_string).or_else(|| {
        cache
            .and_then(|cache| cache.effective_current_zone_id())
            .map(str::to_string)
    });
    let runtime_state = world
        .get_non_send::<DesktopMediaRuntime>()
        .map(DesktopMediaRuntime::state);
    let sync_state = world.get_resource::<DesktopMediaSyncState>();
    #[cfg(not(target_os = "windows"))]
    let current_snapshot = sync_state.and_then(|state| state.model.current_snapshot());
    #[cfg(not(target_os = "windows"))]
    let current_music_id = current_snapshot.and_then(|snapshot| snapshot.music_id.clone());
    #[cfg(target_os = "windows")]
    let current_music_id = sync_state
        .and_then(|state| state.builder.desired_snapshot())
        .and_then(|snapshot| snapshot.session_key.content_identity.music_id().cloned());
    #[cfg(not(target_os = "windows"))]
    let current_cover_hash = current_snapshot.and_then(|snapshot| snapshot.cover_hash.clone());
    #[cfg(target_os = "windows")]
    let current_cover_hash = None;
    #[cfg(not(target_os = "windows"))]
    let current_cover_url_present = current_snapshot.is_some_and(|snapshot| snapshot.cover_url.is_some());
    #[cfg(target_os = "windows")]
    let current_cover_url_present = sync_state
        .and_then(|state| state.builder.desired_snapshot())
        .is_some_and(|snapshot| snapshot.cover_url.is_some());
    let gui_lifecycle_state = world
        .get_resource::<State<GuiLifecycleState>>()
        .map(|state| state.get().clone());
    let startup_options = world
        .get_resource::<FrontendStartupOptions>()
        .copied()
        .unwrap_or_default();
    let window_power_state = world.get_resource::<DesktopWindowPowerState>().copied();
    let wake_callback_registered = world
        .get_resource::<DesktopWakeBus>()
        .is_some_and(|bus| bus.callback_registered());
    let fatal_asset_short_circuit = world.contains_resource::<FatalAssetShortCircuit>();
    #[cfg(not(target_os = "windows"))]
    let stable_empty_session = sync_state.is_some_and(|state| {
        state.model.current_snapshot().is_none()
            && !state.bootstrap_in_flight
            && !state.bootstrap_needed
            && runtime_state != Some(DesktopMediaControlState::PendingWindowHandle)
    });
    #[cfg(target_os = "windows")]
    let stable_empty_session = sync_state.is_some_and(|state| {
        state.builder.desired_snapshot().is_none()
            && state.bootstrap_in_flight.is_none()
            && !state.bootstrap_needed
            && runtime_state != Some(DesktopMediaControlState::PendingWindowHandle)
    });

    DesktopWakeContextSnapshot {
        initialized: true,
        stable_empty_session,
        authority_trusted: authority_revision > 0,
        effective_zone_id,
        current_music_id: current_music_id.or_else(|| projection_state.and_then(|state| state.music_id.clone())),
        current_cover_hash: current_cover_hash.or_else(|| projection_state.and_then(|state| state.cover_hash.clone())),
        current_cover_url_present,
        current_metadata_complete: player_state_has_now_playing_metadata(projection_state),
        runtime_context_available: gui_lifecycle_state.is_some()
            || runtime_state.is_some()
            || window_power_state.is_some(),
        startup_hidden: startup_options.start_hidden,
        from_autostart: startup_options.from_autostart,
        window_power_state,
        gui_lifecycle_state,
        wake_callback_registered,
        fatal_asset_short_circuit,
        desktop_media_runtime_ready: runtime_state == Some(DesktopMediaControlState::Ready),
        desktop_media_runtime_pending: runtime_state == Some(DesktopMediaControlState::PendingWindowHandle),
        desktop_media_disabled: runtime_state == Some(DesktopMediaControlState::Disabled),
    }
}

fn player_state_has_now_playing_metadata(state: Option<&PlayerState>) -> bool {
    state
        .and_then(|state| {
            let has_title = state.title.as_deref().is_some_and(|value| !value.trim().is_empty());
            let has_artist = state.artist.as_deref().is_some_and(|value| !value.trim().is_empty());
            (has_title && has_artist).then_some(())
        })
        .is_some()
}

#[cfg(not(target_os = "windows"))]
fn spawn_bootstrap_if_needed(world: &mut World) {
    if world.get_resource::<PlayerStateCache>().is_some_and(|cache| {
        cache.effective_current_target().is_some_and(|target| {
            cache
                .control_authority_snapshot
                .as_ref()
                .and_then(|authority| authority.local_endpoint_id)
                != Some(target.host_endpoint_id)
        })
    }) {
        return;
    }
    let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
    if sync_state.bootstrap_in_flight {
        return;
    }
    sync_state.bootstrap_in_flight = true;
    sync_state.bootstrap_needed = false;
    let key = sync_state.model.begin_bootstrap();
    drop(sync_state);

    let bootstrap_zone_id = current_playback_projection(world).zone_id().map(str::to_string);

    let Some(runtime) = world.get_non_send::<DesktopMediaRuntime>() else {
        return;
    };
    let event_tx = runtime.event_sender();
    let wake_handle = runtime.event_wake_handle();
    let ctx = world.resource::<ResourceClientCtx>();
    let ivk = ctx.invoke_sender.clone();
    let rt = ctx.rt.clone();

    tracing::info!(
        platform = std::env::consts::OS,
        state = "ready",
        event = "bootstrap_start",
        mapped_action = "bootstrap",
        authority_zone_id = bootstrap_zone_id.as_deref().unwrap_or(""),
        bootstrap_needed = true,
        zone_id = bootstrap_zone_id.as_deref().unwrap_or(""),
        music_id = "",
        cover_hash = "",
        reason = "",
        error = "",
        "desktop_media: bootstrap start"
    );

    rt.spawn(async move {
        let (resolved_zone_id, state) = match bootstrap_zone_id {
            Some(zone_id) => {
                let state = match ivk
                    .get_player_state(GetPlayerStateInvoke {
                        zone_id: zone_id.clone(),
                    })
                    .await
                {
                    Ok(player_state) => Some(player_state),
                    Err(error) => {
                        tracing::warn!(
                            platform = std::env::consts::OS,
                            state = "ready",
                            event = "bootstrap_failed",
                            mapped_action = "get_player_state",
                            zone_id = %zone_id,
                            music_id = "",
                            cover_hash = "",
                            reason = "bootstrap_player_state_failed",
                            error = %error,
                            "desktop_media: bootstrap player state failed"
                        );
                        None
                    }
                };
                (Some(zone_id), state)
            }
            None => (None, None),
        };

        match event_tx.send(DesktopMediaRawEvent::BootstrapResolved {
            key,
            resolved_zone_id,
            state,
        }) {
            Ok(()) => {
                if let Some(wake) = wake_handle {
                    wake.request_wake(DesktopWakeSource::DesktopMediaBootstrapResult);
                }
            }
            Err(error) => {
                tracing::warn!(
                    reason = %error,
                    "desktop_media: failed to enqueue bootstrap result"
                );
            }
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn handle_bootstrap_result(
    world: &mut World,
    key: self::session::ActiveSessionKey,
    resolved_zone_id: Option<lianyin_share::structs::player_state::ZoneId>,
    state: Option<lianyin_share::structs::player_state::PlayerState>,
) {
    let cached_zone_id = current_playback_projection(world).zone_id().map(str::to_string);
    if resolved_zone_id.is_some() && cached_zone_id.is_none() {
        // Authority projection has no zone since bootstrap was launched. Use epoch-gated
        // apply_bootstrap_empty(key) so a newer session that arrived concurrently is not
        // accidentally cleared by this stale result.
        tracing::debug!(
            platform = std::env::consts::OS,
            event = "bootstrap_result_stale",
            resolved_zone_id = resolved_zone_id.as_deref().unwrap_or(""),
            authority_zone_id = "",
            action = "apply_bootstrap_empty",
            recovery_stage = "bootstrap_result",
            "desktop_media: bootstrap resolved zone but authority projection has no zone; epoch-gated clear"
        );
        let update = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.bootstrap_in_flight = false;
            sync_state.bootstrap_needed = false;
            sync_state.model.apply_bootstrap_empty(key)
        };
        apply_session_update(world, update);
        return;
    }

    if resolved_zone_id.as_deref().is_some_and(|zone_id| {
        cached_zone_id
            .as_deref()
            .is_some_and(|current_zone_id| current_zone_id != zone_id)
    }) {
        let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
        sync_state.bootstrap_in_flight = false;
        sync_state.bootstrap_needed = true;
        sync_state.dirty = true;
        return;
    }

    let update = {
        let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
        sync_state.bootstrap_in_flight = false;
        match state {
            Some(player_state) => match DesktopMediaPlayback::from_player_state(&player_state) {
                Some(playback) => {
                    let cover_path = playback
                        .cover_hash
                        .as_deref()
                        .map(cover_path_from_hash)
                        .filter(|path| path.exists());
                    let snapshot = playback.to_snapshot(cover_path.as_deref().and_then(file_url_from_path));
                    sync_state.model.apply_bootstrap_result(key, snapshot)
                }
                None => sync_state.model.apply_bootstrap_empty(key),
            },
            None => sync_state.model.apply_bootstrap_empty(key),
        }
    };

    apply_session_update(world, update);
}

#[cfg(target_os = "windows")]
fn spawn_bootstrap_if_needed(world: &mut World) {
    let key = {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        let Some(key) = sync.builder.attempt_key().cloned() else {
            return;
        };
        let Some(retry) = sync.full_read_retry.as_mut() else {
            return;
        };
        if !retry.request_refresh(&key) {
            return;
        }
        sync.bootstrap_in_flight = Some(key.clone());
        key
    };
    launch_full_read_request(world, key);
}

#[cfg(target_os = "windows")]
fn launch_full_read_request(world: &mut World, key: MvpDesktopMediaAttemptKey) {
    if key.remote.is_some() {
        let cache = world.resource::<PlayerStateCache>();
        let state = cache
            .current_playback_guard()
            .filter(|guard| {
                guard.target == key.target
                    && guard.remote == key.remote
                    && guard.control_authority_revision == key.control_authority_revision
            })
            .and_then(|_| cache.state_for_target(&key.target))
            .cloned();
        if let Some(mut state) = state {
            state.control_authority_revision = Some(key.control_authority_revision);
            handle_bootstrap_result(world, key, Ok(state));
        }
        return;
    }
    let Some(runtime) = world.get_non_send::<DesktopMediaRuntime>() else {
        return;
    };
    let event_tx = runtime.event_sender();
    let wake_handle = runtime.event_wake_handle();
    let ctx = world.resource::<ResourceClientCtx>();
    let ivk = ctx.invoke_sender.clone();
    let rt = ctx.rt.clone();
    rt.spawn(async move {
        let result = ivk
            .get_player_state(GetPlayerStateInvoke {
                zone_id: key.target.zone_id.clone(),
            })
            .await
            .map_err(|_| self::runtime::DesktopMediaFullReadFailure::Transport);
        if event_tx
            .send(DesktopMediaRawEvent::BootstrapResolved { key, result })
            .is_ok()
            && let Some(wake) = wake_handle
        {
            wake.request_wake(DesktopWakeSource::DesktopMediaBootstrapResult);
        }
    });
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopMediaFullReadDecision {
    ApplyToBuilder,
    RetryMissingIdentity,
}

#[cfg(target_os = "windows")]
fn desktop_media_full_read_decision(state: &PlayerState) -> DesktopMediaFullReadDecision {
    if state
        .playback_state
        .is_some_and(|playback| matches!(playback, PlaybackState::Stopped | PlaybackState::Error))
        || retains_system_media_track(state)
        || self::session::DesktopMediaContentIdentity::from_state(state).is_some()
    {
        DesktopMediaFullReadDecision::ApplyToBuilder
    } else {
        DesktopMediaFullReadDecision::RetryMissingIdentity
    }
}

#[cfg(target_os = "windows")]
fn handle_bootstrap_result(
    world: &mut World,
    key: MvpDesktopMediaAttemptKey,
    result: std::result::Result<PlayerState, self::runtime::DesktopMediaFullReadFailure>,
) {
    if world.resource::<DesktopMediaSyncState>().builder.attempt_key() != Some(&key) {
        return;
    }
    world.resource_mut::<DesktopMediaSyncState>().bootstrap_in_flight = None;

    let Ok(state) = result else {
        schedule_full_read_failure(world, &key);
        return;
    };
    if desktop_media_full_read_decision(&state) == DesktopMediaFullReadDecision::RetryMissingIdentity {
        schedule_full_read_failure(world, &key);
        return;
    }

    let cover_hash_to_request = state
        .cover_hash
        .clone()
        .filter(|cover_hash| !cover_path_from_hash(cover_hash).exists());
    let (update, next_attempt) = {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        let update = sync.builder.apply_exact_full_read(&key, state);
        let next_attempt = sync.builder.attempt_key().cloned();
        (update, next_attempt)
    };
    if update == BuilderUpdate::PendingFullRead && next_attempt.as_ref() != Some(&key) {
        if let Some(mut clock) = world.get_resource_mut::<PlaybackDisplayClock>() {
            clock.clear_desktop_media_session_binding();
        }
        let Some(next_attempt) = next_attempt else {
            return;
        };
        {
            let mut sync = world.resource_mut::<DesktopMediaSyncState>();
            match sync.full_read_retry.as_mut() {
                Some(retry) => retry.begin_attempt(next_attempt.clone()),
                None => sync.full_read_retry = Some(AttemptScopedFullReadRetry::new(next_attempt.clone())),
            }
            if let Some(retry) = sync.full_read_retry.as_mut() {
                let _ = retry.request_refresh(&next_attempt);
            }
            sync.bootstrap_in_flight = Some(next_attempt.clone());
        }
        launch_full_read_request(world, next_attempt);
        return;
    }
    if update == BuilderUpdate::PendingFullRead {
        schedule_full_read_failure(world, &key);
        return;
    }

    let follow_up = {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        sync.full_read_retry
            .as_mut()
            .is_some_and(|retry| retry.resolve_success(&key))
    };
    apply_builder_update(world, update);
    if let Some(cover_hash) = cover_hash_to_request {
        request_desktop_media_cover(world, cover_hash);
    }
    if follow_up {
        world.resource_mut::<DesktopMediaSyncState>().bootstrap_in_flight = Some(key.clone());
        launch_full_read_request(world, key);
    }
}

#[cfg(target_os = "windows")]
fn schedule_full_read_failure(world: &mut World, key: &MvpDesktopMediaAttemptKey) {
    let token = {
        let mut sync = world.resource_mut::<DesktopMediaSyncState>();
        sync.full_read_retry
            .as_mut()
            .and_then(|retry| retry.resolve_failure(key, std::time::Instant::now()))
    };
    let Some(token) = token else {
        return;
    };
    let Some(runtime) = world.get_non_send::<DesktopMediaRuntime>() else {
        return;
    };
    let event_tx = runtime.event_sender();
    let wake_handle = runtime.event_wake_handle();
    let rt = world.resource::<ResourceClientCtx>().rt.clone();
    rt.spawn(async move {
        tokio::time::sleep_until(tokio::time::Instant::from_std(token.next_at)).await;
        if event_tx.send(DesktopMediaRawEvent::RetryDeadline(token)).is_ok()
            && let Some(wake) = wake_handle
        {
            wake.request_wake(DesktopWakeSource::DesktopMediaEvent);
        }
    });
}

fn request_desktop_media_cover(world: &World, cover_hash: String) {
    let ctx = world.resource::<ResourceClientCtx>();
    let ivk = ctx.invoke_sender.clone();
    let source = PlaybackMediaSource::from_world(world);
    ctx.rt.spawn(async move {
        if source.ensure_cover(&ivk, cover_hash, None).await.is_err() {
            tracing::warn!(reason = "cover_request_failed", "desktop_media: ensure cover failed");
        }
    });
}

fn handle_platform_event(world: &mut World, event: souvlaki::MediaControlEvent) {
    handle_captured_platform_event(world, event, None);
}

fn handle_captured_platform_event(
    world: &mut World,
    event: souvlaki::MediaControlEvent,
    captured: Option<(
        lianyin_share::structs::invoke::PlaybackAuthorityGuard,
        Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
    )>,
) {
    let mapping = map_media_control_event(event.clone(), None);
    let EventMapping::Dispatch(command) = mapping else {
        tracing::debug!(
            platform = std::env::consts::OS,
            state = "ready",
            event = platform_event_log_category(&event),
            mapped_action = "ignored",
            zone_id = "",
            music_id = "",
            cover_hash = "",
            reason = "unsupported_event",
            error = "",
            "desktop_media: ignored unsupported media control event"
        );
        return;
    };

    let Some(cache) = world.get_resource::<PlayerStateCache>() else {
        return;
    };
    let Some(guard) = cache.current_playback_guard() else {
        return;
    };
    let entry = cache.current_entry_intent();
    let (guard, entry) = match captured {
        Some((captured_guard, captured_entry)) => {
            if captured_guard != guard
                || (matches!(
                    command,
                    SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. }
                ) && captured_entry != entry)
            {
                return;
            }
            (captured_guard, captured_entry)
        }
        None => (guard, entry),
    };
    let zone_id = guard.target.zone_id.clone();
    let display_position_ctx = world.get_resource::<PlaybackDisplayClock>().and_then(|clock| {
        clock.position_context_for_target(
            &guard.target,
            cache
                .state_for_target(&guard.target)
                .and_then(|state| state.playback_source.as_ref())
                .map(|source| &source.background),
        )
    });
    if matches!(
        command,
        SystemMediaCommand::SeekTo { .. } | SystemMediaCommand::SeekBy { .. }
    ) && !crate::plugin::system_media::types::SystemMediaCapabilities::from_facts(cache).seek
    {
        return;
    }
    let position_ctx = dispatch_context_for_event(display_position_ctx.as_ref(), &command);

    let ctx = world.resource::<ResourceClientCtx>();
    let ivk = ctx.invoke_sender.clone();
    let rt = ctx.rt.clone();
    let event_for_log = event.clone();
    let command_for_dispatch = command.clone();

    let ticket = crate::invoke_sender::reserve_playback_request();
    rt.spawn(crate::invoke_sender::ordered_playback(ticket, async move {
        match dispatch_system_media_command(&ivk, guard, entry, command_for_dispatch.clone(), position_ctx).await {
            Ok(crate::plugin::system_media::DispatchOutcome::Sent { mapped_action }) => {
                tracing::info!(
                    platform = std::env::consts::OS,
                    state = "ready",
                    event = platform_event_log_category(&event_for_log),
                    mapped_action,
                    zone_id = %zone_id,
                    music_id = "",
                    cover_hash = "",
                    reason = "",
                    error = "",
                    "desktop_media: dispatched media control command"
                );
            }
            Ok(crate::plugin::system_media::DispatchOutcome::Dropped { mapped_action, reason }) => {
                tracing::warn!(
                    platform = std::env::consts::OS,
                    state = "ready",
                    event = platform_event_log_category(&event_for_log),
                    mapped_action,
                    zone_id = %zone_id,
                    music_id = "",
                    cover_hash = "",
                    reason = %reason,
                    error = "",
                    "desktop_media: dropped media control command"
                );
            }
            Err(error) => {
                tracing::warn!(
                    platform = std::env::consts::OS,
                    state = "ready",
                    event = platform_event_log_category(&event_for_log),
                    mapped_action = crate::plugin::system_media::mapped_action_for_command(&command_for_dispatch),
                    zone_id = %zone_id,
                    music_id = "",
                    cover_hash = "",
                    reason = "dispatch_failed",
                    error = %error,
                    "desktop_media: media command dispatch failed"
                );
            }
        }
    }));
}

fn current_playback_projection(world: &World) -> CurrentZonePlaybackProjection {
    world
        .get_resource::<CurrentZonePlaybackProjection>()
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
fn resolve_desktop_media_fallback_zone(
    _fallback_zone_id: String,
    authority_snapshot: &ZoneControlAuthoritySnapshot,
) -> Option<String> {
    if authority_snapshot.control_authority_revision == 0 {
        return None;
    }

    authority_snapshot
        .authority
        .target()
        .map(|target| target.zone_id.clone())
}

#[cfg(test)]
fn desktop_media_frozen_command_allowed(command: &SystemMediaCommand) -> bool {
    matches!(
        command,
        SystemMediaCommand::Play
            | SystemMediaCommand::Next
            | SystemMediaCommand::SeekTo { .. }
            | SystemMediaCommand::SeekBy { .. }
            | SystemMediaCommand::Stop
            | SystemMediaCommand::Toggle
    )
}

#[cfg(test)]
fn resolve_desktop_media_authority_zone_for_command(
    authority_snapshot: &ZoneControlAuthoritySnapshot,
    command: &SystemMediaCommand,
) -> Result<Option<String>, &'static str> {
    if authority_snapshot.control_authority_revision == 0 {
        return Err("authority_unestablished");
    }

    let Some(zone_id) = resolve_desktop_media_fallback_zone(String::new(), authority_snapshot) else {
        return Err("authority_has_no_active_zone");
    };

    match &authority_snapshot.authority {
        ZoneControlAuthorityState::Active { .. } => Ok(Some(zone_id)),
        ZoneControlAuthorityState::Frozen { .. } if desktop_media_frozen_command_allowed(command) => Ok(Some(zone_id)),
        ZoneControlAuthorityState::Frozen { .. } => Err("frozen_command_blocked"),
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_session_update(world: &mut World, update: SessionUpdate) {
    match update {
        SessionUpdate::Publish(snapshot) => {
            let snapshot = desktop_media_snapshot_for_publish(world, snapshot);
            if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>()
                && let Err(error) = runtime.publish_snapshot(&snapshot)
            {
                tracing::warn!(
                    platform = std::env::consts::OS,
                    state = "ready",
                    event = "publish_snapshot",
                    mapped_action = "set_metadata",
                    zone_id = %snapshot.zone_id,
                    music_id = snapshot.music_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
                    cover_hash = snapshot.cover_hash.as_deref().unwrap_or(""),
                    reason = "sync_failed",
                    error = %error,
                    "desktop_media: failed to publish snapshot"
                );
            }
        }
        SessionUpdate::Clear => {
            if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>()
                && let Err(error) = runtime.clear()
            {
                tracing::warn!(
                    platform = std::env::consts::OS,
                    state = "ready",
                    event = "clear_session",
                    mapped_action = "clear",
                    zone_id = "",
                    music_id = "",
                    cover_hash = "",
                    reason = "sync_failed",
                    error = %error,
                    "desktop_media: failed to clear media session"
                );
            }
        }
        SessionUpdate::RequestCover {
            cover_hash,
            issue_request,
        } => {
            let snapshot = world
                .resource::<DesktopMediaSyncState>()
                .model
                .current_snapshot()
                .cloned();

            if let Some(snapshot) = snapshot {
                let snapshot = desktop_media_snapshot_for_publish(world, snapshot);
                if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
                    match runtime.publish_snapshot(&snapshot) {
                        Ok(()) => {
                            world
                                .resource_mut::<DesktopMediaSyncState>()
                                .model
                                .mark_current_snapshot_published();
                        }
                        Err(error) => {
                            tracing::warn!(
                                platform = std::env::consts::OS,
                                state = "ready",
                                event = "publish_snapshot",
                                mapped_action = "set_metadata",
                                zone_id = %snapshot.zone_id,
                                music_id = snapshot.music_id.as_ref().map(|id| id.as_str()).unwrap_or(""),
                                cover_hash = snapshot.cover_hash.as_deref().unwrap_or(""),
                                reason = "sync_failed",
                                error = %error,
                                "desktop_media: failed to publish snapshot while requesting cover"
                            );
                        }
                    }
                }
            }

            if !issue_request {
                return;
            }

            request_desktop_media_cover(world, cover_hash);
        }
        SessionUpdate::Noop => {
            #[cfg(target_os = "windows")]
            if world
                .resource::<DesktopMediaSyncState>()
                .model
                .current_snapshot()
                .is_none()
            {
                if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
                    let _ = runtime.clear_if_needed();
                }
                schedule_desktop_media_retry_deadlines(world);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_builder_update(world: &mut World, update: BuilderUpdate) {
    let entry = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.current_entry_intent());
    let entry_changed = world.resource_mut::<DesktopMediaSyncState>().builder.set_entry(entry);
    let update = if entry_changed && update == BuilderUpdate::Noop {
        BuilderUpdate::DesiredChanged
    } else {
        update
    };

    match update {
        BuilderUpdate::DesiredChanged => {
            let (mut desired, ready_key) = {
                let sync = world.resource::<DesktopMediaSyncState>();
                let Some(desired) = sync.builder.desired_snapshot().cloned() else {
                    return;
                };
                let Some(ready_key) = sync.builder.ready_session_key().cloned() else {
                    return;
                };
                (desired, ready_key)
            };
            let binding = DesktopMediaClockBindingKey {
                control_authority_revision: ready_key.attempt_key.control_authority_revision,
                local_generation: ready_key.attempt_key.local_generation,
                target: ready_key.attempt_key.target.clone(),
                content_identity: ready_key.content_identity.clone(),
                precise_execution_id: current_playback_projection(world)
                    .snapshot_shared()
                    .and_then(|state| state.precise_progress.map(|progress| progress.execution_id)),
                play_cursor: ready_key.play_cursor.clone(),
            };
            let can_control = world
                .get_resource::<PlayerStateCache>()
                .is_none_or(|cache| cache.current_playback_guard().is_some());
            if can_control && let Some(mut clock) = world.get_resource_mut::<PlaybackDisplayClock>() {
                let _ = clock.bind_desktop_media_session(binding);
                if let Some(position) = clock.desktop_media_position_context()
                    && position.control_authority_revision == ready_key.attempt_key.control_authority_revision
                    && position.local_generation == ready_key.attempt_key.local_generation
                    && position.target == ready_key.attempt_key.target
                    && position.content_identity == ready_key.content_identity
                    && position.play_cursor == ready_key.play_cursor
                {
                    desired.playback.position_ms = Some(position.position_ms);
                    desired.metadata.duration_ms = (position.total_ms > 0).then_some(position.total_ms);
                }
            }
            let fully_applied = if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
                if runtime.publish_desired_snapshot(&desired).is_err() {
                    tracing::warn!(
                        reason = "publish_desired_failed",
                        "desktop_media: desired publish failed"
                    );
                    false
                } else {
                    runtime.ready_session_fully_applied(&ready_key)
                }
            } else {
                false
            };
            if fully_applied {
                world
                    .resource_mut::<DesktopMediaSyncState>()
                    .builder
                    .mark_published(&ready_key);
            }
            schedule_desktop_media_retry_deadlines(world);
        }
        BuilderUpdate::ClearDesired => {
            if let Some(mut clock) = world.get_resource_mut::<PlaybackDisplayClock>() {
                clock.clear_desktop_media_session_binding();
            }
            if let Some(mut runtime) = world.get_non_send_mut::<DesktopMediaRuntime>() {
                let _ = runtime.clear_if_needed();
            }
            schedule_desktop_media_retry_deadlines(world);
        }
        BuilderUpdate::PendingFullRead => {
            if let Some(mut clock) = world.get_resource_mut::<PlaybackDisplayClock>() {
                clock.clear_desktop_media_session_binding();
            }
            world.resource_mut::<DesktopMediaSyncState>().bootstrap_needed = true;
        }
        BuilderUpdate::Noop => {}
    }
}

#[cfg(not(target_os = "windows"))]
fn desktop_media_snapshot_for_publish(
    world: &World,
    mut snapshot: self::session::DesktopMediaSnapshot,
) -> self::session::DesktopMediaSnapshot {
    let Some(display_clock) = world.get_resource::<PlaybackDisplayClock>() else {
        return snapshot;
    };
    let projection = current_playback_projection(world);
    if display_clock.zone_id() != Some(snapshot.zone_id.as_str())
        || !display_clock.matches_projection(&projection)
        || projection.snapshot().is_some_and(retains_system_media_track)
    {
        return snapshot;
    }

    if let Some(position) = world
        .get_resource::<PlayerStateCache>()
        .and_then(PlayerStateCache::effective_current_target)
        .and_then(|target| {
            display_clock.position_context_for_target(
                target,
                snapshot.playback_source.as_ref().map(|source| &source.background),
            )
        })
    {
        snapshot.position_ms = Some(position.position_ms);
        snapshot.duration_ms = (position.total_ms > 0).then_some(position.total_ms);
    }
    snapshot
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "windows")]
    use lianyin_share::structs::player_state::AuthorityLifecyclePhase;
    #[cfg(target_os = "windows")]
    use std::io::{self, Write};
    #[cfg(target_os = "windows")]
    use std::sync::Mutex;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use bevy::prelude::App;
    use bevy::prelude::World;
    use lianyin_share::frontend_wake::FrontendWakeHandle;
    use lianyin_share::structs::invoke::Ivk;
    use lianyin_share::structs::music::MusicId;
    use lianyin_share::structs::player_state::{
        PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
    };
    use tokio::sync::mpsc::{channel, unbounded_channel};
    use tokio::time::{Duration, timeout};
    #[cfg(target_os = "windows")]
    use tracing_subscriber::fmt::MakeWriter;
    use uuid::Uuid;

    use super::*;
    use crate::invoke_sender::InvokeSender;
    use crate::plugin::desktop_media::session::DesktopMediaPlayback;
    use crate::plugin::desktop_wake::DesktopWakeSource;
    use crate::ui::playback_display_clock::PlaybackDisplayClock;
    use crate::ui::playback_projection::bootstrap::{
        StaleGatedRealtimePlayerStateGate, apply_stale_gated_realtime_player_state_to_world,
    };
    use crate::ui::playback_projection::current_zone::{
        CurrentZonePlaybackProjection, project_current_zone_playback, refresh_current_zone_projection_resource,
    };

    fn test_music_id(seed: &str) -> MusicId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in seed.bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes).into()
    }

    #[cfg(target_os = "windows")]
    #[derive(Clone, Default)]
    struct PrivacyLogCapture(Arc<Mutex<Vec<u8>>>);

    #[cfg(target_os = "windows")]
    struct PrivacyLogWriter(Arc<Mutex<Vec<u8>>>);

    #[cfg(target_os = "windows")]
    impl Write for PrivacyLogWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("privacy log capture lock")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(target_os = "windows")]
    impl<'a> MakeWriter<'a> for PrivacyLogCapture {
        type Writer = PrivacyLogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            PrivacyLogWriter(Arc::clone(&self.0))
        }
    }

    fn sample_playback(zone_id: &str, seed: &str) -> DesktopMediaPlayback {
        DesktopMediaPlayback {
            zone_id: zone_id.to_string(),
            playback_source: None,
            music_id: Some(test_music_id(seed)),
            cover_hash: None,
            title: Some(format!("Song {seed}")),
            artist: Some(format!("Artist {seed}")),
            album: Some(format!("Album {seed}")),
            duration_ms: Some(180_000),
            position_ms: Some(42_000),
            playback_state: Some(PlaybackState::Playing),
            progress_held: false,
        }
    }

    fn ready_world() -> World {
        let mut world = World::default();
        world.init_resource::<DesktopMediaSyncState>();
        world.insert_resource(PlayerStateCache::default());
        world.insert_resource(CurrentZonePlaybackProjection::default());
        world.insert_non_send(DesktopMediaRuntime::ready_for_test());
        world
    }

    #[cfg(target_os = "windows")]
    #[test]
    // JUSTIFY(default/T1): isolated World and ready_for_test runtime; no COM, device or network access.
    fn desktop_media_session_shared_disconnect_retains_display_and_revokes_commands() {
        use lianyin_share::structs::{
            player_state::ZoneSyncSnapshot,
            zone_control::{ZoneAccessError, ZoneCapabilities, ZoneClientMembership, ZoneSharedSnapshot},
        };
        let mut world = ready_world();
        let local = crate::zone_test_support::target("room");
        let mut target = local.clone();
        target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let snapshot = ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(1),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 1,
            playback_intent: PlaybackState::Playing,
            name: "Remote".into(),
            player: PlayerState {
                zone_id: "room".into(),
                music_id: Some(test_music_id("retained")),
                title: Some("Retained song".into()),
                artist: Some("Remote artist".into()),
                playback_state: Some(PlaybackState::Playing),
                playback_position: Some(lianyin_share::structs::player_state::PlaybackPosition {
                    current_ms: 4200,
                    total_ms: 9000,
                    ..Default::default()
                }),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: "room".into(),
                ..Default::default()
            },
            devices: Vec::new(),
            queues: Vec::new(),
            cleanup: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            members: vec![ZoneClientMembership {
                endpoint_id: local.host_endpoint_id,
                relationship_epoch: 1,
                membership_id: uuid::Uuid::from_u128(2),
                capabilities: ZoneCapabilities::ALL,
            }],
        };
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(local.host_endpoint_id),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: Vec::new(),
            });
            cache.begin_shared_observation(&target, 1);
            cache.apply_shared_snapshot(1, &snapshot);
        }
        world.resource_mut::<DesktopMediaSyncState>().dirty = true;
        sync_desktop_media_from_cache(&mut world);
        let original = world
            .get_non_send::<DesktopMediaRuntime>()
            .unwrap()
            .accepted_session_key()
            .unwrap();
        world
            .resource_mut::<PlayerStateCache>()
            .mark_shared_unavailable(&target, 1, ZoneAccessError::HostUnavailable);
        world.resource_mut::<DesktopMediaSyncState>().dirty = true;
        sync_desktop_media_from_cache(&mut world);
        let retained = world
            .resource::<DesktopMediaSyncState>()
            .builder
            .desired_snapshot()
            .unwrap();
        assert_eq!(retained.metadata.title, "Retained song");
        assert_eq!(retained.playback.playback_state, PlaybackState::Paused);
        assert_eq!(retained.playback.position_ms, Some(4200));
        assert!(
            world
                .get_non_send::<DesktopMediaRuntime>()
                .unwrap()
                .accepted_session_key()
                .is_none()
        );
        world
            .resource_mut::<PlayerStateCache>()
            .begin_shared_observation(&target, 2);
        world
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(2, &snapshot);
        world.resource_mut::<DesktopMediaSyncState>().dirty = true;
        sync_desktop_media_from_cache(&mut world);
        let restored = world
            .get_non_send::<DesktopMediaRuntime>()
            .unwrap()
            .accepted_session_key()
            .unwrap();
        assert_ne!(restored, original, "old callbacks must not revive after reconnect");
    }

    fn counting_wake_bus() -> (DesktopWakeBus, Arc<AtomicUsize>) {
        let bus = DesktopWakeBus::new(FrontendWakeHandle::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        bus.register_callback(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (bus, calls)
    }

    fn sync_shared_projection(world: &mut World) {
        refresh_current_zone_projection_resource(world);
    }

    #[cfg(not(target_os = "windows"))]
    fn publish_playback(world: &mut World, playback: DesktopMediaPlayback) {
        let update = world
            .resource_mut::<DesktopMediaSyncState>()
            .model
            .apply_playback(playback, None);
        apply_session_update(world, update);
    }

    fn wake_context_snapshot(world: &World) -> DesktopWakeContextSnapshot {
        world.resource::<DesktopWakeContextStore>().reader().snapshot()
    }

    fn install_dispatch_context(
        world: &mut World,
        runtime: &tokio::runtime::Runtime,
    ) -> tokio::sync::mpsc::Receiver<Ivk> {
        let (ivk_tx, ivk_rx) = channel(4);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });
        ivk_rx
    }

    fn install_authority_projection(world: &mut World, zone_id: &str, position_ms: u64, total_ms: u64) {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: zone_id.to_owned(),
                sync_state: Default::default(),
                snapshot_version: None,
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.last_applied_current_zone = Some(zone_id.to_string());
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                zone_id.to_string(),
                PlayerState {
                    zone_id: zone_id.to_string(),
                    music_id: Some(test_music_id("platform-command")),
                    music_list_id: Some("queue-a".into()),
                    play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                        entry_id: uuid::Uuid::from_u128(3).into(),
                    }),
                    playback_input_id: Some(7),
                    title: Some("Platform Song".to_string()),
                    artist: Some("Platform Artist".to_string()),
                    playback_state: Some(PlaybackState::Playing),
                    playback_position: Some(lianyin_share::structs::player_state::PlaybackPosition {
                        current_ms: position_ms,
                        total_ms,
                        buffer_fill: 0.0,
                    }),
                    ..Default::default()
                },
            );
        });
        *world.resource_mut::<PlayerStateCache>() = cache;
        sync_shared_projection(world);
    }

    fn install_display_clock(world: &mut World, position_ms: u64, total_ms: u64) {
        let projection = world.resource::<CurrentZonePlaybackProjection>().clone();
        let mut display_clock = PlaybackDisplayClock::default();
        display_clock.refresh_from_projection_at(&projection, Some(1), 0.0, 0.0);
        display_clock.set_local_seek_optimistic("zone-a", position_ms, total_ms, Some(PlaybackState::Playing), 0.0);
        world.insert_resource(display_clock);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_reads_shared_context_instead_of_direct_current_state() {
        let mut world = ready_world();
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: lianyin_share::structs::player_state::ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.last_applied_current_zone = Some("zone-a".to_string());
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    music_id: Some(test_music_id("shared")),
                    title: Some("Song shared".to_string()),
                    artist: Some("Artist shared".to_string()),
                    album: Some("Album shared".to_string()),
                    playback_state: Some(PlaybackState::Playing),
                    ..Default::default()
                },
            );
        });
        world.insert_resource(project_current_zone_playback(&cache));
        *world.resource_mut::<PlayerStateCache>() = PlayerStateCache::default();
        world.resource_mut::<DesktopMediaSyncState>().dirty = true;

        sync_desktop_media_from_cache(&mut world);

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        let snapshot = runtime
            .last_snapshot_for_test()
            .expect("shared projection snapshot published");
        assert_eq!(snapshot.zone_id, "zone-a");
        assert_eq!(snapshot.music_id.as_ref(), Some(&test_music_id("shared")));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_refreshes_wake_context_from_current_session() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        world.insert_resource(DesktopWakeContextStore::default());
        world.insert_resource(FrontendStartupOptions {
            from_autostart: true,
            start_hidden: true,
            ..default()
        });
        world.insert_resource(DesktopWindowPowerState::HiddenToTray);
        let (_ivk_tx, _ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx: _ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });
        let mut playback = sample_playback("zone-a", "wake-context");
        playback.cover_hash = Some("cover-a".to_string());
        let music_id = playback.music_id.clone();
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        publish_playback(&mut world, playback);

        refresh_desktop_media_wake_context(&mut world);

        let snapshot = wake_context_snapshot(&world);
        assert!(snapshot.initialized);
        assert!(snapshot.authority_trusted);
        assert_eq!(snapshot.effective_zone_id.as_deref(), Some("zone-a"));
        assert_eq!(snapshot.current_music_id, music_id);
        assert_eq!(snapshot.current_cover_hash.as_deref(), Some("cover-a"));
        assert!(!snapshot.current_cover_url_present);
        assert!(snapshot.current_metadata_complete);
        assert!(snapshot.runtime_context_available);
        assert!(snapshot.startup_hidden);
        assert!(snapshot.from_autostart);
        assert_eq!(snapshot.window_power_state, Some(DesktopWindowPowerState::HiddenToTray));
        assert!(snapshot.desktop_media_runtime_ready);
        assert!(!snapshot.desktop_media_runtime_pending);
        assert!(!snapshot.desktop_media_disabled);
        assert!(!snapshot.stable_empty_session);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_wake_context_metadata_completeness_uses_raw_player_state() {
        let mut world = ready_world();
        world.insert_resource(DesktopWakeContextStore::default());
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
            if let Some(state) = facts.states_by_zone.get_mut("zone-a") {
                state.title = None;
                state.artist = None;
            }
        });
        sync_shared_projection(&mut world);
        publish_playback(&mut world, sample_playback("zone-a", "fallback-looking-snapshot"));

        refresh_desktop_media_wake_context(&mut world);

        let snapshot = wake_context_snapshot(&world);
        assert!(snapshot.initialized);
        assert!(snapshot.current_music_id.is_some());
        assert!(!snapshot.current_metadata_complete);
    }

    #[test]
    fn desktop_media_refreshes_runtime_disabled_and_pending_context() {
        let mut world = ready_world();
        world.insert_resource(DesktopWakeContextStore::default());
        world.insert_non_send(DesktopMediaRuntime::disabled_for_test());

        refresh_desktop_media_wake_context(&mut world);

        let disabled = wake_context_snapshot(&world);
        assert!(disabled.desktop_media_disabled);
        assert!(!disabled.desktop_media_runtime_ready);
        assert!(!disabled.desktop_media_runtime_pending);

        world.insert_non_send(DesktopMediaRuntime::pending_window_handle());
        refresh_desktop_media_wake_context(&mut world);

        let pending = wake_context_snapshot(&world);
        assert!(pending.desktop_media_runtime_pending);
        assert!(!pending.desktop_media_runtime_ready);
        assert!(!pending.desktop_media_disabled);
    }

    #[test]
    fn desktop_media_dirty_helper_marks_private_sync_state() {
        let mut world = ready_world();
        world.resource_mut::<DesktopMediaSyncState>().dirty = false;

        mark_desktop_media_dirty(&mut world, "test");

        assert!(world.resource::<DesktopMediaSyncState>().dirty);
    }

    #[test]
    fn restore_calibration_accepted_apply_marks_desktop_media_dirty() {
        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        world.resource_mut::<DesktopMediaSyncState>().dirty = false;
        let requested_at = std::time::Instant::now();
        let generation = world
            .resource_mut::<PlayerStateCache>()
            .begin_current_zone_hydration_fallback();
        let baseline_realtime_version = world
            .resource::<PlayerStateCache>()
            .current_hydration_fallback_baseline_realtime_version(generation);

        let result = apply_stale_gated_realtime_player_state_to_world(
            &mut world,
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 1,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(1),
                title: Some("Calibrated".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            },
            requested_at + Duration::from_millis(10),
        );

        assert!(matches!(
            result,
            crate::ui::playback_projection::bootstrap::StaleGatedRealtimeApplyResult::Applied
        ));
        assert!(world.resource::<DesktopMediaSyncState>().dirty);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_retains_preparing_track_and_clears_explicit_stop() {
        use lianyin_share::structs::player_state::{PlaybackSelectionPhase, PlaybackSelectionProjection};

        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        sync_desktop_media_from_cache(&mut world);

        let mut cache = world.resource_mut::<PlayerStateCache>();
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    playback_state: Some(PlaybackState::Buffering),
                    title: Some(String::new()),
                    selection: Some(PlaybackSelectionProjection {
                        request_id: 1,
                        phase: PlaybackSelectionPhase::Preparing,
                        can_navigate: false,
                    }),
                    ..Default::default()
                },
            );
        });
        sync_shared_projection(&mut world);
        mark_desktop_media_dirty(&mut world, "test_preparing");
        sync_desktop_media_from_cache(&mut world);

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        let waiting = runtime.last_snapshot_for_test().unwrap();
        assert_eq!(waiting.title, "Platform Song");
        assert_eq!(waiting.position_ms, Some(42_000));
        assert_eq!(waiting.playback_state, Some(PlaybackState::Buffering));

        let mut cache = world.resource_mut::<PlayerStateCache>();
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    playback_state: Some(PlaybackState::Stopped),
                    ..Default::default()
                },
            );
        });
        sync_shared_projection(&mut world);
        world.resource_mut::<DesktopMediaSyncState>().dirty = true;

        sync_desktop_media_from_cache(&mut world);

        {
            let sync_state = world.resource::<DesktopMediaSyncState>();
            assert!(sync_state.model.current_snapshot().is_none());
            assert!(!sync_state.bootstrap_in_flight);
        }

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        assert!(runtime.last_snapshot_for_test().is_none());
    }

    #[test]
    fn desktop_media_seek_by_uses_display_clock_context() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 5_000, 100_000);
        let entry = lianyin_share::structs::zone_control::ZoneEntryIntent::Queue {
            queue_id: "queue-a".into(),
            cursor: lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: uuid::Uuid::from_u128(3).into(),
            },
            input_id: 7,
        };
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            crate::zone_test_support::edit_facts(&mut cache, |cache| {
                let state = cache.states_by_zone.get_mut("zone-a").unwrap();
                state.music_list_id = Some("queue-a".into());
                state.play_cursor = Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                    entry_id: uuid::Uuid::from_u128(3).into(),
                });
                state.playback_input_id = Some(7);
            });
        }
        install_display_clock(&mut world, 20_000, 100_000);
        let mut ivk_rx = install_dispatch_context(&mut world, &runtime);

        handle_platform_event(
            &mut world,
            souvlaki::MediaControlEvent::Seek(souvlaki::SeekDirection::Forward),
        );

        let first_invoke = runtime.block_on(async {
            timeout(Duration::from_millis(100), ivk_rx.recv())
                .await
                .expect("seek invoke should arrive before timeout")
        });
        let Some(Ivk::Sequenced { request, .. }) = first_invoke else {
            panic!("media input must carry its receive order");
        };
        let Ivk::SystemMediaTransport(reply_tx, params) = *request else {
            panic!("expected guarded media transport invoke");
        };
        assert_eq!(params.guard.target, crate::zone_test_support::target("zone-a"));
        assert_eq!(
            params.command,
            lianyin_share::structs::invoke::SystemMediaTransportCommand::SeekTo {
                position_ms: 30_000,
                entry: Some(entry)
            }
        );
        let _ = reply_tx.send(Ok(
            lianyin_share::structs::invoke::SystemMediaTransportOutcome::Accepted,
        ));
    }

    #[test]
    fn desktop_media_seek_by_without_display_clock_context_fails_closed() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 5_000, 100_000);
        world.insert_resource(PlaybackDisplayClock::default());
        let mut ivk_rx = install_dispatch_context(&mut world, &runtime);

        handle_platform_event(
            &mut world,
            souvlaki::MediaControlEvent::Seek(souvlaki::SeekDirection::Forward),
        );

        let result = runtime.block_on(async { timeout(Duration::from_millis(100), ivk_rx.recv()).await });
        assert!(
            result.is_err(),
            "relative desktop media seek should fail closed without display clock context"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_published_snapshot_uses_display_clock_position_without_polluting_model() {
        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        install_display_clock(&mut world, 65_000, 200_000);

        publish_playback(&mut world, sample_playback("zone-a", "display"));

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        let runtime_snapshot = runtime.last_snapshot_for_test().expect("runtime snapshot published");
        assert_eq!(runtime_snapshot.position_ms, Some(65_000));
        assert_eq!(runtime_snapshot.duration_ms, Some(200_000));

        let model_snapshot = world
            .resource::<DesktopMediaSyncState>()
            .model
            .current_snapshot()
            .expect("model snapshot retained");
        assert_eq!(model_snapshot.position_ms, Some(42_000));
        assert_eq!(model_snapshot.duration_ms, Some(180_000));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_buffering_published_snapshot_uses_frozen_display_clock_position() {
        let mut world = ready_world();
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        install_display_clock(&mut world, 65_000, 200_000);
        let mut playback = sample_playback("zone-a", "buffering");
        playback.playback_state = Some(PlaybackState::Buffering);

        publish_playback(&mut world, playback);

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        let runtime_snapshot = runtime.last_snapshot_for_test().expect("runtime snapshot published");
        assert_eq!(runtime_snapshot.playback_state, Some(PlaybackState::Buffering));
        assert_eq!(runtime_snapshot.position_ms, Some(65_000));
        assert_eq!(runtime_snapshot.duration_ms, Some(200_000));

        let model_snapshot = world
            .resource::<DesktopMediaSyncState>()
            .model
            .current_snapshot()
            .expect("model snapshot retained");
        assert_eq!(model_snapshot.position_ms, Some(42_000));
        assert_eq!(model_snapshot.duration_ms, Some(180_000));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_ignores_stale_bootstrap_none_for_newer_session() {
        let mut world = ready_world();
        publish_playback(&mut world, sample_playback("zone-a", "a"));

        let stale_key = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            let key = sync_state.model.begin_bootstrap();
            sync_state.bootstrap_in_flight = true;
            key
        };

        publish_playback(&mut world, sample_playback("zone-b", "b"));
        handle_bootstrap_result(&mut world, stale_key, Some("zone-a".to_string()), None);

        {
            let sync_state = world.resource::<DesktopMediaSyncState>();
            let snapshot = sync_state.model.current_snapshot().expect("newer snapshot retained");
            assert_eq!(snapshot.zone_id, "zone-b");
            assert_eq!(snapshot.music_id.as_ref(), Some(&test_music_id("b")));
        }

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        let snapshot = runtime
            .last_snapshot_for_test()
            .expect("runtime snapshot retained after stale bootstrap");
        assert_eq!(snapshot.zone_id, "zone-b");
        assert_eq!(snapshot.music_id.as_ref(), Some(&test_music_id("b")));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_drops_bootstrap_snapshot_after_session_was_cleared() {
        let mut world = ready_world();
        publish_playback(&mut world, sample_playback("zone-a", "a"));

        let stale_key = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            let key = sync_state.model.begin_bootstrap();
            sync_state.bootstrap_in_flight = true;
            key
        };

        let clear_update = world
            .resource_mut::<DesktopMediaSyncState>()
            .model
            .apply_player_state(None);
        apply_session_update(&mut world, clear_update);

        handle_bootstrap_result(
            &mut world,
            stale_key,
            Some("zone-a".to_string()),
            Some(PlayerState {
                zone_id: "zone-a".to_string(),
                music_id: Some(test_music_id("a")),
                title: Some("Song a".to_string()),
                artist: Some("Artist a".to_string()),
                album: Some("Album a".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            }),
        );

        {
            let sync_state = world.resource::<DesktopMediaSyncState>();
            assert!(sync_state.model.current_snapshot().is_none());
            assert!(!sync_state.bootstrap_in_flight);
        }

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        assert!(runtime.last_snapshot_for_test().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_ignores_stale_bootstrap_snapshot_after_current_zone_switch() {
        let mut world = ready_world();
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-b".to_string()),
                },
                summaries: Vec::new(),
            });
        world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-b".to_string());
        sync_shared_projection(&mut world);

        let stale_key = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            let key = sync_state.model.begin_bootstrap();
            sync_state.bootstrap_in_flight = true;
            key
        };

        handle_bootstrap_result(
            &mut world,
            stale_key,
            Some("zone-a".to_string()),
            Some(PlayerState {
                zone_id: "zone-a".to_string(),
                music_id: Some(test_music_id("a")),
                title: Some("Song a".to_string()),
                artist: Some("Artist a".to_string()),
                album: Some("Album a".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            }),
        );

        {
            let sync_state = world.resource::<DesktopMediaSyncState>();
            assert!(sync_state.model.current_snapshot().is_none());
        }

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        assert!(runtime.last_snapshot_for_test().is_none());
    }

    #[test]
    fn desktop_media_plugin_skips_registration_in_fatal_asset_short_circuit_mode() {
        let mut app = App::new();
        app.world_mut().insert_resource(FatalAssetShortCircuit);
        app.add_plugins(DesktopMediaPlugin);

        assert!(!app.world().contains_resource::<DesktopMediaSyncState>());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_does_not_bootstrap_without_authority_backed_zone() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-a".to_string());
        sync_shared_projection(&mut world);
        let (ivk_tx, _ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });
        {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.dirty = true;
            sync_state.bootstrap_needed = true;
        }

        sync_desktop_media_from_cache(&mut world);

        let sync_state = world.resource::<DesktopMediaSyncState>();
        assert!(!sync_state.bootstrap_in_flight);
        assert!(sync_state.model.bootstrap_key().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_bootstrap_result_enqueue_requests_wake() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        let (bus, calls) = counting_wake_bus();
        world.insert_resource(bus.clone());
        world.insert_non_send(DesktopMediaRuntime::ready_for_test_with_wake(Some(bus.handle())));
        install_authority_projection(&mut world, "zone-a", 42_000, 180_000);
        let mut ivk_rx = install_dispatch_context(&mut world, &runtime);

        spawn_bootstrap_if_needed(&mut world);

        let first_invoke = runtime.block_on(async {
            timeout(Duration::from_millis(100), ivk_rx.recv())
                .await
                .expect("bootstrap invoke should arrive before timeout")
        });
        let Some(Ivk::GetPlayerState(reply_tx, params)) = first_invoke else {
            panic!("expected GetPlayerState invoke");
        };
        assert_eq!(params.zone_id, "zone-a");
        reply_tx
            .send(Ok(PlayerState {
                zone_id: "zone-a".to_string(),
                music_id: Some(test_music_id("bootstrap-wake")),
                title: Some("Song bootstrap-wake".to_string()),
                artist: Some("Artist bootstrap-wake".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            }))
            .expect("bootstrap response should be accepted");

        runtime.block_on(async {
            timeout(Duration::from_millis(500), async {
                while calls.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("bootstrap result wake should arrive before timeout");
        });

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            bus.snapshot().last_sources,
            vec![DesktopWakeSource::DesktopMediaBootstrapResult]
        );
        let queued_events = world
            .get_non_send_mut::<DesktopMediaRuntime>()
            .expect("desktop media runtime")
            .drain_raw_events();
        assert!(matches!(
            queued_events.as_slice(),
            [DesktopMediaRawEvent::BootstrapResolved { resolved_zone_id: Some(zone_id), .. }]
                if zone_id == "zone-a"
        ));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_clears_session_when_authority_changes_to_no_zone() {
        let mut world = ready_world();
        publish_playback(&mut world, sample_playback("zone-a", "a"));
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Frozen { last_target: None },
                summaries: Vec::new(),
            });
        sync_shared_projection(&mut world);
        {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.dirty = true;
            sync_state.bootstrap_needed = true;
        }

        sync_desktop_media_from_cache(&mut world);

        let sync_state = world.resource::<DesktopMediaSyncState>();
        assert!(!sync_state.bootstrap_in_flight);
        assert!(sync_state.model.current_snapshot().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_bootstrap_prefers_effective_authority_zone_before_current_zone_lookup() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-b".to_string()),
                },
                summaries: Vec::new(),
            });
        sync_shared_projection(&mut world);
        let (ivk_tx, mut ivk_rx) = channel(4);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });
        {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.dirty = true;
            sync_state.bootstrap_needed = true;
        }

        sync_desktop_media_from_cache(&mut world);
        let first_invoke = runtime.block_on(async {
            timeout(Duration::from_millis(100), ivk_rx.recv())
                .await
                .expect("bootstrap invoke should arrive before timeout")
        });

        match first_invoke {
            Some(Ivk::GetPlayerState(_, params)) => assert_eq!(params.zone_id, "zone-b"),
            Some(other) => panic!("unexpected bootstrap invoke: {:?}", std::mem::discriminant(&other)),
            None => panic!("bootstrap invoke channel closed unexpectedly"),
        }
    }

    #[test]
    fn desktop_media_platform_commands_fail_closed_when_authority_has_no_zone() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("legacy-zone".to_string());
        crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
            facts.states_by_zone.insert(
                "legacy-zone".to_string(),
                PlayerState {
                    zone_id: "legacy-zone".to_string(),
                    playback_state: Some(PlaybackState::Paused),
                    ..Default::default()
                },
            );
        });
        sync_shared_projection(&mut world);
        let (ivk_tx, mut ivk_rx) = channel(4);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });

        handle_platform_event(&mut world, souvlaki::MediaControlEvent::Play);

        let result = runtime.block_on(async { timeout(Duration::from_millis(100), ivk_rx.recv()).await });
        assert!(
            result.is_err(),
            "pre-authority desktop media command should fail closed"
        );

        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Frozen { last_target: None },
                summaries: Vec::new(),
            });
        sync_shared_projection(&mut world);

        handle_platform_event(&mut world, souvlaki::MediaControlEvent::Play);

        let result = runtime.block_on(async { timeout(Duration::from_millis(100), ivk_rx.recv()).await });
        assert!(
            result.is_err(),
            "authority-cleared desktop media command should fail closed"
        );
    }

    #[test]
    fn desktop_media_legacy_fallback_zone_is_only_used_before_authority_revision_exists() {
        assert_eq!(
            resolve_desktop_media_fallback_zone("legacy-zone".to_string(), &ZoneControlAuthoritySnapshot::default()),
            None
        );

        assert_eq!(
            resolve_desktop_media_authority_zone_for_command(
                &ZoneControlAuthoritySnapshot::default(),
                &SystemMediaCommand::Play
            ),
            Err("authority_unestablished")
        );

        assert_eq!(
            resolve_desktop_media_fallback_zone(
                "legacy-zone".to_string(),
                &ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-b".to_string())
                    },
                    summaries: Vec::new(),
                }
            )
            .as_deref(),
            Some("zone-b")
        );

        assert_eq!(
            resolve_desktop_media_fallback_zone(
                "legacy-zone".to_string(),
                &ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Frozen { last_target: None },
                    summaries: Vec::new(),
                }
            ),
            None
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_clears_stale_session_when_zone_switch_has_no_authority_projection() {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let mut world = ready_world();
        publish_playback(&mut world, sample_playback("zone-a", "a"));
        world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-b".to_string());
        sync_shared_projection(&mut world);
        let (ivk_tx, _ivk_rx) = channel(1);
        let (_emt_tx, emt_rx) = unbounded_channel();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        });
        {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            sync_state.dirty = true;
            sync_state.bootstrap_needed = true;
        }

        sync_desktop_media_from_cache(&mut world);

        {
            let sync_state = world.resource::<DesktopMediaSyncState>();
            assert!(!sync_state.bootstrap_in_flight);
            assert!(sync_state.model.current_snapshot().is_none());
        }

        let runtime = world.get_non_send::<DesktopMediaRuntime>().unwrap();
        assert!(runtime.last_snapshot_for_test().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_plugin_retries_when_stale_bootstrap_none_arrives_after_zone_switch() {
        let mut world = ready_world();
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-b".to_string()),
                },
                summaries: Vec::new(),
            });
        world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-b".to_string());
        sync_shared_projection(&mut world);
        let stale_key = {
            let mut sync_state = world.resource_mut::<DesktopMediaSyncState>();
            let key = sync_state.model.begin_bootstrap();
            sync_state.bootstrap_in_flight = true;
            key
        };

        handle_bootstrap_result(&mut world, stale_key, Some("zone-a".to_string()), None);

        let sync_state = world.resource::<DesktopMediaSyncState>();
        assert!(!sync_state.bootstrap_in_flight);
        assert!(sync_state.bootstrap_needed);
        assert!(sync_state.dirty);
    }

    #[test]
    fn desktop_media_frozen_pause_is_blocked_even_with_last_zone() {
        let snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: Vec::new(),
        };

        assert_eq!(
            resolve_desktop_media_authority_zone_for_command(&snapshot, &SystemMediaCommand::Pause),
            Err("frozen_command_blocked")
        );
    }

    #[test]
    fn desktop_media_frozen_toggle_defers_action_to_zone_owner() {
        let snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: Vec::new(),
        };

        assert_eq!(
            resolve_desktop_media_authority_zone_for_command(&snapshot, &SystemMediaCommand::Toggle)
                .ok()
                .flatten()
                .as_deref(),
            Some("zone-a")
        );
    }

    // JUSTIFY(default/T0): these Windows cfg state tests are pure memory, perform no
    // IO/COM/sleep, and are fast and parallel-safe under nextest.
    #[cfg(target_os = "windows")]
    fn desktop_media_session_attempt_for_retry(generation: u64, zone_id: &str) -> MvpDesktopMediaAttemptKey {
        MvpDesktopMediaAttemptKey {
            control_authority_revision: generation,
            local_generation: generation,
            target: crate::zone_test_support::target(zone_id.to_string()),
            remote: None,
            authority_phase: AuthorityLifecyclePhase::Active,
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_full_read_refreshes_coalesce_to_one_serial_follow_up() {
        let attempt = desktop_media_session_attempt_for_retry(1, "zone-a");
        let mut retry = AttemptScopedFullReadRetry::new(attempt.clone());

        assert!(retry.request_refresh(&attempt));
        assert!(!retry.request_refresh(&attempt));
        assert!(!retry.request_refresh(&attempt));
        assert!(retry.resolve_success(&attempt));
        assert!(!retry.resolve_success(&attempt));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_missing_music_schedules_attempt_bound_retry_and_success_resets_it() {
        let attempt = desktop_media_session_attempt_for_retry(1, "zone-a");
        let mut retry = AttemptScopedFullReadRetry::new(attempt.clone());
        let now = std::time::Instant::now();
        assert!(retry.request_refresh(&attempt));

        let deadline = retry.resolve_failure(&attempt, now).expect("retry deadline");
        assert_eq!(deadline.stage, DesktopMediaRetryStage::FullRead);
        assert_eq!(deadline.attempt_key.as_ref(), Some(&attempt));
        assert_eq!(deadline.next_at.duration_since(now), std::time::Duration::from_secs(1));
        assert!(!retry.handle_deadline(&deadline, now));
        assert!(retry.handle_deadline(&deadline, deadline.next_at));
        let second = retry.resolve_failure(&attempt, deadline.next_at).expect("second retry");
        assert_eq!(
            second.next_at.duration_since(deadline.next_at),
            std::time::Duration::from_secs(5)
        );
        assert!(retry.handle_deadline(&second, second.next_at));
        let third = retry.resolve_failure(&attempt, second.next_at).expect("third retry");
        assert_eq!(
            third.next_at.duration_since(second.next_at),
            std::time::Duration::from_secs(30)
        );
        assert!(retry.handle_deadline(&third, third.next_at));
        assert!(!retry.resolve_success(&attempt));
        assert!(retry.scheduled_deadline().is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_new_attempt_launches_while_old_in_flight_and_rejects_old_events() {
        let attempt_a = desktop_media_session_attempt_for_retry(1, "zone-a");
        let attempt_b = desktop_media_session_attempt_for_retry(2, "zone-b");
        let mut retry = AttemptScopedFullReadRetry::new(attempt_a.clone());
        let now = std::time::Instant::now();
        assert!(retry.request_refresh(&attempt_a));
        let stale_deadline = retry.resolve_failure(&attempt_a, now).expect("A deadline");
        assert!(retry.request_refresh(&attempt_a));

        retry.begin_attempt(attempt_b.clone());
        assert!(retry.request_refresh(&attempt_b));
        assert!(!retry.resolve_success(&attempt_a));
        assert!(!retry.handle_deadline(&stale_deadline, stale_deadline.next_at));
        assert!(retry.active_request());
        assert_eq!(retry.attempt_key(), &attempt_b);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_bootstrap_missing_identity_stopped_applies_before_retry_decision() {
        let stopped_without_music = PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Stopped),
            music_id: None,
            ..Default::default()
        };
        let playing_without_music = PlayerState {
            playback_state: Some(PlaybackState::Playing),
            ..stopped_without_music.clone()
        };

        assert_eq!(
            desktop_media_full_read_decision(&stopped_without_music),
            DesktopMediaFullReadDecision::ApplyToBuilder
        );
        assert_eq!(
            desktop_media_full_read_decision(&playing_without_music),
            DesktopMediaFullReadDecision::RetryMissingIdentity
        );
    }

    // JUSTIFY(default/T2): these Windows-only cutover gates use a minimal Bevy App to
    // exercise the production schedule/resource boundary. They use an in-memory sink,
    // no COM/audio/network/real sleep, and are parallel-safe under nextest.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_authority_integration_windows_production_mode_is_guarded() {
        assert_eq!(
            self::runtime::desktop_media_production_dispatch_mode(),
            self::runtime::DesktopMediaDispatchMode::Guarded
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_authority_integration_frozen_none_clears_existing_desired_and_token() {
        let active = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        };
        let mut app = App::new();
        app.init_resource::<DesktopMediaSyncState>()
            .insert_resource(PlayerStateCache::default())
            .insert_non_send(DesktopMediaRuntime::ready_for_test())
            .add_systems(Update, sync_desktop_media_from_cache);
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&active);
        let update = {
            let mut sync = app.world_mut().resource_mut::<DesktopMediaSyncState>();
            sync.builder.begin_attempt(&active, AuthorityLifecyclePhase::Active);
            let attempt = sync.builder.attempt_key().cloned().expect("active attempt");
            sync.builder.apply_exact_full_read(
                &attempt,
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(1),
                    music_id: Some(test_music_id("authority-cutover")),
                    title: Some("Cutover title".to_string()),
                    artist: Some("Cutover artist".to_string()),
                    playback_state: Some(PlaybackState::Playing),
                    ..Default::default()
                },
            )
        };
        apply_builder_update(app.world_mut(), update);
        assert!(
            app.world()
                .get_non_send::<DesktopMediaRuntime>()
                .and_then(DesktopMediaRuntime::accepted_session_key)
                .is_some(),
            "the active session must establish the precondition token"
        );

        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 2,
                authority: ZoneControlAuthorityState::Frozen { last_target: None },
                summaries: Vec::new(),
            });
        {
            let mut sync = app.world_mut().resource_mut::<DesktopMediaSyncState>();
            sync.dirty = true;
            sync.bootstrap_needed = true;
        }
        app.update();

        let sync = app.world().resource::<DesktopMediaSyncState>();
        assert!(sync.builder.attempt_key().is_none());
        assert!(sync.builder.desired_snapshot().is_none());
        assert!(
            app.world()
                .get_non_send::<DesktopMediaRuntime>()
                .and_then(DesktopMediaRuntime::accepted_session_key)
                .is_none(),
            "Frozen(None) must revoke the accepted token before any callback can dispatch"
        );
        assert!(
            app.world()
                .get_non_send::<DesktopMediaRuntime>()
                .and_then(DesktopMediaRuntime::last_snapshot_for_test)
                .is_none(),
            "Frozen(None) must clear the platform desired snapshot"
        );
    }

    // JUSTIFY(default/T2): a minimal Bevy App exercises the real Windows observer ->
    // bootstrap -> full-read publication chain with an injected cover-availability result.
    // It performs no filesystem access, COM, network, audio, sleep, or global mutation.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_authority_integration_missing_remote_cover_matches_ready_session_only() {
        let authority = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 17,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-cover".to_string()),
            },
            summaries: Vec::new(),
        };
        let cover_hash = "cover-arrives-after-first-full-read";
        let cover_url = "file:///C:/fixture/cover-arrives-after-first-full-read.webp".to_string();
        let state = PlayerState {
            zone_id: "zone-cover".to_string(),
            control_authority_revision: Some(17),
            music_id: Some(test_music_id("late-cover")),
            title: Some("Late cover title".to_string()),
            artist: Some("Late cover artist".to_string()),
            cover_hash: Some(cover_hash.to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        };
        let mut app = App::new();
        app.init_resource::<DesktopMediaSyncState>()
            .insert_non_send(DesktopMediaRuntime::ready_for_test())
            .add_observer(on_remote_covers_downloaded);
        let initial = {
            let mut sync = app.world_mut().resource_mut::<DesktopMediaSyncState>();
            sync.builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
            let attempt = sync.builder.attempt_key().cloned().expect("cover attempt");
            let update =
                sync.builder
                    .apply_exact_full_read_with_cover_resolver_for_test(&attempt, state.clone(), |_| None);
            assert_eq!(sync.builder.ready_cover_hash(), Some(cover_hash));
            assert_eq!(
                sync.builder
                    .desired_snapshot()
                    .and_then(|snapshot| snapshot.cover_url.as_ref()),
                None
            );
            update
        };
        apply_builder_update(app.world_mut(), initial);
        {
            let mut sync = app.world_mut().resource_mut::<DesktopMediaSyncState>();
            sync.dirty = false;
            sync.bootstrap_needed = false;
        }

        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                cover_hashes: vec!["unrelated-cover".to_string()],
                ..Default::default()
            },
        ));
        assert!(!app.world().resource::<DesktopMediaSyncState>().dirty);
        assert!(!app.world().resource::<DesktopMediaSyncState>().bootstrap_needed);

        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                cover_hashes: vec![cover_hash.to_string()],
                ..Default::default()
            },
        ));
        assert!(app.world().resource::<DesktopMediaSyncState>().dirty);
        assert!(app.world().resource::<DesktopMediaSyncState>().bootstrap_needed);

        let refreshed = {
            let mut sync = app.world_mut().resource_mut::<DesktopMediaSyncState>();
            let attempt = sync.builder.attempt_key().cloned().expect("same cover attempt");
            let expected = cover_url.clone();
            sync.builder
                .apply_exact_full_read_with_cover_resolver_for_test(&attempt, state, move |_| Some(expected.clone()))
        };
        apply_builder_update(app.world_mut(), refreshed);
        assert_eq!(
            app.world()
                .get_non_send::<DesktopMediaRuntime>()
                .and_then(DesktopMediaRuntime::last_snapshot_for_test)
                .and_then(|snapshot| snapshot.cover_url.as_ref()),
            Some(&cover_url)
        );
    }

    // JUSTIFY(default/T1): a scoped TRACE subscriber captures in-memory fake-sink logs only;
    // no global subscriber, COM, filesystem access, network, audio, or real sleep is used.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_privacy_canary_redacts_publish_retry_clear_and_command_drop_at_all_levels() {
        const TITLE: &str = "PRIVATE_TITLE_CANARY_4E34";
        const ARTIST: &str = "PRIVATE_ARTIST_CANARY_6A91";
        const ALBUM: &str = "PRIVATE_ALBUM_CANARY_9C27";
        const URL: &str = "PRIVATE_URL_CANARY_D550";
        const PATH: &str = "PRIVATE_PATH_CANARY_F813";
        const ERROR: &str = "PRIVATE_WRAPPED_ERROR_CANARY_B742";

        let capture = PrivacyLogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(capture.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let command_id = Uuid::now_v7();

        tracing::dispatcher::with_default(&dispatch, || {
            let session_key = self::session::MvpDesktopMediaSessionKey {
                attempt_key: self::session::MvpDesktopMediaAttemptKey {
                    control_authority_revision: 41,
                    local_generation: 7,
                    target: crate::zone_test_support::target("zone-privacy-safe-summary".to_string()),
                    remote: None,
                    authority_phase: AuthorityLifecyclePhase::Active,
                },
                content_identity: self::session::DesktopMediaContentIdentity::Music(test_music_id(
                    "privacy-safe-summary",
                )),
                play_cursor: None,
                entry: None,
            };
            let desired = self::session::DesktopMediaDesiredSnapshot {
                session_key: session_key.clone(),
                metadata: self::runtime::DesktopMediaBaseMetadata {
                    title: TITLE.to_string(),
                    artist: ARTIST.to_string(),
                    album: Some(ALBUM.to_string()),
                    duration_ms: Some(180_000),
                },
                playback: self::runtime::DesktopMediaPlaybackFields {
                    playback_state: PlaybackState::Playing,
                    progress_held: false,
                    position_ms: Some(42_000),
                },
                cover_url: Some(format!("file:///C:/{PATH}/{URL}.webp")),
            };
            let mut runtime = DesktopMediaRuntime::privacy_canary_for_test(ERROR.to_string());
            runtime
                .publish_desired_snapshot(&desired)
                .expect("fake publication failures stay retryable");
            let retry = runtime
                .take_retry_deadlines_to_schedule()
                .into_iter()
                .next()
                .expect("publication retry");
            runtime.handle_retry_deadline_for_test(retry.clone(), retry.next_at);
            let _ = runtime.clear_if_needed();

            let mut world = World::default();
            world.insert_non_send(runtime);
            handle_guarded_platform_envelope(
                &mut world,
                MvpDesktopMediaCommandEnvelope {
                    command_id,
                    session_key,
                    command: SystemMediaCommand::Play,
                },
            );
        });

        let logs = String::from_utf8(capture.0.lock().expect("privacy log capture lock").clone())
            .expect("UTF-8 tracing output");
        for secret in [TITLE, ARTIST, ALBUM, URL, PATH, ERROR] {
            assert!(!logs.contains(secret), "private canary leaked: {secret}");
        }
        assert!(
            logs.matches("platform_metadata_failed").count() >= 2,
            "publish and retry must be captured"
        );
        assert!(logs.contains("platform_clear_failed"));
        assert!(logs.contains("stale_session"));
        assert!(logs.contains(&command_id.to_string()));
    }
}

fn request_unknown_desktop_artwork(world: &mut World) {
    let target = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .and_then(|projection| projection.snapshot())
        .filter(|state| state.cover_hash.as_deref().is_none_or(str::is_empty))
        .and_then(|state| state.music_id.clone());
    let source = PlaybackMediaSource::from_world(world);
    let target = target.map(|music| (source, music));
    if world.resource::<DesktopMediaSyncState>().auxiliary_target == target {
        return;
    }
    world.resource_mut::<DesktopMediaSyncState>().auxiliary_target = target.clone();
    let Some((source, music_id)) = target else {
        return;
    };
    let Some(ctx) = world.get_resource::<ResourceClientCtx>() else {
        return;
    };
    let sender = ctx.invoke_sender.clone();
    ctx.rt.spawn(async move {
        if let Err(error) = source.ensure_cover(&sender, String::new(), Some(music_id)).await {
            tracing::debug!(%error, "desktop artwork request ended");
        }
    });
}
