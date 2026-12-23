#[cfg(target_os = "windows")]
use crate::plugin::desktop_media::session::DesktopMediaContentIdentity;
use bevy::{app::Update, prelude::*};
use lianyin_share::structs::player_state::PlaybackBackgroundIdentity;
use lianyin_share::structs::{
    music::MusicId,
    player_state::{PlaybackPosition, PlaybackState, PrecisePlaybackProgress},
    query::PlayCursor,
    zone_control::ZoneTarget,
};

use crate::ui::{
    playback_projection::current_zone::CurrentZonePlaybackProjection, player_state_cache::PlayerStateCache,
};

const FOREGROUND_RESUME_DELTA_SECONDS: f64 = 2.0;
const LOCAL_SEEK_OPTIMISTIC_TIMEOUT_SECONDS: f64 = 3.0;
const NORMAL_PLAYBACK_RATE: f64 = 1.0;
const AUTHORITY_CONTINUITY_TOLERANCE_MS: u64 = 1_500;

#[derive(SystemSet, Debug, Hash, PartialEq, Eq, Clone, Copy)]
pub enum PlaybackDisplayClockSet {
    Ingest,
    Refresh,
    Consumers,
}

pub struct PlaybackDisplayClockPlugin;

/// A visible progress bar needs smooth clock samples. Kept pages and the mobile
/// mini-player do not declare this demand merely because audio is playing.
#[derive(Component, Default)]
pub(crate) struct PlaybackProgressDisplay;

fn request_visible_progress_updates(
    clock: Res<PlaybackDisplayClock>,
    displays: Query<(&ComputedNode, &InheritedVisibility), With<PlaybackProgressDisplay>>,
    mut demand: ResMut<ui_widget::UiUpdateDemand>,
) {
    if !clock.awaiting_calibration
        && clock.anchor.as_ref().is_some_and(|anchor| {
            anchor.playback_state == PlaybackState::Playing && anchor.rate > 0.0 && anchor.total_ms > 0
        })
        && displays
            .iter()
            .any(|(node, visibility)| visibility.get() && node.size().min_element() > 0.0)
    {
        demand.update_every(std::time::Duration::from_secs_f32(1.0 / 30.0));
    }
}

impl Plugin for PlaybackDisplayClockPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PlaybackDisplayClock>()
            .init_resource::<ui_widget::UiUpdateDemand>()
            .configure_sets(
                Update,
                (
                    PlaybackDisplayClockSet::Ingest,
                    PlaybackDisplayClockSet::Refresh,
                    PlaybackDisplayClockSet::Consumers,
                )
                    .chain(),
            )
            .add_systems(
                Update,
                refresh_playback_display_clock.in_set(PlaybackDisplayClockSet::Refresh),
            )
            .add_systems(
                PostUpdate,
                request_visible_progress_updates
                    .after(bevy::ui::UiSystems::Layout)
                    .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            );
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionContext {
    pub zone_id: String,
    pub position_ms: u64,
    pub total_ms: u64,
    pub playback_state: PlaybackState,
    pub rate: f64,
    pub anchor_started_at_seconds: f64,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopMediaClockBindingKey {
    pub control_authority_revision: u64,
    pub local_generation: u64,
    pub target: ZoneTarget,
    pub content_identity: DesktopMediaContentIdentity,
    pub precise_execution_id: Option<uuid::Uuid>,
    pub play_cursor: Option<PlayCursor>,
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopMediaPositionContext {
    pub control_authority_revision: u64,
    pub local_generation: u64,
    pub target: ZoneTarget,
    pub content_identity: DesktopMediaContentIdentity,
    pub play_cursor: Option<PlayCursor>,
    pub position_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackDisplayAnchorReason {
    Authority,
    LocalSeekOptimistic,
    ExternalPlatformSeek,
    IdentityChange,
    Stop,
    Error,
    ForegroundResumeAwaitingCalibration,
}

#[derive(Debug, Clone)]
pub struct PlaybackDisplayAnchor {
    zone_id: String,
    play_cursor: Option<PlayCursor>,
    music_id: Option<MusicId>,
    background: Option<PlaybackBackgroundIdentity>,
    position_anchor_ms: u64,
    total_ms: u64,
    buffer_fill: f32,
    anchor_started_at_seconds: f64,
    playback_state: PlaybackState,
    rate: f64,
    reason: PlaybackDisplayAnchorReason,
    local_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthorityPositionKey {
    target: ZoneTarget,
    host_runtime_epoch: Option<uuid::Uuid>,
    transport_available: bool,
    zone_id: String,
    control_authority_revision: Option<u64>,
    playback_entry_revision: Option<u64>,
    play_cursor: Option<PlayCursor>,
    music_id: Option<MusicId>,
    background: Option<PlaybackBackgroundIdentity>,
    position_ms: u64,
    total_ms: u64,
    playback_state: PlaybackState,
    precise_progress: Option<PrecisePlaybackProgress>,
}

struct AuthorityPositionSnapshot {
    key: AuthorityPositionKey,
    buffer_fill: f32,
}

impl AuthorityPositionKey {
    fn same_identity(&self, other: &Self) -> bool {
        self.target == other.target
            && self.host_runtime_epoch == other.host_runtime_epoch
            && self.control_authority_revision == other.control_authority_revision
            && self.playback_entry_revision == other.playback_entry_revision
            && self.play_cursor == other.play_cursor
            && self.music_id == other.music_id
            && self.background == other.background
    }
}

#[derive(Resource, Default, Debug, Clone)]
pub struct PlaybackDisplayClock {
    anchor: Option<PlaybackDisplayAnchor>,
    authority_anchor: Option<PlaybackDisplayAnchor>,
    cached_position: Option<PlaybackPosition>,
    last_authority_key: Option<AuthorityPositionKey>,
    awaiting_calibration: bool,
    baseline_calibration_pending: bool,
    local_anchor_seq: u64,
    local_shadowed_authority_key: Option<AuthorityPositionKey>,
    local_optimistic_deadline_seconds: Option<f64>,
    last_anchor_reason: Option<PlaybackDisplayAnchorReason>,
    #[cfg(target_os = "windows")]
    desktop_media_binding: Option<DesktopMediaClockBindingKey>,
}

impl PlaybackDisplayClock {
    pub(crate) fn confirm_baseline_install(&mut self) {
        self.baseline_calibration_pending = true;
    }
    pub fn cached_effective_position(&self) -> Option<PlaybackPosition> {
        self.cached_position.clone()
    }

    pub(crate) fn position_context_for_target(
        &self,
        target: &ZoneTarget,
        background: Option<&PlaybackBackgroundIdentity>,
    ) -> Option<PositionContext> {
        let key = self.last_authority_key.as_ref()?;
        if &key.target != target
            || key.background.as_ref().unwrap_or(&PlaybackBackgroundIdentity::Queue)
                != background.unwrap_or(&PlaybackBackgroundIdentity::Queue)
        {
            return None;
        }
        self.position_context()
            .filter(|context| context.zone_id == target.zone_id)
    }

    pub fn position_context(&self) -> Option<PositionContext> {
        let anchor = self.anchor.as_ref()?;
        let position = self.cached_position.as_ref()?;

        Some(PositionContext {
            zone_id: anchor.zone_id.clone(),
            position_ms: position.current_ms,
            total_ms: position.total_ms,
            playback_state: anchor.playback_state,
            rate: anchor.rate,
            anchor_started_at_seconds: anchor.anchor_started_at_seconds,
        })
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn bind_desktop_media_session(&mut self, key: DesktopMediaClockBindingKey) -> bool {
        if !self.desktop_binding_matches_authority(&key) {
            return false;
        }
        self.desktop_media_binding = Some(key);
        true
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn clear_desktop_media_session_binding(&mut self) {
        self.desktop_media_binding = None;
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn desktop_media_position_context(&self) -> Option<DesktopMediaPositionContext> {
        let binding = self.desktop_media_binding.as_ref()?;
        if !self.desktop_binding_matches_authority(binding) {
            return None;
        }
        let position = self.cached_position.as_ref()?;
        Some(DesktopMediaPositionContext {
            control_authority_revision: binding.control_authority_revision,
            local_generation: binding.local_generation,
            target: binding.target.clone(),
            content_identity: binding.content_identity.clone(),
            play_cursor: binding.play_cursor.clone(),
            position_ms: position.current_ms,
            total_ms: position.total_ms,
        })
    }

    pub fn zone_id(&self) -> Option<&str> {
        self.anchor.as_ref().map(|anchor| anchor.zone_id.as_str())
    }

    pub(crate) fn precise_execution_id(&self) -> Option<uuid::Uuid> {
        self.last_authority_key
            .as_ref()?
            .precise_progress
            .map(|progress| progress.execution_id)
    }

    pub(crate) fn matches_projection(&self, projection: &CurrentZonePlaybackProjection) -> bool {
        self.last_authority_key.as_ref().is_some_and(|key| {
            projection.target() == Some(&key.target)
                && key.host_runtime_epoch == projection.host_runtime_epoch()
                && projection.snapshot().is_some_and(|state| {
                    key.playback_entry_revision == state.playback_entry_revision
                        && key.music_id == state.music_id
                        && key.play_cursor == state.play_cursor
                        && key.background.as_ref() == state.playback_source.as_ref().map(|source| &source.background)
                        && self.precise_execution_id() == state.precise_progress.map(|progress| progress.execution_id)
                })
        })
    }

    pub fn awaiting_calibration(&self) -> bool {
        self.awaiting_calibration
    }

    pub fn local_anchor_seq(&self) -> u64 {
        self.anchor
            .as_ref()
            .map(|anchor| anchor.local_seq)
            .unwrap_or(self.local_anchor_seq)
    }

    pub fn last_anchor_reason(&self) -> Option<PlaybackDisplayAnchorReason> {
        self.last_anchor_reason
    }

    pub fn set_local_seek_optimistic(
        &mut self,
        zone_id: &str,
        position_ms: u64,
        total_ms: u64,
        _playback_state: Option<PlaybackState>,
        now_seconds: f64,
    ) -> u64 {
        self.local_anchor_seq = self.local_anchor_seq.saturating_add(1);
        let buffer_fill = self
            .anchor
            .as_ref()
            .map(|anchor| anchor.buffer_fill)
            .unwrap_or_default();
        let anchor = PlaybackDisplayAnchor {
            zone_id: zone_id.to_string(),
            play_cursor: self.anchor.as_ref().and_then(|anchor| anchor.play_cursor.clone()),
            music_id: self.anchor.as_ref().and_then(|anchor| anchor.music_id.clone()),
            background: self.anchor.as_ref().and_then(|anchor| anchor.background.clone()),
            position_anchor_ms: position_ms,
            total_ms,
            buffer_fill,
            anchor_started_at_seconds: now_seconds,
            playback_state: PlaybackState::Buffering,
            rate: NORMAL_PLAYBACK_RATE,
            reason: PlaybackDisplayAnchorReason::LocalSeekOptimistic,
            local_seq: self.local_anchor_seq,
        };

        self.anchor = Some(anchor);
        self.awaiting_calibration = false;
        self.local_shadowed_authority_key = self.last_authority_key.clone();
        // The grace period protects state delivery after the request returns.
        // While the request is pending, the previous position is still stale.
        self.local_optimistic_deadline_seconds = None;
        self.last_anchor_reason = Some(PlaybackDisplayAnchorReason::LocalSeekOptimistic);
        self.recompute_cached_position(now_seconds);
        self.local_anchor_seq
    }

    pub(super) fn finish_local_seek_request(&mut self, local_seq: u64, rejected: bool, now_seconds: f64) -> bool {
        if self.anchor.as_ref().is_none_or(|anchor| {
            anchor.reason != PlaybackDisplayAnchorReason::LocalSeekOptimistic || anchor.local_seq != local_seq
        }) {
            return false;
        }
        if rejected {
            self.restore_authority_anchor(now_seconds);
        } else {
            self.local_optimistic_deadline_seconds = Some(now_seconds + LOCAL_SEEK_OPTIMISTIC_TIMEOUT_SECONDS);
        }
        true
    }

    pub(crate) fn refresh_from_projection_at(
        &mut self,
        projection: &CurrentZonePlaybackProjection,
        control_authority_revision: Option<u64>,
        now_seconds: f64,
        delta_seconds: f64,
    ) {
        let baseline_calibrated = std::mem::take(&mut self.baseline_calibration_pending);
        let Some(authority) = AuthorityPositionSnapshot::from_projection(projection, control_authority_revision) else {
            self.clear_display_clock();
            return;
        };

        #[cfg(target_os = "windows")]
        if self
            .desktop_media_binding
            .as_ref()
            .is_some_and(|binding| !desktop_binding_matches_key(binding, &authority.key))
            || self.last_authority_key.as_ref().is_some_and(|previous| {
                previous.target != authority.key.target
                    || previous.host_runtime_epoch != authority.key.host_runtime_epoch
            })
        {
            self.desktop_media_binding = None;
        }

        let authority_key_changed = self
            .last_authority_key
            .as_ref()
            .is_none_or(|last_key| last_key != &authority.key);

        if self.should_hold_local_optimistic_anchor(&authority.key, now_seconds) {
            if authority.key.playback_state == PlaybackState::Buffering
                && let Some(deadline) = self.local_optimistic_deadline_seconds.as_mut()
            {
                *deadline = now_seconds + LOCAL_SEEK_OPTIMISTIC_TIMEOUT_SECONDS;
            }
            self.recompute_cached_position(now_seconds);
            return;
        }

        if baseline_calibrated {
            self.apply_authority_snapshot(authority, now_seconds);
            return;
        }

        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| anchor.reason == PlaybackDisplayAnchorReason::LocalSeekOptimistic)
        {
            if authority_key_changed {
                self.apply_authority_snapshot(authority, now_seconds);
            } else {
                self.restore_authority_anchor(now_seconds);
            }
            return;
        }

        if self.should_enter_awaiting_calibration(delta_seconds, authority_key_changed) {
            self.awaiting_calibration = true;
            self.last_anchor_reason = Some(PlaybackDisplayAnchorReason::ForegroundResumeAwaitingCalibration);
            return;
        }

        if authority_key_changed {
            self.apply_authority_snapshot(authority, now_seconds);
            return;
        }

        if self.awaiting_calibration {
            return;
        }

        if self.anchor.is_none() {
            self.apply_authority_snapshot(authority, now_seconds);
            return;
        }

        self.recompute_cached_position(now_seconds);
    }

    fn should_hold_local_optimistic_anchor(&self, authority_key: &AuthorityPositionKey, now_seconds: f64) -> bool {
        let Some(anchor) = self.anchor.as_ref() else {
            return false;
        };
        if anchor.reason != PlaybackDisplayAnchorReason::LocalSeekOptimistic {
            return false;
        }
        let Some(shadowed) = self.local_shadowed_authority_key.as_ref() else {
            return false;
        };
        if !shadowed.same_identity(authority_key)
            || !authority_key.transport_available
            || matches!(
                authority_key.playback_state,
                PlaybackState::Stopped | PlaybackState::Error
            )
        {
            return false;
        }
        if authority_key.precise_progress.is_some_and(|next| {
            shadowed.precise_progress.map(|previous| previous.execution_id) != Some(next.execution_id)
        }) {
            return false;
        }
        // Buffering is an explicit pending transition, not a seek acknowledgement.
        // Its position (and a last in-flight Playing tick) may still precede the seek.
        if authority_key.playback_state == PlaybackState::Buffering {
            return true;
        }
        if self
            .local_optimistic_deadline_seconds
            .is_some_and(|deadline| now_seconds > deadline)
        {
            return false;
        }
        shadowed == authority_key
            || authority_key.position_ms.abs_diff(anchor.position_anchor_ms) > AUTHORITY_CONTINUITY_TOLERANCE_MS
    }

    fn should_enter_awaiting_calibration(&self, delta_seconds: f64, authority_key_changed: bool) -> bool {
        delta_seconds > FOREGROUND_RESUME_DELTA_SECONDS
            && !authority_key_changed
            && self.anchor.as_ref().is_some_and(|anchor| {
                anchor.reason != PlaybackDisplayAnchorReason::LocalSeekOptimistic
                    && anchor.playback_state == PlaybackState::Playing
            })
    }

    fn apply_authority_snapshot(&mut self, authority: AuthorityPositionSnapshot, now_seconds: f64) {
        let reason = self.authority_anchor_reason(&authority.key, now_seconds);
        // A normal delayed progress tick calibrates the clock without undoing
        // already displayed progress. Real seeks, identity changes and resumes
        // still take the authoritative position immediately.
        let display_position = self
            .anchor
            .as_ref()
            .filter(|anchor| {
                reason == PlaybackDisplayAnchorReason::Authority
                    && !self.awaiting_calibration
                    && anchor.reason != PlaybackDisplayAnchorReason::LocalSeekOptimistic
                    && anchor.playback_state == PlaybackState::Playing
                    && anchor.rate > 0.0
                    && authority.key.playback_state == PlaybackState::Playing
                    && authority.key.transport_available
                    && authority.key.precise_progress.is_none_or(|progress| progress.advancing)
            })
            .map(|anchor| position_from_anchor(anchor, false, now_seconds))
            .filter(|current| current.abs_diff(authority.key.position_ms) <= AUTHORITY_CONTINUITY_TOLERANCE_MS)
            .map_or(authority.key.position_ms, |current| {
                current.max(authority.key.position_ms)
            });
        let authority_anchor = PlaybackDisplayAnchor {
            zone_id: authority.key.zone_id.clone(),
            play_cursor: authority.key.play_cursor.clone(),
            music_id: authority.key.music_id.clone(),
            background: authority.key.background.clone(),
            position_anchor_ms: authority.key.position_ms,
            total_ms: authority.key.total_ms,
            buffer_fill: authority.buffer_fill,
            anchor_started_at_seconds: now_seconds,
            playback_state: authority.key.playback_state,
            rate: if authority.key.transport_available
                && authority.key.precise_progress.is_none_or(|progress| progress.advancing)
            {
                NORMAL_PLAYBACK_RATE
            } else {
                0.0
            },
            reason,
            local_seq: self.local_anchor_seq,
        };

        self.authority_anchor = Some(authority_anchor.clone());
        self.anchor = Some(PlaybackDisplayAnchor {
            position_anchor_ms: display_position,
            ..authority_anchor
        });
        self.cached_position = None;
        self.last_authority_key = Some(authority.key);
        self.awaiting_calibration = false;
        self.local_shadowed_authority_key = None;
        self.local_optimistic_deadline_seconds = None;
        self.last_anchor_reason = Some(reason);
        self.recompute_cached_position(now_seconds);
    }

    fn restore_authority_anchor(&mut self, now_seconds: f64) {
        let Some(mut authority_anchor) = self.authority_anchor.clone() else {
            self.recompute_cached_position(now_seconds);
            return;
        };

        authority_anchor.reason = PlaybackDisplayAnchorReason::Authority;
        self.anchor = Some(authority_anchor);
        self.awaiting_calibration = false;
        self.local_shadowed_authority_key = None;
        self.local_optimistic_deadline_seconds = None;
        self.last_anchor_reason = Some(PlaybackDisplayAnchorReason::Authority);
        self.recompute_cached_position(now_seconds);
    }

    fn authority_anchor_reason(
        &self,
        next_key: &AuthorityPositionKey,
        now_seconds: f64,
    ) -> PlaybackDisplayAnchorReason {
        match next_key.playback_state {
            PlaybackState::Stopped => return PlaybackDisplayAnchorReason::Stop,
            PlaybackState::Error => return PlaybackDisplayAnchorReason::Error,
            PlaybackState::Playing | PlaybackState::Pausing | PlaybackState::Paused | PlaybackState::Buffering => {}
        }

        let Some(last_key) = self.last_authority_key.as_ref() else {
            return PlaybackDisplayAnchorReason::Authority;
        };

        if !last_key.same_identity(next_key)
            || last_key.precise_progress.map(|progress| progress.execution_id)
                != next_key.precise_progress.map(|progress| progress.execution_id)
        {
            return PlaybackDisplayAnchorReason::IdentityChange;
        }

        if last_key.position_ms != next_key.position_ms && !self.authority_position_is_continuous(next_key, now_seconds)
        {
            return PlaybackDisplayAnchorReason::ExternalPlatformSeek;
        }

        PlaybackDisplayAnchorReason::Authority
    }

    fn authority_position_is_continuous(&self, next_key: &AuthorityPositionKey, now_seconds: f64) -> bool {
        let Some(anchor) = self.authority_anchor.as_ref() else {
            return false;
        };
        if anchor.playback_state != PlaybackState::Playing {
            return false;
        }
        let expected_ms = position_from_anchor(anchor, false, now_seconds);
        expected_ms.abs_diff(next_key.position_ms) <= AUTHORITY_CONTINUITY_TOLERANCE_MS
    }

    fn recompute_cached_position(&mut self, now_seconds: f64) {
        let Some(anchor) = self.anchor.as_ref() else {
            self.cached_position = None;
            return;
        };

        let current_ms = position_from_anchor(anchor, self.awaiting_calibration, now_seconds);

        self.cached_position = Some(PlaybackPosition {
            current_ms,
            total_ms: anchor.total_ms,
            buffer_fill: anchor.buffer_fill,
        });
    }

    fn clear_display_clock(&mut self) {
        self.anchor = None;
        self.authority_anchor = None;
        self.cached_position = None;
        self.last_authority_key = None;
        self.awaiting_calibration = false;
        self.local_shadowed_authority_key = None;
        self.local_optimistic_deadline_seconds = None;
        self.last_anchor_reason = None;
        #[cfg(target_os = "windows")]
        {
            self.desktop_media_binding = None;
        }
    }

    #[cfg(target_os = "windows")]
    fn desktop_binding_matches_authority(&self, binding: &DesktopMediaClockBindingKey) -> bool {
        let authority_matches = self
            .last_authority_key
            .as_ref()
            .is_some_and(|authority| desktop_binding_matches_key(binding, authority));
        let anchor_matches = self.anchor.as_ref().is_some_and(|anchor| {
            anchor.zone_id == binding.target.zone_id
                && desktop_content_matches(
                    &binding.content_identity,
                    anchor.music_id.as_ref(),
                    anchor.background.as_ref(),
                )
                && anchor.play_cursor == binding.play_cursor
        });
        authority_matches && anchor_matches
    }
}

#[cfg(target_os = "windows")]
fn desktop_content_matches(
    identity: &DesktopMediaContentIdentity,
    music_id: Option<&MusicId>,
    background: Option<&PlaybackBackgroundIdentity>,
) -> bool {
    match identity {
        DesktopMediaContentIdentity::Music(id) => {
            music_id == Some(id) && background.is_none_or(|source| *source == PlaybackBackgroundIdentity::Queue)
        }
        DesktopMediaContentIdentity::Input(id) => {
            matches!(background, Some(PlaybackBackgroundIdentity::Input { id: current }) if current == id)
        }
    }
}

#[cfg(target_os = "windows")]
fn desktop_binding_matches_key(binding: &DesktopMediaClockBindingKey, authority: &AuthorityPositionKey) -> bool {
    authority.transport_available
        && authority.control_authority_revision == Some(binding.control_authority_revision)
        && authority.target == binding.target
        && desktop_content_matches(
            &binding.content_identity,
            authority.music_id.as_ref(),
            authority.background.as_ref(),
        )
        && authority.precise_progress.map(|progress| progress.execution_id) == binding.precise_execution_id
        && authority.play_cursor == binding.play_cursor
}

fn position_from_anchor(anchor: &PlaybackDisplayAnchor, awaiting_calibration: bool, now_seconds: f64) -> u64 {
    let current_ms = if anchor.playback_state == PlaybackState::Playing && !awaiting_calibration {
        let elapsed_ms =
            ((now_seconds - anchor.anchor_started_at_seconds).max(0.0) * 1000.0 * anchor.rate).round() as u64;
        anchor.position_anchor_ms.saturating_add(elapsed_ms)
    } else {
        anchor.position_anchor_ms
    };

    if anchor.total_ms > 0 {
        current_ms.min(anchor.total_ms)
    } else {
        current_ms
    }
}

impl AuthorityPositionSnapshot {
    fn from_projection(
        projection: &CurrentZonePlaybackProjection,
        control_authority_revision: Option<u64>,
    ) -> Option<Self> {
        let snapshot = projection.snapshot()?;
        let position = snapshot.playback_position.as_ref()?;
        let zone_id = projection
            .zone_id()
            .filter(|zone_id| !zone_id.is_empty())
            .map(str::to_string)
            .or_else(|| (!snapshot.zone_id.is_empty()).then(|| snapshot.zone_id.clone()))?;

        Some(Self {
            key: AuthorityPositionKey {
                target: projection.target()?.clone(),
                host_runtime_epoch: projection.host_runtime_epoch(),
                transport_available: projection.transport_available(),
                zone_id,
                control_authority_revision,
                playback_entry_revision: snapshot.playback_entry_revision,
                play_cursor: snapshot.play_cursor.clone(),
                music_id: snapshot.music_id.clone(),
                background: snapshot
                    .playback_source
                    .as_ref()
                    .map(|source| source.background.clone()),
                position_ms: position.current_ms,
                total_ms: position.total_ms,
                playback_state: snapshot.playback_state.unwrap_or(PlaybackState::Stopped),
                precise_progress: snapshot.precise_progress,
            },
            buffer_fill: position.buffer_fill,
        })
    }
}

fn refresh_playback_display_clock(
    time: Res<Time<Real>>,
    projection: Res<CurrentZonePlaybackProjection>,
    cache: Res<PlayerStateCache>,
    mut clock: ResMut<PlaybackDisplayClock>,
) {
    let control_authority_revision = cache
        .control_authority_snapshot
        .as_ref()
        .map(|snapshot| snapshot.control_authority_revision);
    clock.refresh_from_projection_at(
        &projection,
        control_authority_revision,
        time.elapsed().as_secs_f64(),
        time.delta().as_secs_f64(),
    );
}

#[cfg(test)]
mod tests {
    // T1: the real display clock and displayed geometry decide cadence. Hidden
    // keepalive progress must not keep the application at its sampling rate.
    #[test]
    fn smooth_progress_updates_require_a_visible_playing_display() {
        use super::*;
        let mut world = World::new();
        let mut clock = PlaybackDisplayClock::default();
        clock.refresh_from_projection_at(
            &projection("clock-zone", PlaybackState::Playing, Some(position(1000, 180_000))),
            Some(1),
            0.0,
            0.016,
        );
        world.insert_resource(clock);
        world.init_resource::<ui_widget::UiUpdateDemand>();
        let display = world
            .spawn((
                PlaybackProgressDisplay,
                ComputedNode {
                    size: Vec2::new(200.0, 20.0),
                    ..default()
                },
                InheritedVisibility::VISIBLE,
            ))
            .id();
        world.run_system_cached(request_visible_progress_updates).unwrap();
        assert_eq!(
            world.resource::<ui_widget::UiUpdateDemand>().interval(),
            Some(std::time::Duration::from_secs_f32(1.0 / 30.0))
        );
        world.insert_resource(ui_widget::UiUpdateDemand::default());
        world.entity_mut(display).insert(InheritedVisibility::HIDDEN);
        world.run_system_cached(request_visible_progress_updates).unwrap();
        assert_eq!(world.resource::<ui_widget::UiUpdateDemand>().interval(), None);
        world.entity_mut(display).insert(InheritedVisibility::VISIBLE);
        world.resource_mut::<PlaybackDisplayClock>().refresh_from_projection_at(
            &projection("clock-zone", PlaybackState::Paused, Some(position(1000, 180_000))),
            Some(1),
            1.0,
            0.016,
        );
        world.run_system_cached(request_visible_progress_updates).unwrap();
        assert_eq!(world.resource::<ui_widget::UiUpdateDemand>().interval(), None);
    }
    use lianyin_share::structs::{
        music::MusicId,
        player_state::{
            PlaybackPosition, PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
            ZoneInfo,
        },
    };

    #[cfg(target_os = "windows")]
    use super::{DesktopMediaClockBindingKey, DesktopMediaContentIdentity, PlaybackBackgroundIdentity};
    use crate::ui::{
        playback_display_clock::{PlaybackDisplayAnchorReason, PlaybackDisplayClock},
        playback_projection::current_zone::project_current_zone_playback,
        player_state_cache::PlayerStateCache,
    };

    fn position(current_ms: u64, total_ms: u64) -> PlaybackPosition {
        PlaybackPosition {
            current_ms,
            total_ms,
            buffer_fill: 0.0,
        }
    }

    fn zone_info(zone_id: &str, playback_state: PlaybackState) -> ZoneInfo {
        ZoneInfo {
            id: zone_id.to_string(),
            name: format!("Zone {zone_id}"),
            playback_state,
            current_track: None,
            volume: 0.5,
            devices: Vec::new(),
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    fn projection(
        zone_id: &str,
        playback_state: PlaybackState,
        playback_position: Option<PlaybackPosition>,
    ) -> crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection {
        projection_with_progress(zone_id, playback_state, playback_position, None)
    }

    fn projection_with_progress(
        zone_id: &str,
        playback_state: PlaybackState,
        playback_position: Option<PlaybackPosition>,
        precise_progress: Option<super::PrecisePlaybackProgress>,
    ) -> crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&zone_info(zone_id, playback_state));
        cache.apply_player_state_change(&PlayerState {
            zone_id: zone_id.to_string(),
            control_authority_revision: Some(1),
            playback_state: Some(playback_state),
            playback_position,
            precise_progress,
            music_id: Some(MusicId::default()),
            ..Default::default()
        });
        project_current_zone_playback(&cache)
    }

    #[test]
    fn precise_display_clock_restarts_on_new_execution_and_advances_at_unchanged_position() {
        let mut clock = PlaybackDisplayClock::default();
        let sample = |execution, advancing, ms| {
            projection_with_progress(
                "zone-a",
                PlaybackState::Playing,
                Some(position(ms, 10_000)),
                Some(super::PrecisePlaybackProgress {
                    execution_id: uuid::Uuid::from_u128(execution),
                    advancing,
                }),
            )
        };
        clock.refresh_from_projection_at(&sample(1, true, 4_500), Some(1), 1.0, 0.01);
        let held = sample(2, false, 4_000);
        clock.refresh_from_projection_at(&held, Some(1), 1.5, 0.01);
        clock.refresh_from_projection_at(&held, Some(1), 2.0, 0.01);
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 4_000);
        let advancing = sample(2, true, 4_000);
        clock.refresh_from_projection_at(&advancing, Some(1), 2.1, 0.01);
        clock.refresh_from_projection_at(&advancing, Some(1), 2.35, 0.01);
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 4_250);
    }

    #[test]
    fn playback_display_clock_system_uses_real_time_across_background_updates() {
        use bevy::{ecs::system::RunSystemOnce, prelude::*};
        use std::time::Duration;

        // T1: exercise the production system adapter; injected scalar clock tests
        // cannot detect accidentally selecting Bevy's clamped virtual time.
        let mut world = World::new();
        world.insert_resource(Time::<Real>::default());
        world.insert_resource(Time::<()>::default());
        world.insert_resource(PlayerStateCache::default());
        world.insert_resource(PlaybackDisplayClock::default());
        world.insert_resource(projection(
            "zone-a",
            PlaybackState::Playing,
            Some(position(1_000, 60_000)),
        ));
        world.run_system_once(super::refresh_playback_display_clock).unwrap();

        world.resource_mut::<Time<Real>>().advance_by(Duration::from_secs(1));
        world.resource_mut::<Time>().advance_by(Duration::from_millis(250));
        world.run_system_once(super::refresh_playback_display_clock).unwrap();
        assert_eq!(
            world
                .resource::<PlaybackDisplayClock>()
                .cached_effective_position()
                .unwrap()
                .current_ms,
            2_000,
        );

        world.resource_mut::<Time<Real>>().advance_by(Duration::from_secs(5));
        world.resource_mut::<Time>().advance_by(Duration::from_millis(250));
        world.run_system_once(super::refresh_playback_display_clock).unwrap();
        assert!(world.resource::<PlaybackDisplayClock>().awaiting_calibration());

        world.insert_resource(projection(
            "zone-a",
            PlaybackState::Playing,
            Some(position(7_000, 60_000)),
        ));
        world.run_system_once(super::refresh_playback_display_clock).unwrap();
        let clock = world.resource::<PlaybackDisplayClock>();
        assert!(!clock.awaiting_calibration());
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 7_000);
    }

    #[test]
    fn playback_display_clock_playing_advances_from_authority_anchor() {
        let mut clock = PlaybackDisplayClock::default();
        let projection = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&projection, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&projection, Some(1), 11.5, 0.016);

        let current_ms = clock.cached_effective_position().map(|position| position.current_ms);
        assert_eq!(current_ms, Some(2_500));
    }

    #[test]
    fn playback_display_clock_paused_error_and_buffering_freeze() {
        for state in [PlaybackState::Paused, PlaybackState::Error, PlaybackState::Buffering] {
            let mut clock = PlaybackDisplayClock::default();
            let projection = projection("zone-a", state, Some(position(3_000, 10_000)));

            clock.refresh_from_projection_at(&projection, Some(1), 10.0, 0.016);
            clock.refresh_from_projection_at(&projection, Some(1), 15.0, 0.016);

            let current_ms = clock.cached_effective_position().map(|position| position.current_ms);
            assert_eq!(current_ms, Some(3_000), "{state:?} should freeze display position");
        }
    }

    #[test]
    fn playback_display_clock_large_delta_without_new_authority_awaits_calibration() {
        let mut clock = PlaybackDisplayClock::default();
        let projection = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&projection, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&projection, Some(1), 15.0, 5.0);

        assert!(clock.awaiting_calibration());
        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::ForegroundResumeAwaitingCalibration)
        );
    }

    #[test]
    fn playback_display_clock_unchanged_authority_snapshot_does_not_reanchor() {
        let mut clock = PlaybackDisplayClock::default();
        let projection = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&projection, Some(1), 10.0, 0.016);
        let first_context = clock.position_context();
        clock.refresh_from_projection_at(&projection, Some(1), 10.5, 0.016);
        let second_context = clock.position_context();

        assert_eq!(
            first_context.map(|context| context.anchor_started_at_seconds),
            second_context.map(|context| context.anchor_started_at_seconds)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(1_500)
        );
    }

    #[test]
    fn playback_display_clock_continuous_ticks_do_not_move_backwards() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 60_000)));
        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&initial, Some(1), 11.2, 0.016);
        let before = clock.cached_effective_position().unwrap().current_ms;
        let delayed = projection("zone-a", PlaybackState::Playing, Some(position(2_000, 60_000)));
        clock.refresh_from_projection_at(&delayed, Some(1), 11.21, 0.016);
        assert!(clock.cached_effective_position().unwrap().current_ms >= before);
        assert_eq!(clock.last_anchor_reason(), Some(PlaybackDisplayAnchorReason::Authority));
    }

    #[test]
    fn playback_display_clock_seek_holds_through_buffering_and_old_progress_until_target() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 60_000)));
        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        clock.set_local_seek_optimistic("zone-a", 40_000, 60_000, None, 10.2);
        for (state, current, time) in [
            (PlaybackState::Buffering, 1_100, 10.3),
            (PlaybackState::Playing, 1_200, 10.4),
            (PlaybackState::Buffering, 1_300, 15.0),
            (PlaybackState::Playing, 1_400, 15.1),
        ] {
            clock.refresh_from_projection_at(
                &projection("zone-a", state, Some(position(current, 60_000))),
                Some(1),
                time,
                0.016,
            );
            assert_eq!(clock.cached_effective_position().unwrap().current_ms, 40_000);
        }
        let settled = projection("zone-a", PlaybackState::Playing, Some(position(40_000, 60_000)));
        clock.refresh_from_projection_at(&settled, Some(1), 15.2, 0.016);
        clock.refresh_from_projection_at(&settled, Some(1), 15.7, 0.016);
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 40_500);
    }

    #[test]
    fn playback_display_clock_regular_authority_tick_is_authority_calibration() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));
        let regular_tick = projection("zone-a", PlaybackState::Playing, Some(position(2_000, 10_000)));

        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&regular_tick, Some(1), 11.0, 0.016);

        assert_eq!(clock.last_anchor_reason(), Some(PlaybackDisplayAnchorReason::Authority));
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(2_000)
        );
    }

    #[test]
    fn playback_display_clock_authority_revision_change_reanchors_even_when_position_snapshot_matches() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&authority, Some(2), 12.0, 0.016);

        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::IdentityChange)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(1_000)
        );
        assert_eq!(
            clock
                .position_context()
                .map(|context| context.anchor_started_at_seconds),
            Some(12.0)
        );
    }

    #[test]
    fn playback_display_clock_discontinuous_authority_position_is_external_seek() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));
        let seeked = projection("zone-a", PlaybackState::Playing, Some(position(7_000, 10_000)));

        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&seeked, Some(1), 11.0, 0.016);

        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::ExternalPlatformSeek)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(7_000)
        );
    }

    #[test]
    fn playback_display_clock_missing_authority_position_clears_display_clock() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));
        let missing = projection("zone-a", PlaybackState::Playing, None);

        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        clock.refresh_from_projection_at(&missing, Some(1), 11.0, 0.016);

        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            None
        );
        assert_eq!(clock.zone_id(), None);
    }

    #[test]
    fn playback_display_clock_local_seek_optimistic_is_not_overwritten_by_old_snapshot() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        clock.set_local_seek_optimistic("zone-a", 7_000, 10_000, None, 10.2);
        clock.refresh_from_projection_at(&authority, Some(1), 11.0, 0.016);

        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::LocalSeekOptimistic)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(7_000)
        );
    }

    #[test]
    fn playback_display_clock_local_seek_optimistic_freezes_at_seek_target_for_three_seconds() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        clock.set_local_seek_optimistic("zone-a", 7_000, 10_000, Some(PlaybackState::Playing), 10.2);
        clock.refresh_from_projection_at(&authority, Some(1), 13.2, 0.016);

        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::LocalSeekOptimistic)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(7_000)
        );
        assert_eq!(
            clock.position_context().map(|context| context.playback_state),
            Some(PlaybackState::Buffering)
        );
    }

    #[test]
    fn playback_display_clock_keeps_seek_target_before_the_host_responds() {
        let mut clock = PlaybackDisplayClock::default();
        let still_playing = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 60_000)));
        clock.refresh_from_projection_at(&still_playing, Some(1), 10.0, 0.016);
        let old = clock.set_local_seek_optimistic("zone-a", 20_000, 60_000, Some(PlaybackState::Playing), 10.1);
        let current = clock.set_local_seek_optimistic("zone-a", 40_000, 60_000, Some(PlaybackState::Playing), 10.2);
        assert!(!clock.finish_local_seek_request(old, true, 14.0));
        clock.refresh_from_projection_at(&still_playing, Some(1), 15.0, 0.016);

        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 40_000);
        assert!(clock.finish_local_seek_request(current, false, 15.1));
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 40_000);

        let settled = projection("zone-a", PlaybackState::Playing, Some(position(40_000, 60_000)));
        clock.refresh_from_projection_at(&settled, Some(1), 15.2, 0.016);
        clock.refresh_from_projection_at(&settled, Some(1), 15.7, 0.016);

        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 40_500);
    }

    #[test]
    fn playback_display_clock_local_seek_optimistic_times_out_to_authority() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        let seq = clock.set_local_seek_optimistic("zone-a", 7_000, 10_000, None, 10.2);
        assert!(clock.finish_local_seek_request(seq, false, 10.2));
        clock.refresh_from_projection_at(&authority, Some(1), 13.3, 0.016);

        assert_eq!(clock.last_anchor_reason(), Some(PlaybackDisplayAnchorReason::Authority));
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(4_300)
        );
    }

    #[test]
    fn playback_display_clock_local_seek_shadow_key_includes_authority_revision() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        clock.set_local_seek_optimistic("zone-a", 7_000, 10_000, None, 10.2);
        clock.refresh_from_projection_at(&authority, Some(2), 11.0, 0.016);

        assert_eq!(
            clock.last_anchor_reason(),
            Some(PlaybackDisplayAnchorReason::IdentityChange)
        );
        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(1_000)
        );
    }

    #[test]
    fn playback_display_clock_paused_local_seek_optimistic_does_not_advance() {
        let mut clock = PlaybackDisplayClock::default();
        let authority = projection("zone-a", PlaybackState::Paused, Some(position(1_000, 10_000)));

        clock.refresh_from_projection_at(&authority, Some(1), 10.0, 0.016);
        clock.set_local_seek_optimistic("zone-a", 7_000, 10_000, None, 10.2);
        clock.refresh_from_projection_at(&authority, Some(1), 11.0, 0.016);

        assert_eq!(
            clock.cached_effective_position().map(|position| position.current_ms),
            Some(7_000)
        );
    }

    // JUSTIFY(default/T0): real builder/clock identity binding in memory; no OS session or IO.
    #[cfg(target_os = "windows")]
    #[test]
    fn audio_resource_windows_input_builder_and_clock_revoke_replaced_identity() {
        use crate::plugin::desktop_media::session::{BuilderUpdate, DesktopMediaSnapshotBuilder};
        use lianyin_share::structs::player_state::{AuthorityLifecyclePhase, PlaybackSourceProjection};
        let authority = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: Vec::new(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&authority);
        cache.apply_current_zone_changed(&zone_info("zone-a", PlaybackState::Playing));
        let first_id = uuid::Uuid::from_u128(17);
        let mut input = PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(7),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input { id: first_id },
                can_seek: true,
                live_program: None,
            }),
            title: Some("Independent file".into()),
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(position(1_000, 10_000)),
            ..Default::default()
        };
        let mut builder = DesktopMediaSnapshotBuilder::default();
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().expect("attempt");
        assert_eq!(
            builder.apply_exact_full_read(&attempt, input.clone()),
            BuilderUpdate::DesiredChanged
        );
        let first_session = builder.ready_session_key().cloned().expect("input session");
        assert_eq!(
            first_session.content_identity,
            DesktopMediaContentIdentity::Input(first_id)
        );
        let binding = DesktopMediaClockBindingKey {
            control_authority_revision: 7,
            local_generation: first_session.attempt_key.local_generation,
            target: crate::zone_test_support::target("zone-a"),
            content_identity: first_session.content_identity.clone(),
            precise_execution_id: None,
            play_cursor: None,
        };
        cache.apply_player_state_change(&input);
        let mut clock = PlaybackDisplayClock::default();
        clock.refresh_from_projection_at(&project_current_zone_playback(&cache), Some(7), 10.0, 0.016);
        assert!(clock.bind_desktop_media_session(binding.clone()));
        assert_eq!(
            clock
                .desktop_media_position_context()
                .expect("input clock")
                .content_identity,
            DesktopMediaContentIdentity::Input(first_id)
        );

        input.playback_position = Some(position(2_000, 10_000));
        assert_eq!(builder.apply_partial_patch(&input), BuilderUpdate::DesiredChanged);
        cache.apply_player_state_change(&input);
        clock.refresh_from_projection_at(&project_current_zone_playback(&cache), Some(7), 11.0, 0.016);
        assert_eq!(builder.ready_session_key(), Some(&first_session));
        assert!(clock.bind_desktop_media_session(binding.clone()));

        input.playback_source.as_mut().expect("source").background = PlaybackBackgroundIdentity::Input {
            id: uuid::Uuid::from_u128(18),
        };
        assert_eq!(builder.apply_partial_patch(&input), BuilderUpdate::PendingFullRead);
        assert!(builder.ready_session_key().is_none());
        assert_eq!(
            builder.apply_exact_full_read(&attempt, input.clone()),
            BuilderUpdate::Noop
        );
        cache.apply_player_state_change(&input);
        clock.refresh_from_projection_at(&project_current_zone_playback(&cache), Some(7), 12.0, 0.016);
        assert!(clock.desktop_media_position_context().is_none());
        assert!(!clock.bind_desktop_media_session(binding));
    }

    // JUSTIFY(default/T0): Windows cfg selects a pure in-memory binding contract; these tests
    // perform no IO/COM/sleep and are fast and parallel-safe under nextest.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_clock_binds_only_complete_matching_authority_identity() {
        let mut clock = PlaybackDisplayClock::default();
        let music_id = MusicId::default();
        let cursor = PlayCursor::ExplicitEntry {
            entry_id: MusicListEntryId::default(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&zone_info("zone-a", PlaybackState::Playing));
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(7),
            play_cursor: Some(cursor.clone()),
            music_id: Some(music_id.clone()),
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(position(1_000, 10_000)),
            ..Default::default()
        });
        let authority = project_current_zone_playback(&cache);
        clock.refresh_from_projection_at(&authority, Some(7), 10.0, 0.016);

        let matching = DesktopMediaClockBindingKey {
            control_authority_revision: 7,
            local_generation: 11,
            target: crate::zone_test_support::target("zone-a"),
            content_identity: DesktopMediaContentIdentity::Music(music_id.clone()),
            precise_execution_id: None,
            play_cursor: Some(cursor.clone()),
        };
        assert!(clock.bind_desktop_media_session(matching.clone()));
        let context = clock.desktop_media_position_context().expect("bound context");
        assert_eq!(context.local_generation, 11);
        assert_eq!(context.content_identity, DesktopMediaContentIdentity::Music(music_id));
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(7),
            play_cursor: Some(cursor.clone()),
            music_id: Some(MusicId::default()),
            playback_state: Some(PlaybackState::Paused),
            playback_position: Some(position(2_000, 10_000)),
            ..Default::default()
        });
        let stable_tick = project_current_zone_playback(&cache);
        clock.refresh_from_projection_at(&stable_tick, Some(7), 11.0, 0.016);
        assert_eq!(
            clock
                .desktop_media_position_context()
                .map(|context| (context.local_generation, context.position_ms)),
            Some((11, 2_000))
        );
        assert!(!clock.bind_desktop_media_session(DesktopMediaClockBindingKey {
            local_generation: 12,
            target: crate::zone_test_support::target("zone-b"),
            ..matching
        }));
        clock.clear_desktop_media_session_binding();
        assert!(clock.desktop_media_position_context().is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_clock_authority_identity_change_clears_binding() {
        let mut clock = PlaybackDisplayClock::default();
        let initial = projection("zone-a", PlaybackState::Playing, Some(position(1_000, 10_000)));
        clock.refresh_from_projection_at(&initial, Some(1), 10.0, 0.016);
        assert!(clock.bind_desktop_media_session(DesktopMediaClockBindingKey {
            control_authority_revision: 1,
            local_generation: 1,
            target: crate::zone_test_support::target("zone-a"),
            content_identity: DesktopMediaContentIdentity::Music(MusicId::default()),
            precise_execution_id: None,
            play_cursor: None,
        }));

        let next = projection("zone-a", PlaybackState::Playing, Some(position(2_000, 10_000)));
        clock.refresh_from_projection_at(&next, Some(2), 11.0, 0.016);

        assert!(clock.desktop_media_position_context().is_none());
    }
}
