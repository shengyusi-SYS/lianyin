//! Pure adaptation shared by the native JNI entry and host-side contract tests.

use lianyin_share::structs::{
    invoke::{PlaybackAuthorityGuard, SystemMediaTransportCommand},
    player_state::AuthorityLifecyclePhase,
};

use crate::plugin::system_media::publish_token::PublishToken;

pub(crate) fn should_drop_jni_command_for_generation(
    current: &PublishToken,
    authority_revision: i64,
    publish_generation: i64,
) -> bool {
    current.authority_revision != authority_revision.max(0) as u64
        || current.publish_generation != publish_generation.max(0) as u64
}

pub(crate) fn map_jni_command(command: i32, extra_long: i64) -> Option<SystemMediaTransportCommand> {
    match command {
        0 => Some(SystemMediaTransportCommand::Play),
        1 => Some(SystemMediaTransportCommand::Pause),
        2 => Some(SystemMediaTransportCommand::Next),
        3 => Some(SystemMediaTransportCommand::Previous),
        4 => Some(SystemMediaTransportCommand::SeekTo {
            position_ms: extra_long.max(0) as u64,
            entry: None,
        }),
        5 => Some(SystemMediaTransportCommand::Stop),
        _ => None,
    }
}

pub(crate) fn resolve_android_authority_guard_for_media_command(
    accepted: &crate::plugin::system_media::authority::AcceptedAuthorityState,
    command: &SystemMediaTransportCommand,
) -> Result<Option<PlaybackAuthorityGuard>, &'static str> {
    let Some(guard) = accepted.publish_token.guard.as_ref() else {
        return Ok(None);
    };
    if guard.authority_phase == AuthorityLifecyclePhase::Frozen
        && !matches!(
            command,
            SystemMediaTransportCommand::Play
                | SystemMediaTransportCommand::Next
                | SystemMediaTransportCommand::SeekTo { .. }
                | SystemMediaTransportCommand::Stop
        )
    {
        return Err("frozen_command_blocked");
    }
    Ok(Some(guard.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use crate::plugin::system_media::authority::AuthorityIngress;
    use crate::plugin::system_media::{DispatchOutcome, DropReason, dispatch_guarded_system_media_command};
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
    use lianyin_share::structs::{
        emit::ControlAuthorityChangedMsg,
        invoke::{Ivk, SystemMediaTransportOutcome, SystemMediaTransportRejectReason},
    };

    fn publication(revision: u64, zone_id: &str) -> ControlAuthorityChangedMsg {
        ControlAuthorityChangedMsg {
            publication_revision: revision,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: revision,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target(zone_id),
                },
                summaries: Vec::new(),
            },
        }
    }

    // The real JNI mapper and accepted publication produce the guard carried by
    // the actual dispatcher. The backend reply is the only simulated boundary.
    #[tokio::test]
    async fn system_media_command_envelope_android_keeps_accepted_target_through_dispatch() {
        let mut ingress = AuthorityIngress::default();
        let mut remote_publication = publication(7, "zone-a");
        let mut target = crate::zone_test_support::target("zone-a");
        target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        remote_publication.snapshot.authority = ZoneControlAuthorityState::Active { target: target.clone() };
        ingress.apply(&remote_publication);
        use lianyin_share::structs::{
            emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
            player_state::{PlaybackState, PlayerState, ZoneSyncSnapshot},
            zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneSharedSnapshot},
        };
        ingress.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Started,
        });
        let baseline = ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(10),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 4,
            playback_intent: PlaybackState::Playing,
            name: "Remote".into(),
            player: PlayerState {
                zone_id: "zone-a".into(),
                playback_state: Some(PlaybackState::Playing),
                title: Some("Remote title".into()),
                music_id: Some(uuid::Uuid::from_u128(42).into()),
                ..Default::default()
            },
            sync: ZoneSyncSnapshot {
                zone_id: "zone-a".into(),
                ..Default::default()
            },
            devices: Vec::new(),
            queues: Vec::new(),
            cleanup: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            members: vec![ZoneClientMembership {
                endpoint_id: crate::zone_test_support::target("").host_endpoint_id,
                relationship_epoch: 1,
                membership_id: uuid::Uuid::from_u128(11),
                capabilities: ZoneCapabilities::ALL,
            }],
        };
        let (accepted, player) = ingress
            .apply_shared_observation(&ZoneSharedObservationMsg {
                target: target.clone(),
                generation: 1,
                update: ZoneSharedObservationUpdate::Snapshot(Box::new(baseline)),
            })
            .unwrap();
        assert_eq!(player.unwrap().title.as_deref(), Some("Remote title"));
        let local_edit = lianyin_share::structs::music::MusicMeta {
            id: uuid::Uuid::from_u128(42).into(),
            title: "Private title".into(),
            ..Default::default()
        };
        assert!(
            ingress.apply_local_metadata(&[local_edit.clone()]).is_none(),
            "private metadata must not enter the remote notification reducer"
        );
        assert_eq!(ingress.accepted_state(), accepted);

        let callback_generation = accepted.publish_token.publish_generation as i64;
        assert!(!should_drop_jni_command_for_generation(
            &accepted.publish_token,
            7,
            callback_generation
        ));
        let command = map_jni_command(2, 0).unwrap();
        let guard = resolve_android_authority_guard_for_media_command(&accepted, &command)
            .unwrap()
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let sender = InvokeSender { ivk_tx: tx };
        let dispatch = tokio::spawn(async move {
            dispatch_guarded_system_media_command(&sender, uuid::Uuid::now_v7(), guard, command).await
        });
        let Some(Ivk::SystemMediaTransport(reply, params)) = rx.recv().await else {
            panic!("JNI commands must use the guarded transport, not an ordinary current-zone endpoint");
        };
        let switched = ingress.apply(&publication(8, "zone-b")).current;
        assert!(
            ingress.apply_local_metadata(&[local_edit]).is_some(),
            "local selection retains the metadata notification path"
        );
        assert!(should_drop_jni_command_for_generation(
            &switched.publish_token,
            7,
            callback_generation
        ));
        assert_eq!(params.guard.target, target);
        assert_eq!(params.guard.remote.unwrap().membership_id, uuid::Uuid::from_u128(11));
        assert_eq!(params.guard.control_authority_revision, 7);
        assert_eq!(params.guard.authority_phase, AuthorityLifecyclePhase::Active);
        assert_eq!(params.command, SystemMediaTransportCommand::Next);
        reply
            .send(Ok(SystemMediaTransportOutcome::Rejected {
                reason: SystemMediaTransportRejectReason::StaleRevision,
            }))
            .unwrap();
        assert_eq!(
            dispatch.await.unwrap().unwrap(),
            DispatchOutcome::Dropped {
                mapped_action: "next_music",
                reason: DropReason::StaleRevision,
            }
        );
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
    }

    fn accepted(
        snapshot: &ZoneControlAuthoritySnapshot,
    ) -> crate::plugin::system_media::authority::AcceptedAuthorityState {
        AuthorityIngress::default()
            .apply(&ControlAuthorityChangedMsg {
                publication_revision: 1,
                snapshot: snapshot.clone(),
            })
            .current
    }

    #[test]
    fn system_media_command_envelope_android_preserves_frozen_command_policy() {
        let mut snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a")),
            },
            summaries: Vec::new(),
        };
        for raw in [0, 2, 4, 5] {
            let command = map_jni_command(raw, 1_000).unwrap();
            let guard = resolve_android_authority_guard_for_media_command(&accepted(&snapshot), &command)
                .unwrap()
                .unwrap();
            assert_eq!(guard.target.zone_id, "zone-a");
            assert_eq!(guard.authority_phase, AuthorityLifecyclePhase::Frozen);
        }
        for raw in [1, 3] {
            assert_eq!(
                resolve_android_authority_guard_for_media_command(
                    &accepted(&snapshot),
                    &map_jni_command(raw, 0).unwrap()
                ),
                Err("frozen_command_blocked")
            );
        }
        snapshot.control_authority_revision = 0;
        assert_eq!(
            resolve_android_authority_guard_for_media_command(&accepted(&snapshot), &SystemMediaTransportCommand::Play),
            Ok(None)
        );
        snapshot.control_authority_revision = 2;
        snapshot.authority = ZoneControlAuthorityState::Frozen { last_target: None };
        assert_eq!(
            resolve_android_authority_guard_for_media_command(&accepted(&snapshot), &SystemMediaTransportCommand::Play),
            Ok(None)
        );
    }

    #[test]
    fn system_media_command_envelope_android_rejects_stale_callback_generations() {
        let current = PublishToken::new(3, 5, Some("zone-b".into()));
        assert!(!should_drop_jni_command_for_generation(&current, 3, 5));
        assert!(should_drop_jni_command_for_generation(&current, 2, 5));
        assert!(should_drop_jni_command_for_generation(&current, 3, 4));
        let bootstrap = PublishToken::default();
        assert!(!should_drop_jni_command_for_generation(&bootstrap, 0, 0));
        assert!(should_drop_jni_command_for_generation(&bootstrap, 0, 1));
        assert!(should_drop_jni_command_for_generation(&bootstrap, 1, 0));
        assert_eq!(
            map_jni_command(4, -1),
            Some(SystemMediaTransportCommand::SeekTo {
                position_ms: 0,
                entry: None
            })
        );
        assert_eq!(map_jni_command(99, 0), None);
    }
}
