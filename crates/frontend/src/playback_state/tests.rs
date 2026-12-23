//! T0: the real in-memory reducer and shared adoption boundary; no UI schedule or runtime.
use super::*;
use crate::ui::player_state_cache::PlayerStateCache;
use lianyin_share::structs::{
    emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
    player_state::PlaybackState,
    zone_control::{ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot},
};

fn local_store() -> PlaybackStateStore {
    let mut facts = PlaybackFacts::default();
    facts.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("a").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("a"),
        },
        summaries: Vec::new(),
    });
    facts.apply_player_state_change(&player("a", "Initial"));
    PlaybackStateStore::new(facts)
}

fn player(zone: &str, title: &str) -> PlayerState {
    PlayerState {
        zone_id: zone.into(),
        control_authority_revision: Some(1),
        title: Some(title.into()),
        ..Default::default()
    }
}

fn receive(store: &PlaybackStateStore, state: &PlayerState) {
    store.update(|facts| {
        let applied = facts.apply_player_state_change(state);
        ((), applied)
    });
}

#[test]
fn rejected_store_update_preserves_the_accepted_snapshot_identity() {
    let store = local_store();
    let before = store.snapshot();
    let receiver = store.subscribe();
    let mut stale = before.control_authority_snapshot.as_ref().unwrap().clone();
    stale.control_authority_revision = 0;
    let (applied, adopted) = store.update(|facts| {
        let applied = facts.apply_control_authority_snapshot(&stale);
        (applied, applied)
    });

    assert!(!applied);
    assert!(!receiver.has_changed().unwrap());
    assert!(Arc::ptr_eq(&before, &adopted));
    assert!(Arc::ptr_eq(&before, &store.snapshot()));

    let (applied, next) = store.update(|facts| {
        let applied = facts.apply_player_state_change(&player("a", "Next"));
        (applied, applied)
    });
    assert!(applied);
    assert!(receiver.has_changed().unwrap());
    assert!(!Arc::ptr_eq(&before, &next));
    assert!(Arc::ptr_eq(&next, &store.snapshot()));
    assert_eq!(
        before.effective_current_state().unwrap().title.as_deref(),
        Some("Initial")
    );
    assert_eq!(next.effective_current_state().unwrap().title.as_deref(), Some("Next"));
}

#[test]
fn multizone_state_other_zone_reception_keeps_accepted_fallback() {
    let store = local_store();
    let mut cache = PlayerStateCache::with_store(store.clone());
    let generation = cache.begin_current_zone_hydration_fallback();
    assert!(cache.apply_player_state_hydration_fallback(generation, &player("a", "Calibrated")));
    receive(&store, &player("b", "Other Zone"));
    cache.install_facts(store.snapshot());
    assert_eq!(
        cache.effective_current_state().unwrap().title.as_deref(),
        Some("Calibrated")
    );
    assert_eq!(cache.states_by_zone["b"].title.as_deref(), Some("Other Zone"));
}

#[test]
fn multizone_state_uninstalled_same_zone_reception_rejects_old_fallback() {
    let store = local_store();
    let mut cache = PlayerStateCache::with_store(store.clone());
    let generation = cache.begin_current_zone_hydration_fallback();
    receive(&store, &player("a", "Received while UI paused"));
    assert_eq!(
        cache.effective_current_state().unwrap().title.as_deref(),
        Some("Initial")
    );
    assert!(!cache.apply_player_state_hydration_fallback(generation, &player("a", "Late read")));
    assert_eq!(
        store.snapshot().effective_current_state().unwrap().title.as_deref(),
        Some("Received while UI paused")
    );
}

#[test]
fn multizone_state_realtime_guard_advances_across_reception_and_direct_reads() {
    let store = local_store();
    let mut cache = PlayerStateCache::with_store(store.clone());
    let generation = cache.begin_current_zone_hydration_fallback();
    assert_eq!(
        cache.current_hydration_fallback_baseline_realtime_version(generation),
        Some(1)
    );
    assert!(cache.apply_player_state_hydration_fallback(generation, &player("a", "Read")));
    receive(&store, &player("a", "Next"));
    let next = cache.begin_current_zone_hydration_fallback();
    assert_eq!(
        cache.current_hydration_fallback_baseline_realtime_version(next),
        Some(3)
    );
    assert!(cache.apply_player_state_hydration_fallback(next, &player("a", "New read")));
    assert_eq!(store.snapshot().realtime_version("a"), 4);
}

#[test]
fn multizone_state_shared_direct_read_remains_in_common_facts() {
    let store = local_store();
    let mut cache = PlayerStateCache::with_store(store.clone());
    let target = crate::zone_test_support::target("details");
    store.update(|facts| {
        let changed = facts.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 7,
            update: ZoneSharedObservationUpdate::Started,
        });
        ((), changed)
    });
    let snapshot = ZoneSharedSnapshot {
        target: target.clone(),
        host_runtime_epoch: uuid::Uuid::from_u128(2),
        snapshot_revision: 3,
        input_id: 1,
        playback_intent: PlaybackState::Paused,
        name: "Details read".into(),
        player: player("details", "Details song"),
        sync: ZoneSyncSnapshot {
            zone_id: "details".into(),
            ..Default::default()
        },
        devices: Vec::new(),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        members: Vec::new(),
        overlay: None,
        caller_capabilities: ZoneCapabilities::default(),
        workspace: ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: Vec::new(),
        },
        queues: Vec::new(),
        queue_metadata: None,
        cleanup: Vec::new(),
    };
    // The UI has not installed Started; adoption checks the common current generation.
    assert!(cache.apply_shared_snapshot(7, &snapshot));
    let adopted = store.snapshot();
    receive(&store, &player("a", "Next local"));
    assert!(store.snapshot().changed_observation_targets(&adopted).is_empty());
    cache.install_facts(store.snapshot());
    assert_eq!(cache.current_observed_snapshot(&target).unwrap().name, "Details read");
    assert_eq!(cache.current_shared_observation_generation(&target), Some(7));
    store.update(|facts| {
        let changed = facts.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 8,
            update: ZoneSharedObservationUpdate::ScopeChanged,
        });
        ((), changed)
    });
    let changed = store.snapshot();
    assert_eq!(changed.changed_observation_targets(&adopted), vec![target.clone()]);
    assert_eq!(changed.observed_snapshot(&target).unwrap().snapshot_revision, 3);
    assert!(changed.current_observed_snapshot(&target).is_none());
}
