//! Accepted playback facts shared by ingress, direct reads, and platform adapters.
//! No UI request or interaction state belongs in this reducer.
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use lianyin_share::structs::audio_input::ZoneAudioInputs;
use lianyin_share::structs::emit::{
    ControlAuthorityChangedMsg, ControlAuthorityPublicationDisposition, control_authority_publication_disposition,
};
use lianyin_share::structs::music::{MusicId, MusicMeta};
use lianyin_share::structs::player_state::{
    AuthorityLifecyclePhase, PlaybackState, PlaybackSummaryCompleteness, PlayerState, ZoneControlAuthoritySnapshot,
    ZoneControlAuthorityState, ZoneInfo, ZoneLivenessState, ZoneSyncSnapshot,
};
use lianyin_share::structs::query::PlayCursor;
use lianyin_share::structs::zone_control::ZoneTarget;

use crate::playback_display::{reset_player_state_metadata, should_reset_playback_metadata};

mod baseline;
mod shared_zones;
pub(crate) use shared_zones::{SharedViewPublication, SharedViewReadStart};

#[derive(Default, Clone)]
pub struct PlaybackFacts {
    pub(crate) audio_inputs_by_zone: HashMap<String, ZoneAudioInputs>,
    shared_zones: HashMap<ZoneTarget, shared_zones::SharedZoneObservation>,
    pub(crate) states_by_zone: HashMap<String, PlayerState>,
    pub(crate) zone_sync_snapshots: HashMap<String, ZoneSyncSnapshot>,
    pub(crate) latest_zone_sync_versions: HashMap<String, u64>,
    pub(crate) lyrics_auth_epochs_by_endpoint: HashMap<String, u64>,
    pub(crate) control_authority_snapshot: Option<ZoneControlAuthoritySnapshot>,
    pub(crate) control_authority_publication: Option<ControlAuthorityChangedMsg>,
    hydration_by_zone: HashMap<String, PlayerStateHydrationState>,
    summary_complete_candidates_by_zone: HashMap<String, SummaryPlaybackCandidate>,
    summary_complete_versions_by_zone: HashMap<String, SummaryGenerationProof>,
    /// Zones whose cached transport belongs to an earlier liveness generation.
    /// A new explicit transport patch or a runtime-fresh current-zone seed is
    /// required before that cached value may drive UI actions again.
    transport_untrusted_zones: HashSet<String>,
    realtime_versions_by_zone: HashMap<String, u64>,
    /// Immutable between roster publications. Position updates share these labels.
    pub(crate) zone_roster: Arc<HashMap<String, LocalZoneLabels>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LocalZoneLabels {
    pub(crate) name: String,
    outputs: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayerStateHydrationState {
    #[default]
    Unknown,
    ZoneInfoSeeded,
    PlayerStateHydrated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SummaryGenerationProofKey {
    authority_revision: u64,
    snapshot_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SummaryPlaybackCandidate {
    music_id: MusicId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SummaryGenerationProof {
    generation_key: SummaryGenerationProofKey,
    music_id: MusicId,
}

impl PlaybackFacts {
    pub(crate) fn zone_audio_inputs(&self, zone_id: &str) -> Option<&ZoneAudioInputs> {
        self.audio_inputs_by_zone.get(zone_id)
    }

    pub(crate) fn audio_inputs_version(&self, zone_id: &str) -> Option<(uuid::Uuid, u64)> {
        self.zone_audio_inputs(zone_id)
            .map(|snapshot| (snapshot.instance_id, snapshot.revision))
    }

    pub(crate) fn apply_audio_inputs(&mut self, snapshot: ZoneAudioInputs) -> bool {
        if self
            .zone_audio_inputs(&snapshot.zone_id)
            .is_some_and(|current| current.instance_id == snapshot.instance_id && current.revision >= snapshot.revision)
        {
            return false;
        }
        self.audio_inputs_by_zone.insert(snapshot.zone_id.clone(), snapshot);
        true
    }

    pub(crate) fn apply_audio_inputs_read(
        &mut self,
        snapshot: ZoneAudioInputs,
        baseline: Option<(uuid::Uuid, u64)>,
    ) -> bool {
        if self.audio_inputs_version(&snapshot.zone_id) != baseline {
            return false;
        }
        self.apply_audio_inputs(snapshot)
    }

    fn has_bootstrap_binding(state: &PlayerState) -> bool {
        state.control_authority_publication_revision.is_some() || state.zone_sync_snapshot_version.is_some()
    }

    fn accepts_bootstrap_binding(&self, state: &PlayerState) -> bool {
        self.control_authority_publication.as_ref().is_some_and(|publication| {
            state.control_authority_publication_revision == Some(publication.publication_revision)
        }) && self.bootstrap_scope_is_current(state)
    }

    /// The control target owns adopted track metadata. Its current output
    /// topology version only qualifies incoming seeds and installation proofs.
    fn bootstrap_target_version(&self, state: &PlayerState) -> Option<u64> {
        let authority = self.control_authority_snapshot.as_ref()?;
        if state.control_authority_revision != Some(authority.control_authority_revision)
            || authority.active_local_zone_id() != Some(&state.zone_id)
        {
            return None;
        }
        self.zone_authority_summary(&state.zone_id)?.snapshot_version
    }

    fn bootstrap_scope_is_current(&self, state: &PlayerState) -> bool {
        self.bootstrap_target_version(state).is_some_and(|version| {
            state.zone_sync_snapshot_version == Some(version)
                && self
                    .zone_sync_snapshots
                    .get(&state.zone_id)
                    .is_some_and(|snapshot| snapshot.snapshot_version == version)
        })
    }

    fn drop_obsolete_bootstrap_seeds(&mut self) {
        let obsolete: Vec<_> = self
            .states_by_zone
            .iter()
            .filter(|(_, state)| Self::has_bootstrap_binding(state) && self.bootstrap_target_version(state).is_none())
            .map(|(zone_id, _)| zone_id.clone())
            .collect();
        for zone_id in obsolete {
            self.states_by_zone.remove(&zone_id);
            self.hydration_by_zone.remove(&zone_id);
            self.invalidate_summary_generation_state(&zone_id);
        }
    }

    fn has_complete_summary_fields(state: &PlayerState) -> bool {
        state.playback_state.is_some()
            && state.music_id.is_some()
            && state.cover_hash.as_ref().is_some_and(|value| !value.is_empty())
            && state.title.as_ref().is_some_and(|value| !value.is_empty())
            && state.artist.as_ref().is_some_and(|value| !value.is_empty())
            && state.album.as_ref().is_some_and(|value| !value.is_empty())
    }

    fn summary_candidate_from_state(state: &PlayerState) -> Option<SummaryPlaybackCandidate> {
        if !Self::has_complete_summary_fields(state) {
            return None;
        }

        Some(SummaryPlaybackCandidate {
            music_id: state.music_id.clone()?,
        })
    }

    fn current_summary_generation_key(&self, zone_id: &str) -> Option<SummaryGenerationProofKey> {
        let authority_summary = self.zone_authority_summary(zone_id)?;
        let sync_snapshot = self.zone_sync_snapshot(zone_id)?;
        let snapshot_version = authority_summary.snapshot_version?;
        let authority_revision = self
            .control_authority_snapshot
            .as_ref()
            .map(|snapshot| snapshot.control_authority_revision)?;

        (snapshot_version == sync_snapshot.snapshot_version).then_some(SummaryGenerationProofKey {
            authority_revision,
            snapshot_version,
        })
    }

    fn try_record_summary_complete_proof(&mut self, zone_id: &str) {
        let Some(candidate) = self.summary_complete_candidates_by_zone.get(zone_id).cloned() else {
            return;
        };
        let Some(state) = self.states_by_zone.get(zone_id) else {
            return;
        };
        if !Self::has_complete_summary_fields(state) {
            return;
        }
        if state.music_id.as_ref() != Some(&candidate.music_id) {
            return;
        }

        let Some(generation_key) = self.current_summary_generation_key(zone_id) else {
            return;
        };

        self.summary_complete_versions_by_zone.insert(
            zone_id.to_string(),
            SummaryGenerationProof {
                generation_key,
                music_id: candidate.music_id,
            },
        );
    }

    fn invalidate_summary_complete_proof(&mut self, zone_id: &str) {
        self.summary_complete_versions_by_zone.remove(zone_id);
    }

    fn invalidate_summary_generation_state(&mut self, zone_id: &str) {
        self.summary_complete_candidates_by_zone.remove(zone_id);
        self.summary_complete_versions_by_zone.remove(zone_id);
    }

    pub(crate) fn zone_transport_is_trusted(&self, zone_id: &str) -> bool {
        !self.transport_untrusted_zones.contains(zone_id)
    }

    fn transport_source_is_current(&self, zone_id: &str) -> bool {
        self.authority_lifecycle_phase() != AuthorityLifecyclePhase::MissingAfterEstablished
            && self.zone_liveness_state(zone_id) != ZoneLivenessState::Tombstoned
    }

    fn record_explicit_transport(&mut self, zone_id: &str) {
        if self.transport_source_is_current(zone_id) {
            self.transport_untrusted_zones.remove(zone_id);
        } else {
            self.transport_untrusted_zones.insert(zone_id.to_string());
        }
    }

    pub(crate) fn authority_lifecycle_phase(&self) -> AuthorityLifecyclePhase {
        let Some(snapshot) = self.control_authority_snapshot.as_ref() else {
            return AuthorityLifecyclePhase::Unestablished;
        };

        match &snapshot.authority {
            ZoneControlAuthorityState::Active { .. } => AuthorityLifecyclePhase::Active,
            ZoneControlAuthorityState::Frozen { last_target: Some(_) } => AuthorityLifecyclePhase::Frozen,
            ZoneControlAuthorityState::Frozen { last_target: None } if snapshot.control_authority_revision == 0 => {
                AuthorityLifecyclePhase::Unestablished
            }
            ZoneControlAuthorityState::Frozen { last_target: None } => AuthorityLifecyclePhase::MissingAfterEstablished,
        }
    }

    pub(crate) fn authority_zone_id(&self) -> Option<&str> {
        let snapshot = self.control_authority_snapshot.as_ref()?;
        if matches!(snapshot.authority, ZoneControlAuthorityState::Frozen { .. })
            && snapshot.control_authority_revision == 0
        {
            return None;
        }
        snapshot.local_zone_id().map(String::as_str)
    }

    /// Returns true if a committed authority exists, regardless of whether it is
    /// currently Active or Frozen. Returns false only when authority was never
    /// established (revision 0 + Frozen { last_zone_id: None }).
    /// TODO: 缓存状态查询方法已实现，待前端对接
    #[allow(dead_code)]
    pub(crate) fn is_authority_established(&self) -> bool {
        !matches!(self.authority_lifecycle_phase(), AuthorityLifecyclePhase::Unestablished)
    }

    pub(crate) fn effective_current_zone_id(&self) -> Option<&str> {
        self.effective_current_target().map(|target| target.zone_id.as_str())
    }

    pub(crate) fn effective_current_state(&self) -> Option<&PlayerState> {
        self.state_for_target(self.effective_current_target()?)
    }

    pub(crate) fn effective_current_hydration_state(&self) -> PlayerStateHydrationState {
        let Some(target) = self.effective_current_target() else {
            return PlayerStateHydrationState::Unknown;
        };
        self.hydration_for_target(target)
    }

    pub(crate) fn zone_authority_summary(
        &self,
        zone_id: &str,
    ) -> Option<&lianyin_share::structs::player_state::ZoneAuthoritySummary> {
        self.control_authority_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.summaries.iter().find(|summary| summary.zone_id == zone_id))
    }

    pub(crate) fn zone_sync_snapshot(&self, zone_id: &str) -> Option<&ZoneSyncSnapshot> {
        self.zone_sync_snapshots.get(zone_id)
    }

    pub(crate) fn zone_liveness_state(&self, zone_id: &str) -> ZoneLivenessState {
        let Some(snapshot) = self.control_authority_snapshot.as_ref() else {
            return ZoneLivenessState::Unknown;
        };

        if snapshot.summaries.is_empty() {
            return ZoneLivenessState::Unknown;
        }

        if self.zone_authority_summary(zone_id).is_some() {
            ZoneLivenessState::Alive
        } else {
            ZoneLivenessState::Tombstoned
        }
    }

    pub(crate) fn playback_summary_completeness(&self, zone_id: &str) -> PlaybackSummaryCompleteness {
        let Some(state) = self.states_by_zone.get(zone_id) else {
            return PlaybackSummaryCompleteness::Missing;
        };

        let has_any = state.playback_state.is_some()
            || state.music_id.is_some()
            || state.cover_hash.is_some()
            || state.title.as_ref().is_some_and(|value| !value.is_empty())
            || state.artist.as_ref().is_some_and(|value| !value.is_empty())
            || state.album.as_ref().is_some_and(|value| !value.is_empty());

        if !has_any {
            return PlaybackSummaryCompleteness::Missing;
        }

        let is_complete = self
            .current_summary_generation_key(zone_id)
            .zip(self.summary_complete_versions_by_zone.get(zone_id))
            .is_some_and(|(current_key, proof)| {
                current_key == proof.generation_key && state.music_id.as_ref() == Some(&proof.music_id)
            })
            && Self::has_complete_summary_fields(state);

        if is_complete {
            PlaybackSummaryCompleteness::Complete
        } else {
            PlaybackSummaryCompleteness::Partial
        }
    }

    pub(crate) fn zone_summary_generation_ready(&self, zone_id: &str) -> bool {
        let Some(authority_summary) = self.zone_authority_summary(zone_id) else {
            return false;
        };
        let Some(sync_snapshot) = self.zone_sync_snapshot(zone_id) else {
            return false;
        };

        authority_summary.snapshot_version == Some(sync_snapshot.snapshot_version)
    }

    pub(crate) fn zone_summary_projection_ready(&self, zone_id: &str) -> bool {
        self.authority_lifecycle_phase() != AuthorityLifecyclePhase::MissingAfterEstablished
            && self.zone_liveness_state(zone_id) == ZoneLivenessState::Alive
            && self.playback_summary_completeness(zone_id) == PlaybackSummaryCompleteness::Complete
            && self.zone_summary_generation_ready(zone_id)
    }

    pub(crate) fn apply_zone_sync_snapshot(&mut self, snapshot: &ZoneSyncSnapshot) -> bool {
        let next_version = snapshot.snapshot_version;
        let current_version = self
            .latest_zone_sync_versions
            .get(&snapshot.zone_id)
            .copied()
            .unwrap_or(0);

        if next_version < current_version {
            return false;
        }

        self.latest_zone_sync_versions
            .insert(snapshot.zone_id.clone(), next_version);
        if next_version != current_version {
            self.invalidate_summary_complete_proof(&snapshot.zone_id);
            if current_version != 0
                && self
                    .zone_authority_summary(&snapshot.zone_id)
                    .and_then(|summary| summary.snapshot_version)
                    != Some(next_version)
            {
                self.summary_complete_candidates_by_zone.remove(&snapshot.zone_id);
            }
        }
        self.zone_sync_snapshots
            .insert(snapshot.zone_id.clone(), snapshot.clone());
        self.try_record_summary_complete_proof(&snapshot.zone_id);
        true
    }

    pub(crate) fn apply_zone_roster(&mut self, zones: &[ZoneInfo]) {
        self.zone_roster = Arc::new(
            zones
                .iter()
                .map(|zone| {
                    (
                        zone.id.clone(),
                        LocalZoneLabels {
                            name: zone.name.clone(),
                            outputs: zone.output_device_names.clone(),
                        },
                    )
                })
                .collect(),
        );
        self.audio_inputs_by_zone
            .retain(|id, _| self.zone_roster.contains_key(id));
    }

    pub(crate) fn apply_control_authority_snapshot(&mut self, snapshot: &ZoneControlAuthoritySnapshot) -> bool {
        let current_revision = self
            .control_authority_snapshot
            .as_ref()
            .map(|current| current.control_authority_revision)
            .unwrap_or(0);

        if snapshot.control_authority_revision < current_revision {
            return false;
        }

        if snapshot.control_authority_revision != current_revision {
            self.summary_complete_candidates_by_zone.clear();
            self.summary_complete_versions_by_zone.clear();
        }

        let previous_summary_versions: HashMap<String, Option<u64>> = self
            .control_authority_snapshot
            .as_ref()
            .map(|current| {
                current
                    .summaries
                    .iter()
                    .map(|summary| (summary.zone_id.clone(), summary.snapshot_version))
                    .collect()
            })
            .unwrap_or_default();

        let next_summary_versions: HashMap<String, Option<u64>> = snapshot
            .summaries
            .iter()
            .map(|summary| (summary.zone_id.clone(), summary.snapshot_version))
            .collect();

        let missing_after_established = snapshot.control_authority_revision > 0
            && matches!(
                snapshot.authority,
                ZoneControlAuthorityState::Frozen { last_target: None }
            );
        if missing_after_established {
            self.transport_untrusted_zones
                .extend(self.states_by_zone.keys().cloned());
        } else if !next_summary_versions.is_empty() {
            for zone_id in self.states_by_zone.keys() {
                if !next_summary_versions.contains_key(zone_id) {
                    self.transport_untrusted_zones.insert(zone_id.clone());
                }
            }
        }

        for zone_id in previous_summary_versions.keys().chain(next_summary_versions.keys()) {
            if previous_summary_versions.get(zone_id) != next_summary_versions.get(zone_id) {
                self.invalidate_summary_generation_state(zone_id);
            }
        }

        self.control_authority_snapshot = Some(snapshot.clone());
        for summary in &snapshot.summaries {
            self.try_record_summary_complete_proof(&summary.zone_id);
        }
        true
    }

    pub(crate) fn apply_control_authority_publication(&mut self, publication: &ControlAuthorityChangedMsg) -> bool {
        match control_authority_publication_disposition(self.control_authority_publication.as_ref(), publication) {
            ControlAuthorityPublicationDisposition::Apply => {}
            ControlAuthorityPublicationDisposition::Idempotent
            | ControlAuthorityPublicationDisposition::RejectStale => return false,
            ControlAuthorityPublicationDisposition::RejectConflict => {
                tracing::warn!(
                    publication_revision = publication.publication_revision,
                    "control authority publication rejected: conflicting payload for committed revision"
                );
                return false;
            }
        }

        if !self.apply_control_authority_snapshot(&publication.snapshot) {
            return false;
        }
        self.control_authority_publication = Some(publication.clone());
        self.drop_obsolete_bootstrap_seeds();
        true
    }

    pub(crate) fn zone_hydration_state(&self, zone_id: &str) -> PlayerStateHydrationState {
        self.hydration_by_zone
            .get(zone_id)
            .copied()
            .unwrap_or(PlayerStateHydrationState::Unknown)
    }

    pub(crate) fn apply_current_zone_seed(&mut self, zone_info: &ZoneInfo, is_same_zone_refresh: bool) {
        let zone_id = zone_info.id.clone();

        let cached = self
            .states_by_zone
            .entry(zone_id.clone())
            .or_insert_with(|| PlayerState {
                zone_id: zone_id.clone(),
                ..Default::default()
            });

        cached.zone_id = zone_id.clone();
        cached.playback_state = Some(zone_info.playback_state);
        cached.volume = Some(zone_info.volume);
        if !is_same_zone_refresh {
            let preserved_music_id = zone_info.current_track.as_ref().and_then(|track| {
                should_preserve_cached_music_id(cached, track)
                    .then(|| cached.music_id.clone())
                    .flatten()
            });
            cached.music_list_id = None;
            cached.active_working_order = None;
            cached.loop_mode = None;
            cached.playback_order_mode = None;
            cached.active_queue_playback_state = None;
            cached.play_cursor = None;
            reset_player_state_metadata(cached);
            cached.music_id = preserved_music_id;
        }

        match &zone_info.current_track {
            Some(track) if track_lacks_display_metadata(track) && should_preserve_cached_music_id(cached, track) => {}
            Some(track) => {
                cached.title = Some(track.title.clone());
                cached.artist = track.artist.clone();
                cached.album = track.album.clone();
            }
            None => reset_player_state_metadata(cached),
        }

        let hydration = self
            .hydration_by_zone
            .entry(zone_id)
            .or_insert(PlayerStateHydrationState::ZoneInfoSeeded);
        if *hydration != PlayerStateHydrationState::PlayerStateHydrated {
            *hydration = PlayerStateHydrationState::ZoneInfoSeeded;
        }
        self.record_explicit_transport(&zone_info.id);
    }

    pub(crate) fn accepts_player_state_change(&self, state: &PlayerState) -> bool {
        if Self::has_bootstrap_binding(state) {
            return self.accepts_bootstrap_binding(state);
        }

        let Some(snapshot) = self.control_authority_snapshot.as_ref() else {
            return true;
        };

        if snapshot.control_authority_revision == 0 {
            return true;
        }

        // Only enforce revision gate for the authority zone; non-current zone
        // states arrive via PlayerStateChanged emit without stamped revision.
        let is_authority_zone = self
            .authority_zone_id()
            .is_some_and(|authority_zone| authority_zone == state.zone_id);

        if !is_authority_zone {
            return true;
        }

        state.control_authority_revision == Some(snapshot.control_authority_revision)
    }

    pub(crate) fn apply_player_state_change(&mut self, state: &PlayerState) -> bool {
        if !self.accepts_player_state_change(state) {
            return false;
        }

        self.record_realtime_event(&state.zone_id);
        if Self::has_bootstrap_binding(state) {
            self.states_by_zone.insert(state.zone_id.clone(), state.clone());
            if let Some(candidate) = Self::summary_candidate_from_state(state) {
                self.summary_complete_candidates_by_zone
                    .insert(state.zone_id.clone(), candidate);
            } else if state.music_id.is_some() {
                self.invalidate_summary_generation_state(&state.zone_id);
            }
            self.try_record_summary_complete_proof(&state.zone_id);
            self.hydration_by_zone
                .insert(state.zone_id.clone(), PlayerStateHydrationState::PlayerStateHydrated);
            if state.playback_state.is_some() {
                self.record_explicit_transport(&state.zone_id);
            }
            return true;
        }

        self.apply_player_state_change_inner(state);
        // 非 bootstrap 的实时状态如果已经携带当前队列与显式播放游标，
        // 足以支撑播放列表定位等业务 UI，应该恢复/提升为 Hydrated。
        // 否则切歌后旧的 bootstrap 绑定失效被清理时，hydration 会掉回
        // Unknown，导致定位按钮被误判为不可用。
        if state.playback_source.is_some()
            || (state.music_list_id.is_some() && matches!(state.play_cursor, Some(PlayCursor::ExplicitEntry { .. })))
        {
            self.hydration_by_zone
                .insert(state.zone_id.clone(), PlayerStateHydrationState::PlayerStateHydrated);
        }
        if state.playback_state.is_some() {
            self.record_explicit_transport(&state.zone_id);
        }
        true
    }

    fn apply_player_state_change_inner(&mut self, state: &PlayerState) {
        if let Some(cached) = self.states_by_zone.get_mut(&state.zone_id) {
            merge_player_state(cached, state);
        } else {
            self.states_by_zone.insert(state.zone_id.clone(), state.clone());
        }

        if let Some(candidate) = Self::summary_candidate_from_state(state) {
            self.summary_complete_candidates_by_zone
                .insert(state.zone_id.clone(), candidate);
        } else if state.music_id.is_some() {
            self.invalidate_summary_generation_state(&state.zone_id);
        }
        self.try_record_summary_complete_proof(&state.zone_id);
    }

    pub(crate) fn apply_music_metadata_updated(&mut self, updates: &[MusicMeta]) {
        for updated in updates {
            for state in self.states_by_zone.values_mut() {
                // File-wide metadata cannot qualify a specific release. The
                // playback owner republishes that occurrence after a catalog edit.
                if state.track_selection.is_some() || state.music_id.as_deref() != Some(updated.id.as_str()) {
                    continue;
                }
                state.title = Some(updated.title.clone());
                state.artist = Some(updated.artist.clone());
                state.album = Some(updated.album.clone());
                state.quality = (!updated.quality.is_empty()).then(|| updated.quality.clone());
                state.cover_hash = (!updated.cover_hash.is_empty()).then(|| updated.cover_hash.clone());
            }
        }
    }

    pub(crate) fn apply_lyrics_auth_epoch_changed(&mut self, endpoint_id: &str, epoch: u64) {
        self.lyrics_auth_epochs_by_endpoint
            .entry(endpoint_id.to_string())
            .and_modify(|current| *current = (*current).max(epoch))
            .or_insert(epoch);
    }

    pub(crate) fn realtime_version(&self, zone_id: &str) -> u64 {
        self.realtime_versions_by_zone.get(zone_id).copied().unwrap_or(0)
    }

    pub(crate) fn record_realtime_event(&mut self, zone_id: &str) {
        let version = self.realtime_versions_by_zone.entry(zone_id.to_string()).or_insert(0);
        *version = version.saturating_add(1);
    }
    /// Adopt a qualified direct read using the same merge and realtime guard.
    pub(crate) fn apply_hydrated_player_state(&mut self, state: &PlayerState) {
        self.record_realtime_event(&state.zone_id);
        self.apply_player_state_change_inner(state);
        if state.playback_state.is_some() {
            self.record_explicit_transport(&state.zone_id);
        }
        self.hydration_by_zone
            .insert(state.zone_id.clone(), PlayerStateHydrationState::PlayerStateHydrated);
    }
}

fn track_matches_cached_metadata(
    cached: &PlayerState,
    track: &lianyin_share::structs::player_state::TrackInfo,
) -> bool {
    cached.title.as_deref() == Some(track.title.as_str())
        && cached.artist.as_deref() == track.artist.as_deref()
        && cached.album.as_deref() == track.album.as_deref()
}

fn track_lacks_display_metadata(track: &lianyin_share::structs::player_state::TrackInfo) -> bool {
    track.title.is_empty()
        && track.artist.as_deref().is_none_or(str::is_empty)
        && track.album.as_deref().is_none_or(str::is_empty)
}

fn should_preserve_cached_music_id(
    cached: &PlayerState,
    track: &lianyin_share::structs::player_state::TrackInfo,
) -> bool {
    track_matches_cached_metadata(cached, track)
        || (track_lacks_display_metadata(track)
            && cached
                .playback_position
                .as_ref()
                .is_none_or(|position| position.total_ms == 0 || position.total_ms == track.duration_ms))
}

fn merge_player_state(cached: &mut PlayerState, patch: &PlayerState) {
    if let Some(input_id) = patch.playback_input_id {
        cached.playback_input_id = Some(input_id);
    }
    if let Some(revision) = patch.playback_entry_revision {
        cached.playback_entry_revision = Some(revision);
    }
    if let Some(selection) = patch.selection {
        if cached.selection.map(|selected| selected.request_id) != Some(selection.request_id) {
            reset_player_state_metadata(cached);
            cached.music_id = None;
            cached.music_list_id = None;
            cached.play_cursor = None;
            cached.active_working_order = None;
            cached.active_queue_playback_state = None;
        }
        cached.selection = Some(selection);
    }
    if should_reset_playback_metadata(
        cached.playback_source.as_ref().map(|source| &source.background),
        cached.music_id.as_ref(),
        patch,
    ) {
        reset_player_state_metadata(cached);
        cached.music_list_id = None;
        cached.play_cursor = None;
    }

    cached.zone_id = patch.zone_id.clone();
    if let Some(source) = &patch.playback_source {
        cached.playback_source = Some(source.clone());
    }
    if let Some(control_authority_revision) = patch.control_authority_revision {
        cached.control_authority_revision = Some(control_authority_revision);
    }
    if let Some(publication_revision) = patch.control_authority_publication_revision {
        cached.control_authority_publication_revision = Some(publication_revision);
    }
    if let Some(snapshot_version) = patch.zone_sync_snapshot_version {
        cached.zone_sync_snapshot_version = Some(snapshot_version);
    }

    if let Some(music_list_id) = &patch.music_list_id {
        if cached.music_list_id.as_deref() != Some(music_list_id.as_str()) && patch.active_working_order.is_none() {
            cached.active_working_order = None;
        }
        cached.music_list_id = Some(music_list_id.clone());
    }
    if let Some(active_working_order) = &patch.active_working_order {
        cached.active_working_order = Some(active_working_order.clone());
    }
    if let Some(play_cursor) = &patch.play_cursor {
        cached.play_cursor = Some(play_cursor.clone());
    }
    if let Some(playback_state) = patch.playback_state {
        cached.playback_state = Some(playback_state);
    }
    if let Some(revision) = patch.lyrics_revision {
        cached.lyrics_revision = Some(revision);
    }
    if let Some(source_failure) = &patch.source_failure {
        cached.source_failure = Some(source_failure.clone());
    }
    if let Some(playback_control) = patch.playback_control {
        cached.playback_control = Some(playback_control);
    }
    if let Some(loop_mode) = patch.loop_mode {
        cached.loop_mode = Some(loop_mode);
    }
    if let Some(playback_order_mode) = patch.playback_order_mode {
        cached.playback_order_mode = Some(playback_order_mode);
    }
    if let Some(active_queue_playback_state) = &patch.active_queue_playback_state {
        cached.active_queue_playback_state = Some(active_queue_playback_state.clone());
    }
    if let Some(playback_position) = &patch.playback_position {
        cached.playback_position = Some(playback_position.clone());
        cached.precise_progress = patch.precise_progress;
    } else if patch
        .playback_state
        .is_some_and(|state| state != PlaybackState::Playing)
    {
        cached.precise_progress = None;
    }
    if let Some(volume) = patch.volume {
        cached.volume = Some(volume);
    }
    if let Some(music_id) = &patch.music_id {
        if patch.track_selection.is_some() || patch.play_cursor.is_some() || cached.music_id.as_ref() != Some(music_id)
        {
            cached.track_selection = patch.track_selection.clone();
        }
        if patch.host_file.is_some() || patch.play_cursor.is_some() || cached.music_id.as_ref() != Some(music_id) {
            cached.host_file = patch.host_file.clone();
        }
        cached.music_id = Some(music_id.clone());
    }
    if let Some(cover_hash) = &patch.cover_hash {
        cached.cover_hash = Some(cover_hash.clone());
    }
    if let Some(title) = &patch.title {
        cached.title = Some(title.clone());
    }
    if let Some(alias) = &patch.alias {
        cached.alias = Some(alias.clone());
    }
    if let Some(artist) = &patch.artist {
        cached.artist = Some(artist.clone());
    }
    if let Some(album) = &patch.album {
        cached.album = Some(album.clone());
    }
    if let Some(quality) = &patch.quality {
        cached.quality = Some(quality.clone());
    }
    // A full song snapshot replaces the file facts even for the same music
    // id. Sparse position/volume updates do not describe a different file.
    if patch.source_format.is_some() || patch.quality.is_some() {
        cached.source_format.clone_from(&patch.source_format);
    }
}

/// One synchronous adoption point for runtime reception and qualified UI reads.
/// The watch value is immutable to readers; request identities remain at their UI owner.
#[derive(Clone)]
pub(crate) struct PlaybackStateStore {
    sender: tokio::sync::watch::Sender<Arc<PlaybackFacts>>,
}

impl Default for PlaybackStateStore {
    fn default() -> Self {
        Self::new(PlaybackFacts::default())
    }
}

impl PlaybackStateStore {
    pub(crate) fn new(facts: PlaybackFacts) -> Self {
        let (sender, _) = tokio::sync::watch::channel(Arc::new(facts));
        Self { sender }
    }

    pub(crate) fn snapshot(&self) -> Arc<PlaybackFacts> {
        self.sender.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<Arc<PlaybackFacts>> {
        self.sender.subscribe()
    }

    /// The callback runs exactly once under watch's write access. It must report
    /// whether facts changed, and may neither await nor access World/observers.
    /// Returned facts are from this adoption, even if another writer runs next.
    pub(crate) fn update<R>(&self, update: impl FnOnce(&mut PlaybackFacts) -> (R, bool)) -> (R, Arc<PlaybackFacts>) {
        let mut adopted = None;
        self.sender.send_if_modified(|current| {
            // A rejected update must not look like a new accepted publication
            // to readers that retain the previous snapshot. Do not force a
            // copy when the store is the sole owner.
            let previous = (Arc::strong_count(current) > 1).then(|| current.clone());
            let (result, changed) = update(Arc::make_mut(current));
            if !changed && let Some(previous) = previous {
                *current = previous;
            }
            #[cfg(feature = "perf-probe")]
            crate::plugin::runtime_profile::details::record_store_update(changed);
            adopted = Some((result, current.clone()));
            changed
        });
        adopted.expect("watch::Sender::send_if_modified invokes its synchronous callback exactly once")
    }
}

#[cfg(test)]
mod tests;
