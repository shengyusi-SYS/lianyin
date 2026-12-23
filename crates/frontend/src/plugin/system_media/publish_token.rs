use lianyin_share::structs::{
    invoke::PlaybackAuthorityGuard,
    player_state::{PlayerState, ZoneId},
    zone_control::ZoneTarget,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PublishToken {
    pub(crate) authority_revision: u64,
    pub(crate) publish_generation: u64,
    pub(crate) zone_id: Option<ZoneId>,
    pub(crate) target: Option<ZoneTarget>,
    pub(crate) guard: Option<PlaybackAuthorityGuard>,
    pub(crate) entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
}

impl PublishToken {
    #[cfg(test)]
    pub(crate) fn new(authority_revision: u64, publish_generation: u64, zone_id: Option<ZoneId>) -> Self {
        Self {
            authority_revision,
            publish_generation,
            target: zone_id.as_ref().map(crate::zone_test_support::target),
            guard: None,
            entry: None,
            zone_id,
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios", test))]
pub(crate) fn rotate_guarded_publish_token(
    current: &PublishToken,
    authority_revision: u64,
    target: Option<ZoneTarget>,
    guard: Option<PlaybackAuthorityGuard>,
    entry: Option<lianyin_share::structs::zone_control::ZoneEntryIntent>,
) -> PublishToken {
    let changed = current.authority_revision != authority_revision
        || current.target != target
        || current.guard != guard
        || current.entry != entry;
    PublishToken {
        authority_revision,
        publish_generation: current.publish_generation.saturating_add(u64::from(changed)),
        zone_id: target.as_ref().map(|target| target.zone_id.clone()),
        target,
        guard,
        entry,
    }
}

#[cfg(test)]
fn rotate_publish_token(current: Option<&PublishToken>, revision: u64, zone_id: Option<&str>) -> PublishToken {
    rotate_guarded_publish_token(
        current.unwrap_or(&PublishToken::default()),
        revision,
        zone_id.map(crate::zone_test_support::target),
        None,
        None,
    )
}

pub(crate) fn publish_token_matches(current: &PublishToken, candidate: &PublishToken) -> bool {
    current == candidate
}

pub(crate) fn restore_input_is_current_generation(current: &PublishToken, candidate: &PublishToken) -> bool {
    publish_token_matches(current, candidate)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn player_state_is_current_generation(current: &PublishToken, player_state: &PlayerState) -> bool {
    player_state.control_authority_revision == Some(current.authority_revision)
        && current.zone_id.as_deref() == Some(player_state.zone_id.as_str())
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn player_state_should_enter_publish_ingress(
    active_zone_id: Option<&str>,
    current: &PublishToken,
    player_state: &PlayerState,
) -> bool {
    active_zone_id == Some(player_state.zone_id.as_str()) && player_state_is_current_generation(current, player_state)
}

#[cfg(test)]
mod tests {
    use super::{
        PublishToken, player_state_is_current_generation, player_state_should_enter_publish_ingress,
        publish_token_matches, restore_input_is_current_generation, rotate_publish_token,
    };
    use lianyin_share::structs::player_state::PlayerState;

    #[test]
    fn android_publish_token_rotates_when_authority_revision_changes() {
        let token = rotate_publish_token(None, 1, Some("zone-a"));
        let next = rotate_publish_token(Some(&token), 2, Some("zone-a"));

        assert_eq!(next.authority_revision, 2);
        assert_eq!(next.publish_generation, 2);
    }

    #[test]
    fn android_publish_token_rotates_when_a_to_b_to_a_returns_same_zone_id() {
        let a = crate::zone_test_support::target("same-zone");
        let mut b = a.clone();
        b.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let first = super::rotate_guarded_publish_token(&PublishToken::default(), 1, Some(a.clone()), None, None);
        let second = super::rotate_guarded_publish_token(&first, 1, Some(b), None, None);
        let third = super::rotate_guarded_publish_token(&second, 1, Some(a.clone()), None, None);
        assert_eq!(third.zone_id.as_deref(), Some("same-zone"));
        assert_eq!(third.publish_generation, 3);
        assert!(!publish_token_matches(&first, &third));
        let mut guard = lianyin_share::structs::invoke::PlaybackAuthorityGuard {
            target: a.clone(),
            control_authority_revision: 1,
            authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
            remote: Some(lianyin_share::structs::invoke::RemoteZonePlaybackAuthority {
                host_runtime_epoch: uuid::Uuid::from_u128(1),
                membership_id: uuid::Uuid::from_u128(2),
            }),
        };
        let member = super::rotate_guarded_publish_token(&third, 1, Some(a.clone()), Some(guard.clone()), None);
        guard.remote.as_mut().unwrap().membership_id = uuid::Uuid::from_u128(3);
        let rejoined = super::rotate_guarded_publish_token(&member, 1, Some(a), Some(guard), None);
        assert_eq!(rejoined.publish_generation, member.publish_generation + 1);
        assert!(!publish_token_matches(&member, &rejoined));
    }

    #[test]
    fn android_publish_token_projection_not_ready_forces_fail_closed_publish_path() {
        let token = PublishToken::default();
        let candidate = PublishToken::new(0, 0, None);

        assert!(publish_token_matches(&token, &candidate));

        let unresolved = PublishToken::new(1, 1, None);
        assert!(!publish_token_matches(&token, &unresolved));
    }

    #[test]
    fn android_publish_token_restore_input_is_dropped_after_generation_switch() {
        let current = rotate_publish_token(None, 1, Some("zone-a"));
        let stale_restore = current.clone();
        let next = rotate_publish_token(Some(&current), 2, Some("zone-b"));

        assert!(!restore_input_is_current_generation(&next, &stale_restore));
    }

    #[test]
    fn android_publish_token_rejects_same_zone_player_state_from_old_authority_revision() {
        let current = PublishToken::new(3, 3, Some("zone-a".to_string()));
        let stale_player_state = PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(2);

        assert!(!player_state_is_current_generation(&current, &stale_player_state));
    }

    #[test]
    fn android_publish_ingress_rejects_same_zone_stale_authority_revision() {
        let current = PublishToken::new(3, 3, Some("zone-a".to_string()));
        let stale_player_state = PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(2);

        assert!(!player_state_should_enter_publish_ingress(
            Some("zone-a"),
            &current,
            &stale_player_state,
        ));
    }
}
