use crate::cli::{
    contract::{CLI_SCHEMA_VERSION, CliCommand, CliErrorCode, CliRequest, ZoneCommand},
    dispatcher::CliDispatcher,
    invoke_client::InvokeClient,
};
use lianyin_share::structs::{
    invoke::Ivk,
    player_state::{ZoneControlPlaneSnapshot, ZoneRosterEntry},
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn zone_remove_requires_exact_member() {
    let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
    let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(sender), CancellationToken::new());
    let full_id = "wasapi:{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}";
    let backend = tokio::spawn(async move {
        let mut removed = Vec::new();
        while let Some(invoke) = invokes.recv().await {
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let snapshot = ZoneControlPlaneSnapshot {
                        zones: vec![ZoneRosterEntry {
                            id: "zone-a".into(),
                            name: "Room".into(),
                            devices: vec![full_id.into()],
                            ..Default::default()
                        }],
                        ..Default::default()
                    };
                    reply.send(Ok(snapshot)).unwrap();
                }
                Ivk::RemoveDeviceFromZone(reply, params) => {
                    removed.push(params.device_id);
                    reply.send(Ok(())).unwrap();
                }
                _ => panic!("unexpected Invoke"),
            }
        }
        removed
    });
    let request = |device_id: &str| CliRequest {
        schema_version: CLI_SCHEMA_VERSION,
        profile_hash: "profile-a".into(),
        request_id: "11111111-2222-3333-4444-555555555555".into(),
        command: CliCommand::Zone(ZoneCommand::RemoveOutput {
            zone: "zone-a".into(),
            device_id: device_id.into(),
        }),
    };
    let incomplete = dispatcher.dispatch(request("wasapi:")).await;
    let valid = dispatcher.dispatch(request(full_id)).await;
    drop(dispatcher);
    let removed = backend.await.unwrap();
    let error = incomplete.error.unwrap();
    assert_eq!(error.code, CliErrorCode::InvalidArgument);
    assert!(error.message.contains("Output is not in this region"));
    assert_eq!(
        serde_json::to_value(&error).unwrap()["details"]["kind"],
        "output_not_in_region"
    );
    assert!(valid.ok, "{:?}", valid.error);
    assert_eq!(removed, vec![full_id.to_owned()]);
}

#[tokio::test]
async fn playback_status_marks_a_duplicate_region_name() {
    use crate::cli::contract::PlaybackCommand;
    use lianyin_share::structs::{
        invoke::GetZoneQueuesReturn,
        player_state::{PlayerState, ZoneControlAuthorityState, ZoneSyncSnapshot},
        zone_control::ZoneQueues,
    };
    let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
    let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(sender), CancellationToken::new());
    let backend = tokio::spawn(async move {
        while let Some(invoke) = invokes.recv().await {
            match invoke {
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let mut snapshot = ZoneControlPlaneSnapshot::default();
                    let target = lianyin_share::structs::zone_control::ZoneTarget {
                        zone_id: "room-a".into(),
                        host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                            .parse()
                            .unwrap(),
                    };
                    snapshot.authority.local_endpoint_id = Some(target.host_endpoint_id);
                    snapshot.authority.authority = ZoneControlAuthorityState::Active { target };
                    snapshot.zones = ["room-a", "room-b"]
                        .into_iter()
                        .map(|id| ZoneRosterEntry {
                            id: id.into(),
                            name: "Room".into(),
                            ..Default::default()
                        })
                        .collect();
                    reply.send(Ok(snapshot)).unwrap();
                }
                Ivk::GetPlayerState(reply, _) => reply.send(Ok(PlayerState::default())).unwrap(),
                Ivk::GetZoneSyncSnapshot(reply, _) => reply.send(Ok(ZoneSyncSnapshot::default())).unwrap(),
                Ivk::GetZoneQueues(reply, params) => reply
                    .send(Ok(GetZoneQueuesReturn {
                        directory: ZoneQueues {
                            revision: 0,
                            target: params.target,
                            queues: vec![],
                        },
                        browse_queue_id: None,
                    }))
                    .unwrap(),
                _ => panic!("unexpected Invoke"),
            }
        }
    });
    let response = dispatcher
        .dispatch(CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".into(),
            request_id: "11111111-2222-3333-4444-555555555555".into(),
            command: CliCommand::Playback(PlaybackCommand::Status { zone: None, host: None }),
        })
        .await;
    drop(dispatcher);
    backend.await.unwrap();
    let data = response.data.expect("status");
    assert_eq!(data["zone_id"], "room-a");
    assert_eq!(data["name_ambiguous"], true);
}

#[tokio::test]
async fn agent_ambiguous_region_returns_structured_candidates() {
    let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
    let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(sender), CancellationToken::new());
    let backend = tokio::spawn(async move {
        let Ivk::GetZoneControlPlaneSnapshot(reply, _) = invokes.recv().await.unwrap() else {
            panic!("snapshot")
        };
        let mut snapshot = ZoneControlPlaneSnapshot::default();
        snapshot.authority.local_endpoint_id = Some(
            "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse()
                .unwrap(),
        );
        snapshot.zones = ["room-a", "room-b"]
            .into_iter()
            .map(|id| ZoneRosterEntry {
                id: id.into(),
                name: "Room".into(),
                ..Default::default()
            })
            .collect();
        reply.send(Ok(snapshot)).unwrap();
        let Ivk::GetJoinedZones(reply) = invokes.recv().await.unwrap() else {
            panic!("joined")
        };
        reply.send(Ok(vec![])).unwrap();
    });
    let response = dispatcher
        .dispatch(CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".into(),
            request_id: "11111111-2222-3333-4444-555555555555".into(),
            command: CliCommand::Zone(ZoneCommand::Select {
                zone: "Room".into(),
                host: None,
            }),
        })
        .await;
    backend.await.unwrap();
    let error = serde_json::to_value(response.error.unwrap()).unwrap();
    assert_eq!(error["details"]["kind"], "ambiguous_region");
    assert_eq!(error["details"]["candidates"][0]["id"], "room-a");
    assert_eq!(error["details"]["candidates"][1]["id"], "room-b");
}

#[tokio::test]
async fn agent_missing_output_returns_structured_identity() {
    use crate::cli::contract::OutputCommand;
    let (sender, mut invokes) = tokio::sync::mpsc::channel(1);
    let dispatcher = CliDispatcher::activated("profile-a", InvokeClient::new(sender), CancellationToken::new());
    let backend = tokio::spawn(async move {
        let Ivk::GetOutputDevices(reply) = invokes.recv().await.unwrap() else {
            panic!("outputs")
        };
        reply.send(Ok(vec![])).unwrap();
    });
    let response = dispatcher
        .dispatch(CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".into(),
            request_id: "11111111-2222-3333-4444-555555555555".into(),
            command: CliCommand::Output(OutputCommand::Claim {
                device_id: "speaker-a".into(),
            }),
        })
        .await;
    backend.await.unwrap();
    let error = serde_json::to_value(response.error.unwrap()).unwrap();
    assert_eq!(error["details"]["kind"], "output_not_found");
    assert_eq!(error["details"]["device_id"], "speaker-a");
}
