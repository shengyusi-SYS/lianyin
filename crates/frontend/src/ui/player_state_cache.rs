#[cfg(test)]
use lianyin_share::structs::{
    emit::ZoneSharedObservationMsg,
    player_state::ZoneControlAuthoritySnapshot,
    zone_control::{ZoneAccessError, ZoneSharedSnapshot},
};
use std::{ops::Deref, sync::Arc};

use bevy::prelude::*;
use lianyin_share::structs::{
    audio_input::ZoneAudioInputs,
    emit::ControlAuthorityChangedMsg,
    music::MusicMeta,
    player_state::{LiveZoneInfoResult, PlayerState, ZoneInfo, ZoneSyncSnapshot},
    zone_control::ZoneTarget,
};

pub use crate::playback_state::PlayerStateHydrationState;
use crate::playback_state::{PlaybackFacts, PlaybackStateStore};
pub(crate) use crate::playback_state::{SharedViewPublication, SharedViewReadStart};
use crate::ui::ui_event::{
    AudioInputsChangedEvent, ControlAuthorityChanged, LyricsAuthEpochChanged, MusicMetadataUpdated, PlayerStateChange,
    ZoneListChanged, ZoneSyncChanged,
};
use crate::ui::{
    playback_display_clock::PlaybackDisplayClock,
    playback_projection::current_zone::{CurrentZonePlaybackProjection, refresh_projection_with_clock},
};

#[cfg(test)]
use lianyin_share::structs::{music::MusicId, player_state::ZoneControlAuthorityState};

#[cfg(test)]
mod shared_zones;

pub struct PlayerStateCachePlugin;

impl Plugin for PlayerStateCachePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PlayerStateCache>()
            .add_observer(on_audio_inputs_changed)
            .add_observer(on_zone_sync_changed)
            .add_observer(on_control_authority_changed)
            .add_observer(on_music_metadata_updated)
            .add_observer(on_lyrics_auth_epoch_changed)
            .add_observer(on_player_state_change)
            .add_observer(on_zone_list_changed);
    }
}

/// UI request state around an immutable publication of the common fact source.
#[derive(Resource, Default, Clone)]
pub struct PlayerStateCache {
    facts: Arc<PlaybackFacts>,
    store: Option<PlaybackStateStore>,
    /// Notices emitted after an atomic installation must not reduce the same facts again.
    pub(crate) installing_publication: bool,
    next_fallback_generation: u64,
    active_fallback: Option<PlayerStateFallbackAttempt>,
    /// Seed merge context only; committed authority owns the current target.
    pub(crate) last_applied_current_zone: Option<String>,
}

#[derive(Debug, Clone)]
struct PlayerStateFallbackAttempt {
    generation: u64,
    target_zone_id: Option<String>,
    baseline_realtime_version: Option<u64>,
}

impl Deref for PlayerStateCache {
    type Target = PlaybackFacts;
    fn deref(&self) -> &Self::Target {
        &self.facts
    }
}

impl From<PlaybackFacts> for PlayerStateCache {
    fn from(facts: PlaybackFacts) -> Self {
        Self {
            facts: Arc::new(facts),
            ..Default::default()
        }
    }
}

impl PlayerStateCache {
    pub(crate) fn apply_audio_inputs(&mut self, snapshot: ZoneAudioInputs) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_audio_inputs(snapshot);
            (applied, applied)
        })
    }

    pub(crate) fn apply_audio_inputs_read(
        &mut self,
        snapshot: ZoneAudioInputs,
        baseline: Option<(uuid::Uuid, u64)>,
    ) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_audio_inputs_read(snapshot, baseline);
            (applied, applied)
        })
    }

    pub(crate) fn effective_current_target(&self) -> Option<&ZoneTarget> {
        self.facts.effective_current_target()
    }

    pub(crate) fn current_playback_guard(&self) -> Option<lianyin_share::structs::invoke::PlaybackAuthorityGuard> {
        self.facts.current_playback_guard()
    }

    pub(crate) fn with_store(store: PlaybackStateStore) -> Self {
        Self {
            facts: store.snapshot(),
            store: Some(store),
            ..Default::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn facts_shared(&self) -> Arc<PlaybackFacts> {
        self.facts.clone()
    }

    /// Install facts only; request identities and seed context remain UI-owned.
    pub(crate) fn install_facts(&mut self, facts: Arc<PlaybackFacts>) {
        self.facts = facts;
    }

    fn sync_current_facts(&mut self) {
        if let Some(store) = &self.store {
            self.facts = store.snapshot();
        }
    }

    fn update_facts<R>(&mut self, update: impl FnOnce(&mut PlaybackFacts) -> (R, bool)) -> R {
        if let Some(store) = &self.store {
            let (result, facts) = store.update(update);
            self.facts = facts;
            result
        } else {
            update(Arc::make_mut(&mut self.facts)).0
        }
    }
    pub(crate) fn apply_zone_sync_snapshot(&mut self, snapshot: &ZoneSyncSnapshot) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_zone_sync_snapshot(snapshot);
            (applied, applied)
        })
    }

    #[cfg(test)]
    pub(crate) fn apply_control_authority_snapshot(&mut self, snapshot: &ZoneControlAuthoritySnapshot) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_control_authority_snapshot(snapshot);
            (applied, applied)
        })
    }

    pub(crate) fn apply_control_authority_publication(&mut self, publication: &ControlAuthorityChangedMsg) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_control_authority_publication(publication);
            (applied, applied)
        })
    }

    pub(crate) fn apply_player_state_change(&mut self, state: &PlayerState) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_player_state_change(state);
            (applied, applied)
        })
    }

    #[cfg(test)]
    pub(crate) fn apply_shared_observation(&mut self, observation: &ZoneSharedObservationMsg) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_shared_observation(observation);
            (applied, applied)
        })
    }

    #[cfg(test)]
    pub(crate) fn begin_shared_observation(&mut self, target: &ZoneTarget, generation: u64) -> bool {
        self.update_facts(|facts| {
            let applied = facts.begin_shared_observation(target, generation);
            (applied, applied)
        })
    }

    #[cfg(test)]
    pub(crate) fn apply_shared_snapshot(&mut self, generation: u64, snapshot: &ZoneSharedSnapshot) -> bool {
        self.update_facts(|facts| {
            let applied = facts.apply_shared_snapshot(generation, snapshot);
            (applied, applied)
        })
    }

    #[cfg(test)]
    pub(crate) fn mark_shared_unavailable(
        &mut self,
        target: &ZoneTarget,
        generation: u64,
        error: ZoneAccessError,
    ) -> bool {
        self.update_facts(|facts| {
            let applied = facts.mark_shared_unavailable(target, generation, error);
            (applied, applied)
        })
    }

    pub(crate) fn apply_zone_roster(&mut self, zones: &[ZoneInfo]) {
        self.update_facts(|facts| {
            facts.apply_zone_roster(zones);
            ((), true)
        });
    }

    pub(crate) fn apply_music_metadata_updated(&mut self, updates: &[MusicMeta]) {
        self.update_facts(|facts| {
            facts.apply_music_metadata_updated(updates);
            ((), true)
        });
    }

    pub(crate) fn apply_lyrics_auth_epoch_changed(&mut self, endpoint_id: &str, epoch: u64) {
        self.update_facts(|facts| {
            facts.apply_lyrics_auth_epoch_changed(endpoint_id, epoch);
            ((), true)
        });
    }

    pub(crate) fn apply_current_zone_changed(&mut self, zone_info: &ZoneInfo) {
        let same_zone = self.last_applied_current_zone.as_deref() == Some(zone_info.id.as_str());
        if !same_zone {
            self.active_fallback = None;
        }
        self.update_facts(|facts| {
            facts.record_realtime_event(&zone_info.id);
            facts.apply_current_zone_seed(zone_info, same_zone);
            ((), true)
        });
        self.last_applied_current_zone = Some(zone_info.id.clone());
    }

    pub(crate) fn apply_current_zone_snapshot_fallback(
        &mut self,
        generation: u64,
        snapshot: &LiveZoneInfoResult,
    ) -> bool {
        if !snapshot.runtime_fresh {
            return false;
        }
        let Some(fallback) = self.active_fallback.clone() else {
            return false;
        };
        if fallback.generation != generation || fallback.target_zone_id.as_deref() != Some(snapshot.info.id.as_str()) {
            return false;
        }
        let same_zone = self.last_applied_current_zone.as_deref() == Some(snapshot.info.id.as_str());
        let baseline = self.update_facts(|facts| {
            let current = facts.realtime_version(&snapshot.info.id);
            if fallback
                .baseline_realtime_version
                .is_some_and(|baseline| baseline != current)
            {
                return (None, false);
            }
            facts.apply_current_zone_seed(&snapshot.info, same_zone);
            (Some(current), true)
        });
        let Some(baseline) = baseline else {
            return false;
        };
        self.last_applied_current_zone = Some(snapshot.info.id.clone());
        if let Some(fallback) = self.active_fallback.as_mut() {
            fallback.target_zone_id = Some(snapshot.info.id.clone());
            fallback.baseline_realtime_version = Some(baseline);
        }
        true
    }

    pub(crate) fn begin_current_zone_hydration_fallback(&mut self) -> u64 {
        self.sync_current_facts();
        self.next_fallback_generation = self.next_fallback_generation.saturating_add(1);
        let target_zone_id = self.effective_current_zone_id().map(str::to_string);
        let baseline_realtime_version = target_zone_id.as_deref().map(|zone_id| self.realtime_version(zone_id));
        self.active_fallback = Some(PlayerStateFallbackAttempt {
            generation: self.next_fallback_generation,
            target_zone_id,
            baseline_realtime_version,
        });
        self.next_fallback_generation
    }

    pub(crate) fn current_hydration_fallback_baseline_realtime_version(&self, generation: u64) -> Option<u64> {
        self.active_fallback
            .as_ref()
            .filter(|fallback| fallback.generation == generation)
            .and_then(|fallback| fallback.baseline_realtime_version)
    }

    pub(crate) fn retarget_current_zone_hydration_fallback(&mut self, generation: u64, zone_id: &str) -> bool {
        self.sync_current_facts();
        let baseline = self.realtime_version(zone_id);
        let Some(fallback) = self.active_fallback.as_mut() else {
            return false;
        };
        if fallback.generation != generation {
            return false;
        }
        fallback.target_zone_id = Some(zone_id.to_string());
        fallback.baseline_realtime_version = Some(baseline);
        true
    }

    pub(crate) fn apply_player_state_hydration_fallback(&mut self, generation: u64, state: &PlayerState) -> bool {
        self.apply_player_state_hydration_fallback_inner(generation, None, None, state)
    }

    /// Restore calibration must check its captured authority inside the common source update.
    pub(crate) fn apply_player_state_hydration_fallback_with_authority(
        &mut self,
        generation: u64,
        baseline: Option<u64>,
        authority_revision: u64,
        state: &PlayerState,
    ) -> bool {
        self.apply_player_state_hydration_fallback_inner(generation, Some(baseline), Some(authority_revision), state)
    }

    fn apply_player_state_hydration_fallback_inner(
        &mut self,
        generation: u64,
        expected_baseline: Option<Option<u64>>,
        expected_authority: Option<u64>,
        state: &PlayerState,
    ) -> bool {
        let Some(fallback) = self.active_fallback.clone() else {
            return false;
        };
        if fallback.generation != generation || fallback.target_zone_id.as_deref() != Some(state.zone_id.as_str()) {
            return false;
        }
        if expected_baseline.is_some_and(|expected| expected != fallback.baseline_realtime_version) {
            return false;
        }
        let applied = self.update_facts(|facts| {
            if !facts.accepts_player_state_change(state)
                || fallback.baseline_realtime_version != Some(facts.realtime_version(&state.zone_id))
            {
                return (false, false);
            }
            if expected_authority.is_some_and(|expected| {
                expected == 0
                    || state.control_authority_revision != Some(expected)
                    || facts
                        .control_authority_snapshot
                        .as_ref()
                        .map(|snapshot| snapshot.control_authority_revision)
                        != Some(expected)
            }) {
                return (false, false);
            }
            facts.apply_hydrated_player_state(state);
            (true, true)
        });
        if applied {
            self.active_fallback = None;
        }
        applied
    }

    #[cfg(test)]
    pub(crate) fn current_state(&self) -> Option<&PlayerState> {
        let zone = self
            .effective_current_zone_id()
            .or(self.last_applied_current_zone.as_deref())?;
        self.states_by_zone.get(zone)
    }
}

fn refresh_projection(
    cache: &PlayerStateCache,
    projection: Option<ResMut<CurrentZonePlaybackProjection>>,
    clock: Option<Res<PlaybackDisplayClock>>,
) {
    if let Some(mut projection) = projection {
        refresh_projection_with_clock(&mut projection, cache, clock.as_deref());
    }
}

fn on_audio_inputs_changed(event: On<AudioInputsChangedEvent>, mut cache: ResMut<PlayerStateCache>) {
    if !cache.installing_publication {
        cache.apply_audio_inputs(event.0.clone());
    }
}

fn on_zone_sync_changed(
    ev: On<ZoneSyncChanged>,
    mut cache: ResMut<PlayerStateCache>,
    projection: Option<ResMut<CurrentZonePlaybackProjection>>,
    clock: Option<Res<PlaybackDisplayClock>>,
) {
    if cache.installing_publication {
        return;
    }
    if cache.apply_zone_sync_snapshot(&ev.snapshot)
        && cache.effective_current_zone_id() == Some(ev.snapshot.zone_id.as_str())
    {
        refresh_projection(&cache, projection, clock);
    }
}

fn on_control_authority_changed(
    ev: On<ControlAuthorityChanged>,
    mut cache: ResMut<PlayerStateCache>,
    projection: Option<ResMut<CurrentZonePlaybackProjection>>,
    clock: Option<Res<PlaybackDisplayClock>>,
) {
    if cache.installing_publication {
        return;
    }
    if cache.apply_control_authority_publication(&ev.publication()) {
        refresh_projection(&cache, projection, clock);
    }
}

fn on_music_metadata_updated(
    ev: On<MusicMetadataUpdated>,
    mut cache: ResMut<PlayerStateCache>,
    projection: Option<ResMut<CurrentZonePlaybackProjection>>,
    clock: Option<Res<PlaybackDisplayClock>>,
) {
    if cache.installing_publication {
        return;
    }
    let affects_current = cache
        .effective_current_state()
        .and_then(|state| state.music_id.as_ref())
        .is_some_and(|id| ev.0.metas.iter().any(|music| &music.id == id));
    cache.apply_music_metadata_updated(&ev.0.metas);
    if affects_current {
        refresh_projection(&cache, projection, clock);
    }
}

fn on_lyrics_auth_epoch_changed(ev: On<LyricsAuthEpochChanged>, mut cache: ResMut<PlayerStateCache>) {
    if cache.installing_publication {
        return;
    }
    cache.apply_lyrics_auth_epoch_changed(&ev.0.endpoint_id, ev.0.epoch);
}

fn on_player_state_change(
    ev: On<PlayerStateChange>,
    mut cache: ResMut<PlayerStateCache>,
    projection: Option<ResMut<CurrentZonePlaybackProjection>>,
    clock: Option<Res<PlaybackDisplayClock>>,
) {
    if ev.cache_already_applied {
        return;
    }
    // All accepted Zones still update the cache; this resource only presents the current one.
    if cache.apply_player_state_change(&ev.state)
        && cache.effective_current_zone_id() == Some(ev.state.zone_id.as_str())
    {
        refresh_projection(&cache, projection, clock);
    }
}

fn on_zone_list_changed(ev: On<ZoneListChanged>, mut cache: ResMut<PlayerStateCache>) {
    if cache.installing_publication {
        return;
    }
    cache.apply_zone_roster(&ev.zones);
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::emit::ControlAuthorityChangedMsg;
    use lianyin_share::structs::music::{MusicId, MusicListEntryId, MusicMeta};
    use lianyin_share::structs::player_state::{
        AuthorityLifecyclePhase, LiveZoneInfoResult, PlaybackOrderMode, PlaybackPosition, PlaybackState,
        PlaybackSummaryCompleteness, QueuePlaybackState, TrackInfo, ZoneControlAuthoritySnapshot,
        ZoneControlAuthorityState, ZoneInfo, ZoneSyncSnapshot,
    };
    use lianyin_share::structs::playlist_order::QueueWorkingOrderSummary;
    use lianyin_share::structs::query::PlayCursor;
    use uuid::Uuid;

    use super::{PlayerStateCache, PlayerStateHydrationState};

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

    fn authority_publication(publication_revision: u64, zone_id: &str) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 9,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target(zone_id.to_string()),
                },
                summaries: Vec::new(),
            },
        }
    }

    fn seeded_authority_publication(
        publication_revision: u64,
        control_authority_revision: u64,
        zone_id: &str,
        snapshot_version: u64,
    ) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target(zone_id.to_string()),
                },
                summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                    zone_id: zone_id.to_string(),
                    sync_state: lianyin_share::structs::player_state::ZoneSyncState::Disabled,
                    snapshot_version: Some(snapshot_version),
                    can_accept_controls: true,
                    is_available: true,
                }],
            },
        }
    }

    #[test]
    fn startup_seed_applies_when_publication_zone_and_snapshot_match() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(11, 7, "zone-a", 5)));
        assert!(cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 5,
            ..Default::default()
        }));

        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                control_authority_publication_revision: Some(11),
                zone_sync_snapshot_version: Some(5),
                title: Some("Seeded Song".to_string()),
                ..Default::default()
            })
        );

        assert_eq!(
            cache.current_state().and_then(|state| state.title.as_deref()),
            Some("Seeded Song")
        );
        assert_eq!(
            cache.zone_hydration_state("zone-a"),
            PlayerStateHydrationState::PlayerStateHydrated
        );
    }

    #[test]
    fn unbound_full_player_state_restores_hydration_after_bootstrap_invalidated() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(11, 7, "zone-a", 5)));
        assert!(cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 5,
            ..Default::default()
        }));
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                control_authority_publication_revision: Some(11),
                zone_sync_snapshot_version: Some(5),
                title: Some("Seeded Song".to_string()),
                ..Default::default()
            })
        );
        assert_eq!(
            cache.zone_hydration_state("zone-a"),
            PlayerStateHydrationState::PlayerStateHydrated
        );

        // 新的 authority publication 使旧的 bootstrap 绑定失效，缓存会清理旧状态。
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(12, 8, "zone-a", 6)));
        assert_eq!(cache.zone_hydration_state("zone-a"), PlayerStateHydrationState::Unknown);

        // 随后到达的未绑定实时状态如果已带当前队列和显式游标，应恢复 Hydrated。
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(8),
                music_list_id: Some("queue-a".to_string()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: MusicListEntryId::new(),
                }),
                ..Default::default()
            })
        );
        assert_eq!(
            cache.zone_hydration_state("zone-a"),
            PlayerStateHydrationState::PlayerStateHydrated
        );
    }

    #[test]
    fn startup_seed_rejects_late_publication_or_snapshot_generation() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(11, 7, "zone-a", 5)));
        assert!(cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 5,
            ..Default::default()
        }));
        for (publication_revision, snapshot_version) in [(Some(11), None), (None, Some(5))] {
            assert!(
                !cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(7),
                    control_authority_publication_revision: publication_revision,
                    zone_sync_snapshot_version: snapshot_version,
                    title: Some("Incomplete Binding".to_string()),
                    ..Default::default()
                })
            );
            assert!(cache.current_state().is_none());
            assert_eq!(cache.zone_hydration_state("zone-a"), PlayerStateHydrationState::Unknown);
        }
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                control_authority_publication_revision: Some(11),
                zone_sync_snapshot_version: Some(5),
                playback_state: Some(PlaybackState::Playing),
                playback_order_mode: Some(PlaybackOrderMode::Shuffle),
                playback_position: Some(PlaybackPosition {
                    current_ms: 4_200,
                    total_ms: 180_000,
                    buffer_fill: 1.0,
                }),
                music_id: Some(test_music_id("old-seed")),
                cover_hash: Some("old-cover".to_string()),
                title: Some("Old Seed".to_string()),
                artist: Some("Old Artist".to_string()),
                album: Some("Old Album".to_string()),
                ..Default::default()
            })
        );
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                volume: Some(0.42),
                ..Default::default()
            })
        );
        assert_eq!(
            cache.current_state().and_then(|state| state.title.as_deref()),
            Some("Old Seed")
        );
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                playback_state: Some(PlaybackState::Playing),
                music_id: Some(test_music_id("old-seed")),
                cover_hash: Some("realtime-cover".to_string()),
                title: Some("Realtime Summary".to_string()),
                artist: Some("Realtime Artist".to_string()),
                album: Some("Realtime Album".to_string()),
                ..Default::default()
            })
        );
        let merged = cache.current_state().expect("merged realtime state exists");
        assert_eq!(merged.playback_order_mode, Some(PlaybackOrderMode::Shuffle));
        assert_eq!(
            merged.playback_position.as_ref().map(|position| position.current_ms),
            Some(4_200)
        );

        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(12, 7, "zone-a", 6)));
        assert!(cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 6,
            ..Default::default()
        }));

        for (publication_revision, snapshot_version) in [(11, 6), (12, 5)] {
            assert!(
                !cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                    zone_id: "zone-a".to_string(),
                    control_authority_revision: Some(7),
                    control_authority_publication_revision: Some(publication_revision),
                    zone_sync_snapshot_version: Some(snapshot_version),
                    title: Some("Stale Seed".to_string()),
                    ..Default::default()
                })
            );
        }

        let retained = cache
            .current_state()
            .expect("a new output snapshot preserves the current track");
        assert_eq!(retained.title.as_deref(), Some("Realtime Summary"));
        assert_eq!(
            cache.zone_hydration_state("zone-a"),
            PlayerStateHydrationState::PlayerStateHydrated
        );
    }

    #[test]
    fn unbound_realtime_player_state_keeps_existing_revision_contract() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(12, 7, "zone-a", 6)));

        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Realtime Song".to_string()),
                ..Default::default()
            })
        );
        assert!(
            !cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(6),
                title: Some("Stale Realtime Song".to_string()),
                ..Default::default()
            })
        );

        assert_eq!(
            cache.current_state().and_then(|state| state.title.as_deref()),
            Some("Realtime Song")
        );
        assert_eq!(cache.zone_hydration_state("zone-a"), PlayerStateHydrationState::Unknown);
    }

    #[test]
    fn unbound_current_player_state_preserves_same_queue_order_projection() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&seeded_authority_publication(12, 7, "zone-a", 6)));
        let working_order = QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            ..Default::default()
        };
        let queue_playback = QueuePlaybackState {
            queue_id: "queue-a".to_string(),
            order_mode: PlaybackOrderMode::Shuffle,
            current_entry_id: None,
            last_entry_id: None,
            shuffle_seed: Some(17),
            shuffle_base_kind: None,
        };
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                music_list_id: Some("queue-a".to_string()),
                active_working_order: Some(working_order.clone()),
                active_queue_playback_state: Some(queue_playback.clone()),
                ..Default::default()
            })
        );

        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                music_list_id: Some("queue-a".to_string()),
                volume: Some(0.42),
                control_authority_publication_revision: None,
                zone_sync_snapshot_version: None,
                ..Default::default()
            })
        );

        let current = cache.current_state().expect("current state retained");
        assert_eq!(current.volume, Some(0.42));
        assert_eq!(current.active_working_order, Some(working_order));
        assert_eq!(current.active_queue_playback_state, Some(queue_playback));
    }

    #[test]
    fn cache_rejects_older_authority_publication_with_same_control_revision() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&authority_publication(11, "zone-new")));
        assert!(!cache.apply_control_authority_publication(&authority_publication(10, "zone-old")));
        assert_eq!(cache.authority_zone_id(), Some("zone-new"));
    }

    #[test]
    fn cache_rejects_conflicting_equal_authority_publication() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_publication(&authority_publication(11, "zone-new")));
        assert!(!cache.apply_control_authority_publication(&authority_publication(11, "zone-conflict")));
        assert_eq!(cache.authority_zone_id(), Some("zone-new"));
    }

    fn test_entry_id(seed: &str) -> MusicListEntryId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in format!("entry:{seed}").bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes).into()
    }

    fn test_play_cursor(seed: &str) -> PlayCursor {
        PlayCursor::ExplicitEntry {
            entry_id: test_entry_id(seed),
        }
    }

    #[test]
    fn lyrics_auth_epoch_changed_updates_endpoint_epoch() {
        let mut cache = PlayerStateCache::default();

        cache.apply_lyrics_auth_epoch_changed("endpoint-a", 1);
        cache.apply_lyrics_auth_epoch_changed("endpoint-b", 3);
        cache.apply_lyrics_auth_epoch_changed("endpoint-a", 2);
        cache.apply_lyrics_auth_epoch_changed("endpoint-a", 1);

        assert_eq!(cache.lyrics_auth_epochs_by_endpoint.get("endpoint-a"), Some(&2));
        assert_eq!(cache.lyrics_auth_epochs_by_endpoint.get("endpoint-b"), Some(&3));
    }

    #[test]
    fn current_zone_changes_update_cache_pointer() {
        let mut cache = PlayerStateCache::default();

        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));

        assert_eq!(cache.last_applied_current_zone.as_deref(), Some("zone-a"));
    }

    #[test]
    fn current_zone_change_seeds_minimal_snapshot_from_zone_info() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        let zone_info = sample_zone_info(
            "zone-a",
            Some(sample_track("Song A", Some("Artist A"), Some("Album A"))),
        );

        cache.apply_current_zone_changed(&zone_info);

        let state = cache.current_state().expect("current state seeded");
        assert_eq!(state.zone_id, "zone-a");
        assert_eq!(state.playback_state, Some(PlaybackState::Playing));
        assert_eq!(state.volume, Some(0.75));
        assert_eq!(state.title.as_deref(), Some("Song A"));
        assert_eq!(state.artist.as_deref(), Some("Artist A"));
        assert_eq!(state.album.as_deref(), Some("Album A"));
        assert_eq!(state.music_id, None);
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::ZoneInfoSeeded
        );
    }

    #[test]
    fn player_state_change_upserts_zone_snapshot() {
        let mut cache = PlayerStateCache::default();
        let state = lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 1_000,
                total_ms: 2_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        };

        cache.apply_player_state_change(&state);

        assert_eq!(
            cache.states_by_zone.get("zone-a").and_then(|it| it.music_id.as_ref()),
            Some(&test_music_id("music-1"))
        );
        assert_eq!(
            cache.states_by_zone.get("zone-a").and_then(|it| it.title.as_deref()),
            Some("Song A")
        );
        assert_eq!(cache.zone_hydration_state("zone-a"), PlayerStateHydrationState::Unknown);
    }

    #[test]
    fn player_state_cache_playback_state_pausing_is_preserved() {
        let mut cache = PlayerStateCache::default();
        let state = lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Pausing),
            ..Default::default()
        };

        assert!(cache.apply_player_state_change(&state));
        assert_eq!(
            cache
                .states_by_zone
                .get("zone-a")
                .and_then(|state| state.playback_state),
            Some(PlaybackState::Pausing)
        );
    }

    #[test]
    fn live_snapshot_fallback_seeds_unknown_current_zone() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        let generation = cache.begin_current_zone_hydration_fallback();

        assert!(cache.apply_current_zone_snapshot_fallback(
            generation,
            &LiveZoneInfoResult {
                info: sample_zone_info(
                    "zone-a",
                    Some(sample_track("Song A", Some("Artist A"), Some("Album A")))
                ),
                runtime_fresh: true,
            },
        ));

        assert_eq!(cache.last_applied_current_zone.as_deref(), Some("zone-a"));
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::ZoneInfoSeeded
        );
    }

    #[test]
    fn stale_live_snapshot_fallback_is_ignored() {
        let mut cache = PlayerStateCache::default();
        let generation = cache.begin_current_zone_hydration_fallback();

        assert!(!cache.apply_current_zone_snapshot_fallback(
            generation,
            &LiveZoneInfoResult {
                info: sample_zone_info("zone-a", None),
                runtime_fresh: false,
            },
        ));

        assert!(cache.last_applied_current_zone.is_none());
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::Unknown
        );
    }

    #[test]
    fn late_fallback_player_state_is_dropped_after_realtime_update() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));
        let generation = cache.begin_current_zone_hydration_fallback();

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            title: Some("Realtime Song".to_string()),
            control_authority_revision: Some(1),
            ..Default::default()
        });

        assert!(!cache.apply_player_state_hydration_fallback(
            generation,
            &lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Fallback Song".to_string()),
                control_authority_revision: Some(1),
                ..Default::default()
            },
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.title.as_deref(), Some("Realtime Song"));
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::ZoneInfoSeeded
        );
    }

    #[test]
    fn newer_fallback_generation_invalidates_older_results() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });
        let first = cache.begin_current_zone_hydration_fallback();
        let second = cache.begin_current_zone_hydration_fallback();

        assert!(!cache.apply_current_zone_snapshot_fallback(
            first,
            &LiveZoneInfoResult {
                info: sample_zone_info("zone-b", None),
                runtime_fresh: true,
            },
        ));
        assert!(cache.apply_current_zone_snapshot_fallback(
            second,
            &LiveZoneInfoResult {
                info: sample_zone_info("zone-b", None),
                runtime_fresh: true,
            },
        ));

        assert_eq!(cache.last_applied_current_zone.as_deref(), Some("zone-b"));
    }

    #[test]
    fn fallback_without_authority_target_fail_closes_live_snapshot_bridge() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("legacy-zone", None));

        let generation = cache.begin_current_zone_hydration_fallback();

        assert_eq!(
            cache
                .active_fallback
                .as_ref()
                .and_then(|fallback| fallback.target_zone_id.as_deref()),
            None
        );
        assert!(!cache.apply_current_zone_snapshot_fallback(
            generation,
            &LiveZoneInfoResult {
                info: sample_zone_info("legacy-zone", None),
                runtime_fresh: true,
            },
        ));
    }

    #[test]
    fn guarded_player_state_fallback_promotes_zone_to_hydrated() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
        let generation = cache.begin_current_zone_hydration_fallback();

        assert!(cache.apply_current_zone_snapshot_fallback(
            generation,
            &LiveZoneInfoResult {
                info: sample_zone_info("zone-a", None),
                runtime_fresh: true,
            },
        ));
        assert!(cache.apply_player_state_hydration_fallback(
            generation,
            &lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Song A".to_string()),
                control_authority_revision: Some(1),
                ..Default::default()
            },
        ));

        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::PlayerStateHydrated
        );
    }

    #[test]
    fn cache_drops_older_zone_sync_snapshot_versions() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 4,
            ..Default::default()
        }));

        assert!(!cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 3,
            ..Default::default()
        }));
        assert_eq!(cache.latest_zone_sync_versions.get("zone-a"), Some(&4));
    }

    #[test]
    fn cache_drops_older_authority_revisions() {
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string()))
            },
            summaries: Vec::new(),
        }));

        assert!(!cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        }));
        assert_eq!(
            cache
                .control_authority_snapshot
                .as_ref()
                .map(|snapshot| snapshot.control_authority_revision),
            Some(2)
        );
    }

    #[test]
    fn current_target_preserves_remote_identity_without_aliasing_local_state() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("legacy-zone", None));

        // Before committed authority arrives, legacy state does not select a target.
        assert_eq!(cache.effective_current_zone_id(), None);

        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string())
            },
            summaries: Vec::new(),
        }));
        assert_eq!(cache.authority_zone_id(), Some("zone-a"));
        assert_eq!(cache.effective_current_zone_id(), Some("zone-a"));

        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 4,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-b".to_string()))
            },
            summaries: Vec::new(),
        }));
        assert_eq!(cache.authority_zone_id(), Some("zone-b"));
        assert_eq!(cache.effective_current_zone_id(), Some("zone-b"));

        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 5,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        }));
        assert_eq!(cache.authority_zone_id(), None);
        assert_eq!(cache.effective_current_zone_id(), None);

        let local_host = crate::zone_test_support::target("").host_endpoint_id;
        let mut remote = crate::zone_test_support::target("zone-a");
        remote.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));
        assert!(cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local_host),
            control_authority_revision: 6,
            authority: ZoneControlAuthorityState::Active { target: remote.clone() },
            summaries: Vec::new(),
        }));
        assert_eq!(
            cache.authority_zone_id(),
            None,
            "the local-only accessor must not return a remote Zone"
        );
        assert_eq!(cache.effective_current_target(), Some(&remote));
        assert_eq!(cache.effective_current_zone_id(), Some("zone-a"));
        assert!(
            cache.effective_current_state().is_none(),
            "a remote Zone must not alias a cached local Zone"
        );
    }

    #[test]
    fn effective_current_zone_id_falls_back_to_none_when_authority_is_missing() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("legacy-zone", None));
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 0,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        });

        assert_eq!(
            cache.authority_lifecycle_phase(),
            AuthorityLifecyclePhase::Unestablished
        );
        // Unestablished authority has no current target.
        assert_eq!(cache.effective_current_zone_id(), None);
    }

    #[test]
    fn cache_reports_missing_authority_after_established_as_non_renderable_for_summary_usage() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        });

        assert_eq!(
            cache.authority_lifecycle_phase(),
            AuthorityLifecyclePhase::MissingAfterEstablished
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));
    }

    #[test]
    fn cache_marks_partial_patch_as_partial_summary_completeness() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Playing),
            title: Some("Song A".to_string()),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
    }

    #[test]
    fn cache_rejects_stale_player_state_change_with_explicit_authority_revision() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });

        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(3),
                title: Some("Fresh Song".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            })
        );

        assert!(
            !cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(2),
                title: Some("Stale Song".to_string()),
                playback_state: Some(PlaybackState::Paused),
                ..Default::default()
            })
        );

        assert_eq!(
            cache
                .states_by_zone
                .get("zone-a")
                .and_then(|state| state.title.as_deref()),
            Some("Fresh Song")
        );
        assert_eq!(
            cache
                .states_by_zone
                .get("zone-a")
                .and_then(|state| state.playback_state),
            Some(PlaybackState::Playing)
        );
    }

    #[test]
    fn cache_rejects_legacy_player_state_change_without_explicit_authority_revision_after_authority_established() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });

        assert!(
            !cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Legacy Song".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            })
        );

        assert!(cache.states_by_zone.get("zone-a").is_none());
    }

    #[test]
    fn cache_promotes_non_current_zone_to_summary_hydrated_when_full_patch_and_generation_match() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(4),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-b".to_string(),
                control_authority_revision: Some(1),
                music_id: Some(test_music_id("authority-music")),
                title: Some("Authority song".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            })
        );
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 4,
            ..Default::default()
        });
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-complete")),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Complete
        );
        assert!(cache.zone_summary_projection_ready("zone-a"));
        assert_eq!(cache.zone_hydration_state("zone-a"), PlayerStateHydrationState::Unknown);
        assert!(
            cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".to_string(),
                playback_state: Some(PlaybackState::Paused),
                ..Default::default()
            })
        );
        assert_eq!(
            cache.states_by_zone["zone-a"].playback_state,
            Some(PlaybackState::Paused)
        );
        assert_eq!(cache.effective_current_zone_id(), Some("zone-b"));
        let current = cache.effective_current_state().expect("authority state remains");
        assert_eq!(current.title.as_deref(), Some("Authority song"));
        assert_eq!(current.playback_state, Some(PlaybackState::Playing));
    }

    #[test]
    fn cache_invalidates_non_current_summary_proof_when_generation_changes() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(4),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 4,
            ..Default::default()
        });
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-complete")),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Complete
        );
        assert!(cache.zone_summary_projection_ready("zone-a"));

        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(5),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 5,
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));

        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(5),
                can_accept_controls: true,
                is_available: true,
            }],
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Paused),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));
    }

    #[test]
    fn cache_recovers_non_current_summary_proof_when_sync_snapshot_arrives_after_full_patch() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(7),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-complete")),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));

        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 7,
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Complete
        );
        assert!(cache.zone_summary_projection_ready("zone-a"));
    }

    #[test]
    fn cache_does_not_restore_non_current_summary_proof_from_metadata_only_after_new_track_partial_patch() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(9),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 9,
            ..Default::default()
        });
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Complete
        );

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-b")),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );

        cache.apply_music_metadata_updated(&[MusicMeta {
            id: test_music_id("music-b"),
            title: "Song B".to_string(),
            artist: "Artist B".to_string(),
            album: "Album B".to_string(),
            cover_hash: "cover-b".to_string(),
            ..Default::default()
        }]);

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Partial
        );
        assert!(!cache.zone_summary_projection_ready("zone-a"));
    }

    #[test]
    fn cache_keeps_non_current_summary_proof_when_metadata_updates_same_track() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![lianyin_share::structs::player_state::ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Locked,
                snapshot_version: Some(10),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 10,
            ..Default::default()
        });
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        cache.apply_music_metadata_updated(&[MusicMeta {
            id: test_music_id("music-a"),
            title: "Song A2".to_string(),
            artist: "Artist A2".to_string(),
            album: "Album A2".to_string(),
            cover_hash: "cover-a2".to_string(),
            ..Default::default()
        }]);

        assert_eq!(
            cache.playback_summary_completeness("zone-a"),
            PlaybackSummaryCompleteness::Complete
        );
        assert!(cache.zone_summary_projection_ready("zone-a"));
    }

    #[test]
    fn partial_player_state_change_preserves_existing_fields() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 1_000,
                total_ms: 2_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Paused),
            volume: Some(0.5),
            ..Default::default()
        });

        let state = cache.states_by_zone.get("zone-a").expect("zone state exists");
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-1")));
        assert_eq!(state.cover_hash.as_deref(), Some("cover-1"));
        assert_eq!(state.title.as_deref(), Some("Song A"));
        assert_eq!(state.artist.as_deref(), Some("Artist A"));
        assert_eq!(state.playback_state, Some(PlaybackState::Paused));
        assert_eq!(state.volume, Some(0.5));
        assert_eq!(state.playback_position.as_ref().map(|it| it.current_ms), Some(1_000));
    }

    #[test]
    fn cache_returns_snapshot_for_current_zone() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            title: Some("Song A".to_string()),
            ..Default::default()
        });
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", Some(sample_track("Song A", None, None))));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.zone_id, "zone-a");
        assert_eq!(state.title.as_deref(), Some("Song A"));
    }

    #[test]
    fn cache_miss_returns_none() {
        let mut cache = PlayerStateCache::default();

        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));

        assert!(cache.current_state().is_some());

        cache.last_applied_current_zone = Some("zone-b".to_string());
        assert!(cache.current_state().is_none());
    }

    #[test]
    fn same_zone_current_zone_change_preserves_runtime_fields() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_list_id: Some("list-a".to_string()),
            playback_order_mode: Some(PlaybackOrderMode::Shuffle),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            quality: Some("FLAC".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        cache.apply_current_zone_changed(&sample_zone_info(
            "zone-a",
            Some(sample_track("Song A", Some("Artist A"), Some("Album A"))),
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.playback_state, Some(PlaybackState::Playing));
        assert_eq!(state.volume, Some(0.75));
        assert_eq!(state.music_list_id.as_deref(), Some("list-a"));
        assert_eq!(state.playback_order_mode, Some(PlaybackOrderMode::Shuffle));
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-1")));
        assert_eq!(state.cover_hash.as_deref(), Some("cover-1"));
        assert_eq!(state.quality.as_deref(), Some("FLAC"));
        assert_eq!(state.playback_position.as_ref().map(|it| it.current_ms), Some(42_000));
    }

    #[test]
    fn same_zone_skeletal_current_zone_change_preserves_cached_metadata() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        cache.apply_current_zone_changed(&sample_zone_info(
            "zone-a",
            Some(TrackInfo {
                title: String::new(),
                artist: None,
                album: None,
                duration_ms: 180_000,
                ..Default::default()
            }),
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-1")));
        assert_eq!(state.title.as_deref(), Some("Song A"));
        assert_eq!(state.artist.as_deref(), Some("Artist A"));
        assert_eq!(state.album.as_deref(), Some("Album A"));
    }

    #[test]
    fn same_zone_current_zone_change_with_none_track_resets_existing_metadata() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            ..Default::default()
        });
        cache.apply_current_zone_changed(&sample_zone_info("zone-a", None));

        let state = cache.current_state().expect("current state exists");
        assert!(state.title.is_none());
        assert!(state.artist.is_none());
        assert!(state.album.is_none());
        assert!(state.music_id.is_none());
        assert!(state.cover_hash.is_none());
    }

    #[test]
    fn track_change_patch_resets_old_metadata_before_merge() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            quality: Some("FLAC".to_string()),
            ..Default::default()
        });

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-2")),
            title: Some(String::new()),
            artist: Some(String::new()),
            ..Default::default()
        });

        let state = cache.states_by_zone.get("zone-a").expect("zone state exists");
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-2")));
        assert_eq!(state.title.as_deref(), Some(""));
        assert_eq!(state.artist.as_deref(), Some(""));
        assert!(state.album.is_none());
        assert!(state.cover_hash.is_none());
        assert!(state.quality.is_none());
    }

    #[test]
    fn audio_resource_source_changes_clear_song_fields_and_preserve_partial_updates() {
        use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection, PlayerState};

        let mut cache = PlayerStateCache::default();
        let music_id = test_music_id("resource-background");
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: true,
                live_program: None,
            }),
            playback_state: Some(PlaybackState::Playing),
            music_id: Some(music_id.clone()),
            title: Some("Song".into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            cover_hash: Some("song-cover".into()),
            alias: Some(vec!["Song alias".into()]),
            quality: Some("FLAC".into()),
            ..Default::default()
        });
        let input = PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Input {
                id: Uuid::from_u128(42),
            },
            can_seek: false,
            live_program: None,
        };
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            playback_source: Some(input.clone()),
            playback_state: Some(PlaybackState::Playing),
            title: Some("PCM".into()),
            ..Default::default()
        });
        let state = cache.states_by_zone.get("zone-a").unwrap();
        assert_eq!(state.title.as_deref(), Some("PCM"));
        assert!(state.music_id.is_none(), "a stream must not retain song actions");
        assert!(state.cover_hash.is_none());
        assert!(state.artist.is_none());
        assert!(state.album.is_none());
        assert!(state.alias.is_none());
        assert!(state.quality.is_none());
        assert_eq!(state.playback_source.as_ref(), Some(&input));

        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            volume: Some(0.4),
            ..Default::default()
        });
        let state = cache.states_by_zone.get("zone-a").unwrap();
        assert_eq!(state.title.as_deref(), Some("PCM"));
        assert_eq!(state.playback_source.as_ref(), Some(&input));

        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Idle,
                can_seek: false,
                live_program: None,
            }),
            ..Default::default()
        });
        assert!(cache.states_by_zone.get("zone-a").unwrap().title.is_none());

        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: true,
                live_program: None,
            }),
            music_id: Some(music_id.clone()),
            title: Some("Song".into()),
            ..Default::default()
        });
        let state = cache.states_by_zone.get("zone-a").unwrap();
        assert_eq!(state.music_id.as_ref(), Some(&music_id));
        assert!(state.playback_source.as_ref().unwrap().can_seek);
    }

    #[test]
    fn stopped_patch_without_track_clears_cached_metadata() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            cover_hash: Some("cover-1".to_string()),
            ..Default::default()
        });

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Stopped),
            ..Default::default()
        });

        let state = cache.states_by_zone.get("zone-a").expect("zone state exists");
        assert!(state.music_id.is_none());
        assert!(state.title.is_none());
        assert!(state.artist.is_none());
        assert!(state.cover_hash.is_none());
    }

    #[test]
    fn stopped_patch_without_track_clears_cached_queue_cursor() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            music_list_id: Some("list-a".to_string()),
            play_cursor: Some(test_play_cursor("music-1")),
            title: Some("Song A".to_string()),
            ..Default::default()
        });

        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Stopped),
            ..Default::default()
        });

        let state = cache.states_by_zone.get("zone-a").expect("zone state exists");
        assert!(state.music_list_id.is_none());
        assert!(state.play_cursor.is_none());
    }

    #[test]
    fn different_zone_current_zone_change_preserves_music_id_for_known_same_track() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-b".to_string(),
            music_id: Some(test_music_id("music-b")),
            cover_hash: Some("cover-b".to_string()),
            title: Some("Song B".to_string()),
            artist: Some("Artist B".to_string()),
            album: Some("Album B".to_string()),
            quality: Some("FLAC".to_string()),
            ..Default::default()
        });

        cache.apply_current_zone_changed(&sample_zone_info(
            "zone-b",
            Some(sample_track("Song B", Some("Artist B"), Some("Album B"))),
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-b")));
        assert_eq!(state.cover_hash, None);
        assert_eq!(state.quality, None);
    }

    #[test]
    fn different_zone_current_zone_change_preserves_music_id_when_snapshot_metadata_is_stale_empty() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-b".to_string(),
            music_id: Some(test_music_id("music-b")),
            title: Some("Song B".to_string()),
            artist: Some("Artist B".to_string()),
            album: Some("Album B".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 1_000,
                total_ms: 180_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        cache.apply_current_zone_changed(&sample_zone_info(
            "zone-b",
            Some(TrackInfo {
                title: String::new(),
                artist: None,
                album: None,
                duration_ms: 180_000,
                ..Default::default()
            }),
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.music_id.as_ref(), Some(&test_music_id("music-b")));
    }

    #[test]
    fn music_metadata_update_backfills_matching_cached_zone() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(test_music_id("music-1")),
            title: Some(String::new()),
            artist: Some(String::new()),
            source_format: Some(lianyin_share::structs::player_state::AudioPathSource {
                rate_hz: 96_000,
                channels: 2,
                codec: Some("flac".into()),
                bits_per_sample: Some(24),
            }),
            ..Default::default()
        });

        cache.apply_music_metadata_updated(&[MusicMeta {
            id: test_music_id("music-1"),
            title: "Song A".to_string(),
            artist: "Artist A".to_string(),
            album: "Album A".to_string(),
            cover_hash: "cover-a".to_string(),
            quality: "FLAC".to_string(),
            ..Default::default()
        }]);

        let state = cache.states_by_zone.get("zone-a").expect("zone state exists");
        assert_eq!(state.title.as_deref(), Some("Song A"));
        assert_eq!(state.artist.as_deref(), Some("Artist A"));
        assert_eq!(state.album.as_deref(), Some("Album A"));
        assert_eq!(state.cover_hash.as_deref(), Some("cover-a"));
        assert_eq!(state.quality.as_deref(), Some("FLAC"));
        assert_eq!(state.source_format.as_ref().unwrap().rate_hz, 96_000);

        // The selected file can change while the requested track stays the
        // same. A complete snapshot must clear the previous file’s quality.
        cache.apply_player_state_change(
            &lianyin_share::structs::player_state::PlayerState {
                zone_id: "zone-a".into(),
                ..Default::default()
            }
            .with_music(&MusicMeta {
                id: test_music_id("music-1"),
                title: "Song A".to_owned(),
                ..Default::default()
            }),
        );
        let state = &cache.states_by_zone["zone-a"];
        assert!(state.quality.as_deref().is_none_or(str::is_empty));
        assert!(state.source_format.is_none());
    }

    #[test]
    fn different_zone_current_zone_change_still_clears_unreliable_fields() {
        let mut cache = PlayerStateCache::default();
        cache.apply_player_state_change(&lianyin_share::structs::player_state::PlayerState {
            zone_id: "zone-a".to_string(),
            music_list_id: Some("list-a".to_string()),
            playback_order_mode: Some(PlaybackOrderMode::Shuffle),
            music_id: Some(test_music_id("music-1")),
            cover_hash: Some("cover-1".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            quality: Some("FLAC".to_string()),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        cache.apply_current_zone_changed(&sample_zone_info(
            "zone-b",
            Some(sample_track("Song B", Some("Artist B"), Some("Album B"))),
        ));

        let state = cache.current_state().expect("current state exists");
        assert_eq!(state.music_list_id, None);
        assert_eq!(state.playback_order_mode, None);
        assert_eq!(state.music_id, None);
        assert_eq!(state.cover_hash, None);
        assert_eq!(state.quality, None);
        assert!(state.playback_position.is_none());
        assert_eq!(state.title.as_deref(), Some("Song B"));
        assert_eq!(state.artist.as_deref(), Some("Artist B"));
        assert_eq!(state.album.as_deref(), Some("Album B"));
    }

    fn sample_zone_info(zone_id: &str, track: Option<TrackInfo>) -> ZoneInfo {
        ZoneInfo {
            id: zone_id.to_string(),
            name: format!("Zone {zone_id}"),
            playback_state: PlaybackState::Playing,
            current_track: track,
            volume: 0.75,
            devices: Vec::new(),
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    fn sample_track(title: &str, artist: Option<&str>, album: Option<&str>) -> TrackInfo {
        TrackInfo {
            id: Uuid::new_v4(),
            title: title.to_string(),
            artist: artist.map(str::to_string),
            album: album.map(str::to_string),
            duration_ms: 180_000,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod projection_tests;
