//! T2: real CLI dispatch and generated Invoke; only backend replies are synthetic.
use lianyin_share::structs::{
    invoke::*,
    music::{MusicId, MusicListEntryId, MusicMeta},
    music_list::MusicList,
    player_state::{PlaybackOrderMode, ZoneControlAuthorityState, ZoneControlPlaneSnapshot, ZoneRosterEntry},
    playlist_order::{
        PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, PlaylistMoveTarget, WorkingBaseKind,
        WorkingOrderAuthorityState,
    },
};
use serde_json::json;
use uuid::Uuid;

use super::tests::{activated_dispatcher, request};
use crate::cli::contract::{CliCommand, CliErrorCode, CollectionTrack, PlaybackCommand, PlaybackSource, QueueCommand};

fn control_snapshot() -> ZoneControlPlaneSnapshot {
    let mut snapshot = ZoneControlPlaneSnapshot::default();
    snapshot.authority.local_endpoint_id = Some(crate::test_harness::zone_target("").host_endpoint_id);
    snapshot.authority.authority = ZoneControlAuthorityState::Active {
        target: crate::test_harness::zone_target("zone-a"),
    };
    snapshot.zones = ["zone-a", "zone-b"]
        .into_iter()
        .map(|id| ZoneRosterEntry {
            id: id.into(),
            name: id.into(),
            ..Default::default()
        })
        .collect();
    snapshot
}

fn entry(n: u128, music: u128) -> PlaylistTrackEntry {
    PlaylistTrackEntry {
        live_source: None,
        entry_id: MusicListEntryId::from(Uuid::from_u128(n)),
        music_id: MusicId::from(Uuid::from_u128(music)),
        sort_order: n as i64,
        music: MusicMeta {
            id: MusicId::from(Uuid::from_u128(music + 100)),
            title: format!("Track {music}"),
            ..Default::default()
        },
    }
}

// T2: the real CLI adapter must preserve the post-commit advisory separately
// from playback acceptance. The backend reply is synthetic; this does not prove
// the submitting Handler's permission/scope calculation or remote transaction.
#[tokio::test]
async fn cli_playback_accepted_preserves_source_sharing_hint() {
    let (dispatcher, mut invokes) = activated_dispatcher();
    let mut target = crate::test_harness::zone_target("remote-room");
    target.host_endpoint_id = iroh::SecretKey::from_bytes(&[57; 32]).public();
    let hint = json!({
        "target": target,
        "host_name": "Living room",
        "missing_permissions": true,
        "unshared_music_count": 2
    });
    let accepted = json!({
        "status": "accepted",
        "target": target,
        "receipt": {
            "operation_id": {
                "session": {
                    "host_runtime_epoch": Uuid::from_u128(10),
                    "session_id": Uuid::from_u128(11),
                    "membership_id": Uuid::from_u128(12)
                },
                "domain": "transport",
                "sequence": 3
            },
            "input_id": 7
        },
        "source_sharing": hint
    });
    let expected = accepted.clone();
    let backend = tokio::spawn(async move {
        let invoke = invokes.recv().await.expect("play Invoke");
        let invoke = match invoke {
            Ivk::Sequenced { request, .. } => *request,
            invoke => invoke,
        };
        let Ivk::LianYin(reply, _) = invoke else {
            panic!("captured guard should dispatch content directly")
        };
        // Wire input keeps RED compilable before the optional DTO field exists.
        reply.send(Ok(serde_json::from_value(accepted).unwrap())).unwrap();
    });
    let response = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Play {
            selection: None,
            zone: None,
            host: None,
            guard: Some(PlaybackAuthorityGuard {
                target,
                control_authority_revision: 1,
                authority_phase: Default::default(),
                remote: Some(RemoteZonePlaybackAuthority {
                    host_runtime_epoch: Uuid::from_u128(10),
                    membership_id: Uuid::from_u128(12),
                }),
            }),
            source: PlaybackSource::Music {
                music_id: MusicId::new(),
            },
        })))
        .await;
    backend.await.unwrap();
    assert!(response.ok, "{response:?}");
    let data = response.data.unwrap();
    assert_eq!(data["status"], "accepted");
    assert_eq!(data["receipt"], expected["receipt"]);
    assert_eq!(data["source_sharing"], expected["source_sharing"]);
}

// T2: CLI dispatch captures one full target and consumes the generated Invoke
// contracts. Synthetic backend replies isolate routing from storage and network.
#[tokio::test]
async fn cli_shared_zone_queue_browsing_uses_full_target_and_personal_selection() {
    use lianyin_share::structs::zone_control::{ZoneQueueInfo, ZoneQueueReadVersion, ZoneQueueWindow, ZoneQueues};
    let (dispatcher, mut invokes) = activated_dispatcher();
    let mut target = crate::test_harness::zone_target("zone-a");
    target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        .parse()
        .unwrap();
    let expected = target.clone();
    let backend = tokio::spawn(async move {
        let mut actions = Vec::new();
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let mut snapshot = control_snapshot();
                    snapshot.authority.authority = ZoneControlAuthorityState::Active { target: target.clone() };
                    reply.send(Ok(snapshot)).unwrap();
                }
                Ivk::GetZoneQueues(reply, params) => {
                    assert_eq!(params.target, target);
                    reply
                        .send(Ok(GetZoneQueuesReturn {
                            directory: ZoneQueues {
                                revision: 0,
                                target: target.clone(),
                                queues: vec![
                                    ZoneQueueInfo {
                                        id: "host-queue".into(),
                                        name: "Host queue".into(),
                                    },
                                    ZoneQueueInfo {
                                        id: "personal-queue".into(),
                                        name: "Personal choice".into(),
                                    },
                                ],
                            },
                            browse_queue_id: Some("personal-queue".into()),
                        }))
                        .unwrap();
                }
                Ivk::GetZoneQueueWindow(reply, params) => {
                    assert_eq!(params.target, target);
                    assert_eq!(params.queue_id, "personal-queue");
                    actions.push("tracks");
                    reply
                        .send(Ok(ZoneQueueWindow {
                            sort_field: lianyin_share::structs::music_list::SortField::SortOrder,
                            sort_order: lianyin_share::structs::music_list::SortOrder::Asc,
                            editable_authority: None,
                            metadata_revision: 0,
                            metadata_epoch: uuid::Uuid::nil(),
                            target: target.clone(),
                            queue_id: params.queue_id,
                            version: ZoneQueueReadVersion {
                                baseline_revision: 2,
                                working_order: None,
                            },
                            items: [entry(1, 10), entry(2, 20)]
                                .into_iter()
                                .take(params.limit as usize)
                                .collect(),
                            total: 2,
                            has_more: params.limit == 1,
                            // The resume query returns only the first row; its
                            // remembered entry is deliberately outside that page.
                            resume_entry_id: Some(MusicListEntryId::from(Uuid::from_u128(2))),
                        }))
                        .unwrap();
                }
                Ivk::SetZoneBrowseQueue(reply, params) => {
                    assert_eq!(params.target, target);
                    assert_eq!(params.queue_id, "personal-queue");
                    actions.push("select");
                    reply.send(Ok(())).unwrap();
                }
                Ivk::SavePlaylistAsMusiclist(reply, params) => {
                    assert_eq!(params.queue.target, target);
                    assert_eq!(params.queue.queue_id, "personal-queue");
                    assert_eq!(
                        params.expected_version,
                        Some(ZoneQueueReadVersion {
                            baseline_revision: 2,
                            working_order: None,
                        })
                    );
                    assert_eq!(params.name, "Saved remote queue");
                    actions.push("save");
                    reply
                        .send(Ok(SavePlaylistAsMusiclistReturn {
                            musiclist: MusicList {
                                id: "local-collection".into(),
                                name: params.name,
                                kind: lianyin_share::structs::music_list::ListKind::Collection,
                                ..Default::default()
                            },
                        }))
                        .unwrap();
                }
                Ivk::ControlZonePlayback(reply, params) => {
                    assert_eq!(params.target, target);
                    assert_eq!(params.remote.as_ref().unwrap().membership_id, Uuid::from_u128(11));
                    assert_eq!(
                        params.command,
                        lianyin_share::structs::zone_control::ZoneCommand::SelectEntry {
                            queue_id: "personal-queue".into(),
                            entry_id: MusicListEntryId::from(Uuid::from_u128(2)),
                        }
                    );
                    actions.push("play");
                    reply
                        .send(Ok(PlaybackReceipt::Handled {
                            zone_id: target.zone_id.clone(),
                        }))
                        .unwrap();
                }
                _ => panic!("queue browsing must not read local tracks or mutate the host workspace"),
            }
        }
        actions
    });
    for (command, expected_field, expected_value) in [
        (
            json!({"list":{"zone":null,"offset":0,"limit":20}}),
            "current_queue_id",
            json!("personal-queue"),
        ),
        (
            json!({"tracks":{"queue_id":null,"offset":0,"limit":20}}),
            "queue_id",
            json!("personal-queue"),
        ),
        (
            json!({"select":{"queue_id":"personal-queue"}}),
            "browse_queue_id",
            json!("personal-queue"),
        ),
    ] {
        let response = dispatcher
            .dispatch(request(CliCommand::Queue(serde_json::from_value(command).unwrap())))
            .await;
        assert!(response.error.is_none(), "{:?}", response.error);
        let data = response.data.unwrap();
        assert_eq!(data["target"], json!(expected));
        assert_eq!(data[expected_field], expected_value);
        if expected_field == "current_queue_id" {
            assert_eq!(
                data["items"],
                json!([
                    {"id":"host-queue", "name":"Host queue"},
                    {"id":"personal-queue", "name":"Personal choice"},
                ])
            );
        } else if expected_field == "queue_id" {
            assert_eq!(data["items"].as_array().unwrap().len(), 2);
        }
    }
    let saved = dispatcher
        .dispatch(request(CliCommand::Queue(QueueCommand::Save {
            zone: None,
            host: None,
            queue_id: "personal-queue".into(),
            expected_version: Some(ZoneQueueReadVersion {
                baseline_revision: 2,
                working_order: None,
            }),
            name: "Saved remote queue".into(),
        })))
        .await;
    assert!(saved.ok, "{:?}", saved.error);
    let saved = saved.data.unwrap();
    assert_eq!(saved["musiclist"]["id"], "local-collection");
    assert_eq!(saved["musiclist"]["name"], "Saved remote queue");
    let response = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Play {
            selection: None,
            source: PlaybackSource::Queue {
                source_target: None,
                expected_version: None,
                queue_id: "personal-queue".into(),
                entry_id: None,
            },
            zone: None,
            host: None,
            guard: Some(PlaybackAuthorityGuard {
                target: expected,
                control_authority_revision: 7,
                authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                remote: Some(RemoteZonePlaybackAuthority {
                    host_runtime_epoch: Uuid::from_u128(10),
                    membership_id: Uuid::from_u128(11),
                }),
            }),
        })))
        .await;
    assert!(response.ok, "{:?}", response.error);
    drop(dispatcher);
    assert_eq!(
        backend.await.unwrap(),
        vec!["tracks", "select", "save", "tracks", "play"]
    );
}

#[tokio::test]
async fn zone_shared_control_cli_order_accepts_selected_remote_target() {
    use lianyin_share::structs::zone_control::*;
    // T2: exercise real CLI target resolution and typed Invoke dispatch together;
    // a lower-level test would miss the CLI's local-only target rejection.
    let (dispatcher, mut invokes) = activated_dispatcher();
    let mut target = crate::test_harness::zone_target("zone-a");
    target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        .parse()
        .unwrap();
    let expected_target = target.clone();
    let version = ZoneQueueReadVersion {
        baseline_revision: 4,
        working_order: None,
    };
    let expected_version = version.clone();
    let backend = tokio::spawn(async move {
        let mut controls = 0;
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let mut snapshot = control_snapshot();
                    snapshot.authority.authority = ZoneControlAuthorityState::Active { target: target.clone() };
                    reply.send(Ok(snapshot)).unwrap();
                }
                Ivk::GetCurrentPlaybackControl(reply) => {
                    reply
                        .send(Ok(GetCurrentPlaybackControlReturn {
                            guard: PlaybackAuthorityGuard {
                                target: target.clone(),
                                control_authority_revision: 7,
                                authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                                remote: Some(RemoteZonePlaybackAuthority {
                                    host_runtime_epoch: Uuid::from_u128(10),
                                    membership_id: Uuid::from_u128(11),
                                }),
                            },
                            entry: None,
                            player: lianyin_share::structs::player_state::PlayerState {
                                music_list_id: Some("remote-queue".into()),
                                ..Default::default()
                            },
                        }))
                        .unwrap();
                }
                Ivk::GetZoneQueueWindow(reply, params) => {
                    assert_eq!(params.target, target);
                    assert_eq!(params.queue_id, "remote-queue");
                    assert_eq!((params.offset, params.limit), (0, 1));
                    assert_eq!(params.expected_version, None);
                    reply
                        .send(Ok(ZoneQueueWindow {
                            sort_field: lianyin_share::structs::music_list::SortField::SortOrder,
                            sort_order: lianyin_share::structs::music_list::SortOrder::Asc,
                            target: target.clone(),
                            queue_id: "remote-queue".into(),
                            version: version.clone(),
                            editable_authority: None,
                            metadata_revision: 0,
                            metadata_epoch: Uuid::nil(),
                            resume_entry_id: None,
                            items: Vec::new(),
                            total: 0,
                            has_more: false,
                        }))
                        .unwrap();
                }
                Ivk::SetPlaybackOrderMode(reply, params) => {
                    assert_eq!(
                        params.guard,
                        PlaybackAuthorityGuard {
                            target: target.clone(),
                            control_authority_revision: 7,
                            authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                            remote: Some(RemoteZonePlaybackAuthority {
                                host_runtime_epoch: Uuid::from_u128(10),
                                membership_id: Uuid::from_u128(11),
                            }),
                        }
                    );
                    assert_eq!(params.queue_id, "remote-queue");
                    assert_eq!(params.expected_version, version);
                    assert_eq!(params.mode, PlaybackOrderMode::Shuffle);
                    controls += 1;
                    reply
                        .send(Ok(SetPlaybackOrderModeReturn {
                            source_sharing: None,
                            receipt: ZoneQueueEditReceipt {
                                queue: ZoneQueueRef {
                                    target: target.clone(),
                                    queue_id: "remote-queue".into(),
                                },
                                operation_id: ZoneEditOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: Uuid::from_u128(10),
                                        session_id: Uuid::from_u128(12),
                                        membership_id: Uuid::from_u128(11),
                                    },
                                    sequence: 1,
                                },
                                result: Ok(ZoneQueueEditCommit {
                                    version: Some(version.clone()),
                                    changed: true,
                                    inserted_entries: Vec::new(),
                                }),
                            },
                            issues: Vec::new(),
                            superseded_zones: Vec::new(),
                        }))
                        .unwrap();
                }
                _ => panic!("order must use the selected playback Invoke"),
            }
        }
        controls
    });
    let result = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Order {
            mode: PlaybackOrderMode::Shuffle,
        })))
        .await;
    drop(dispatcher);
    let controls = backend.await.unwrap();
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(controls, 1);
    let data = result.data.unwrap();
    assert_eq!(
        data["receipt"]["queue"],
        json!({ "target": expected_target, "queue_id": "remote-queue" })
    );
    assert_eq!(data["receipt"]["result"]["Ok"]["version"], json!(expected_version));
    assert_eq!(data["receipt"]["result"]["Ok"]["changed"], true);
    assert_eq!(data["receipt"]["operation_id"]["sequence"], 1);
}

#[tokio::test]
async fn cli_playback_default_loop_uses_selected_remote_and_preserves_result() {
    let (dispatcher, mut invokes) = activated_dispatcher();
    let mut target = crate::test_harness::zone_target("zone-a");
    target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        .parse()
        .unwrap();
    let backend = tokio::spawn(async move {
        let mut controls = 0;
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let mut snapshot = control_snapshot();
                    snapshot.authority.authority = ZoneControlAuthorityState::Active { target: target.clone() };
                    reply.send(Ok(snapshot)).unwrap();
                }
                Ivk::GetCurrentPlaybackControl(reply) => {
                    reply
                        .send(Ok(GetCurrentPlaybackControlReturn {
                            guard: PlaybackAuthorityGuard {
                                target: target.clone(),
                                control_authority_revision: 7,
                                authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                                remote: Some(RemoteZonePlaybackAuthority {
                                    host_runtime_epoch: Uuid::from_u128(10),
                                    membership_id: Uuid::from_u128(11),
                                }),
                            },
                            entry: None,
                            player: Default::default(),
                        }))
                        .unwrap();
                }
                Ivk::SetPlaybackLoopMode(reply, params) => {
                    assert_eq!(params.guard.target, target);
                    assert_eq!(params.guard.control_authority_revision, 7);
                    assert_eq!(
                        params.guard.authority_phase,
                        lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active
                    );
                    assert_eq!(
                        params.guard.remote,
                        Some(RemoteZonePlaybackAuthority {
                            host_runtime_epoch: Uuid::from_u128(10),
                            membership_id: Uuid::from_u128(11),
                        })
                    );
                    assert_eq!(
                        params.mode,
                        lianyin_share::structs::player_state::PlaybackLoopMode::RepeatOne
                    );
                    controls += 1;
                    reply.send(Err(PlaybackActionCancelled.into())).unwrap();
                }
                _ => panic!("default loop must use the selected playback Invoke"),
            }
        }
        controls
    });
    let result = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Loop {
            mode: lianyin_share::structs::player_state::PlaybackLoopMode::RepeatOne,
            zone: None,
            host: None,
        })))
        .await;
    drop(dispatcher);
    let controls = backend.await.unwrap();
    assert_eq!(result.error.unwrap().code, CliErrorCode::Cancelled);
    assert_eq!(controls, 1);
}

#[tokio::test]
async fn cli_playback_direct_target_rejection_and_actual_control_receipt() {
    let (dispatcher, mut invokes) = activated_dispatcher();
    let local = crate::test_harness::zone_target("zone-a");
    let remote = lianyin_share::structs::zone_control::ZoneTarget {
        zone_id: "zone-a".into(),
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
    };
    let expected_remote = remote.clone();
    let backend = tokio::spawn(async move {
        let mut actions = Vec::new();
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    reply.send(Ok(control_snapshot())).unwrap();
                }
                Ivk::GetCurrentPlaybackControl(reply) => {
                    let is_remote = actions.len() == 2;
                    reply
                        .send(Ok(GetCurrentPlaybackControlReturn {
                            guard: PlaybackAuthorityGuard {
                                target: if is_remote { remote.clone() } else { local.clone() },
                                control_authority_revision: 7,
                                authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                                remote: is_remote.then_some(RemoteZonePlaybackAuthority {
                                    host_runtime_epoch: Uuid::from_u128(10),
                                    membership_id: Uuid::from_u128(11),
                                }),
                            },
                            entry: None,
                            player: Default::default(),
                        }))
                        .unwrap();
                }
                Ivk::GetJoinedZones(reply) => {
                    reply.send(Ok(vec![])).unwrap();
                }
                Ivk::GetZonePlaybackSnapshot(reply, params) => {
                    reply
                        .send(Ok(lianyin_share::structs::zone_control::ZoneSharedSnapshot {
                            output_levels: Default::default(),
                            output_device_names: Default::default(),
                            queue_metadata: None,
                            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                                target: params.target.clone(),
                                revision: 0,
                                queues: vec![],
                            },
                            target: params.target,
                            host_runtime_epoch: Uuid::from_u128(10),
                            snapshot_revision: 1,
                            input_id: 1,
                            playback_intent: lianyin_share::structs::player_state::PlaybackState::Stopped,
                            name: "Direct".into(),
                            player: Default::default(),
                            sync: Default::default(),
                            devices: vec![],
                            members: vec![],
                            overlay: None,
                            caller_capabilities: lianyin_share::structs::zone_control::ZoneCapabilities::ALL,
                            queues: vec![],
                            cleanup: vec![],
                        }))
                        .unwrap();
                }
                Ivk::ControlZonePlayback(reply, params) => {
                    assert!(matches!(
                        params.command,
                        lianyin_share::structs::zone_control::ZoneCommand::Next
                    ));
                    actions.push(("direct", params.target));
                    reply.send(Err(anyhow::anyhow!("target unavailable"))).unwrap();
                }
                Ivk::PrevMusic(reply, params) => {
                    actions.push(("current", params.guard.target.clone()));
                    assert_eq!(params.guard.control_authority_revision, 7);
                    if let Some(identity) = params.guard.remote {
                        use lianyin_share::structs::zone_control::*;
                        reply
                            .send(Err(ZoneCommandAttemptError {
                                target: params.guard.target,
                                operation_id: Some(ZoneOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: identity.host_runtime_epoch,
                                        membership_id: identity.membership_id,
                                        session_id: Uuid::from_u128(12),
                                    },
                                    domain: ZoneCommandDomain::Transport,
                                    sequence: 1,
                                }),
                                failure: ZoneInputFailure::Unconfirmed("reply lost".into()),
                            }
                            .into()))
                            .unwrap();
                    } else {
                        reply
                            .send(Ok(PlaybackReceipt::Handled {
                                zone_id: "zone-a".into(),
                            }))
                            .unwrap();
                    }
                }
                _ => panic!("unexpected control Invoke"),
            }
        }
        actions
    });
    let direct = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Next {
            zone: Some("zone-b".into()),
            host: None,
        })))
        .await;
    let current = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Previous {
            zone: None,
            host: None,
        })))
        .await;
    let remote_selected = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Previous {
            zone: None,
            host: None,
        })))
        .await;
    assert!(!remote_selected.ok);
    let error = remote_selected.error.unwrap();
    assert_eq!(error.code, CliErrorCode::Indeterminate);
    let crate::cli::contract::CliErrorDetails::ZoneCommand {
        target, operation_id, ..
    } = error.details.unwrap()
    else {
        panic!("preserve the unknown operation for lookup");
    };
    assert_eq!(target, expected_remote);
    assert_eq!(operation_id.unwrap().sequence, 1);
    drop(dispatcher);
    assert_eq!(
        backend.await.unwrap(),
        vec![
            ("direct", crate::test_harness::zone_target("zone-b")),
            ("current", crate::test_harness::zone_target("zone-a")),
            ("current", expected_remote),
        ],
        "the unknown remote request is not replayed or redirected to the same-ID local Zone"
    );
    assert!(!direct.ok);
    assert_eq!(direct.error.unwrap().code, CliErrorCode::BackendError);
    assert_eq!(current.data, Some(json!({"status": "handled", "zone_id": "zone-a"})));
}

#[tokio::test]
async fn cli_playback_collection_entry_keeps_retained_identity_and_cancelled_result() {
    let (dispatcher, mut invokes) = activated_dispatcher();
    let selected = entry(3, 10);
    let selected_entry = selected.entry_id.clone();
    let selected_music = selected.music_id.clone();
    let backend = tokio::spawn(async move {
        let mut chosen = None;
        let mut pages = Vec::new();
        let entries = vec![entry(1, 10), entry(2, 20), selected];
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetCurrentPlaybackControl(reply) => {
                    reply
                        .send(Ok(GetCurrentPlaybackControlReturn {
                            guard: PlaybackAuthorityGuard {
                                target: crate::test_harness::zone_target("zone-a"),
                                control_authority_revision: 7,
                                authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
                                remote: None,
                            },
                            entry: None,
                            player: Default::default(),
                        }))
                        .unwrap();
                }
                Ivk::GetMusiclistEntries(reply, params) => {
                    assert_eq!(params.musiclist_id, "collection-a");
                    pages.push((params.offset, params.limit));
                    let items: Vec<_> = entries.iter().skip(params.offset as usize).take(2).cloned().collect();
                    let has_more = params.offset as usize + items.len() < entries.len();
                    reply
                        .send(Ok(GetMusiclistEntriesReturn {
                            items,
                            total: 3,
                            has_more,
                        }))
                        .unwrap();
                }
                Ivk::LianYin(reply, params) => {
                    assert_eq!(params.guard.target, crate::test_harness::zone_target("zone-a"));
                    assert_eq!(params.guard.control_authority_revision, 7);
                    let PlaySourceContext::Musiclist { musiclist_id, entry_id } = params.source_context else {
                        panic!("collection context");
                    };
                    chosen = Some((musiclist_id, entry_id, params.music_id));
                    reply.send(Err(anyhow::Error::new(PlaybackActionCancelled))).unwrap();
                }
                _ => panic!("unexpected selection Invoke"),
            }
        }
        (chosen, pages)
    });
    let result = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Play {
            selection: None,
            zone: None,
            host: None,
            guard: None,
            source: PlaybackSource::Collection {
                collection_id: "collection-a".into(),
                track: Some(CollectionTrack::Entry(selected_entry.clone())),
            },
        })))
        .await;
    drop(dispatcher);
    let (chosen, pages) = backend.await.unwrap();
    assert_eq!(pages, vec![(0, 2000), (2, 2000)]);
    assert_eq!(
        chosen,
        Some(("collection-a".into(), Some(selected_entry), selected_music))
    );
    assert!(!result.ok);
    assert_eq!(
        serde_json::to_value(result.error.unwrap()).unwrap()["code"],
        "cancelled"
    );
}

#[tokio::test]
async fn cli_queue_copy_captures_source_version_and_preserves_commit_issues() {
    use lianyin_share::structs::zone_control::*;
    let (dispatcher, mut invokes) = activated_dispatcher();
    let backend = tokio::spawn(async move {
        let mut copied = false;
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    reply.send(Ok(control_snapshot())).unwrap();
                }
                Ivk::GetJoinedZones(reply) => {
                    reply.send(Ok(Vec::new())).unwrap();
                }
                Ivk::CopyPlaylistVisibleOrderToZone(reply, params) => {
                    assert_eq!(
                        params.source,
                        ZoneQueueRef {
                            target: crate::test_harness::zone_target("zone-a"),
                            queue_id: "queue-a".into(),
                        }
                    );
                    assert_eq!(params.target, crate::test_harness::zone_target("zone-b"));
                    assert_eq!(
                        params.expected_version,
                        Some(ZoneQueueReadVersion {
                            baseline_revision: 2,
                            working_order: None
                        })
                    );
                    assert_eq!(params.expected_revision, 3);
                    assert!(params.remote.is_none());
                    copied = true;
                    reply
                        .send(Ok(ZoneWorkspaceEditOutcome {
                            source_sharing: None,
                            receipt: ZoneWorkspaceEditReceipt {
                                target: params.target,
                                operation_id: ZoneEditOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: Uuid::nil(),
                                        session_id: Uuid::nil(),
                                        membership_id: Uuid::nil(),
                                    },
                                    sequence: 1,
                                },
                                result: Ok(ZoneWorkspaceEditCommit {
                                    revision: 4,
                                    changed: true,
                                    deleted_queue_ids: Vec::new(),
                                    created_queue: Some(ZoneCreatedQueue {
                                        queue: ZoneQueueInfo {
                                            id: "new-queue".into(),
                                            name: "Copied".into(),
                                        },
                                        version: ZoneQueueReadVersion {
                                            baseline_revision: 1,
                                            working_order: None,
                                        },
                                        entry_ids: Vec::new(),
                                    }),
                                }),
                            },
                            issues: vec![QueueMutationIssue {
                                kind: QueueMutationIssueKind::ProjectionRefresh,
                                zone_id: Some("zone-b".into()),
                                reason: "publish failed".into(),
                            }],
                            superseded_zones: Vec::new(),
                        }))
                        .unwrap();
                }
                _ => panic!("copy must forward the Queue identity, not gather a partial list of MusicIds"),
            }
        }
        copied
    });
    let result = dispatcher
        .dispatch(request(CliCommand::Queue(QueueCommand::Copy {
            queue_id: "queue-a".into(),
            source_zone: Some("zone-a".into()),
            source_host: None,
            expected_version: Some(ZoneQueueReadVersion {
                baseline_revision: 2,
                working_order: None,
            }),
            zone: "zone-b".into(),
            host: None,
            expected_revision: Some(3),
            name: None,
        })))
        .await;
    drop(dispatcher);
    assert!(backend.await.unwrap());
    assert!(result.ok, "{:?}", result.error);
    let data = result.data.unwrap();
    assert_eq!(
        data["receipt"]["result"]["Ok"]["created_queue"]["queue"]["id"],
        "new-queue"
    );
    assert_eq!(data["issues"][0]["reason"], "publish failed");
}

#[tokio::test]
async fn cli_queue_move_forwards_query_guard_and_partial_result() {
    use lianyin_share::structs::zone_control::*;
    let (dispatcher, mut invokes) = activated_dispatcher();
    let moved = MusicListEntryId::from(Uuid::from_u128(3));
    let guard = PlaylistMoveAuthorityGuard {
        queue_id: "queue-a".into(),
        working_order_epoch: 17,
        authority_revision: 23,
        order_mode: PlaybackOrderMode::Sequential,
        working_state: WorkingOrderAuthorityState::Ready,
        current_base_kind: WorkingBaseKind::DefaultBaseline,
        shuffle_base_kind: None,
    };
    let mut target = crate::test_harness::zone_target("zone-a");
    let local = target.host_endpoint_id;
    target.host_endpoint_id = iroh::SecretKey::from([72; 32]).public();
    let epoch = Uuid::from_u128(7);
    let member = Uuid::from_u128(8);
    let expected = (moved.clone(), guard.clone());
    let backend = tokio::spawn(async move {
        let mut observed = None;
        let mut workspace_moved = false;
        let mut entry_removed = false;
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let mut plane = control_snapshot();
                    plane.authority.authority = ZoneControlAuthorityState::Active { target: target.clone() };
                    reply.send(Ok(plane)).unwrap();
                }
                Ivk::GetZonePlaybackSnapshot(reply, params) => {
                    assert_eq!(params.target, target);
                    reply
                        .send(Ok(ZoneSharedSnapshot {
                            output_levels: Default::default(),
                            output_device_names: Default::default(),
                            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                                target: target.clone(),
                                revision: 0,
                                queues: vec![],
                            },
                            target: target.clone(),
                            host_runtime_epoch: epoch,
                            snapshot_revision: 1,
                            input_id: 0,
                            playback_intent: Default::default(),
                            name: "remote".into(),
                            player: Default::default(),
                            sync: Default::default(),
                            devices: vec![],
                            members: vec![ZoneClientMembership {
                                endpoint_id: local,
                                relationship_epoch: 1,
                                membership_id: member,
                                capabilities: ZoneCapabilities::ALL,
                            }],
                            overlay: None,
                            caller_capabilities: ZoneCapabilities::ALL,
                            queues: vec![],
                            queue_metadata: None,
                            cleanup: vec![],
                        }))
                        .unwrap();
                }
                Ivk::GetZoneQueueWindow(reply, params) => {
                    assert_eq!(params.target, target);
                    assert_eq!(params.queue_id, "queue-a");
                    assert_eq!((params.offset, params.limit), (0, 1));
                    reply
                        .send(Ok(ZoneQueueWindow {
                            sort_field: lianyin_share::structs::music_list::SortField::SortOrder,
                            sort_order: lianyin_share::structs::music_list::SortOrder::Asc,
                            target: target.clone(),
                            queue_id: params.queue_id,
                            version: ZoneQueueReadVersion {
                                baseline_revision: 2,
                                working_order: None,
                            },
                            editable_authority: Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
                            metadata_revision: 0,
                            metadata_epoch: Uuid::nil(),
                            resume_entry_id: None,
                            items: vec![],
                            total: 0,
                            has_more: false,
                        }))
                        .unwrap();
                }
                Ivk::MovePlaylistEntry(reply, params) => {
                    assert_eq!(params.zone_target, target);
                    assert_eq!(
                        params.remote,
                        Some(RemoteZonePlaybackAuthority {
                            host_runtime_epoch: epoch,
                            membership_id: member
                        })
                    );
                    assert_eq!(params.queue_id, "queue-a");
                    assert_eq!(params.target, PlaylistMoveTarget::Head);
                    observed = Some((params.moved_entry_id, params.authority_guard));
                    reply
                        .send(Ok(ZoneQueueEditOutcome {
                            source_sharing: None,
                            receipt: ZoneQueueEditReceipt {
                                queue: ZoneQueueRef {
                                    target: params.zone_target,
                                    queue_id: params.queue_id,
                                },
                                operation_id: ZoneEditOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: epoch,
                                        session_id: Uuid::from_u128(9),
                                        membership_id: member,
                                    },
                                    sequence: 1,
                                },
                                result: Ok(ZoneQueueEditCommit {
                                    inserted_entries: Vec::new(),
                                    version: Some(ZoneQueueReadVersion {
                                        baseline_revision: 3,
                                        working_order: None,
                                    }),
                                    changed: true,
                                }),
                            },
                            issues: vec![QueueMutationIssue {
                                kind: QueueMutationIssueKind::ProjectionRefresh,
                                zone_id: None,
                                reason: "refresh failed".into(),
                            }],
                            superseded_zones: Vec::new(),
                        }))
                        .unwrap();
                }
                Ivk::GetZoneQueues(reply, params) => {
                    assert_eq!(params.target, target);
                    reply
                        .send(Ok(GetZoneQueuesReturn {
                            directory: ZoneQueues {
                                target: target.clone(),
                                revision: 19,
                                queues: vec![ZoneQueueInfo {
                                    id: "queue-a".into(),
                                    name: "A".into(),
                                }],
                            },
                            browse_queue_id: Some("queue-a".into()),
                        }))
                        .unwrap();
                }
                Ivk::MoveZoneWorkspaceQueue(reply, params) => {
                    assert_eq!(params.zone_target, target);
                    assert_eq!(
                        params.remote,
                        Some(RemoteZonePlaybackAuthority {
                            host_runtime_epoch: epoch,
                            membership_id: member
                        })
                    );
                    assert_eq!(params.expected_revision, 19);
                    assert_eq!(params.playlist_id, "queue-a");
                    assert!(params.before_queue_id.is_none());
                    workspace_moved = true;
                    reply
                        .send(Ok(ZoneWorkspaceEditOutcome {
                            source_sharing: None,
                            receipt: ZoneWorkspaceEditReceipt {
                                target: params.zone_target,
                                operation_id: ZoneEditOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: epoch,
                                        session_id: Uuid::from_u128(9),
                                        membership_id: member,
                                    },
                                    sequence: 1,
                                },
                                result: Err(ZoneEditError::OrderContextChanged),
                            },
                            issues: vec![],
                            superseded_zones: vec![],
                        }))
                        .unwrap();
                }
                Ivk::RemovePlaylistTrack(reply, params) => {
                    assert_eq!(params.zone_target, target);
                    assert_eq!(
                        params.remote,
                        Some(RemoteZonePlaybackAuthority {
                            host_runtime_epoch: epoch,
                            membership_id: member
                        })
                    );
                    assert_eq!(params.playlist_id, "queue-a");
                    assert_eq!(params.entry_id, MusicListEntryId::from(Uuid::from_u128(3)));
                    entry_removed = true;
                    reply
                        .send(Ok(ZoneQueueEditOutcome {
                            source_sharing: None,
                            receipt: ZoneQueueEditReceipt {
                                queue: ZoneQueueRef {
                                    target: params.zone_target,
                                    queue_id: params.playlist_id,
                                },
                                operation_id: ZoneEditOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: epoch,
                                        session_id: Uuid::from_u128(9),
                                        membership_id: member,
                                    },
                                    sequence: 2,
                                },
                                result: Err(ZoneEditError::OrderContextChanged),
                            },
                            issues: vec![],
                            superseded_zones: vec![],
                        }))
                        .unwrap();
                }
                _ => panic!("unexpected queue move Invoke"),
            }
        }
        assert!(workspace_moved && entry_removed);
        observed
    });
    let result = dispatcher
        .dispatch(request(CliCommand::Queue(QueueCommand::Move {
            zone: None,
            host: None,
            context: None,
            queue_id: Some("queue-a".into()),
            entry_id: moved,
            target: PlaylistMoveTarget::Head,
        })))
        .await;
    let workspace = dispatcher
        .dispatch(request(CliCommand::Queue(QueueCommand::Reorder {
            zone: None,
            host: None,
            expected_revision: None,
            queue_id: "queue-a".into(),
            before_queue_id: None,
        })))
        .await;
    assert!(!workspace.ok);
    assert!(matches!(
        workspace.error.unwrap().details,
        Some(crate::cli::contract::CliErrorDetails::ZoneWorkspaceEdit {
            failure: ZoneEditInputFailure::Rejected(ZoneEditError::OrderContextChanged),
            ..
        })
    ));
    let removed = dispatcher
        .dispatch(request(CliCommand::Queue(QueueCommand::Remove {
            zone: None,
            host: None,
            queue_id: None,
            entry_id: MusicListEntryId::from(Uuid::from_u128(3)),
        })))
        .await;
    assert!(!removed.ok, "delivered rejection is not a successful removal");
    assert!(matches!(
        removed.error.unwrap().details,
        Some(crate::cli::contract::CliErrorDetails::ZoneQueueEdit {
            failure: ZoneEditInputFailure::Rejected(ZoneEditError::OrderContextChanged),
            ..
        })
    ));
    drop(dispatcher);
    assert_eq!(backend.await.unwrap(), Some(expected));
    assert!(result.ok, "{:?}", result.error);
    let data = result.data.unwrap();
    assert_eq!(data["receipt"]["queue"]["queue_id"], "queue-a");
    assert_eq!(data["issues"][0]["reason"], "refresh failed");
    assert_eq!(data["issues"][0]["kind"], "ProjectionRefresh");
}

#[tokio::test]
async fn cli_playback_explicit_remote_same_id_preserves_snapshot_and_seek_identity() {
    use lianyin_share::structs::zone_control::{
        JoinedZoneStatus, JoinedZoneTarget, ZoneCapabilities, ZoneClientMembership, ZoneCommand, ZoneCommandDomain,
        ZoneCommandReceipt, ZoneInputSession, ZoneOperationId, ZoneSharedSnapshot, ZoneTarget,
    };
    let (dispatcher, mut invokes) = activated_dispatcher();
    let local = crate::test_harness::zone_target("zone-a");
    let target = ZoneTarget {
        zone_id: local.zone_id.clone(),
        host_endpoint_id: iroh::SecretKey::generate().public(),
    };
    let member = Uuid::from_u128(41);
    let epoch = Uuid::from_u128(42);
    let expected = target.clone();
    let backend = tokio::spawn(async move {
        let mut controls = 0;
        while let Some(invoke) = invokes.recv().await {
            let invoke = match invoke {
                Ivk::Sequenced { request, .. } => *request,
                invoke => invoke,
            };
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    reply.send(Ok(control_snapshot())).unwrap();
                }
                Ivk::GetJoinedZones(reply) => {
                    reply
                        .send(Ok(vec![JoinedZoneTarget {
                            target: expected.clone(),
                            relationship_epoch: 1,
                            name: "Remote room".into(),
                            membership_id: member,
                            status: JoinedZoneStatus::Joined,
                        }]))
                        .unwrap();
                }
                Ivk::GetZoneQueues(reply, params) => {
                    assert_eq!(params.target, expected);
                    reply
                        .send(Ok(GetZoneQueuesReturn {
                            directory: lianyin_share::structs::zone_control::ZoneQueues {
                                revision: 0,
                                target: expected.clone(),
                                queues: vec![
                                    lianyin_share::structs::zone_control::ZoneQueueInfo {
                                        id: "remote-queue".into(),
                                        name: "Playing".into(),
                                    },
                                    lianyin_share::structs::zone_control::ZoneQueueInfo {
                                        id: "browse-queue".into(),
                                        name: "Browsing".into(),
                                    },
                                ],
                            },
                            browse_queue_id: Some("browse-queue".into()),
                        }))
                        .unwrap();
                }
                Ivk::GetZonePlaybackSnapshot(reply, params) => {
                    assert_eq!(params.target, expected);
                    let mut player = lianyin_share::structs::player_state::PlayerState::default();
                    player.music_list_id = Some("remote-queue".into());
                    player.play_cursor = Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                        entry_id: MusicListEntryId::from(Uuid::from_u128(43)),
                    });
                    reply
                        .send(Ok(ZoneSharedSnapshot {
                            output_levels: Default::default(),
                            output_device_names: Default::default(),
                            queue_metadata: None,
                            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                                target: expected.clone(),
                                revision: 0,
                                queues: vec![],
                            },
                            target: expected.clone(),
                            host_runtime_epoch: epoch,
                            snapshot_revision: 7,
                            input_id: 23,
                            playback_intent: lianyin_share::structs::player_state::PlaybackState::Playing,
                            name: "Remote room".into(),
                            player,
                            sync: Default::default(),
                            devices: vec![],
                            members: vec![ZoneClientMembership {
                                endpoint_id: local.host_endpoint_id,
                                relationship_epoch: 1,
                                membership_id: member,
                                capabilities: ZoneCapabilities::ALL,
                            }],
                            overlay: None,
                            caller_capabilities: ZoneCapabilities::ALL,
                            queues: vec![],
                            cleanup: vec![],
                        }))
                        .unwrap();
                }
                Ivk::ControlZonePlayback(reply, params) => {
                    controls += 1;
                    assert_eq!(params.target, expected);
                    assert_eq!(
                        params.remote,
                        Some(RemoteZonePlaybackAuthority {
                            host_runtime_epoch: epoch,
                            membership_id: member
                        })
                    );
                    let ZoneCommand::Seek { entry, position_ms } = params.command else {
                        panic!("exact seek command")
                    };
                    let lianyin_share::structs::zone_control::ZoneEntryIntent::Queue {
                        queue_id,
                        input_id,
                        cursor,
                    } = entry
                    else {
                        panic!("expected queue seek intent");
                    };
                    assert_eq!(queue_id, "remote-queue");
                    assert_eq!(input_id, 23);
                    assert_eq!(
                        cursor,
                        lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                            entry_id: MusicListEntryId::from(Uuid::from_u128(43))
                        }
                    );
                    assert_eq!(position_ms, 1200);
                    reply
                        .send(Ok(PlaybackReceipt::Accepted {
                            source_sharing: None,
                            target: expected.clone(),
                            receipt: ZoneCommandReceipt {
                                operation_id: ZoneOperationId {
                                    session: ZoneInputSession {
                                        host_runtime_epoch: epoch,
                                        membership_id: member,
                                        session_id: Uuid::from_u128(44),
                                    },
                                    domain: ZoneCommandDomain::Parameter,
                                    sequence: 1,
                                },
                                input_id: 23,
                            },
                        }))
                        .unwrap();
                }
                _ => panic!("explicit query/control must not select or use current-target/local player APIs"),
            }
        }
        controls
    });
    let ambiguous = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Status {
            zone: Some("zone-a".into()),
            host: None,
        })))
        .await;
    assert_eq!(ambiguous.error.unwrap().code, CliErrorCode::InvalidArgument);
    let status = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Status {
            zone: Some("zone-a".into()),
            host: Some(target.host_endpoint_id),
        })))
        .await;
    assert!(status.ok, "{status:?}");
    let data = status.data.unwrap();
    assert_eq!(data["target"], json!(target));
    assert_eq!(data["player"]["music_list_id"], "remote-queue");
    assert_eq!(data["selected_queue_id"], "browse-queue");
    assert_eq!(data["selected_queue_name"], "Browsing");
    assert_eq!(data["playing_queue_name"], "Playing");
    assert_eq!(data["guard"]["target"], json!(target));
    let seek = dispatcher
        .dispatch(request(CliCommand::Playback(PlaybackCommand::Seek {
            position_ms: 1200,
            zone: Some("zone-a".into()),
            host: Some(target.host_endpoint_id),
        })))
        .await;
    assert!(seek.ok, "{seek:?}");
    assert_eq!(seek.data.unwrap()["target"], json!(target));
    drop(dispatcher);
    assert_eq!(backend.await.unwrap(), 1);
}

// T1: hold only the real adapter's first Invoke reply. The second request must
// proceed while the first waits, and the original input identity must survive.
#[tokio::test]
async fn cli_playback_snapshot_wait_preserves_original_input_before_pause() {
    let (dispatcher, mut invokes) = activated_dispatcher();
    let old_dispatcher = dispatcher.clone();
    let old = tokio::spawn(async move {
        old_dispatcher
            .dispatch(request(CliCommand::Playback(PlaybackCommand::Next {
                zone: None,
                host: None,
            })))
            .await
    });
    let Ivk::GetCurrentPlaybackControl(old_reply) = invokes.recv().await.unwrap() else {
        panic!("old current snapshot")
    };
    let new_dispatcher = dispatcher.clone();
    let new = tokio::spawn(async move {
        new_dispatcher
            .dispatch(request(CliCommand::Playback(PlaybackCommand::Pause {
                zone: None,
                host: None,
            })))
            .await
    });
    let Ivk::GetCurrentPlaybackControl(new_reply) = invokes.recv().await.unwrap() else {
        panic!("Pause is not blocked by old snapshot")
    };
    let current = || GetCurrentPlaybackControlReturn {
        guard: PlaybackAuthorityGuard {
            target: crate::test_harness::zone_target("zone-a"),
            remote: None,
            control_authority_revision: 1,
            authority_phase: lianyin_share::structs::player_state::AuthorityLifecyclePhase::Active,
        },
        entry: None,
        player: Default::default(),
    };
    new_reply.send(Ok(current())).unwrap();
    let Ivk::Sequenced {
        sequence: new_input,
        request: new_request,
    } = invokes.recv().await.unwrap()
    else {
        panic!("Pause retains its input")
    };
    let Ivk::PauseZone(reply, _) = *new_request else {
        panic!("Pause")
    };
    reply
        .send(Ok(PlaybackReceipt::Handled {
            zone_id: "zone-a".into(),
        }))
        .unwrap();
    assert!(new.await.unwrap().ok);
    old_reply.send(Ok(current())).unwrap();
    let Ivk::Sequenced {
        sequence: old_input,
        request: old_request,
    } = invokes.recv().await.unwrap()
    else {
        panic!("Next retains its input")
    };
    assert!(
        old_input < new_input,
        "query completion must not mint a newer playback input"
    );
    let Ivk::NextMusic(reply, _) = *old_request else {
        panic!("Next")
    };
    reply
        .send(Ok(PlaybackReceipt::Handled {
            zone_id: "zone-a".into(),
        }))
        .unwrap();
    assert!(old.await.unwrap().ok);
}
