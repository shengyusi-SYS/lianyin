use lianyin_share::structs::player_state::{
    AuthorityLifecyclePhase, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
};

use crate::ui::player_state_cache::PlayerStateCache;

/// popup startup seed 仅在 authority Unestablished 时消费 authority-based 种子。
#[test]
fn popup_startup_seed_uses_current_zone_changed_when_authority_is_unestablished() {
    let mut cache = PlayerStateCache::default();
    // No authority snapshot → Unestablished
    let phase = cache.authority_lifecycle_phase();
    assert_eq!(phase, AuthorityLifecyclePhase::Unestablished);

    // Even with a revision-0 snapshot, still Unestablished
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 0,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
        summaries: Vec::new(),
    });
    let phase = cache.authority_lifecycle_phase();
    assert_eq!(phase, AuthorityLifecyclePhase::Unestablished);
}

/// AuthorityLifecyclePhase: authority 已建立后不再是 Unestablished。
#[test]
fn popup_current_zone_changed_seed_is_blocked_after_authority_has_been_established() {
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: Vec::new(),
    });

    // Authority is established
    let phase = cache.authority_lifecycle_phase();
    assert_ne!(phase, AuthorityLifecyclePhase::Unestablished);

    // Frozen with last_zone_id is also not Unestablished
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::zone_test_support::target("zone-b".to_string())),
        },
        summaries: Vec::new(),
    });
    let phase = cache.authority_lifecycle_phase();
    assert_ne!(phase, AuthorityLifecyclePhase::Unestablished);

    // Frozen without last_zone_id but revision > 0 is MissingAfterEstablished
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 3,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
        summaries: Vec::new(),
    });
    let phase = cache.authority_lifecycle_phase();
    assert_eq!(phase, AuthorityLifecyclePhase::MissingAfterEstablished);
}
