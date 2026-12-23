#[cfg(test)]
mod tests {
    use super::super::*;
    use lianyin_share::structs::{
        emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        music::MusicMeta,
        player_state::{
            PlaybackPosition, PlaybackState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncSnapshot,
        },
        zone_control::ZoneCapabilities,
    };
    use lianyin_share::structs::{
        player_state::PlayerState,
        zone_control::{ZoneAccessError, ZoneSharedSnapshot, ZoneTarget},
    };
    use uuid::Uuid;

    fn baseline(target: &ZoneTarget, epoch: u128, revision: u64, title: &str) -> ZoneSharedSnapshot {
        ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: Uuid::from_u128(epoch),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: revision,
            input_id: 7,
            playback_intent: PlaybackState::Playing,
            name: "Shared room".into(),
            player: PlayerState {
                zone_id: target.zone_id.clone(),
                music_id: Some(Uuid::from_u128(42).into()),
                title: Some(title.into()),
                playback_state: Some(PlaybackState::Playing),
                playback_position: Some(PlaybackPosition {
                    current_ms: 1_000,
                    total_ms: 30_000,
                    ..Default::default()
                }),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            devices: Vec::new(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            queues: Vec::new(),
            cleanup: Vec::new(),
        }
    }

    #[test]
    fn zone_shared_control_scope_change_keeps_old_content_but_not_current_baseline() {
        let target = crate::zone_test_support::target("room");
        let mut cache = PlayerStateCache::default();
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Started,
        }));
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(baseline(&target, 2, 1, "old"))),
        }));
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 2,
            update: ZoneSharedObservationUpdate::ScopeChanged,
        }));
        assert!(cache.shared_target_available(&target));
        assert_eq!(
            cache.observed_snapshot(&target).unwrap().player.title.as_deref(),
            Some("old")
        );
        assert!(cache.current_observed_snapshot(&target).is_none());
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 2,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(baseline(&target, 2, 2, "new"))),
        }));
        assert_eq!(
            cache
                .current_observed_snapshot(&target)
                .unwrap()
                .player
                .title
                .as_deref(),
            Some("new")
        );
    }

    // T0: accepted cache projections and pure platform action values only.
    #[test]
    fn stopping_observation_retains_display_but_not_command_authority() {
        let target = crate::zone_test_support::target("joined-room");
        let mut cache = PlayerStateCache::default();
        assert!(cache.begin_shared_observation(&target, 1));
        assert!(cache.apply_shared_snapshot(1, &baseline(&target, 2, 1, "playing")));
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Stopped,
        }));
        assert_eq!(cache.observed_snapshot(&target).unwrap().name, "Shared room");
        assert!(!cache.shared_target_available(&target));
        assert!(cache.current_shared_observation_generation(&target).is_none());
        assert!(!cache.apply_shared_snapshot(1, &baseline(&target, 2, 2, "late")));
        assert!(cache.begin_shared_observation(&target, 2));
        assert!(cache.mark_shared_unavailable(&target, 2, ZoneAccessError::NotMember));
        assert!(cache.observed_snapshot(&target).is_none());
        assert!(cache.shared_observation_closed(&target));
    }

    #[test]
    fn zone_shared_control_local_view_observation_does_not_replace_playback_state() {
        let target = crate::zone_test_support::target("room");
        let mut facts = PlaybackFacts::default();
        facts.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active { target: target.clone() },
            summaries: Vec::new(),
        });
        facts.states_by_zone.insert(
            target.zone_id.clone(),
            PlayerState {
                zone_id: target.zone_id.clone(),
                title: Some("local playback owner".into()),
                ..Default::default()
            },
        );
        let mut cache = PlayerStateCache::from(facts);
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Started,
        }));
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(baseline(&target, 2, 1, "view snapshot"))),
        }));
        assert_eq!(cache.observed_snapshot(&target).unwrap().name, "Shared room");
        assert!(
            cache.shared_snapshot(&target).is_none(),
            "local views must not select remote media readers"
        );
        assert_eq!(
            cache.state_for_target(&target).unwrap().title.as_deref(),
            Some("local playback owner")
        );
        assert_eq!(cache.effective_current_target(), Some(&target));
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Stopped,
        }));
        assert!(cache.shared_observation_stopped(&target));
        assert!(!cache.shared_observation_closed(&target));
        assert!(!cache.shared_target_available(&target));
        assert_eq!(cache.observed_snapshot(&target).unwrap().name, "Shared room");
        assert_eq!(cache.effective_current_target(), Some(&target));
        assert_eq!(
            cache.state_for_target(&target).unwrap().title.as_deref(),
            Some("local playback owner")
        );
    }

    // T0: accepted cache projections and pure platform action values only.
    #[test]
    fn zone_shared_control_media_capabilities_follow_permissions_and_availability() {
        use crate::plugin::system_media::types::SystemMediaCapabilities;
        use lianyin_share::structs::{permission::Permissions, query::PlayCursor, zone_control::ZoneClientMembership};
        let local = crate::zone_test_support::target("room");
        let remote = ZoneTarget {
            zone_id: "room".into(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 9,
            authority: ZoneControlAuthorityState::Active { target: remote.clone() },
            summaries: Vec::new(),
        });
        let mut snapshot = baseline(&remote, 5, 1, "same song");
        snapshot.members.push(ZoneClientMembership {
            endpoint_id: local.host_endpoint_id,
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(20),
            capabilities: ZoneCapabilities::ALL,
        });
        snapshot.player.music_list_id = Some("queue".into());
        snapshot.player.play_cursor = Some(PlayCursor::ExplicitEntry {
            entry_id: Uuid::from_u128(21).into(),
        });
        cache.begin_shared_observation(&remote, 1);
        cache.apply_shared_snapshot(1, &snapshot);
        assert_eq!(
            SystemMediaCapabilities::from_facts(&cache),
            SystemMediaCapabilities {
                play: true,
                pause: true,
                stop: true,
                next: true,
                previous: true,
                seek: true,
            }
        );

        // Permission-only updates must affect OS controls even with unchanged
        // music, position, input and selection identities.
        snapshot.snapshot_revision = 2;
        snapshot.caller_capabilities = ZoneCapabilities::try_from(Permissions::ZONE_SEEK).unwrap();
        snapshot.members[0].capabilities = snapshot.caller_capabilities;
        cache.apply_shared_snapshot(1, &snapshot);
        assert_eq!(
            SystemMediaCapabilities::from_facts(&cache),
            SystemMediaCapabilities {
                play: false,
                pause: false,
                stop: false,
                next: false,
                previous: false,
                seek: true,
            }
        );
        cache.mark_shared_unavailable(&remote, 1, ZoneAccessError::HostUnavailable);
        assert_eq!(
            SystemMediaCapabilities::from_facts(&cache),
            SystemMediaCapabilities::default()
        );
        assert_eq!(
            cache.effective_current_state().unwrap().title.as_deref(),
            Some("same song")
        );

        // Local Stop remains available when outputs are unavailable; Frozen
        // never advertises Pause/Previous as a way to recover that state.
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 10,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(local),
            },
            summaries: Vec::new(),
        });
        assert_eq!(
            SystemMediaCapabilities::from_facts(&cache),
            SystemMediaCapabilities {
                play: false,
                pause: false,
                stop: true,
                next: false,
                previous: false,
                seek: false,
            }
        );
    }

    #[test]
    fn zone_shared_control_captures_member_and_seek_identity_from_available_projection() {
        use crate::ui::playback_projection::context_reader::PlaybackSeekGesture;
        use lianyin_share::structs::{permission::Permissions, query::PlayCursor, zone_control::ZoneClientMembership};
        let local = crate::zone_test_support::target("room");
        let remote = ZoneTarget {
            zone_id: "room".into(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 9,
            authority: ZoneControlAuthorityState::Active { target: remote.clone() },
            summaries: Vec::new(),
        });
        let mut snapshot = baseline(&remote, 5, 1, "remote song");
        snapshot.members.push(ZoneClientMembership {
            endpoint_id: local.host_endpoint_id,
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(20),
            capabilities: ZoneCapabilities::ALL,
        });
        snapshot.player.music_list_id = Some("queue".into());
        snapshot.player.play_cursor = Some(PlayCursor::ExplicitEntry {
            entry_id: Uuid::from_u128(21).into(),
        });
        cache.begin_shared_observation(&remote, 1);
        cache.apply_shared_snapshot(1, &snapshot);
        let gesture = PlaybackSeekGesture::capture(&cache, 30_000).unwrap();
        assert_eq!(gesture.guard.target, remote);
        assert_eq!(gesture.guard.remote.unwrap().membership_id, Uuid::from_u128(20));
        assert!(matches!(
            gesture.entry,
            Some(lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { input_id: 7, .. })
        ));
        assert!(gesture.is_current(&cache));

        // Seek cannot jump to the next track when it finishes loading mid-drag.
        snapshot.snapshot_revision = 2;
        snapshot.input_id = 8;
        cache.apply_shared_snapshot(1, &snapshot);
        assert!(!gesture.is_current(&cache));
        let next = PlaybackSeekGesture::capture(&cache, 30_000).unwrap();
        cache.mark_shared_unavailable(&remote, 1, ZoneAccessError::HostUnavailable);
        assert!(cache.current_playback_guard().is_none());
        assert_eq!(
            cache.effective_current_state().unwrap().title.as_deref(),
            Some("remote song")
        );
        cache.begin_shared_observation(&remote, 2);
        snapshot.members[0].membership_id = Uuid::from_u128(22);
        cache.apply_shared_snapshot(2, &snapshot);
        assert!(
            !next.is_current(&cache),
            "same host epoch does not reuse a departed member's guard"
        );
        let explicit = PlaybackSeekGesture::capture(&cache, 30_000).unwrap();
        snapshot.snapshot_revision = 3;
        snapshot.player.play_cursor = Some(PlayCursor::Keyset(lianyin_share::structs::query::MusicCursor {
            member_id: None,
            sort_value: "remote song".into(),
            id: snapshot.player.music_id.clone().unwrap(),
        }));
        cache.apply_shared_snapshot(2, &snapshot);
        let dynamic = PlaybackSeekGesture::capture(&cache, 30_000).unwrap();
        let lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { cursor, .. } = dynamic.entry.unwrap() else {
            panic!("expected queue intent");
        };
        assert_eq!(Some(cursor), snapshot.player.play_cursor);
        assert!(
            !explicit.is_current(&cache),
            "a different source cursor invalidates the old gesture"
        );
        snapshot.snapshot_revision = 4;
        snapshot.caller_capabilities = ZoneCapabilities::try_from(Permissions::ZONE_VOLUME).unwrap();
        cache.apply_shared_snapshot(2, &snapshot);
        assert!(cache.current_action_allowed(Permissions::ZONE_VOLUME));
        assert!(!cache.current_action_allowed(Permissions::ZONE_TRANSPORT));
        assert!(PlaybackSeekGesture::capture(&cache, 30_000).is_none());
    }

    // T1: real feedback task, Invoke channel and projection; the host receipt
    // boundary is synthetic. Arrival order must never restore the old title.
    #[tokio::test]
    async fn zone_shared_control_navigation_waits_for_accepted_snapshot_in_either_order() {
        use crate::{
            invoke_sender::InvokeSender,
            ui::playback_projection::{
                current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection_resource},
                selection_feedback::navigation_task,
            },
        };
        use bevy::prelude::World;
        use lianyin_share::structs::{invoke::*, zone_control::*};
        let local = crate::zone_test_support::target("room");
        let target = ZoneTarget {
            zone_id: "room".into(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let session = ZoneInputSession {
            host_runtime_epoch: Uuid::from_u128(5),
            membership_id: Uuid::from_u128(20),
            session_id: Uuid::from_u128(30),
        };
        for snapshot_first in [false, true] {
            let mut cache = PlayerStateCache::default();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(local.host_endpoint_id),
                control_authority_revision: 9,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: Vec::new(),
            });
            let mut snapshot = baseline(&target, 5, 1, "old title");
            snapshot.members.push(ZoneClientMembership {
                endpoint_id: local.host_endpoint_id,
                relationship_epoch: 1,
                membership_id: session.membership_id,
                capabilities: ZoneCapabilities::ALL,
            });
            cache.begin_shared_observation(&target, 1);
            cache.apply_shared_snapshot(1, &snapshot);
            let guard = cache.current_playback_guard().unwrap();
            let expected_guard = guard.clone();
            let mut world = World::new();
            world.insert_resource(cache);
            let mut task = navigation_task(&mut world.commands(), guard.clone(), async move |sender| {
                sender.next_music(NextMusicInvoke { guard }).await
            });
            world.flush();
            assert!(
                world
                    .resource::<CurrentZonePlaybackProjection>()
                    .snapshot()
                    .unwrap()
                    .playback_control
                    .unwrap()
                    .waiting_for_playback
            );
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let pending = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: tx }));
            let Ivk::Sequenced { request, .. } = rx.recv().await.unwrap() else {
                panic!("sequenced input")
            };
            let Ivk::NextMusic(reply, params) = *request else {
                panic!("next request")
            };
            assert_eq!(params.guard, expected_guard);
            snapshot.snapshot_revision = 2;
            snapshot.input_id = 8;
            snapshot.player.title = Some("new title".into());
            if snapshot_first {
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_shared_snapshot(1, &snapshot);
                refresh_current_zone_projection_resource(&mut world);
            }
            reply
                .send(Ok(PlaybackReceipt::Accepted {
                    source_sharing: None,
                    target: target.clone(),
                    receipt: ZoneCommandReceipt {
                        input_id: 8,
                        operation_id: ZoneOperationId {
                            session,
                            domain: ZoneCommandDomain::Transport,
                            sequence: 1,
                        },
                    },
                }))
                .unwrap();
            pending.await.unwrap().unwrap().apply(&mut world);
            if !snapshot_first {
                let projection = world.resource::<CurrentZonePlaybackProjection>();
                assert!(
                    projection
                        .snapshot()
                        .unwrap()
                        .playback_control
                        .unwrap()
                        .waiting_for_playback,
                    "acceptance does not restore the previous song"
                );
                assert_ne!(projection.snapshot().unwrap().title.as_deref(), Some("old title"));
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_shared_snapshot(1, &snapshot);
                refresh_current_zone_projection_resource(&mut world);
            }
            let projection = world.resource::<CurrentZonePlaybackProjection>();
            assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some("new title"));
        }
    }

    #[test]
    fn zone_shared_control_cache_isolates_targets_and_adopts_only_current_baseline() {
        let local = crate::zone_test_support::target("room");
        let remote_a = ZoneTarget {
            zone_id: "room".into(),
            host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
                .parse()
                .unwrap(),
        };
        let remote_b = ZoneTarget {
            zone_id: "room".into(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let mut cache = PlayerStateCache::default();
        // Legacy local events may arrive before the local endpoint is known.
        cache.apply_player_state_change(&baseline(&local, 1, 1, "Local").player);
        assert!(cache.state_for_target(&local).is_none());
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: remote_a.clone(),
            },
            summaries: Vec::new(),
        });
        let mut projection = crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection::default();
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: remote_a.clone(),
            generation: 10,
            update: ZoneSharedObservationUpdate::Started,
        }));
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection(&mut projection, &cache);
        assert!(cache.begin_shared_observation(&remote_b, 20));
        let a = baseline(&remote_a, 1, 8, "Remote A");
        let b = baseline(&remote_b, 2, 3, "Remote B");
        assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: remote_a.clone(),
            generation: 10,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(a.clone())),
        }));
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection(&mut projection, &cache);
        assert_eq!(cache.observed_snapshot(&remote_a).unwrap().target, remote_a);
        assert_eq!(projection.target(), Some(&remote_a));
        assert_eq!(projection.title_text(), "Remote A");
        let mut clock = crate::ui::playback_display_clock::PlaybackDisplayClock::default();
        clock.refresh_from_projection_at(&projection, Some(1), 0.0, 0.0);
        clock.refresh_from_projection_at(&projection, Some(1), 0.5, 0.5);
        assert_eq!(clock.cached_effective_position().unwrap().current_ms, 1_500);
        assert!(cache.apply_shared_snapshot(20, &b));
        assert_eq!(cache.effective_current_target(), Some(&remote_a));
        assert_eq!(cache.effective_current_zone_id(), Some("room"));
        assert_eq!(
            cache.effective_current_state().unwrap().title.as_deref(),
            Some("Remote A")
        );
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::PlayerStateHydrated
        );

        cache.apply_music_metadata_updated(&[MusicMeta {
            id: Uuid::from_u128(42).into(),
            title: "Local updated".into(),
            ..Default::default()
        }]);
        assert_eq!(
            cache.state_for_target(&local).unwrap().title.as_deref(),
            Some("Local updated")
        );
        assert_eq!(
            cache.state_for_target(&remote_a).unwrap().title.as_deref(),
            Some("Remote A")
        );
        assert_eq!(
            cache.state_for_target(&remote_b).unwrap().title.as_deref(),
            Some("Remote B")
        );
        assert!(!cache.apply_shared_snapshot(9, &baseline(&remote_a, 1, 9, "Late")));
        assert!(!cache.apply_shared_snapshot(10, &baseline(&remote_a, 1, 7, "Old revision")));
        assert!(!cache.apply_shared_snapshot(10, &baseline(&remote_a, 3, 1, "Unannounced epoch")));

        assert!(cache.mark_shared_unavailable(&remote_a, 10, ZoneAccessError::HostUnavailable));
        assert!(!cache.shared_target_available(&remote_a));
        assert_eq!(
            cache.effective_current_state().unwrap().title.as_deref(),
            Some("Remote A")
        );
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection(&mut projection, &cache);
        clock.refresh_from_projection_at(&projection, Some(1), 1.0, 0.5);
        let disconnected_position = clock.cached_effective_position().unwrap().current_ms;
        clock.refresh_from_projection_at(&projection, Some(1), 3.0, 2.0);
        assert_eq!(
            clock.cached_effective_position().unwrap().current_ms,
            disconnected_position,
            "last known content remains visible without extrapolating a disconnected host"
        );
        assert!(cache.begin_shared_observation(&remote_a, 11));
        assert!(!cache.begin_shared_observation(&remote_a, 10));
        assert!(!cache.apply_shared_snapshot(10, &a));
        // A reconnect can restore availability without a content revision change.
        assert!(cache.apply_shared_snapshot(11, &a));
        assert!(cache.shared_target_available(&remote_a));
        assert!(cache.begin_shared_observation(&remote_a, 12));
        assert!(!cache.shared_target_available(&remote_a));
        let restarted = baseline(&remote_a, 3, 1, "Restarted A");
        assert!(cache.apply_shared_snapshot(12, &restarted));
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection(&mut projection, &cache);
        clock.refresh_from_projection_at(&projection, Some(1), 4.0, 1.0);
        assert_eq!(
            clock.last_anchor_reason(),
            Some(crate::ui::playback_display_clock::PlaybackDisplayAnchorReason::IdentityChange)
        );
        assert!(!cache.apply_shared_snapshot(12, &a));
        assert!(!cache.mark_shared_unavailable(&remote_a, 11, ZoneAccessError::NotMember));
        assert_eq!(
            cache.effective_current_state().unwrap().title.as_deref(),
            Some("Restarted A")
        );
        assert!(cache.mark_shared_unavailable(&remote_a, 12, ZoneAccessError::NotMember));
        assert!(cache.shared_snapshot(&remote_a).is_none());
        assert!(!cache.shared_target_available(&remote_a));
        assert!(!cache.apply_shared_snapshot(12, &restarted));
        assert_eq!(
            cache.effective_current_hydration_state(),
            PlayerStateHydrationState::Unknown
        );
        assert_eq!(
            cache.state_for_target(&remote_b).unwrap().title.as_deref(),
            Some("Remote B")
        );
        assert_eq!(
            cache.state_for_target(&local).unwrap().title.as_deref(),
            Some("Local updated")
        );
    }
}
