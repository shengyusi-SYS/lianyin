use lianyin_share::structs::player_state::{
    AuthorityLifecyclePhase, PlaybackState, PlaybackSummaryCompleteness, ZoneInfo, ZoneLivenessState, ZoneSyncSnapshot,
};
use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneSharedSnapshot, ZoneTarget};

use crate::ui::player_state_cache::PlayerStateCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoneTargetReadState {
    /// No baseline yet. Missing content alone never means a failed observation.
    Pending,
    /// Content can be displayed, including retained content while reacquiring.
    Ready,
    /// An explicit failure; retained content remains readable if present.
    Unavailable(ZoneAccessError),
}

pub(crate) struct ZoneTargetSummaryReadModel<'a> {
    pub(crate) state: ZoneTargetReadState,
    pub(crate) snapshot: Option<&'a ZoneSharedSnapshot>,
    /// Existing observation qualification, independent from retained display
    /// content. Callers still apply the original target/member/action guards.
    pub(crate) available: bool,
}

/// Card/detail view of a complete local or remote Target. Current local media
/// keeps using `read_zone_summary` and its original authority/seed kernel.
pub(crate) fn read_zone_target_summary<'a>(
    cache: &'a PlayerStateCache,
    target: &ZoneTarget,
) -> ZoneTargetSummaryReadModel<'a> {
    let snapshot = cache.observed_snapshot(target);
    let state = match cache.shared_observation_error(target) {
        Some(error) => ZoneTargetReadState::Unavailable(error),
        None if snapshot.is_some() => ZoneTargetReadState::Ready,
        None => ZoneTargetReadState::Pending,
    };
    ZoneTargetSummaryReadModel {
        state,
        snapshot,
        available: cache.shared_target_available(target),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoneSummaryRenderState {
    Hidden,
    Tombstone,
    Limited,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoneTransportReadState {
    Trusted(PlaybackState),
    Missing,
    FailClosed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ZoneSummaryKernelState {
    pub(crate) zone_id: String,
    pub(crate) lifecycle: AuthorityLifecyclePhase,
    pub(crate) liveness: ZoneLivenessState,
    pub(crate) playback_completeness: PlaybackSummaryCompleteness,
    pub(crate) generation_ready: bool,
    pub(crate) render_state: ZoneSummaryRenderState,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ZoneSummaryReadModel {
    pub(crate) zone_id: String,
    pub(crate) playback_state: PlaybackState,
    pub(crate) playback_control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
    pub(crate) volume: f32,
    pub(crate) current_track_title: Option<String>,
    pub(crate) current_track_artist: Option<String>,
    pub(crate) sync_snapshot: Option<ZoneSyncSnapshot>,
    pub(crate) kernel: ZoneSummaryKernelState,
}

pub(crate) fn evaluate_zone_summary_kernel(cache: &PlayerStateCache, zone_id: &str) -> ZoneSummaryKernelState {
    let lifecycle = cache.authority_lifecycle_phase();
    let liveness = cache.zone_liveness_state(zone_id);
    let playback_completeness = cache.playback_summary_completeness(zone_id);
    let generation_ready = cache.zone_summary_generation_ready(zone_id);

    let render_state = match liveness {
        ZoneLivenessState::Tombstoned => ZoneSummaryRenderState::Tombstone,
        ZoneLivenessState::Unknown if matches!(lifecycle, AuthorityLifecyclePhase::MissingAfterEstablished) => {
            ZoneSummaryRenderState::Hidden
        }
        ZoneLivenessState::Unknown => ZoneSummaryRenderState::Hidden,
        ZoneLivenessState::Alive
            if playback_completeness == PlaybackSummaryCompleteness::Complete && generation_ready =>
        {
            ZoneSummaryRenderState::Ready
        }
        ZoneLivenessState::Alive => ZoneSummaryRenderState::Limited,
    };

    ZoneSummaryKernelState {
        zone_id: zone_id.to_string(),
        lifecycle,
        liveness,
        playback_completeness,
        generation_ready,
        render_state,
    }
}

pub(crate) fn read_zone_transport(cache: &PlayerStateCache, zone_id: &str) -> ZoneTransportReadState {
    if cache.authority_lifecycle_phase() == AuthorityLifecyclePhase::MissingAfterEstablished
        || cache.zone_liveness_state(zone_id) == ZoneLivenessState::Tombstoned
    {
        return ZoneTransportReadState::FailClosed;
    }
    if !cache.zone_transport_is_trusted(zone_id) {
        return ZoneTransportReadState::FailClosed;
    }

    match cache.states_by_zone.get(zone_id) {
        Some(state) => state
            .playback_state
            .map(ZoneTransportReadState::Trusted)
            .unwrap_or(ZoneTransportReadState::FailClosed),
        None => ZoneTransportReadState::Missing,
    }
}

pub(crate) fn read_zone_summary(cache: &PlayerStateCache, zone: &ZoneInfo) -> ZoneSummaryReadModel {
    let kernel = evaluate_zone_summary_kernel(cache, &zone.id);
    let cached_state = cache.states_by_zone.get(&zone.id);
    let can_render_track_summary = matches!(kernel.render_state, ZoneSummaryRenderState::Ready);
    let can_render_playback_summary = matches!(kernel.render_state, ZoneSummaryRenderState::Ready);

    let playback_state = match read_zone_transport(cache, &zone.id) {
        ZoneTransportReadState::Trusted(state) => state,
        ZoneTransportReadState::Missing => zone.playback_state,
        ZoneTransportReadState::FailClosed => PlaybackState::Error,
    };
    let volume = if can_render_playback_summary {
        cached_state.and_then(|state| state.volume).unwrap_or(zone.volume)
    } else {
        0.0
    };

    let current_track_title = if can_render_track_summary {
        cached_state.and_then(|state| state.title.clone())
    } else {
        None
    };
    let current_track_artist = if can_render_track_summary {
        cached_state.and_then(|state| state.artist.clone())
    } else {
        None
    };
    let sync_snapshot = can_render_playback_summary
        .then(|| cache.zone_sync_snapshot(&zone.id).cloned())
        .flatten();

    ZoneSummaryReadModel {
        zone_id: zone.id.clone(),
        playback_state,
        playback_control: matches!(read_zone_transport(cache, &zone.id), ZoneTransportReadState::Trusted(_))
            .then(|| cached_state.and_then(|state| state.playback_control))
            .flatten(),
        volume,
        current_track_title,
        current_track_artist,
        sync_snapshot,
        kernel,
    }
}

#[cfg(test)]
mod tests {
    use super::{ZoneTargetReadState, read_zone_target_summary};
    use lianyin_share::structs::player_state::{
        LiveZoneInfoResult, PlaybackPosition, PlaybackState, PlayerState, TrackInfo, ZoneAuthoritySummary,
        ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneInfo, ZoneSyncSnapshot, ZoneSyncState,
    };
    use lianyin_share::structs::{
        emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        zone_control::*,
    };

    use super::{
        ZoneSummaryRenderState, ZoneTransportReadState, evaluate_zone_summary_kernel, read_zone_summary,
        read_zone_transport,
    };
    use crate::ui::player_state_cache::PlayerStateCache;

    fn view_baseline(target: &ZoneTarget, title: &str) -> ZoneSharedSnapshot {
        ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(1),
            snapshot_revision: 1,
            input_id: 2,
            playback_intent: PlaybackState::Paused,
            name: title.into(),
            player: PlayerState {
                zone_id: target.zone_id.clone(),
                title: Some(title.into()),
                volume: Some(0.7),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            devices: Vec::new(),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queues: Vec::new(),
            queue_metadata: None,
            cleanup: Vec::new(),
        }
    }

    #[test]
    fn multizone_observation_reader_distinguishes_pending_failure_and_retained_content() {
        let local = crate::zone_test_support::target("room");
        let remote = ZoneTarget {
            zone_id: local.zone_id.clone(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("selected"),
            },
            summaries: Vec::new(),
        });
        for target in [&local, &remote] {
            assert_eq!(
                read_zone_target_summary(&cache, target).state,
                ZoneTargetReadState::Pending
            );
            cache.begin_shared_observation(target, 1);
            let read = read_zone_target_summary(&cache, target);
            assert_eq!(read.state, ZoneTargetReadState::Pending);
            assert!(!read.available);
        }
        cache.apply_shared_snapshot(1, &view_baseline(&local, "local card"));
        let pending = cache.facts_shared();
        cache.mark_shared_unavailable(&remote, 1, ZoneAccessError::HostUnavailable);
        assert_eq!(
            cache.changed_observation_targets(&pending),
            vec![remote.clone()],
            "a first explicit failure must notify UI even though availability was already false"
        );
        let healthy = read_zone_target_summary(&cache, &local);
        assert_eq!(healthy.state, ZoneTargetReadState::Ready);
        assert_eq!(healthy.snapshot.unwrap().player.title.as_deref(), Some("local card"));
        assert!(healthy.available);
        assert_eq!(
            read_zone_target_summary(&cache, &remote).state,
            ZoneTargetReadState::Unavailable(ZoneAccessError::HostUnavailable)
        );
        assert!(read_zone_target_summary(&cache, &remote).snapshot.is_none());

        cache.begin_shared_observation(&remote, 2);
        assert_eq!(
            read_zone_target_summary(&cache, &remote).state,
            ZoneTargetReadState::Pending
        );
        cache.apply_shared_snapshot(2, &view_baseline(&remote, "remote card"));
        cache.mark_shared_unavailable(&remote, 2, ZoneAccessError::HostUnavailable);
        let retained = read_zone_target_summary(&cache, &remote);
        assert_eq!(
            retained.state,
            ZoneTargetReadState::Unavailable(ZoneAccessError::HostUnavailable)
        );
        assert_eq!(retained.snapshot.unwrap().player.title.as_deref(), Some("remote card"));
        assert!(!retained.available);
        assert_eq!(
            read_zone_target_summary(&cache, &local)
                .snapshot
                .unwrap()
                .player
                .title
                .as_deref(),
            Some("local card")
        );
        cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: remote.clone(),
            generation: 2,
            update: ZoneSharedObservationUpdate::Stopped,
        });
        assert_eq!(
            read_zone_target_summary(&cache, &remote).state,
            ZoneTargetReadState::Ready
        );
        assert!(!read_zone_target_summary(&cache, &remote).available);
        cache.begin_shared_observation(&remote, 3);
        assert_eq!(
            read_zone_target_summary(&cache, &remote).state,
            ZoneTargetReadState::Ready
        );
        assert!(!read_zone_target_summary(&cache, &remote).available);
        cache.mark_shared_unavailable(&remote, 3, ZoneAccessError::NotMember);
        assert_eq!(
            read_zone_target_summary(&cache, &remote).state,
            ZoneTargetReadState::Unavailable(ZoneAccessError::NotMember)
        );
        assert!(read_zone_target_summary(&cache, &remote).snapshot.is_none());
        assert_eq!(
            cache.effective_current_target(),
            Some(&crate::zone_test_support::target("selected"))
        );
    }

    fn authority_summary(zone_id: &str, snapshot_version: u64) -> ZoneAuthoritySummary {
        ZoneAuthoritySummary {
            zone_id: zone_id.to_string(),
            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(snapshot_version),
            can_accept_controls: true,
            is_available: true,
        }
    }

    fn zone_info(zone_id: &str) -> ZoneInfo {
        ZoneInfo {
            id: zone_id.to_string(),
            name: format!("Zone {zone_id}"),
            playback_state: PlaybackState::Playing,
            volume: 0.5,
            current_track: Some(TrackInfo {
                title: "Song A".to_string(),
                artist: Some("Artist A".to_string()),
                album: Some("Album A".to_string()),
                ..Default::default()
            }),
            devices: vec!["device-a".to_string()],
            output_device_names: Default::default(),
            sort_order: 0,
        }
    }

    #[test]
    fn zone_summary_is_unavailable_when_authority_was_established_but_now_missing() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
            summaries: Vec::new(),
        });

        let state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(state.render_state, ZoneSummaryRenderState::Hidden);
    }

    #[test]
    fn zone_summary_is_tombstoned_when_zone_is_no_longer_in_committed_roster() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 4,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-b", 1)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 1,
            ..Default::default()
        });

        let state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(state.render_state, ZoneSummaryRenderState::Tombstone);
    }

    #[test]
    fn zone_summary_partial_patch_without_completeness_proof_stays_limited() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 4)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 4,
            ..Default::default()
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            playback_state: Some(PlaybackState::Playing),
            title: Some("Song A".to_string()),
            ..Default::default()
        });

        let state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(state.render_state, ZoneSummaryRenderState::Limited);

        let summary = read_zone_summary(&cache, &zone_info("zone-a"));
        assert_eq!(summary.current_track_title, None);
        assert_eq!(summary.playback_state, PlaybackState::Playing);
    }

    #[test]
    fn zone_summary_non_current_ready_state_exposes_track_summary_only_after_complete_patch() {
        let mut cache = PlayerStateCache::default();
        let zone = zone_info("zone-a");
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 5)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 5,
            ..Default::default()
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            music_id: Some(uuid::Uuid::new_v4().into()),
            cover_hash: Some("cover-a".to_string()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            album: Some("Album A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        });

        let summary = read_zone_summary(&cache, &zone);
        assert_eq!(summary.kernel.render_state, ZoneSummaryRenderState::Ready);
        assert_eq!(summary.current_track_title.as_deref(), Some("Song A"));
    }

    #[test]
    fn zone_summary_projection_not_ready_forces_fail_closed_summary_path() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 7)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 7,
            ..Default::default()
        });
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            music_id: Some(uuid::Uuid::new_v4().into()),
            title: Some("Song A".to_string()),
            artist: Some("Artist A".to_string()),
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(PlaybackPosition {
                current_ms: 1,
                total_ms: 2,
                buffer_fill: 1.0,
            }),
            ..Default::default()
        });

        let state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(state.render_state, ZoneSummaryRenderState::Limited);

        cache.apply_current_zone_changed(&zone_info("zone-a"));
        let generation = cache.begin_current_zone_hydration_fallback();
        assert!(cache.apply_current_zone_snapshot_fallback(
            generation,
            &LiveZoneInfoResult {
                info: zone_info("zone-a"),
                runtime_fresh: true,
            },
        ));
        assert!(cache.apply_player_state_hydration_fallback(
            generation,
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(1),
                music_id: Some(uuid::Uuid::new_v4().into()),
                cover_hash: Some("cover-a".to_string()),
                title: Some("Song A".to_string()),
                artist: Some("Artist A".to_string()),
                album: Some("Album A".to_string()),
                playback_state: Some(PlaybackState::Playing),
                playback_position: Some(PlaybackPosition {
                    current_ms: 1,
                    total_ms: 2,
                    buffer_fill: 1.0,
                }),
                ..Default::default()
            },
        ));
        let ready_state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(ready_state.render_state, ZoneSummaryRenderState::Ready);
    }

    #[test]
    fn zone_summary_degrades_when_sync_snapshot_is_stale() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 10)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 9,
            ..Default::default()
        });

        let state = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(state.render_state, ZoneSummaryRenderState::Limited);
        assert!(!state.generation_ready);
    }

    #[test]
    fn zone_transport_distinguishes_missing_from_explicitly_untrusted_state() {
        let mut cache = PlayerStateCache::default();
        assert_eq!(read_zone_transport(&cache, "zone-a"), ZoneTransportReadState::Missing);

        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    ..Default::default()
                },
            );
        });
        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::FailClosed
        );
    }

    #[test]
    fn zone_transport_fail_closes_tombstoned_cached_state() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-b", 1)],
        });
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    playback_state: Some(PlaybackState::Playing),
                    ..Default::default()
                },
            );
        });

        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::FailClosed
        );
    }

    #[test]
    fn zone_summary_renders_fail_closed_transport_as_error() {
        let mut cache = PlayerStateCache::default();
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".to_string(),
                PlayerState {
                    zone_id: "zone-a".to_string(),
                    ..Default::default()
                },
            );
        });

        let summary = read_zone_summary(&cache, &zone_info("zone-a"));

        assert_eq!(summary.playback_state, PlaybackState::Error);
    }

    #[test]
    fn zone_transport_reappearing_same_id_waits_for_explicit_transport_patch() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 1)],
        });
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        }));

        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-b", 2)],
        });
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 3)],
        });

        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::FailClosed
        );

        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(3),
            playback_position: Some(PlaybackPosition {
                current_ms: 10,
                total_ms: 20,
                buffer_fill: 0.0,
            }),
            ..Default::default()
        }));
        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::FailClosed
        );

        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(3),
            playback_state: Some(PlaybackState::Paused),
            ..Default::default()
        }));
        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::Trusted(PlaybackState::Paused)
        );
    }

    #[test]
    fn zone_transport_reappearing_same_id_accepts_runtime_current_zone_seed() {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 1)],
        });
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        }));
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-b", 2)],
        });
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 3)],
        });

        cache.apply_current_zone_changed(&zone_info("zone-a"));

        assert_eq!(
            read_zone_transport(&cache, "zone-a"),
            ZoneTransportReadState::Trusted(PlaybackState::Playing)
        );
    }

    #[test]
    fn zone_summary_reader_fail_closes_non_current_track_fields_until_projection_is_ready() {
        let mut cache = PlayerStateCache::default();
        let zone = zone_info("zone-a");
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 3)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 3,
            ..Default::default()
        });

        let summary = read_zone_summary(&cache, &zone);
        assert_eq!(summary.current_track_title, None);
        assert_eq!(summary.current_track_artist, None);
        assert_eq!(summary.sync_snapshot, None);
        assert_eq!(summary.playback_state, PlaybackState::Playing);
        assert_eq!(summary.volume, 0.0);
    }

    #[test]
    fn zone_summary_reader_stays_fail_closed_for_current_zone_without_ready_projection() {
        let mut cache = PlayerStateCache::default();
        let zone = zone_info("zone-a");
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![authority_summary("zone-a", 3)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 3,
            ..Default::default()
        });

        let summary = read_zone_summary(&cache, &zone);
        assert_eq!(summary.current_track_title, None);
        assert_eq!(summary.current_track_artist, None);
        assert_eq!(summary.playback_state, PlaybackState::Playing);
        assert_eq!(summary.volume, 0.0);
    }

    /// 非回归 gate：zone_summary_reader 始终以 authority-first 为真源，
    /// 不随 current-zone bridge 删除而回退到 legacy truth。
    #[test]
    fn zone_summary_reader_stays_authority_first_as_non_regression_gate() {
        let mut cache = PlayerStateCache::default();
        // 设置 legacy current zone
        cache.apply_current_zone_changed(&zone_info("legacy-zone"));

        // 建立 authority（zone-b 为 active）
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: vec![authority_summary("zone-b", 2), authority_summary("zone-a", 2)],
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-b".to_string(),
            snapshot_version: 2,
            ..Default::default()
        });
        cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
            zone_id: "zone-a".to_string(),
            snapshot_version: 2,
            ..Default::default()
        });

        // zone-a 的 kernel 应该以 authority summary 为准，不受 legacy current_zone_id 影响
        let zone_a_kernel = evaluate_zone_summary_kernel(&cache, "zone-a");
        assert_eq!(
            zone_a_kernel.liveness,
            lianyin_share::structs::player_state::ZoneLivenessState::Alive
        );

        // zone-b（authority zone）应该也是 Alive
        let zone_b_kernel = evaluate_zone_summary_kernel(&cache, "zone-b");
        assert_eq!(
            zone_b_kernel.liveness,
            lianyin_share::structs::player_state::ZoneLivenessState::Alive
        );
    }
}
