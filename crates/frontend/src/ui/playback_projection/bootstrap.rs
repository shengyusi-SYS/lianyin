use std::time::{Duration, Instant};

use bevy::prelude::*;
use lianyin_share::structs::{
    emit::ControlAuthorityChangedMsg,
    invoke::InvokeSenderTrait,
    player_state::{LiveZoneInfoResult, PlayerState, ZoneControlAuthoritySnapshot},
};

use crate::{
    invoke_sender::InvokeSender,
    ui::{
        playback_projection::current_zone::refresh_current_zone_projection_resource,
        player_state_cache::PlayerStateCache, ui_event::PlayerStateChange,
    },
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SharedPlaybackBootstrapGuard {
    route_key: Option<String>,
    session_key: Option<String>,
}

impl SharedPlaybackBootstrapGuard {
    pub(crate) fn new(route_key: Option<String>, session_key: Option<String>) -> Self {
        Self { route_key, session_key }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedPlaybackBootstrapRequest {
    generation: u64,
    pub(crate) target_zone_id: Option<String>,
    guard: SharedPlaybackBootstrapGuard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedPlaybackBootstrapApplyResult {
    Applied,
    DroppedStale,
    DroppedGuardChanged,
}

pub(crate) fn begin_shared_playback_bootstrap(
    cache: &mut PlayerStateCache,
    guard: SharedPlaybackBootstrapGuard,
) -> SharedPlaybackBootstrapRequest {
    let generation = cache.begin_current_zone_hydration_fallback();
    SharedPlaybackBootstrapRequest {
        generation,
        target_zone_id: cache.effective_current_zone_id().map(str::to_string),
        guard,
    }
}

pub(crate) fn retarget_shared_playback_bootstrap_request(
    cache: &mut PlayerStateCache,
    request: &mut SharedPlaybackBootstrapRequest,
    zone_id: &str,
) -> bool {
    request.target_zone_id = Some(zone_id.to_string());
    cache.retarget_current_zone_hydration_fallback(request.generation, zone_id)
}

pub(crate) fn authority_zone_id_from_snapshot(snapshot: &ZoneControlAuthoritySnapshot) -> Option<String> {
    snapshot.local_zone_id().cloned()
}

pub(crate) async fn resolve_bootstrap_authority_snapshot(
    ivk: &InvokeSender,
    cached_publication: Option<ControlAuthorityChangedMsg>,
    context: &'static str,
) -> Option<ControlAuthorityChangedMsg> {
    if let Some(publication) = cached_publication {
        return Some(publication);
    }

    match ivk.get_control_authority_snapshot().await {
        Ok(publication) => {
            let authority_zone_id = authority_zone_id_from_snapshot(&publication.snapshot).unwrap_or_default();
            tracing::info!(
                %context,
                %authority_zone_id,
                bootstrap_needed = true,
                action = "resolve_authority",
                recovery_stage = "bootstrap_authority_fetch",
                "bootstrap: resolved fresh authority snapshot"
            );
            Some(publication)
        }
        Err(err) => {
            tracing::error!(
                error = %err,
                %context,
                authority_zone_id = "",
                action = "resolve_authority",
                recovery_stage = "bootstrap_authority_fetch",
                "Failed to resolve control authority snapshot for bootstrap"
            );
            None
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_shared_playback_bootstrap(
    cache: &mut PlayerStateCache,
    request: &SharedPlaybackBootstrapRequest,
    current_guard: &SharedPlaybackBootstrapGuard,
    live_zone: &LiveZoneInfoResult,
    player_state: &PlayerState,
) -> SharedPlaybackBootstrapApplyResult {
    apply_shared_playback_bootstrap_payload(cache, request, current_guard, Some(live_zone), player_state)
}

pub(crate) fn apply_shared_playback_bootstrap_payload(
    cache: &mut PlayerStateCache,
    request: &SharedPlaybackBootstrapRequest,
    current_guard: &SharedPlaybackBootstrapGuard,
    live_zone: Option<&LiveZoneInfoResult>,
    player_state: &PlayerState,
) -> SharedPlaybackBootstrapApplyResult {
    if &request.guard != current_guard {
        return SharedPlaybackBootstrapApplyResult::DroppedGuardChanged;
    }
    if live_zone.is_some_and(|live_zone| !cache.apply_current_zone_snapshot_fallback(request.generation, live_zone)) {
        return SharedPlaybackBootstrapApplyResult::DroppedStale;
    }
    if !cache.apply_player_state_hydration_fallback(request.generation, player_state) {
        return SharedPlaybackBootstrapApplyResult::DroppedStale;
    }
    SharedPlaybackBootstrapApplyResult::Applied
}

pub(crate) fn apply_shared_playback_bootstrap_payload_to_world(
    world: &mut World,
    request: &SharedPlaybackBootstrapRequest,
    current_guard: &SharedPlaybackBootstrapGuard,
    live_zone: Option<&LiveZoneInfoResult>,
    player_state: &PlayerState,
) -> SharedPlaybackBootstrapApplyResult {
    let result = {
        let Some(mut cache) = world.get_resource_mut::<PlayerStateCache>() else {
            return SharedPlaybackBootstrapApplyResult::DroppedStale;
        };
        apply_shared_playback_bootstrap_payload(&mut cache, request, current_guard, live_zone, player_state)
    };

    refresh_current_zone_projection_resource(world);
    result
}

pub(crate) fn apply_realtime_player_state_to_world(
    world: &mut World,
    live_zone: &LiveZoneInfoResult,
    player_state: &PlayerState,
) {
    let Some(mut cache) = world.get_resource_mut::<PlayerStateCache>() else {
        refresh_current_zone_projection_resource(world);
        return;
    };
    cache.apply_current_zone_changed(&live_zone.info);
    cache.apply_player_state_change(player_state);
    drop(cache);
    refresh_current_zone_projection_resource(world);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StaleGatedRealtimePlayerStateGate {
    pub generation: u64,
    pub started_zone_id: String,
    pub started_authority_revision: u64,
    pub baseline_realtime_version: Option<u64>,
    pub requested_at: Instant,
    pub ttl: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StaleGatedRealtimeApplyResult {
    Applied,
    DroppedExpired,
    DroppedZoneChanged,
    DroppedAuthorityChanged,
    DroppedStale,
    DroppedMissingCache,
}

pub(crate) fn apply_stale_gated_realtime_player_state_to_world(
    world: &mut World,
    gate: &StaleGatedRealtimePlayerStateGate,
    state: &PlayerState,
    now: Instant,
) -> StaleGatedRealtimeApplyResult {
    if now.duration_since(gate.requested_at) > gate.ttl {
        return StaleGatedRealtimeApplyResult::DroppedExpired;
    }
    if state.zone_id != gate.started_zone_id {
        return StaleGatedRealtimeApplyResult::DroppedZoneChanged;
    }

    let result = {
        let Some(mut cache) = world.get_resource_mut::<PlayerStateCache>() else {
            return StaleGatedRealtimeApplyResult::DroppedMissingCache;
        };
        let current_authority_revision = cache
            .control_authority_snapshot
            .as_ref()
            .map(|snapshot| snapshot.control_authority_revision)
            .unwrap_or(0);
        if current_authority_revision != gate.started_authority_revision {
            return StaleGatedRealtimeApplyResult::DroppedAuthorityChanged;
        }
        if gate.started_authority_revision == 0
            || state.control_authority_revision != Some(gate.started_authority_revision)
        {
            return StaleGatedRealtimeApplyResult::DroppedAuthorityChanged;
        }
        if !cache.apply_player_state_hydration_fallback_with_authority(
            gate.generation,
            gate.baseline_realtime_version,
            gate.started_authority_revision,
            state,
        ) {
            return StaleGatedRealtimeApplyResult::DroppedStale;
        }
        StaleGatedRealtimeApplyResult::Applied
    };

    refresh_current_zone_projection_resource(world);
    mark_desktop_media_dirty_after_restore_calibration(world);
    world.trigger(PlayerStateChange {
        state: state.clone(),
        cache_already_applied: true,
    });
    result
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn mark_desktop_media_dirty_after_restore_calibration(world: &mut World) {
    crate::plugin::desktop_media::mark_desktop_media_dirty(world, "restore_calibration");
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn mark_desktop_media_dirty_after_restore_calibration(_world: &mut World) {}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use bevy::prelude::{App, On, ResMut, Resource, World};
    use lianyin_share::structs::player_state::{LiveZoneInfoResult, PlaybackState, PlayerState, ZoneInfo};
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

    use super::{
        SharedPlaybackBootstrapApplyResult, SharedPlaybackBootstrapGuard, StaleGatedRealtimeApplyResult,
        StaleGatedRealtimePlayerStateGate, apply_shared_playback_bootstrap, apply_shared_playback_bootstrap_payload,
        apply_stale_gated_realtime_player_state_to_world, begin_shared_playback_bootstrap,
    };
    use crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection;
    use crate::ui::player_state_cache::PlayerStateCache;
    use crate::ui::ui_event::PlayerStateChange;

    #[derive(Resource, Default)]
    struct ObservedPlayerStateChanges(Vec<(String, bool)>);

    fn record_player_state_change(ev: On<PlayerStateChange>, mut observed: ResMut<ObservedPlayerStateChanges>) {
        observed.0.push((ev.state.zone_id.clone(), ev.cache_already_applied));
    }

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
    fn shared_bootstrap_drops_stale_result_after_same_zone_realtime_event() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        let request = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("player".to_string()), None),
        );
        cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".to_string(),
            title: Some("Realtime".to_string()),
            ..Default::default()
        });

        let result = apply_shared_playback_bootstrap(
            &mut cache,
            &request,
            &SharedPlaybackBootstrapGuard::new(Some("player".to_string()), None),
            &LiveZoneInfoResult {
                info: zone_info("zone-a"),
                runtime_fresh: true,
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Fallback".to_string()),
                ..Default::default()
            },
        );

        assert_eq!(result, SharedPlaybackBootstrapApplyResult::DroppedStale);
        assert_eq!(
            cache.current_state().and_then(|state| state.title.as_deref()),
            Some("Realtime")
        );
    }

    #[test]
    fn shared_bootstrap_rejects_apply_when_route_or_session_guard_changes() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        let request = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("player".to_string()), Some("session-a".to_string())),
        );

        let result = apply_shared_playback_bootstrap(
            &mut cache,
            &request,
            &SharedPlaybackBootstrapGuard::new(Some("playlist".to_string()), Some("session-a".to_string())),
            &LiveZoneInfoResult {
                info: zone_info("zone-a"),
                runtime_fresh: true,
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Fallback".to_string()),
                ..Default::default()
            },
        );

        assert_eq!(result, SharedPlaybackBootstrapApplyResult::DroppedGuardChanged);
    }

    #[test]
    fn shared_bootstrap_targets_effective_authority_zone() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("legacy-zone"));
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });

        let request = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("playlist".to_string()), None),
        );

        assert_eq!(request.target_zone_id.as_deref(), Some("zone-b"));
    }

    #[test]
    fn shared_bootstrap_can_hydrate_authority_target_without_current_zone_snapshot() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("legacy-zone"));
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });

        let request = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("player".to_string()), Some("1".to_string())),
        );

        let result = apply_shared_playback_bootstrap_payload(
            &mut cache,
            &request,
            &SharedPlaybackBootstrapGuard::new(Some("player".to_string()), Some("1".to_string())),
            None,
            &PlayerState {
                zone_id: "zone-b".to_string(),
                control_authority_revision: Some(1),
                title: Some("Authority song".to_string()),
                ..Default::default()
            },
        );

        assert_eq!(result, SharedPlaybackBootstrapApplyResult::Applied);
        assert_eq!(cache.effective_current_zone_id(), Some("zone-b"));
        assert_eq!(
            cache.effective_current_state().and_then(|state| state.title.as_deref()),
            Some("Authority song")
        );
    }

    #[test]
    fn startup_bootstrap_uses_authority_and_effective_zone_while_current_zone_bridge_is_internal_only() {
        let mut cache = PlayerStateCache::default();
        // Current zone seed exists but authority is established → effective should prefer authority
        cache.apply_current_zone_changed(&zone_info("legacy-zone"));
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });

        let request = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("player".to_string()), Some("s1".to_string())),
        );

        // Bootstrap must target authority zone, not legacy current_zone_id
        assert_eq!(request.target_zone_id.as_deref(), Some("zone-b"));
    }

    #[test]
    fn shared_bootstrap_rejects_apply_when_live_zone_is_stale() {
        let mut cache = PlayerStateCache::default();
        cache.apply_current_zone_changed(&zone_info("zone-a"));
        let request = begin_shared_playback_bootstrap(&mut cache, SharedPlaybackBootstrapGuard::new(None, None));

        let result = apply_shared_playback_bootstrap(
            &mut cache,
            &request,
            &SharedPlaybackBootstrapGuard::new(None, None),
            &LiveZoneInfoResult {
                info: zone_info("zone-a"),
                runtime_fresh: false,
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                ..Default::default()
            },
        );

        assert_eq!(result, SharedPlaybackBootstrapApplyResult::DroppedStale);
    }

    fn restore_calibration_cache(zone_id: &str, authority_revision: u64) -> (PlayerStateCache, u64, Option<u64>) {
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: authority_revision,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            summaries: Vec::new(),
        });
        cache.apply_current_zone_changed(&zone_info(zone_id));
        let generation = begin_shared_playback_bootstrap(
            &mut cache,
            SharedPlaybackBootstrapGuard::new(Some("restore".to_string()), None),
        )
        .generation;
        let baseline_realtime_version = cache.current_hydration_fallback_baseline_realtime_version(generation);
        (cache, generation, baseline_realtime_version)
    }

    fn world_with_restore_calibration_request(
        zone_id: &str,
        authority_revision: u64,
    ) -> (World, u64, Option<u64>, Instant) {
        let (cache, generation, baseline_realtime_version) = restore_calibration_cache(zone_id, authority_revision);
        let requested_at = Instant::now();
        let mut world = World::new();
        world.insert_resource(cache);
        world.insert_resource(CurrentZonePlaybackProjection::default());
        (world, generation, baseline_realtime_version, requested_at)
    }

    #[test]
    fn restore_calibration_drops_when_same_zone_realtime_event_arrived_first() {
        let (mut world, generation, baseline_realtime_version, requested_at) =
            world_with_restore_calibration_request("zone-a", 7);
        world
            .resource_mut::<PlayerStateCache>()
            .apply_player_state_change(&PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Realtime".to_string()),
                ..Default::default()
            });

        let result = apply_stale_gated_realtime_player_state_to_world(
            &mut world,
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 7,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Calibration".to_string()),
                ..Default::default()
            },
            requested_at + Duration::from_millis(500),
        );

        assert_eq!(result, StaleGatedRealtimeApplyResult::DroppedStale);
        assert_eq!(
            world
                .resource::<PlayerStateCache>()
                .effective_current_state()
                .and_then(|state| state.title.as_deref()),
            Some("Realtime")
        );
    }

    #[test]
    fn restore_calibration_drops_when_authority_revision_changes() {
        let (mut world, generation, baseline_realtime_version, requested_at) =
            world_with_restore_calibration_request("zone-a", 7);
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 8,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-a".to_string()),
                },
                summaries: Vec::new(),
            });

        let result = apply_stale_gated_realtime_player_state_to_world(
            &mut world,
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 7,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Calibration".to_string()),
                ..Default::default()
            },
            requested_at + Duration::from_millis(500),
        );

        assert_eq!(result, StaleGatedRealtimeApplyResult::DroppedAuthorityChanged);
    }

    #[test]
    fn restore_calibration_accepted_result_updates_cache_and_projection() {
        let (mut world, generation, baseline_realtime_version, requested_at) =
            world_with_restore_calibration_request("zone-a", 7);

        let result = apply_stale_gated_realtime_player_state_to_world(
            &mut world,
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 7,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Calibration".to_string()),
                ..Default::default()
            },
            requested_at + Duration::from_millis(500),
        );

        assert_eq!(result, StaleGatedRealtimeApplyResult::Applied);
        assert_eq!(
            world
                .resource::<PlayerStateCache>()
                .effective_current_state()
                .and_then(|state| state.title.as_deref()),
            Some("Calibration")
        );
        assert_eq!(
            world
                .resource::<CurrentZonePlaybackProjection>()
                .snapshot()
                .and_then(|state| state.title.as_deref()),
            Some("Calibration")
        );
    }

    #[test]
    fn restore_calibration_accepted_result_advances_realtime_baseline() {
        let (mut world, generation, baseline_realtime_version, requested_at) =
            world_with_restore_calibration_request("zone-a", 7);

        let result = apply_stale_gated_realtime_player_state_to_world(
            &mut world,
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 7,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Calibration".to_string()),
                ..Default::default()
            },
            requested_at + Duration::from_millis(500),
        );

        assert_eq!(result, StaleGatedRealtimeApplyResult::Applied);
        let next_generation = world
            .resource_mut::<PlayerStateCache>()
            .begin_current_zone_hydration_fallback();
        let next_baseline = world
            .resource::<PlayerStateCache>()
            .current_hydration_fallback_baseline_realtime_version(next_generation);
        assert_eq!(next_baseline, baseline_realtime_version.map(|baseline| baseline + 1));
    }

    #[test]
    fn restore_calibration_accepted_result_triggers_player_state_change_observers() {
        let (cache, generation, baseline_realtime_version) = restore_calibration_cache("zone-a", 7);
        let requested_at = Instant::now();
        let mut app = App::new();
        app.insert_resource(cache)
            .insert_resource(CurrentZonePlaybackProjection::default())
            .init_resource::<ObservedPlayerStateChanges>()
            .add_observer(record_player_state_change);

        let result = apply_stale_gated_realtime_player_state_to_world(
            app.world_mut(),
            &StaleGatedRealtimePlayerStateGate {
                generation,
                started_zone_id: "zone-a".to_string(),
                started_authority_revision: 7,
                baseline_realtime_version,
                requested_at,
                ttl: Duration::from_secs(2),
            },
            &PlayerState {
                zone_id: "zone-a".to_string(),
                control_authority_revision: Some(7),
                title: Some("Calibration".to_string()),
                ..Default::default()
            },
            requested_at + Duration::from_millis(500),
        );

        assert_eq!(result, StaleGatedRealtimeApplyResult::Applied);
        assert_eq!(
            app.world().resource::<ObservedPlayerStateChanges>().0,
            vec![("zone-a".to_string(), true)]
        );
    }
}
