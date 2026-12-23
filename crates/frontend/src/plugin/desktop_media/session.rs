#[cfg(not(target_os = "windows"))]
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lianyin_share::covers_dir;
use lianyin_share::structs::music::MusicId;
use lianyin_share::structs::player_state::PlayerState;
#[cfg(target_os = "windows")]
use lianyin_share::structs::player_state::{
    AuthorityLifecyclePhase, PlaybackBackgroundIdentity, ZoneControlAuthoritySnapshot,
};
use lianyin_share::structs::player_state::{PlaybackSourceProjection, PlaybackState, ZoneId};
#[cfg(target_os = "windows")]
use lianyin_share::structs::query::PlayCursor;
use url::Url;

#[cfg(target_os = "windows")]
use super::runtime::{DesktopMediaBaseMetadata, DesktopMediaPlaybackFields};
use crate::playback_display::non_empty_text;
#[cfg(target_os = "windows")]
use crate::playback_display::{
    default_playback_fallback_text, display_artist, display_title, retains_system_media_track,
    system_media_transport_patch,
};

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MvpDesktopMediaAttemptKey {
    pub control_authority_revision: u64,
    pub local_generation: u64,
    pub target: lianyin_share::structs::zone_control::ZoneTarget,
    pub remote: Option<lianyin_share::structs::invoke::RemoteZonePlaybackAuthority>,
    pub authority_phase: AuthorityLifecyclePhase,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopMediaContentIdentity {
    Music(MusicId),
    Input(uuid::Uuid),
}

#[cfg(target_os = "windows")]
impl DesktopMediaContentIdentity {
    pub fn from_state(state: &PlayerState) -> Option<Self> {
        match state.playback_source.as_ref().map(|source| &source.background) {
            Some(PlaybackBackgroundIdentity::Input { id }) => Some(Self::Input(*id)),
            Some(PlaybackBackgroundIdentity::Idle) => None,
            _ => state.music_id.clone().map(Self::Music),
        }
    }
    pub fn music_id(&self) -> Option<&MusicId> {
        match self {
            Self::Music(id) => Some(id),
            Self::Input(_) => None,
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MvpDesktopMediaSessionKey {
    pub attempt_key: MvpDesktopMediaAttemptKey,
    pub content_identity: DesktopMediaContentIdentity,
    pub play_cursor: Option<PlayCursor>,
    pub entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopMediaBaselineProvenance {
    ExactFullRead {
        attempt_key: MvpDesktopMediaAttemptKey,
    },
    InheritedPublishedSession {
        previous_session_key: MvpDesktopMediaSessionKey,
    },
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaFullBaseline {
    pub metadata: DesktopMediaBaseMetadata,
    pub playback: DesktopMediaPlaybackFields,
    pub cover_hash: Option<String>,
    pub cover_url: Option<String>,
    pub provenance: DesktopMediaBaselineProvenance,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaDesiredSnapshot {
    pub session_key: MvpDesktopMediaSessionKey,
    pub metadata: DesktopMediaBaseMetadata,
    pub playback: DesktopMediaPlaybackFields,
    pub cover_url: Option<String>,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuilderUpdate {
    DesiredChanged,
    ClearDesired,
    PendingFullRead,
    Noop,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Debug, Default)]
pub struct DesktopMediaSnapshotBuilder {
    local_generation: u64,
    display_only: bool,
    attempt_key: Option<MvpDesktopMediaAttemptKey>,
    baseline: Option<DesktopMediaFullBaseline>,
    desired: Option<DesktopMediaDesiredSnapshot>,
    ready_session_key: Option<MvpDesktopMediaSessionKey>,
    published_session: Option<(MvpDesktopMediaSessionKey, DesktopMediaFullBaseline)>,
}

#[cfg(target_os = "windows")]
impl DesktopMediaSnapshotBuilder {
    pub fn attempt_key(&self) -> Option<&MvpDesktopMediaAttemptKey> {
        self.attempt_key.as_ref()
    }

    pub fn begin_attempt(&mut self, authority: &ZoneControlAuthoritySnapshot, phase: AuthorityLifecyclePhase) {
        let guard = authority
            .local_zone_id()
            .and_then(|_| authority.authority.target())
            .map(|target| lianyin_share::structs::invoke::PlaybackAuthorityGuard {
                target: target.clone(),
                remote: None,
                control_authority_revision: authority.control_authority_revision,
                authority_phase: phase,
            });
        self.begin_guarded_attempt(guard.as_ref());
    }

    pub fn begin_guarded_attempt(&mut self, guard: Option<&lianyin_share::structs::invoke::PlaybackAuthorityGuard>) {
        let previous_attempt = self.attempt_key.clone();
        let guard = guard.filter(|guard| guard.control_authority_revision > 0 && !guard.target.zone_id.is_empty());
        let Some(guard) = guard else {
            if self.attempt_key.is_some() || self.desired.is_some() {
                self.local_generation = self.local_generation.saturating_add(1);
            }
            self.invalidate_published_session();
            self.attempt_key = None;
            self.revoke_ready();
            return;
        };
        let unchanged = self.attempt_key.as_ref().is_some_and(|current| {
            current.control_authority_revision == guard.control_authority_revision
                && current.target == guard.target
                && current.remote == guard.remote
                && current.authority_phase == guard.authority_phase
        });
        if unchanged && !self.display_only {
            return;
        }

        self.display_only = false;
        let preserve_direct_active_predecessor = previous_attempt.as_ref().is_some_and(|previous| {
            previous.authority_phase == AuthorityLifecyclePhase::Active
                && guard.authority_phase == AuthorityLifecyclePhase::Frozen
                && previous.target == guard.target
                && previous.remote == guard.remote
                && self
                    .published_session
                    .as_ref()
                    .is_some_and(|(published, _)| published.attempt_key == *previous)
        });
        if !preserve_direct_active_predecessor {
            self.invalidate_published_session();
        }

        self.local_generation = self.local_generation.saturating_add(1);
        self.attempt_key = Some(MvpDesktopMediaAttemptKey {
            control_authority_revision: guard.control_authority_revision,
            local_generation: self.local_generation,
            target: guard.target.clone(),
            remote: guard.remote,
            authority_phase: guard.authority_phase,
        });
        self.revoke_ready();
    }

    /// Retain the already adopted display while revoking its callback generation.
    pub fn suspend_display(
        &mut self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        revision: u64,
    ) -> bool {
        let Some(attempt) = self
            .attempt_key
            .as_mut()
            .filter(|key| &key.target == target && key.control_authority_revision == revision)
        else {
            return false;
        };
        let (Some(desired), Some(ready)) = (self.desired.as_mut(), self.ready_session_key.as_mut()) else {
            return false;
        };
        if !self.display_only {
            self.local_generation = self.local_generation.saturating_add(1);
            attempt.local_generation = self.local_generation;
            ready.attempt_key = attempt.clone();
            desired.session_key = ready.clone();
        }
        self.display_only = true;
        self.published_session = None;
        desired.playback.playback_state = PlaybackState::Paused;
        if let Some(baseline) = self.baseline.as_mut() {
            baseline.playback.playback_state = PlaybackState::Paused;
        }
        true
    }

    pub fn apply_exact_full_read(&mut self, key: &MvpDesktopMediaAttemptKey, state: PlayerState) -> BuilderUpdate {
        self.apply_exact_full_read_with_cover_resolver(key, state, local_cover_url)
    }

    #[cfg(test)]
    pub(crate) fn apply_exact_full_read_with_cover_resolver_for_test(
        &mut self,
        key: &MvpDesktopMediaAttemptKey,
        state: PlayerState,
        cover_resolver: impl FnOnce(&str) -> Option<String>,
    ) -> BuilderUpdate {
        self.apply_exact_full_read_with_cover_resolver(key, state, cover_resolver)
    }

    fn apply_exact_full_read_with_cover_resolver(
        &mut self,
        key: &MvpDesktopMediaAttemptKey,
        state: PlayerState,
        cover_resolver: impl FnOnce(&str) -> Option<String>,
    ) -> BuilderUpdate {
        if self.attempt_key.as_ref() != Some(key)
            || state.zone_id != key.target.zone_id
            || state.control_authority_revision != Some(key.control_authority_revision)
        {
            return BuilderUpdate::Noop;
        }
        if retains_system_media_track(&state) {
            return self.apply_partial_patch(&state);
        }
        let Some(playback_state) = state.playback_state else {
            return BuilderUpdate::PendingFullRead;
        };
        if playback_state == PlaybackState::Stopped
            || (playback_state == PlaybackState::Error && state.selection.is_none())
        {
            let had_desired = self.desired.is_some();
            self.invalidate_published_session();
            self.revoke_ready();
            return if had_desired {
                BuilderUpdate::ClearDesired
            } else {
                BuilderUpdate::Noop
            };
        }
        let Some(content_identity) = DesktopMediaContentIdentity::from_state(&state) else {
            return BuilderUpdate::PendingFullRead;
        };
        if self.ready_session_key.as_ref().is_some_and(|session| {
            session.content_identity != content_identity || session.play_cursor != state.play_cursor
        }) {
            self.rotate_current_attempt();
            return BuilderUpdate::PendingFullRead;
        }

        let session_key = MvpDesktopMediaSessionKey {
            attempt_key: key.clone(),
            content_identity,
            play_cursor: state.play_cursor.clone(),
            entry: None,
        };
        let baseline = DesktopMediaFullBaseline::from_full_state_with_cover_resolver(key, &state, cover_resolver);
        let desired = DesktopMediaDesiredSnapshot::from_parts(session_key.clone(), &baseline);
        let changed = self.desired.as_ref() != Some(&desired);
        self.baseline = Some(baseline);
        self.desired = Some(desired);
        self.ready_session_key = Some(session_key);
        if changed {
            BuilderUpdate::DesiredChanged
        } else {
            BuilderUpdate::Noop
        }
    }

    pub fn apply_partial_patch(&mut self, state: &PlayerState) -> BuilderUpdate {
        let Some(attempt) = self.attempt_key.clone() else {
            return BuilderUpdate::Noop;
        };
        if attempt.target.zone_id.is_empty()
            || state.zone_id.is_empty()
            || state.zone_id != attempt.target.zone_id
            || state.control_authority_revision != Some(attempt.control_authority_revision)
        {
            return BuilderUpdate::Noop;
        }
        if state.playback_state == Some(PlaybackState::Stopped)
            || (state.playback_state == Some(PlaybackState::Error) && state.selection.is_none())
        {
            let had_desired = self.desired.is_some();
            self.invalidate_published_session();
            self.revoke_ready();
            return if had_desired {
                BuilderUpdate::ClearDesired
            } else {
                BuilderUpdate::Noop
            };
        }
        let transport = retains_system_media_track(state).then(|| system_media_transport_patch(state));
        let state = transport.as_ref().unwrap_or(state);
        let Some(session) = self.ready_session_key.clone() else {
            let has_identity_or_metadata = state.playback_source.is_some()
                || state.music_id.is_some()
                || state.play_cursor.is_some()
                || state.title.is_some()
                || state.artist.is_some()
                || state.album.is_some()
                || state.cover_hash.is_some()
                || state.playback_state.is_some();
            return if has_identity_or_metadata {
                BuilderUpdate::PendingFullRead
            } else {
                BuilderUpdate::Noop
            };
        };
        if DesktopMediaContentIdentity::from_state(state).is_some_and(|identity| identity != session.content_identity)
            || state.playback_source.as_ref().is_some_and(|source| {
                match (&source.background, &session.content_identity) {
                    (PlaybackBackgroundIdentity::Idle, _) => true,
                    (PlaybackBackgroundIdentity::Queue, DesktopMediaContentIdentity::Input(_)) => true,
                    _ => false,
                }
            })
            || state
                .play_cursor
                .as_ref()
                .is_some_and(|play_cursor| session.play_cursor.as_ref() != Some(play_cursor))
        {
            self.rotate_current_attempt();
            return BuilderUpdate::PendingFullRead;
        }

        let Some(mut baseline) = self.baseline.clone() else {
            return BuilderUpdate::PendingFullRead;
        };
        if let Some((title, subtitle)) =
            crate::playback_display::live_program_text(state.playback_source.as_ref(), state.title.as_deref())
        {
            baseline.metadata.title = title;
            baseline.metadata.artist = subtitle;
        } else {
            if let Some(title) = state.title.as_deref() {
                baseline.metadata.title = display_title(Some(title), default_playback_fallback_text());
            }
            if state.playback_source.is_some() && !crate::playback_display::uses_song_metadata(state) {
                baseline.metadata.artist.clear();
            } else if let Some(artist) = state.artist.as_deref() {
                baseline.metadata.artist = if matches!(session.content_identity, DesktopMediaContentIdentity::Music(_))
                {
                    display_artist(Some(artist), default_playback_fallback_text())
                } else {
                    String::new()
                };
            }
        }
        if matches!(session.content_identity, DesktopMediaContentIdentity::Input(_))
            && state.playback_source.is_some()
            && !crate::playback_display::has_input_track(state)
        {
            baseline.metadata.album = None;
            baseline.cover_hash = None;
            baseline.cover_url = None;
        }
        if let Some(album) = state.album.as_deref() {
            baseline.metadata.album = if crate::playback_display::has_input_track(state)
                || matches!(session.content_identity, DesktopMediaContentIdentity::Music(_))
            {
                non_empty_text(Some(album))
            } else {
                None
            };
        }
        if let Some(playback) = state.playback_state {
            baseline.playback.playback_state = playback;
        }
        if state.precise_progress.is_some() || state.playback_state.is_some() {
            baseline.playback.progress_held = state.playback_progress_held();
        }
        if let Some(position) = state.playback_position.as_ref() {
            baseline.playback.position_ms = Some(position.current_ms);
            baseline.metadata.duration_ms = (position.total_ms > 0).then_some(position.total_ms);
        }
        if let Some(cover_hash) = state.cover_hash.as_deref()
            && (crate::playback_display::has_input_track(state)
                || matches!(session.content_identity, DesktopMediaContentIdentity::Music(_)))
        {
            baseline.cover_hash = (!cover_hash.is_empty()).then(|| cover_hash.to_string());
            baseline.cover_url = local_cover_url(cover_hash);
        }
        let desired = DesktopMediaDesiredSnapshot::from_parts(session, &baseline);
        if self.desired.as_ref() == Some(&desired) {
            return BuilderUpdate::Noop;
        }
        self.baseline = Some(baseline);
        self.desired = Some(desired);
        BuilderUpdate::DesiredChanged
    }

    pub fn inherit_active_to_frozen(&mut self, authority: &ZoneControlAuthoritySnapshot) -> BuilderUpdate {
        let Some(attempt) = self.attempt_key.clone() else {
            return BuilderUpdate::PendingFullRead;
        };
        if attempt.authority_phase != AuthorityLifecyclePhase::Frozen
            || attempt.control_authority_revision != authority.control_authority_revision
        {
            return BuilderUpdate::PendingFullRead;
        }
        let Some((previous_session_key, baseline)) = self.published_session.as_ref() else {
            return BuilderUpdate::PendingFullRead;
        };
        if previous_session_key.attempt_key.authority_phase != AuthorityLifecyclePhase::Active
            || previous_session_key.attempt_key.target != attempt.target
            || previous_session_key.attempt_key.remote != attempt.remote
            || previous_session_key.attempt_key.local_generation.saturating_add(1) != attempt.local_generation
        {
            return BuilderUpdate::PendingFullRead;
        }
        let previous_session_key = previous_session_key.clone();
        let mut baseline = baseline.clone();
        self.published_session = None;
        baseline.provenance = DesktopMediaBaselineProvenance::InheritedPublishedSession {
            previous_session_key: previous_session_key.clone(),
        };
        let session_key = MvpDesktopMediaSessionKey {
            attempt_key: attempt,
            content_identity: previous_session_key.content_identity,
            play_cursor: previous_session_key.play_cursor,
            entry: None,
        };
        self.desired = Some(DesktopMediaDesiredSnapshot::from_parts(session_key.clone(), &baseline));
        self.baseline = Some(baseline);
        self.ready_session_key = Some(session_key);
        BuilderUpdate::DesiredChanged
    }

    pub fn set_entry(&mut self, entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>) -> bool {
        let changed = self.ready_session_key.as_ref().is_some_and(|key| key.entry != entry);
        if let Some(key) = self.ready_session_key.as_mut() {
            key.entry = entry.clone();
        }
        if let Some(desired) = self.desired.as_mut() {
            desired.session_key.entry = entry;
        }
        changed
    }

    pub fn desired_snapshot(&self) -> Option<&DesktopMediaDesiredSnapshot> {
        self.desired.as_ref()
    }

    pub fn ready_session_key(&self) -> Option<&MvpDesktopMediaSessionKey> {
        self.ready_session_key.as_ref()
    }

    pub fn ready_cover_hash(&self) -> Option<&str> {
        self.ready_session_key.as_ref()?;
        self.baseline.as_ref()?.cover_hash.as_deref()
    }

    pub fn mark_published(&mut self, key: &MvpDesktopMediaSessionKey) {
        if self.ready_session_key.as_ref() == Some(key)
            && key.attempt_key.authority_phase == AuthorityLifecyclePhase::Active
            && let Some(baseline) = self.baseline.clone()
        {
            self.published_session = Some((key.clone(), baseline));
        }
    }

    fn rotate_current_attempt(&mut self) {
        let Some(current) = self.attempt_key.clone() else {
            return;
        };
        self.local_generation = self.local_generation.saturating_add(1);
        self.attempt_key = Some(MvpDesktopMediaAttemptKey {
            local_generation: self.local_generation,
            ..current
        });
        self.invalidate_published_session();
        self.revoke_ready();
    }

    fn invalidate_published_session(&mut self) {
        self.published_session = None;
    }

    fn revoke_ready(&mut self) {
        self.baseline = None;
        self.desired = None;
        self.ready_session_key = None;
    }
}

#[cfg(target_os = "windows")]
impl DesktopMediaFullBaseline {
    fn from_full_state_with_cover_resolver(
        key: &MvpDesktopMediaAttemptKey,
        state: &PlayerState,
        cover_resolver: impl FnOnce(&str) -> Option<String>,
    ) -> Self {
        let is_song =
            crate::playback_display::uses_song_metadata(state) || crate::playback_display::has_input_track(state);
        let position = state.playback_position.as_ref();
        let cover_hash = is_song
            .then(|| state.cover_hash.clone())
            .flatten()
            .filter(|cover_hash| !cover_hash.is_empty());
        let cover_url = cover_hash.as_deref().and_then(cover_resolver);
        let (title, artist) = crate::playback_display::system_media_text(
            state.playback_source.as_ref(),
            state.title.as_deref(),
            state.artist.as_deref(),
        );
        Self {
            metadata: DesktopMediaBaseMetadata {
                title,
                artist,
                album: if is_song {
                    non_empty_text(state.album.as_deref())
                } else {
                    None
                },
                duration_ms: position.and_then(|position| (position.total_ms > 0).then_some(position.total_ms)),
            },
            playback: DesktopMediaPlaybackFields {
                playback_state: state.playback_state.unwrap_or(PlaybackState::Stopped),
                progress_held: state.playback_progress_held(),
                position_ms: position.map(|position| position.current_ms),
            },
            cover_hash,
            cover_url,
            provenance: DesktopMediaBaselineProvenance::ExactFullRead {
                attempt_key: key.clone(),
            },
        }
    }
}

#[cfg(target_os = "windows")]
impl DesktopMediaDesiredSnapshot {
    fn from_parts(session_key: MvpDesktopMediaSessionKey, baseline: &DesktopMediaFullBaseline) -> Self {
        Self {
            session_key,
            metadata: baseline.metadata.clone(),
            playback: baseline.playback.clone(),
            cover_url: baseline.cover_url.clone(),
        }
    }
}

#[cfg(target_os = "windows")]
fn local_cover_url(cover_hash: &str) -> Option<String> {
    let path = validated_cover_path_from_hash(cover_hash)?;
    path.exists().then(|| file_url_from_path(&path)).flatten()
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveSessionKey {
    pub epoch: u64,
    pub zone_id: Option<ZoneId>,
    pub music_id: Option<MusicId>,
    pub playback_source: Option<PlaybackSourceProjection>,
    pub cover_hash: Option<String>,
}

#[cfg(not(target_os = "windows"))]
impl Default for ActiveSessionKey {
    fn default() -> Self {
        Self {
            epoch: 0,
            zone_id: None,
            music_id: None,
            playback_source: None,
            cover_hash: None,
        }
    }
}

#[cfg(any(test, not(target_os = "windows")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaSnapshot {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub position_ms: Option<u64>,
    pub playback_state: Option<PlaybackState>,
    pub progress_held: bool,
    pub cover_url: Option<String>,
    pub zone_id: ZoneId,
    pub music_id: Option<MusicId>,
    pub playback_source: Option<PlaybackSourceProjection>,
    pub cover_hash: Option<String>,
}

#[cfg(any(test, not(target_os = "windows")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopMediaPlayback {
    pub zone_id: ZoneId,
    pub music_id: Option<MusicId>,
    pub playback_source: Option<PlaybackSourceProjection>,
    pub cover_hash: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub position_ms: Option<u64>,
    pub playback_state: Option<PlaybackState>,
    pub progress_held: bool,
}

#[cfg(any(test, not(target_os = "windows")))]
impl DesktopMediaPlayback {
    pub(crate) fn has_effective_track(&self) -> bool {
        self.music_id.is_some()
            || self.title.as_deref().is_some_and(|value| !value.is_empty())
            || self.artist.as_deref().is_some_and(|value| !value.is_empty())
            || self.album.as_deref().is_some_and(|value| !value.is_empty())
            || self.cover_hash.as_deref().is_some_and(|value| !value.is_empty())
    }

    pub(crate) fn to_snapshot(&self, cover_url: Option<String>) -> DesktopMediaSnapshot {
        let (title, artist) = crate::playback_display::system_media_text(
            self.playback_source.as_ref(),
            self.title.as_deref(),
            self.artist.as_deref(),
        );
        DesktopMediaSnapshot {
            title,
            artist,
            album: non_empty_text(self.album.as_deref()),
            duration_ms: self.duration_ms,
            position_ms: self.position_ms,
            playback_state: self.playback_state,
            progress_held: self.progress_held,
            cover_url,
            zone_id: self.zone_id.clone(),
            playback_source: self.playback_source.clone(),
            music_id: self.music_id.clone(),
            cover_hash: self.cover_hash.clone().filter(|hash| !hash.is_empty()),
        }
    }
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionUpdate {
    Publish(DesktopMediaSnapshot),
    Clear,
    RequestCover { cover_hash: String, issue_request: bool },
    Noop,
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Debug, Default)]
pub struct DesktopMediaSessionModel {
    active_key: ActiveSessionKey,
    bootstrap_key: Option<ActiveSessionKey>,
    current_snapshot: Option<DesktopMediaSnapshot>,
    published_snapshot: Option<DesktopMediaSnapshot>,
    requested_cover_hashes: HashSet<String>,
}

#[cfg(not(target_os = "windows"))]
impl DesktopMediaSessionModel {
    pub fn from_snapshot(snapshot: DesktopMediaSnapshot) -> Self {
        let key = ActiveSessionKey {
            epoch: 0,
            zone_id: Some(snapshot.zone_id.clone()),
            playback_source: snapshot.playback_source.clone(),
            music_id: snapshot.music_id.clone(),
            cover_hash: snapshot.cover_hash.clone(),
        };
        let requested_cover_hashes = match (&snapshot.cover_hash, &snapshot.cover_url) {
            (Some(cover_hash), None) => HashSet::from([cover_hash.clone()]),
            _ => HashSet::new(),
        };

        Self {
            active_key: key,
            bootstrap_key: None,
            current_snapshot: Some(snapshot.clone()),
            published_snapshot: Some(snapshot),
            requested_cover_hashes,
        }
    }

    pub fn active_key(&self) -> &ActiveSessionKey {
        &self.active_key
    }

    pub fn bootstrap_key(&self) -> Option<&ActiveSessionKey> {
        self.bootstrap_key.as_ref()
    }

    pub fn current_snapshot(&self) -> Option<&DesktopMediaSnapshot> {
        self.current_snapshot.as_ref()
    }

    pub fn mark_current_snapshot_published(&mut self) {
        self.published_snapshot = self.current_snapshot.clone();
    }

    pub fn on_ready(&mut self, cached_snapshot: Option<DesktopMediaSnapshot>) -> SessionUpdate {
        match cached_snapshot {
            Some(snapshot) => {
                self.bootstrap_key = None;
                self.apply_snapshot(snapshot)
            }
            None => {
                self.begin_bootstrap();
                SessionUpdate::Noop
            }
        }
    }

    pub fn begin_bootstrap(&mut self) -> ActiveSessionKey {
        let key = self.bump_epoch(None, None, None, None);
        self.bootstrap_key = Some(key.clone());
        key
    }

    pub fn apply_bootstrap_result(
        &mut self,
        bootstrap_key: ActiveSessionKey,
        snapshot: DesktopMediaSnapshot,
    ) -> SessionUpdate {
        if self.bootstrap_key.as_ref() != Some(&bootstrap_key) || self.active_key != bootstrap_key {
            return SessionUpdate::Noop;
        }

        self.bootstrap_key = None;
        self.apply_snapshot(snapshot)
    }

    pub fn apply_bootstrap_empty(&mut self, bootstrap_key: ActiveSessionKey) -> SessionUpdate {
        if self.bootstrap_key.as_ref() != Some(&bootstrap_key) || self.active_key != bootstrap_key {
            return SessionUpdate::Noop;
        }

        self.bootstrap_key = None;
        self.clear_session_with_update()
    }

    pub fn clear_current_session(&mut self) {
        self.bump_epoch(None, None, None, None);
        self.bootstrap_key = None;
        self.current_snapshot = None;
        self.published_snapshot = None;
        self.requested_cover_hashes.clear();
    }

    pub fn apply_player_state(&mut self, playback: Option<DesktopMediaPlayback>) -> SessionUpdate {
        match playback {
            Some(playback) => self.apply_playback(playback, None),
            None => self.clear_session_with_update(),
        }
    }

    pub(crate) fn apply_preparing_selection(&mut self, state: &PlayerState) -> SessionUpdate {
        let Some(mut snapshot) = self
            .current_snapshot
            .clone()
            .filter(|snapshot| snapshot.zone_id == state.zone_id)
        else {
            return SessionUpdate::Noop;
        };
        snapshot.playback_state = state.playback_state;
        snapshot.progress_held = state.playback_progress_held();
        self.apply_snapshot(snapshot)
    }

    pub fn apply_playback(&mut self, playback: DesktopMediaPlayback, cover_path: Option<PathBuf>) -> SessionUpdate {
        if !playback.has_effective_track() {
            return self.clear_session_with_update();
        }

        let cover_hash = playback.cover_hash.clone().filter(|hash| !hash.is_empty());
        let identity_changed = !self.matches_identity(
            Some(&playback.zone_id),
            playback.music_id.as_ref(),
            cover_hash.as_deref(),
            playback.playback_source.as_ref(),
        );
        if identity_changed {
            self.bump_epoch(
                Some(playback.zone_id.clone()),
                playback.music_id.clone(),
                cover_hash.clone(),
                playback.playback_source.clone(),
            );
            self.bootstrap_key = None;
            self.requested_cover_hashes.clear();
        }

        let cover_url = cover_path.as_deref().and_then(file_url_from_path);
        let snapshot = playback.to_snapshot(cover_url);
        self.apply_snapshot(snapshot)
    }

    pub fn apply_snapshot(&mut self, snapshot: DesktopMediaSnapshot) -> SessionUpdate {
        let identity_changed = !self.matches_identity(
            Some(&snapshot.zone_id),
            snapshot.music_id.as_ref(),
            snapshot.cover_hash.as_deref(),
            snapshot.playback_source.as_ref(),
        );
        if identity_changed {
            self.bump_epoch(
                Some(snapshot.zone_id.clone()),
                snapshot.music_id.clone(),
                snapshot.cover_hash.clone(),
                snapshot.playback_source.clone(),
            );
            self.bootstrap_key = None;
            self.requested_cover_hashes.clear();
        }

        self.current_snapshot = Some(snapshot.clone());
        self.publish_snapshot_or_request_cover(snapshot)
    }

    pub fn apply_cover_downloaded(&mut self, key: ActiveSessionKey, cover_url: String) -> SessionUpdate {
        if self.active_key != key {
            return SessionUpdate::Noop;
        }

        let Some(mut snapshot) = self.current_snapshot.clone() else {
            return SessionUpdate::Noop;
        };
        snapshot.cover_url = Some(cover_url);
        self.current_snapshot = Some(snapshot.clone());
        self.publish_snapshot(snapshot)
    }

    fn clear_session_with_update(&mut self) -> SessionUpdate {
        let had_session = self.current_snapshot.is_some() || self.published_snapshot.is_some();
        self.clear_current_session();
        if had_session {
            SessionUpdate::Clear
        } else {
            SessionUpdate::Noop
        }
    }

    fn publish_snapshot(&mut self, snapshot: DesktopMediaSnapshot) -> SessionUpdate {
        if self.published_snapshot.as_ref() == Some(&snapshot) {
            return SessionUpdate::Noop;
        }

        self.published_snapshot = Some(snapshot.clone());
        SessionUpdate::Publish(snapshot)
    }

    fn publish_snapshot_or_request_cover(&mut self, snapshot: DesktopMediaSnapshot) -> SessionUpdate {
        match (&snapshot.cover_hash, snapshot.cover_url.as_ref()) {
            (Some(cover_hash), None) => {
                let issue_request = self.requested_cover_hashes.insert(cover_hash.clone());
                if self.published_snapshot.as_ref() == Some(&snapshot) && !issue_request {
                    SessionUpdate::Noop
                } else {
                    SessionUpdate::RequestCover {
                        cover_hash: cover_hash.clone(),
                        issue_request,
                    }
                }
            }
            _ => self.publish_snapshot(snapshot),
        }
    }

    fn matches_identity(
        &self,
        zone_id: Option<&str>,
        music_id: Option<&MusicId>,
        cover_hash: Option<&str>,
        source: Option<&PlaybackSourceProjection>,
    ) -> bool {
        self.active_key
            .playback_source
            .as_ref()
            .map(|source| &source.background)
            == source.map(|source| &source.background)
            && self.active_key.zone_id.as_deref() == zone_id
            && self.active_key.music_id.as_ref() == music_id
            && self.active_key.cover_hash.as_deref() == cover_hash
    }

    fn bump_epoch(
        &mut self,
        zone_id: Option<ZoneId>,
        music_id: Option<MusicId>,
        cover_hash: Option<String>,
        playback_source: Option<PlaybackSourceProjection>,
    ) -> ActiveSessionKey {
        self.active_key = ActiveSessionKey {
            epoch: self.active_key.epoch.saturating_add(1),
            zone_id,
            playback_source,
            music_id,
            cover_hash,
        };
        self.active_key.clone()
    }
}

pub fn cover_path_from_hash(cover_hash: &str) -> PathBuf {
    let subdir = &cover_hash[..cover_hash.len().min(3)];
    covers_dir().join(subdir).join(format!("{cover_hash}.webp"))
}

#[cfg(target_os = "windows")]
fn validated_cover_path_from_hash(cover_hash: &str) -> Option<PathBuf> {
    lianyin_share::is_valid_cover_hash(cover_hash).then(|| cover_path_from_hash(cover_hash))
}

pub(crate) fn file_url_from_path(path: &Path) -> Option<String> {
    Url::from_file_path(path).ok().map(|url| url.to_string())
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_os = "windows"))]
    use std::path::PathBuf;

    #[cfg(target_os = "windows")]
    use lianyin_share::structs::{
        music::MusicListEntryId,
        player_state::{
            AuthorityLifecyclePhase, PlaybackPosition, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
        },
        query::PlayCursor,
    };
    use uuid::Uuid;

    use super::*;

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

    #[cfg(not(target_os = "windows"))]
    fn desktop_media_test_snapshot() -> DesktopMediaSnapshot {
        DesktopMediaSnapshot {
            title: "Song A".to_string(),
            artist: "Artist A".to_string(),
            album: Some("Album A".to_string()),
            duration_ms: Some(180_000),
            position_ms: Some(42_000),
            playback_state: Some(PlaybackState::Playing),
            progress_held: false,
            cover_url: None,
            zone_id: "zone-a".to_string(),
            playback_source: None,
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some("cover-a".to_string()),
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn desktop_media_test_playback_with_cover(cover_hash: &str) -> DesktopMediaPlayback {
        DesktopMediaPlayback {
            zone_id: "zone-a".to_string(),
            playback_source: None,
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some(cover_hash.to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            duration_ms: Some(180_000),
            position_ms: Some(42_000),
            playback_state: Some(PlaybackState::Playing),
            progress_held: false,
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn desktop_media_test_cover_url() -> String {
        "file:///tmp/cover-a.png".to_string()
    }

    #[cfg(not(target_os = "windows"))]
    fn desktop_media_test_cover_path(cover_hash: &str) -> PathBuf {
        std::env::temp_dir().join(format!("{cover_hash}.png"))
    }

    // JUSTIFY(default/T0): Windows-only cache-path validation is pure and performs no
    // file access or process-global mutation.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_invalid_cover_hash_cannot_resolve_cache_path() {
        for invalid in ["../escape", r"..\escape", "/absolute", r"C:\absolute", "a/b", r"a\b"] {
            assert_eq!(
                validated_cover_path_from_hash(invalid),
                None,
                "{invalid} must not resolve to a cache path"
            );
        }

        assert_eq!(
            validated_cover_path_from_hash("cover-a_1"),
            Some(cover_path_from_hash("cover-a_1"))
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_ready_bootstraps_from_cache_when_snapshot_exists() {
        let snapshot = desktop_media_test_snapshot();
        let mut model = DesktopMediaSessionModel::default();

        let update = model.on_ready(Some(snapshot.clone()));

        assert_eq!(
            update,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: true,
            }
        );
        assert_eq!(model.current_snapshot(), Some(&snapshot));
        assert!(model.bootstrap_key().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_bootstrap_result_is_dropped_when_epoch_changed() {
        let mut model = DesktopMediaSessionModel::default();
        let stale_key = model.begin_bootstrap();
        model.clear_current_session();

        let update = model.apply_bootstrap_result(stale_key, desktop_media_test_snapshot());

        assert_eq!(update, SessionUpdate::Noop);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_no_effective_track_clears_session_instead_of_showing_fallback_row() {
        let mut model = DesktopMediaSessionModel::from_snapshot(desktop_media_test_snapshot());

        let update = model.apply_player_state(None);

        assert_eq!(update, SessionUpdate::Clear);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_missing_cover_requests_ensure_only_once_per_hash() {
        let mut model = DesktopMediaSessionModel::default();
        let playback = desktop_media_test_playback_with_cover("cover-a");

        let first = model.apply_playback(playback.clone(), None);
        let second = model.apply_playback(playback, None);

        assert_eq!(
            first,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: true,
            }
        );
        assert_eq!(
            second,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: false,
            }
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_missing_cover_still_republishes_changed_snapshot_without_repeating_request() {
        let mut model = DesktopMediaSessionModel::default();
        let first = model.apply_playback(desktop_media_test_playback_with_cover("cover-a"), None);
        let mut changed = desktop_media_test_playback_with_cover("cover-a");
        changed.position_ms = Some(43_000);

        let second = model.apply_playback(changed, None);

        assert_eq!(
            first,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: true,
            }
        );
        assert_eq!(
            second,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: false,
            }
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_bootstrap_snapshot_requests_missing_cover() {
        let mut model = DesktopMediaSessionModel::default();
        let bootstrap_key = model.begin_bootstrap();

        let update = model.apply_bootstrap_result(bootstrap_key, desktop_media_test_snapshot());

        assert_eq!(
            update,
            SessionUpdate::RequestCover {
                cover_hash: "cover-a".to_string(),
                issue_request: true,
            }
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_remote_cover_download_republishes_only_for_current_identity() {
        let mut model = DesktopMediaSessionModel::from_snapshot(desktop_media_test_snapshot());
        let stale_key = ActiveSessionKey {
            epoch: 0,
            zone_id: Some("zone-stale".to_string()),
            playback_source: None,
            music_id: Some(test_music_id("music-stale")),
            cover_hash: Some("cover-stale".to_string()),
        };

        let stale = model.apply_cover_downloaded(stale_key, desktop_media_test_cover_url());
        let current = model.apply_cover_downloaded(model.active_key().clone(), desktop_media_test_cover_url());

        assert_eq!(stale, SessionUpdate::Noop);
        assert!(matches!(current, SessionUpdate::Publish(_)));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_unchanged_snapshot_is_not_republished() {
        let snapshot = desktop_media_test_snapshot();
        let mut model = DesktopMediaSessionModel::from_snapshot(snapshot.clone());

        let update = model.apply_snapshot(snapshot);

        assert_eq!(update, SessionUpdate::Noop);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn desktop_media_existing_cover_hash_publishes_file_url() {
        let mut model = DesktopMediaSessionModel::default();
        let playback = desktop_media_test_playback_with_cover("cover-a");

        let update = model.apply_playback(playback, Some(desktop_media_test_cover_path("cover-a")));

        let SessionUpdate::Publish(snapshot) = update else {
            panic!("expected publish update");
        };
        let cover_url = snapshot.cover_url.expect("missing cover url");
        assert!(cover_url.starts_with("file://"));
        assert!(cover_url.ends_with("cover-a.png"));
    }

    #[cfg(target_os = "windows")]
    fn desktop_media_session_authority(
        revision: u64,
        zone_id: &str,
        phase: AuthorityLifecyclePhase,
    ) -> ZoneControlAuthoritySnapshot {
        let authority = match phase {
            AuthorityLifecyclePhase::Active => ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            AuthorityLifecyclePhase::Frozen => ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target(zone_id.to_string())),
            },
            AuthorityLifecyclePhase::Unestablished | AuthorityLifecyclePhase::MissingAfterEstablished => {
                ZoneControlAuthorityState::Frozen { last_target: None }
            }
        };
        ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: revision,
            authority,
            summaries: Vec::new(),
        }
    }

    #[cfg(target_os = "windows")]
    fn desktop_media_session_cursor(seed: bool) -> PlayCursor {
        PlayCursor::ExplicitEntry {
            entry_id: if seed {
                MusicListEntryId::new()
            } else {
                MusicListEntryId::default()
            },
        }
    }

    #[cfg(target_os = "windows")]
    fn desktop_media_session_full_state(
        revision: u64,
        zone_id: &str,
        music_seed: &str,
        cursor: Option<PlayCursor>,
    ) -> lianyin_share::structs::player_state::PlayerState {
        lianyin_share::structs::player_state::PlayerState {
            zone_id: zone_id.to_string(),
            control_authority_revision: Some(revision),
            play_cursor: cursor,
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                buffer_fill: 1.0,
            }),
            music_id: Some(test_music_id(music_seed)),
            cover_hash: Some(format!("cover-{music_seed}")),
            title: Some(format!("Song {music_seed}")),
            artist: Some(format!("Artist {music_seed}")),
            album: Some(format!("Album {music_seed}")),
            ..Default::default()
        }
    }

    // JUSTIFY(default/T0): Windows cfg selects the contract only; these tests are pure memory,
    // perform no IO/COM/sleep, and are fast and parallel-safe under nextest.
    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_revision_phase_and_zone_rotate_generation_but_metadata_completion_does_not() {
        let mut builder = DesktopMediaSnapshotBuilder::default();
        let authority_a = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority_a, AuthorityLifecyclePhase::Active);
        let first = builder.attempt_key().cloned().expect("first attempt");

        let mut full = desktop_media_session_full_state(1, "zone-a", "a", None);
        full.title = None;
        assert_eq!(
            builder.apply_exact_full_read(&first, full),
            BuilderUpdate::DesiredChanged
        );
        let session_generation = builder
            .ready_session_key()
            .expect("ready after exact read")
            .attempt_key
            .local_generation;
        let metadata_patch = lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            title: Some("Completed title".to_string()),
            ..Default::default()
        };
        assert_eq!(
            builder.apply_partial_patch(&metadata_patch),
            BuilderUpdate::DesiredChanged
        );
        assert_eq!(
            builder
                .ready_session_key()
                .expect("still ready")
                .attempt_key
                .local_generation,
            session_generation
        );

        let authority_b = desktop_media_session_authority(2, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority_b, AuthorityLifecyclePhase::Active);
        let after_revision = builder.attempt_key().expect("revision attempt").local_generation;
        assert!(after_revision > session_generation);
        let authority_b_frozen = desktop_media_session_authority(2, "zone-a", AuthorityLifecyclePhase::Frozen);
        builder.begin_attempt(&authority_b_frozen, AuthorityLifecyclePhase::Frozen);
        let after_phase = builder.attempt_key().expect("phase attempt").local_generation;
        assert!(after_phase > after_revision);
        let authority_c = desktop_media_session_authority(2, "zone-b", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority_c, AuthorityLifecyclePhase::Active);
        assert!(builder.attempt_key().expect("zone attempt").local_generation > after_phase);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_a_b_a_rejects_first_a_response() {
        let mut builder = DesktopMediaSnapshotBuilder::default();
        let a = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        let mut b = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        if let ZoneControlAuthorityState::Active { target } = &mut b.authority {
            target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap();
            b.local_endpoint_id = Some(target.host_endpoint_id);
        }
        builder.begin_attempt(&a, AuthorityLifecyclePhase::Active);
        let first_a = builder.attempt_key().cloned().expect("first A");
        builder.begin_attempt(&b, AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&a, AuthorityLifecyclePhase::Active);

        assert_eq!(
            builder.apply_exact_full_read(&first_a, desktop_media_session_full_state(1, "zone-a", "a", None)),
            BuilderUpdate::Noop
        );
        assert!(builder.ready_session_key().is_none());

        let before_missing = builder.attempt_key().expect("latest A").local_generation;
        builder.begin_attempt(
            &ZoneControlAuthoritySnapshot::default(),
            AuthorityLifecyclePhase::MissingAfterEstablished,
        );
        builder.begin_attempt(&a, AuthorityLifecyclePhase::Active);
        assert!(
            builder.attempt_key().expect("A after missing").local_generation > before_missing,
            "temporary missing authority must not reset local generation"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_initial_exact_bootstrap_materializes_without_second_generation_bump() {
        let mut builder = DesktopMediaSnapshotBuilder::default();
        let authority = desktop_media_session_authority(7, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().expect("attempt");

        assert_eq!(
            builder.apply_exact_full_read(
                &attempt,
                desktop_media_session_full_state(7, "zone-a", "a", Some(desktop_media_session_cursor(false))),
            ),
            BuilderUpdate::DesiredChanged
        );
        assert_eq!(
            builder.ready_session_key().expect("ready").attempt_key.local_generation,
            attempt.local_generation
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_changed_music_or_cursor_requires_second_exact_response() {
        for replacement in ["music", "cursor_none", "cursor_replaced"] {
            let mut builder = DesktopMediaSnapshotBuilder::default();
            let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
            builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
            let initial = builder.attempt_key().cloned().expect("initial");
            let initial_cursor = desktop_media_session_cursor(false);
            assert_eq!(
                builder.apply_exact_full_read(
                    &initial,
                    desktop_media_session_full_state(1, "zone-a", "a", Some(initial_cursor.clone())),
                ),
                BuilderUpdate::DesiredChanged
            );

            let changed_state = match replacement {
                "music" => desktop_media_session_full_state(1, "zone-a", "b", Some(initial_cursor.clone())),
                "cursor_none" => desktop_media_session_full_state(1, "zone-a", "a", None),
                _ => desktop_media_session_full_state(1, "zone-a", "a", Some(desktop_media_session_cursor(true))),
            };
            let changed_identity = (changed_state.music_id.clone(), changed_state.play_cursor.clone());
            assert_eq!(
                builder.apply_exact_full_read(&initial, changed_state.clone()),
                BuilderUpdate::PendingFullRead,
                "{replacement}"
            );
            assert!(builder.ready_session_key().is_none(), "{replacement}");
            let rotated = builder.attempt_key().cloned().expect("rotated");
            assert!(rotated.local_generation > initial.local_generation, "{replacement}");
            assert_eq!(
                builder.apply_exact_full_read(&rotated, changed_state),
                BuilderUpdate::DesiredChanged,
                "{replacement}"
            );
            let ready = builder.ready_session_key().expect("ready on second exact");
            assert_eq!(
                (ready.content_identity.music_id().cloned(), ready.play_cursor.clone()),
                changed_identity
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_raw_partial_cannot_establish_ready_and_position_only_does_not_request_full_read() {
        let mut builder = DesktopMediaSnapshotBuilder::default();
        let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let patch = lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            music_id: Some(test_music_id("a")),
            title: Some("Cached title".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 1_000,
                total_ms: 10_000,
                buffer_fill: 0.5,
            }),
            ..Default::default()
        };

        assert_eq!(builder.apply_partial_patch(&patch), BuilderUpdate::PendingFullRead);
        assert!(builder.ready_session_key().is_none());
        let position_only = lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            playback_position: patch.playback_position,
            ..Default::default()
        };
        assert_eq!(builder.apply_partial_patch(&position_only), BuilderUpdate::Noop);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_partial_patch_requires_exact_attempt_revision_and_zone_before_mutation() {
        let authority = desktop_media_session_authority(7, "zone-a", AuthorityLifecyclePhase::Active);
        let mut builder = DesktopMediaSnapshotBuilder::default();
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().expect("attempt");
        builder.apply_exact_full_read(&attempt, desktop_media_session_full_state(7, "zone-a", "a", None));
        let expected = builder.desired_snapshot().cloned().expect("established desired");

        let patches = [
            PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(6),
                playback_state: Some(PlaybackState::Stopped),
                ..Default::default()
            },
            PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(6),
                title: Some("stale title".to_string()),
                ..Default::default()
            },
            PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: None,
                playback_state: Some(PlaybackState::Stopped),
                title: Some("unbound title".to_string()),
                ..Default::default()
            },
            PlayerState {
                zone_id: String::new(),
                control_authority_revision: Some(7),
                playback_state: Some(PlaybackState::Stopped),
                title: Some("empty-zone title".to_string()),
                ..Default::default()
            },
            PlayerState {
                zone_id: "zone-b".to_string(),
                control_authority_revision: Some(7),
                playback_state: Some(PlaybackState::Stopped),
                title: Some("other-zone title".to_string()),
                ..Default::default()
            },
        ];

        for patch in patches {
            assert_eq!(builder.apply_partial_patch(&patch), BuilderUpdate::Noop);
            assert_eq!(builder.desired_snapshot(), Some(&expected));
            assert_eq!(builder.ready_session_key(), Some(&expected.session_key));
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_empty_active_or_frozen_authority_zone_cannot_establish_or_drive_session() {
        for phase in [AuthorityLifecyclePhase::Active, AuthorityLifecyclePhase::Frozen] {
            let valid = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
            let empty = desktop_media_session_authority(2, "", phase);
            let mut builder = DesktopMediaSnapshotBuilder::default();
            builder.begin_attempt(&valid, AuthorityLifecyclePhase::Active);
            let valid_attempt = builder.attempt_key().cloned().expect("valid attempt");
            builder.apply_exact_full_read(&valid_attempt, desktop_media_session_full_state(1, "zone-a", "a", None));

            builder.begin_attempt(&empty, phase);

            assert!(builder.attempt_key().is_none(), "{phase:?}");
            assert!(builder.ready_session_key().is_none(), "{phase:?}");
            assert!(builder.desired_snapshot().is_none(), "{phase:?}");
            assert_eq!(
                builder.apply_partial_patch(&PlayerState {
                    zone_id: String::new(),
                    control_authority_revision: Some(2),
                    playback_state: Some(PlaybackState::Stopped),
                    title: Some("must not apply".to_string()),
                    ..Default::default()
                }),
                BuilderUpdate::Noop,
                "{phase:?}"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_full_read_fallbacks_and_some_to_none_clears_optional_fields() {
        let mut builder = DesktopMediaSnapshotBuilder::default();
        let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().expect("attempt");
        let initial = desktop_media_session_full_state(1, "zone-a", "a", None);
        assert_eq!(
            builder.apply_exact_full_read(&attempt, initial),
            BuilderUpdate::DesiredChanged
        );
        let mut cleared = desktop_media_session_full_state(1, "zone-a", "a", None);
        cleared.title = None;
        cleared.artist = Some(String::new());
        cleared.album = None;
        cleared.cover_hash = None;
        cleared.playback_position = None;
        assert_eq!(
            builder.apply_exact_full_read(&attempt, cleared),
            BuilderUpdate::DesiredChanged
        );
        let desired = builder.desired_snapshot().expect("desired");
        assert_eq!(desired.metadata.title, default_playback_fallback_text().title.clone());
        assert_eq!(desired.metadata.artist, "V.A");
        assert_eq!(desired.metadata.album, None);
        assert_eq!(desired.metadata.duration_ms, None);
        assert_eq!(desired.cover_url, None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_preserves_exact_baseline_during_unknown_selection() {
        use lianyin_share::structs::player_state::{PlaybackSelectionPhase, PlaybackSelectionProjection};

        let mut builder = DesktopMediaSnapshotBuilder::default();
        let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().unwrap();
        builder.apply_exact_full_read(&attempt, desktop_media_session_full_state(1, "zone-a", "a", None));
        let original = builder.desired_snapshot().cloned().unwrap();
        let waiting = PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Buffering),
            playback_position: Some(PlaybackPosition::default()),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Idle,
                can_seek: false,
                live_program: None,
            }),
            title: Some(String::new()),
            selection: Some(PlaybackSelectionProjection {
                request_id: 1,
                phase: PlaybackSelectionPhase::Preparing,
                can_navigate: false,
            }),
            ..Default::default()
        };

        assert_eq!(builder.apply_partial_patch(&waiting), BuilderUpdate::DesiredChanged);
        assert_eq!(builder.apply_exact_full_read(&attempt, waiting), BuilderUpdate::Noop);
        let held = builder.desired_snapshot().unwrap();
        assert_eq!(held.session_key, original.session_key);
        assert_eq!(held.metadata, original.metadata);
        assert_eq!(held.playback.position_ms, original.playback.position_ms);
        assert_eq!(held.playback.playback_state, PlaybackState::Buffering);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_exact_stopped_or_error_clears_established_ready_session() {
        for terminal_state in [PlaybackState::Stopped, PlaybackState::Error] {
            let mut builder = DesktopMediaSnapshotBuilder::default();
            let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
            builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
            let attempt = builder.attempt_key().cloned().expect("attempt");
            assert_eq!(
                builder.apply_exact_full_read(&attempt, desktop_media_session_full_state(1, "zone-a", "a", None),),
                BuilderUpdate::DesiredChanged
            );
            let mut terminal = desktop_media_session_full_state(1, "zone-a", "a", None);
            terminal.playback_state = Some(terminal_state);
            terminal.music_id = None;

            assert_eq!(
                builder.apply_exact_full_read(&attempt, terminal),
                BuilderUpdate::ClearDesired,
                "{terminal_state:?}"
            );
            assert!(builder.ready_session_key().is_none(), "{terminal_state:?}");
            assert!(builder.desired_snapshot().is_none(), "{terminal_state:?}");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_frozen_inherits_only_direct_published_active_predecessor_once() {
        let authority = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
        let frozen_a = desktop_media_session_authority(2, "zone-a", AuthorityLifecyclePhase::Frozen);
        let mut builder = DesktopMediaSnapshotBuilder::default();
        builder.begin_attempt(&authority, AuthorityLifecyclePhase::Active);
        let attempt = builder.attempt_key().cloned().expect("attempt");
        builder.apply_exact_full_read(&attempt, desktop_media_session_full_state(1, "zone-a", "a", None));
        let published = builder.ready_session_key().cloned().expect("published candidate");
        builder.mark_published(&published);

        builder.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
        assert_eq!(
            builder.inherit_active_to_frozen(&frozen_a),
            BuilderUpdate::DesiredChanged
        );
        assert!(matches!(
            builder.baseline.as_ref().map(|baseline| &baseline.provenance),
            Some(DesktopMediaBaselineProvenance::InheritedPublishedSession {
                previous_session_key
            }) if previous_session_key == &published
        ));
        assert_eq!(
            builder.inherit_active_to_frozen(&frozen_a),
            BuilderUpdate::PendingFullRead,
            "the direct Active predecessor may be inherited only once"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn desktop_media_session_published_active_predecessor_is_invalidated_by_non_direct_transitions() {
        fn published_active_builder() -> (DesktopMediaSnapshotBuilder, ZoneControlAuthoritySnapshot) {
            let active = desktop_media_session_authority(1, "zone-a", AuthorityLifecyclePhase::Active);
            let mut builder = DesktopMediaSnapshotBuilder::default();
            builder.begin_attempt(&active, AuthorityLifecyclePhase::Active);
            let attempt = builder.attempt_key().cloned().expect("attempt");
            builder.apply_exact_full_read(
                &attempt,
                desktop_media_session_full_state(1, "zone-a", "a", Some(desktop_media_session_cursor(false))),
            );
            let published = builder.ready_session_key().cloned().expect("published");
            builder.mark_published(&published);
            (builder, active)
        }

        let frozen_a = desktop_media_session_authority(2, "zone-a", AuthorityLifecyclePhase::Frozen);
        let frozen_b = desktop_media_session_authority(2, "zone-b", AuthorityLifecyclePhase::Frozen);

        for terminal_state in [PlaybackState::Stopped, PlaybackState::Error] {
            let (mut terminal, _) = published_active_builder();
            assert_eq!(
                terminal.apply_partial_patch(&PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(1),
                    playback_state: Some(terminal_state),
                    ..Default::default()
                }),
                BuilderUpdate::ClearDesired,
                "{terminal_state:?}"
            );
            terminal.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
            assert_eq!(
                terminal.inherit_active_to_frozen(&frozen_a),
                BuilderUpdate::PendingFullRead,
                "{terminal_state:?}"
            );
        }

        let (mut missing, _) = published_active_builder();
        missing.begin_attempt(
            &ZoneControlAuthoritySnapshot::default(),
            AuthorityLifecyclePhase::MissingAfterEstablished,
        );
        missing.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
        assert_eq!(
            missing.inherit_active_to_frozen(&frozen_a),
            BuilderUpdate::PendingFullRead
        );

        let (mut wrong_zone_chain, _) = published_active_builder();
        wrong_zone_chain.begin_attempt(&frozen_b, AuthorityLifecyclePhase::Frozen);
        assert_eq!(
            wrong_zone_chain.inherit_active_to_frozen(&frozen_b),
            BuilderUpdate::PendingFullRead
        );
        wrong_zone_chain.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
        assert_eq!(
            wrong_zone_chain.inherit_active_to_frozen(&frozen_a),
            BuilderUpdate::PendingFullRead,
            "Active A -> Frozen B -> Frozen A must not revive A"
        );

        let (mut active_revision_chain, _) = published_active_builder();
        let active_revision_2 = desktop_media_session_authority(2, "zone-a", AuthorityLifecyclePhase::Active);
        active_revision_chain.begin_attempt(&active_revision_2, AuthorityLifecyclePhase::Active);
        active_revision_chain.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
        assert_eq!(
            active_revision_chain.inherit_active_to_frozen(&frozen_a),
            BuilderUpdate::PendingFullRead
        );

        for rotate_cursor in [false, true] {
            let (mut rotated, _) = published_active_builder();
            let patch = if rotate_cursor {
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(1),
                    play_cursor: Some(desktop_media_session_cursor(true)),
                    ..Default::default()
                }
            } else {
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(1),
                    music_id: Some(test_music_id("b")),
                    ..Default::default()
                }
            };
            assert_eq!(rotated.apply_partial_patch(&patch), BuilderUpdate::PendingFullRead);
            rotated.begin_attempt(&frozen_a, AuthorityLifecyclePhase::Frozen);
            assert_eq!(
                rotated.inherit_active_to_frozen(&frozen_a),
                BuilderUpdate::PendingFullRead
            );
        }
    }
}
