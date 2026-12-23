use std::{borrow::Cow, sync::Arc};

use bevy::prelude::*;
use lianyin_share::structs::player_state::{
    PlaybackBackgroundIdentity, PlaybackPosition, PlaybackSelectionPhase, PlaybackState, PlayerState,
};
use lianyin_share::structs::zone_control::ZoneTarget;

use crate::{
    playback_display::{PlaybackFallbackText, default_playback_fallback_text, live_program_text, uses_song_metadata},
    ui::{
        playback_display_clock::PlaybackDisplayClock,
        player_state_cache::{PlayerStateCache, PlayerStateHydrationState},
    },
};

#[derive(Resource, Default, Clone, Debug)]
pub struct CurrentZonePlaybackProjection {
    pub(super) feedback: Option<super::selection_feedback::PendingSelectionFeedback>,
    pub(super) queue_entry_after_source: Option<super::selection_feedback::QueueEntryAfterSource>,
    target: Option<ZoneTarget>,
    host_runtime_epoch: Option<uuid::Uuid>,
    transport_available: bool,
    snapshot: Option<Arc<PlayerState>>,
    presentation: PlaybackPresentation,
    retained: Option<RetainedTrack>,
    hydration_state: PlayerStateHydrationState,
    title_text: String,
    artist_text: String,
}

#[derive(Clone, Debug)]
struct RetainedTrack {
    snapshot: Arc<PlayerState>,
    position: Option<PlaybackPosition>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PlaybackPresentation {
    pub(crate) idle: bool,
    pub(crate) preparing_source: bool,
    pub(crate) retain_track_details: bool,
    pub(crate) live: bool,
    pub(crate) seek_blocked: bool,
    pub(crate) standalone_input: bool,
}

impl PlaybackPresentation {
    pub(crate) fn from_state(state: &PlayerState) -> Self {
        let source = state.playback_source.as_ref();
        let phase = state
            .selection
            .map_or(PlaybackSelectionPhase::Adopted, |selection| selection.phase);
        let uncommitted = phase != PlaybackSelectionPhase::Adopted;
        let idle = source.map_or(
            state.music_id.is_none() && state.playback_state == Some(PlaybackState::Stopped),
            |source| source.background == PlaybackBackgroundIdentity::Idle,
        );
        let waiting =
            super::playback_control_for_display(state.playback_control, state.playback_state).waiting_for_playback;
        let preparing_source = phase == PlaybackSelectionPhase::Preparing || (idle && waiting);
        let has_track_details = state.title.as_deref().is_some_and(|title| !title.is_empty());
        // Only an adopted background has a resolved seek capability. Programme tags
        // are optional metadata even when that background is a live stream.
        let live = !uncommitted
            && source.is_some_and(|source| source.background != PlaybackBackgroundIdentity::Idle && !source.can_seek);
        Self {
            idle: idle && !preparing_source && !(uncommitted && has_track_details),
            preparing_source,
            retain_track_details: preparing_source && !has_track_details,
            live: live
                && !(crate::playback_display::has_input_track(state)
                    && state.playback_position.as_ref().is_some_and(|p| p.total_ms > 0)),
            seek_blocked: idle || uncommitted || live,
            standalone_input: state.has_input_background() && state.music_list_id.is_none() && !state.can_navigate(),
        }
    }
}

impl CurrentZonePlaybackProjection {
    pub(crate) fn zone_id(&self) -> Option<&str> {
        self.target.as_ref().map(|target| target.zone_id.as_str())
    }

    pub(crate) fn target(&self) -> Option<&ZoneTarget> {
        self.target.as_ref()
    }

    pub(crate) fn host_runtime_epoch(&self) -> Option<uuid::Uuid> {
        self.host_runtime_epoch
    }

    pub(crate) fn transport_available(&self) -> bool {
        self.transport_available
    }

    pub(crate) fn snapshot(&self) -> Option<&PlayerState> {
        self.snapshot.as_deref()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "windows")))]
    pub(crate) fn confirmed_snapshot<'a>(&'a self, cache: Option<&'a PlayerStateCache>) -> Option<&'a PlayerState> {
        if self.feedback.is_some() {
            cache?.effective_current_state()
        } else {
            self.snapshot()
        }
    }

    pub(crate) fn presentation(&self) -> PlaybackPresentation {
        self.presentation
    }

    pub(crate) fn snapshot_shared(&self) -> Option<Arc<PlayerState>> {
        self.snapshot.clone()
    }

    pub(crate) fn displayed_snapshot(&self) -> Option<&PlayerState> {
        self.retained_details()
            .map(|track| track.snapshot.as_ref())
            .or(self.snapshot())
    }

    pub(crate) fn retained_snapshot_shared(&self) -> Option<Arc<PlayerState>> {
        self.retained_details().map(|track| track.snapshot.clone())
    }

    pub(crate) fn retains_displayed_track(&self) -> bool {
        self.retained_details().is_some()
    }

    fn retained_details(&self) -> Option<&RetainedTrack> {
        self.retained
            .as_ref()
            .filter(|_| self.presentation().retain_track_details)
    }

    pub(crate) fn retained_cover_state(&self) -> Option<Arc<PlayerState>> {
        self.retained_for_cover().map(|track| track.snapshot.clone())
    }

    pub(crate) fn displayed_cover(&self) -> Option<&str> {
        self.retained_for_cover()
            .map(|track| track.snapshot.as_ref())
            .or(self.snapshot())?
            .cover_hash
            .as_deref()
            .filter(|hash| !hash.is_empty())
    }

    fn retained_for_cover(&self) -> Option<&RetainedTrack> {
        self.retained.as_ref().filter(|track| {
            track
                .snapshot
                .cover_hash
                .as_deref()
                .is_some_and(|hash| !hash.is_empty())
                && self.snapshot().is_some_and(|state| {
                    self.presentation().retain_track_details || state.cover_hash.as_deref().is_none_or(str::is_empty)
                })
        })
    }

    pub(crate) fn display_position(&self, clock: Option<&PlaybackDisplayClock>) -> Option<PlaybackPosition> {
        if let Some(track) = self.retained_details() {
            return track.position.clone();
        }
        clock
            .filter(|clock| clock.matches_projection(self))
            .and_then(PlaybackDisplayClock::cached_effective_position)
            .or_else(|| self.snapshot()?.playback_position.clone())
    }

    pub(crate) fn hydration_state(&self) -> PlayerStateHydrationState {
        self.hydration_state
    }

    pub(crate) fn title_text(&self) -> &str {
        &self.title_text
    }

    pub(crate) fn artist_text(&self) -> &str {
        &self.artist_text
    }
}

// Missing fields in a partial update must not clear text already on screen.
// Explicitly empty song metadata uses the caller's localized fallback.
pub(crate) fn playback_text<'a>(
    state: &'a PlayerState,
    fallback: &'a PlaybackFallbackText,
) -> (Option<Cow<'a, str>>, Option<Cow<'a, str>>) {
    if let Some((title, subtitle)) = live_program_text(state.playback_source.as_ref(), state.title.as_deref()) {
        return (Some(Cow::Owned(title)), Some(Cow::Owned(subtitle)));
    }
    let title = state
        .title
        .as_deref()
        .map(|text| Cow::Borrowed(if text.is_empty() { fallback.title.as_str() } else { text }));
    let artist = if displays_song_artist(state) {
        state.artist.as_deref().map(|text| {
            Cow::Borrowed(if text.is_empty() {
                fallback.artist.as_str()
            } else {
                text
            })
        })
    } else {
        Some(Cow::Borrowed(""))
    };
    (title, artist)
}

fn displays_song_artist(state: &PlayerState) -> bool {
    uses_song_metadata(state)
        || state
            .selection
            .is_some_and(|selection| selection.phase != PlaybackSelectionPhase::Adopted)
}

#[cfg(test)]
pub(crate) fn project_current_zone_playback(cache: &PlayerStateCache) -> CurrentZonePlaybackProjection {
    let mut projection = CurrentZonePlaybackProjection::default();
    refresh_current_zone_projection(&mut projection, cache);
    projection
}

pub(crate) fn refresh_current_zone_projection(
    projection: &mut CurrentZonePlaybackProjection,
    cache: &PlayerStateCache,
) {
    refresh_projection_with_clock(projection, cache, None);
}

pub(crate) fn refresh_projection_with_clock(
    projection: &mut CurrentZonePlaybackProjection,
    cache: &PlayerStateCache,
    clock: Option<&PlaybackDisplayClock>,
) {
    let authoritative = cache.effective_current_state();
    if let Some(entry) = projection.queue_entry_after_source.as_mut()
        && !entry.observe(cache, authoritative)
    {
        projection.queue_entry_after_source = None;
    }
    if projection.feedback.as_ref().is_some_and(|feedback| {
        cache.effective_current_target() != Some(&feedback.target)
            || cache
                .control_authority_snapshot
                .as_ref()
                .map(|snapshot| snapshot.control_authority_revision)
                != Some(feedback.selection_revision)
            || feedback.accepted_input.is_some_and(|(session, accepted)| {
                let current = cache.current_playback_guard().and_then(|guard| guard.remote);
                current.is_none_or(|remote| {
                    remote.host_runtime_epoch != session.host_runtime_epoch
                        || remote.membership_id != session.membership_id
                }) || cache
                    .shared_snapshot(&feedback.target)
                    .is_some_and(|snapshot| snapshot.input_id >= accepted)
            })
            || (cache
                .control_authority_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.local_endpoint_id)
                == Some(feedback.target.host_endpoint_id)
                && authoritative
                    .and_then(|state| state.selection)
                    .is_some_and(|selection| selection.request_id >= feedback.id))
    }) {
        projection.feedback = None;
    }
    let state = projection
        .feedback
        .as_ref()
        .map(|feedback| &feedback.snapshot)
        .or(authoritative);
    let target = cache.effective_current_target();
    let epoch = target
        .and_then(|target| cache.shared_snapshot(target))
        .map(|snapshot| snapshot.host_runtime_epoch);
    let presentation = state.map(PlaybackPresentation::from_state).unwrap_or_default();
    if projection.target.as_ref() != target
        || projection.host_runtime_epoch != epoch
        || !(presentation.retain_track_details
            || (presentation.preparing_source
                && state.is_some_and(|state| state.cover_hash.as_deref().is_none_or(str::is_empty))))
    {
        projection.retained = None;
    } else if projection.retained.is_none()
        && let Some(previous) = projection.snapshot.as_ref().filter(|previous| {
            !projection.presentation.idle && previous.title.as_deref().is_some_and(|title| !title.is_empty())
        })
    {
        projection.retained = Some(RetainedTrack {
            snapshot: previous.clone(),
            position: projection.display_position(clock),
        });
    }
    let display = projection
        .retained
        .as_ref()
        .filter(|_| presentation.retain_track_details)
        .map(|track| track.snapshot.as_ref())
        .or(state);
    let fallback = default_playback_fallback_text();
    let (title, artist) = display.map(|state| playback_text(state, fallback)).unwrap_or_default();
    let title = title.as_deref().unwrap_or(&fallback.title);
    let artist = artist.as_deref().unwrap_or(&fallback.artist);
    if projection.title_text != title {
        projection.title_text.clear();
        projection.title_text.push_str(title);
    }
    if projection.artist_text != artist {
        projection.artist_text.clear();
        projection.artist_text.push_str(artist);
    }
    if projection.target.as_ref() != target {
        projection.target = target.cloned();
    }
    let local = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.local_endpoint_id);
    projection.host_runtime_epoch = epoch;
    projection.transport_available =
        target.is_some_and(|target| local == Some(target.host_endpoint_id) || cache.shared_target_available(target));
    projection.hydration_state = cache.effective_current_hydration_state();
    projection.presentation = presentation;
    // Cache publication owns the snapshot; consumers share it across World mutations.
    // It must stay immutable while an observer still uses the previous publication.
    projection.snapshot = state.cloned().map(Arc::new);
}

pub(crate) fn refresh_current_zone_projection_resource(world: &mut World) {
    if !world.contains_resource::<PlayerStateCache>() {
        return;
    }
    world.init_resource::<CurrentZonePlaybackProjection>();
    world.resource_scope(|world, mut projection: Mut<CurrentZonePlaybackProjection>| {
        refresh_projection_with_clock(
            &mut projection,
            world.resource::<PlayerStateCache>(),
            world.get_resource::<PlaybackDisplayClock>(),
        );
    });
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

    use lianyin_share::structs::player_state::{PlaybackState, PlayerState, ZoneInfo};

    use super::project_current_zone_playback;
    use crate::ui::player_state_cache::{PlayerStateCache, PlayerStateHydrationState};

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
    fn projection_prefers_current_zone_entry_and_shared_fallback_text() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-b".to_string(),
            title: Some("Other song".to_string()),
            artist: Some("Other artist".to_string()),
            ..Default::default()
        });
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            ..Default::default()
        });

        let mut projection = project_current_zone_playback(&cache);

        assert_eq!(projection.zone_id(), Some("zone-a"));
        assert_eq!(
            projection.snapshot().map(|state| state.zone_id.as_str()),
            Some("zone-a")
        );
        assert_eq!(projection.title_text(), "LianYin");
        assert_eq!(projection.artist_text(), "V.A");
        let previous = projection.snapshot_shared().unwrap();
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            title: Some("New song".into()),
            control_authority_revision: Some(1),
            ..Default::default()
        });
        super::refresh_current_zone_projection(&mut projection, &cache);
        assert_eq!(projection.title_text(), "New song");
        assert_eq!(
            previous.title, None,
            "a retained publication must not change under its consumer"
        );
        assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some("New song"));
    }

    #[test]
    fn audio_resource_projection_uses_source_title_without_song_artist() {
        use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};

        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: Vec::new(),
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input {
                    id: uuid::Uuid::from_u128(42),
                },
                can_seek: false,
                live_program: None,
            }),
            title: Some("PCM".into()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        let projection = project_current_zone_playback(&cache);
        assert_eq!(projection.title_text(), "PCM");
        assert_eq!(projection.artist_text(), "");
        let state = projection.snapshot().unwrap();
        assert!(projection.presentation().seek_blocked);
        assert!(projection.presentation().standalone_input);
        assert!(!state.can_navigate());
        assert!(state.clone().with_music_list_id("queue-a".into()).can_navigate());
    }

    #[test]
    fn live_program_updates_full_player_projection_from_zone_state() {
        use lianyin_share::structs::player_state::{LiveProgram, PlaybackBackgroundIdentity, PlaybackSourceProjection};

        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: Vec::new(),
        });
        let mut state = PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            title: Some("Fixture FM".into()),
            playback_state: Some(PlaybackState::Playing),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: false,
                live_program: None,
            }),
            ..Default::default()
        };
        for (program, title, subtitle) in [
            (
                Some(LiveProgram {
                    track_id: None,
                    title: "Artist A - Track A".into(),
                    artist: None,
                }),
                "Artist A - Track A",
                "Fixture FM",
            ),
            (
                Some(LiveProgram {
                    track_id: None,
                    title: "Show B".into(),
                    artist: None,
                }),
                "Show B",
                "Fixture FM",
            ),
            (None, "Fixture FM", ""),
        ] {
            state.playback_source.as_mut().unwrap().live_program = program;
            cache.apply_player_state_change(&state);
            let projection = project_current_zone_playback(&cache);
            assert_eq!(projection.title_text(), title);
            assert_eq!(projection.artist_text(), subtitle);
        }
    }

    #[test]
    fn projection_does_not_upgrade_hydration_from_partial_player_state_patch() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Paused),
            ..Default::default()
        });

        let projection = project_current_zone_playback(&cache);

        assert_eq!(projection.hydration_state(), PlayerStateHydrationState::ZoneInfoSeeded);
    }

    #[test]
    fn projection_prefers_authority_zone_over_legacy_current_zone() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            title: Some("Legacy song".to_string()),
            ..Default::default()
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-b".to_string(),
            title: Some("Authority song".to_string()),
            ..Default::default()
        });
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });

        let projection = project_current_zone_playback(&cache);

        assert_eq!(projection.zone_id(), Some("zone-b"));
        assert_eq!(
            projection.snapshot().and_then(|state| state.title.as_deref()),
            Some("Authority song")
        );
    }
}
