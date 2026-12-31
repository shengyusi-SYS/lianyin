use super::*;
use lianyin_local_ipc::contract::{
    CliError, CliErrorCode, LibraryCommand, ServiceCommand, SetupCommand, UpdateCommand,
};
use lianyin_share::structs::catalog_metadata::{
    CatalogGroupDifference, CatalogMetadata, CatalogMetadataDifference, CatalogUpdateCounts, CatalogUpdateFailure,
    CatalogUpdatePhase, CatalogUpdateSource, CatalogUpdateTarget, CatalogUpdateView, MetadataGroup,
};
use serde_json::{Value, json};

fn rendered(command: &CliCommand, data: Value) -> String {
    rendered_in(command, data, &Context::default())
}

fn rendered_in(command: &CliCommand, data: Value, ctx: &Context) -> String {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exit = write_response(
        &mut stdout,
        &mut stderr,
        &CliResponse::success("request-a", data),
        false,
        Some(command),
        ctx,
    );
    assert_eq!(exit, 0, "{}", String::from_utf8_lossy(&stderr));
    assert!(stderr.is_empty());
    String::from_utf8(stdout).unwrap()
}

#[test]
fn lyrics_show_one_matching_translation_while_preserving_unlabelled_pairs() {
    let command = CliCommand::Music(lianyin_local_ipc::contract::MusicCommand::Lyrics {
        music_id: lianyin_share::structs::music::MusicId::new(),
        offset: 0,
        limit: 20,
    });
    let output = rendered(
        &command,
        json!({
            "translation_languages": ["eng","ja"],
            "lines": [
                {"text":"hi hi！","translation":"初见","start_ms":1000},
                {"text":"晚风","variants":[
                    {"role":"pronunciation","language":"zh-Latn","text":"wǎn"},
                    {"role":"translation","language":"ja","text":"夕風"},
                    {"role":"translation","language":"ENG","text":"Evening breeze"}
                ]}
            ], "has_more":false
        }),
    );
    assert_eq!(output.trim(), "[00:01.00] hi hi！\n初见\n晚风\nEvening breeze");
    let page = rendered(
        &command,
        json!({
            "translation_languages":["eng", "ja"],
            "lines":[{"text":"花","variants":[{"role":"translation","language":"ja","text":"花びら"}]}],
            "has_more":false
        }),
    );
    assert_eq!(page.trim(), "花");
}

#[test]
fn cli_ux_queue_list_distinguishes_duplicate_names() {
    let command = CliCommand::Queue(QueueCommand::List {
        host: None,
        zone: None,
        offset: 0,
        limit: 50,
    });
    let output = rendered(
        &command,
        json!({
            "items": [{"id": "first", "name": "Music"}, {"id": "second", "name": "Music"}],
            "current_queue_id": "first", "has_more": false
        }),
    );
    assert!(output.contains("Music (first)"), "{output}");
    assert!(output.contains("Music (second)"), "{output}");
}

#[test]
fn cli_ux_remove_last_track_reports_queue_removal() {
    let command = CliCommand::Queue(QueueCommand::Remove {
        zone: None,
        host: None,
        queue_id: None,
        entry_id: "0192c61f-4bbb-7000-8000-000000000003".parse().unwrap(),
    });
    let output = rendered(
        &command,
        json!({"receipt": {"result": {"Ok": {"changed": true, "version": null}}}, "issues": [], "superseded_zones": []}),
    );
    assert!(output.contains("queue") && output.contains("removed"), "{output}");
}

#[test]
fn cli_ux_copy_details_show_the_committed_queue_identity() {
    let command = CliCommand::Queue(QueueCommand::Copy {
        queue_id: "source".into(),
        source_zone: None,
        source_host: None,
        expected_version: None,
        zone: "destination".into(),
        host: None,
        expected_revision: None,
        name: None,
    });
    let output = rendered_in(
        &command,
        json!({"receipt": {"result": {"Ok": {"created_queue": {"queue": {"id":"created-copy", "name":"Copy"}}}}}, "issues":[]}),
        &Context {
            details: true,
            ..Default::default()
        },
    );
    assert!(output.contains("created-copy"), "{output}");
}

#[test]
fn cli_ux_unavailable_suggests_service_status() {
    let response = CliResponse::failure(
        "fixture",
        CliError::new(CliErrorCode::Unavailable, "connection unavailable"),
    );
    let ctx = Context {
        locale: crate::preferences::Locale::Chinese,
        ..Default::default()
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    write_response(&mut stdout, &mut stderr, &response, false, None, &ctx);
    let message = String::from_utf8(stderr).unwrap();
    assert!(
        message.contains("查看服务状态") && message.contains("service status"),
        "{message}"
    );
}

#[test]
fn cli_ux_invalid_output_keeps_the_requested_settings_in_selection_hint() {
    use lianyin_local_ipc::contract::OutputCommand;
    let command = CliCommand::Output(OutputCommand::SetDelay {
        device_id: "wasapi:".into(),
        milliseconds: 50.0,
    });
    let response = CliResponse::failure(
        "fixture",
        CliError::new(
            CliErrorCode::InvalidArgument,
            "Output wasapi: was not found; use output list.",
        ),
    );
    let ctx = Context {
        locale: crate::preferences::Locale::Chinese,
        ..Default::default()
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    write_response(&mut stdout, &mut stderr, &response, false, Some(&command), &ctx);
    let message = String::from_utf8(stderr).unwrap();
    assert!(message.contains("output set-delay --milliseconds 50"), "{message}");
}

#[test]
fn cli_ux_unknown_zone_output_suggests_interactive_selection() {
    use lianyin_local_ipc::contract::ZoneCommand;
    let ctx = Context {
        locale: crate::preferences::Locale::Chinese,
        ..Default::default()
    };
    let response = CliResponse::failure(
        "fixture",
        CliError::new(CliErrorCode::BackendError, "Unknown or reserved device id: wasapi:"),
    );
    for (command, expected) in [
        (
            ZoneCommand::Create {
                name: "Room".into(),
                device_ids: vec!["wasapi:".into()],
            },
            "zone create Room",
        ),
        (
            ZoneCommand::AddOutput {
                allow_provider_view: false,
                zone: "Room".into(),
                device_id: "wasapi:".into(),
            },
            "zone add-output Room",
        ),
    ] {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        write_response(
            &mut stdout,
            &mut stderr,
            &response,
            false,
            Some(&CliCommand::Zone(command)),
            &ctx,
        );
        let hint = String::from_utf8(stderr).unwrap();
        assert!(hint.contains(expected), "{hint}");
    }
}

#[test]
fn cli_ux_zone_remove_invalid_id_suggests_selection() {
    use lianyin_local_ipc::contract::ZoneCommand;
    let command = CliCommand::Zone(ZoneCommand::RemoveOutput {
        zone: "Living room".into(),
        device_id: "wasapi:".into(),
    });
    let response = CliResponse::failure(
        "fixture",
        CliError::new(
            CliErrorCode::InvalidArgument,
            "Output is not in this region; select an output or quote the complete output ID.",
        ),
    );
    let ctx = Context {
        locale: crate::preferences::Locale::Chinese,
        ..Default::default()
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    write_response(&mut stdout, &mut stderr, &response, false, Some(&command), &ctx);
    let hint = String::from_utf8(stderr).unwrap();
    assert!(hint.contains("选择输出"), "{hint}");
    assert!(hint.contains("zone remove-output 'Living room'"), "{hint}");
    assert!(stdout.is_empty());
    let missing_region = CliResponse::failure(
        "fixture",
        CliError::new(
            CliErrorCode::InvalidArgument,
            "Region Living room was not found; use zone list.",
        ),
    );
    let mut stderr = Vec::new();
    write_response(&mut stdout, &mut stderr, &missing_region, false, Some(&command), &ctx);
    let hint = String::from_utf8(stderr).unwrap();
    assert!(hint.contains("zone list"), "{hint}");
    assert!(!hint.contains("zone remove-output"), "{hint}");
}

#[test]
fn cli_ux_status_leads_with_region_and_readable_progress() {
    use lianyin_local_ipc::contract::PlaybackCommand;
    use lianyin_share::structs::player_state::{
        PlaybackPosition, PlaybackState, PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
    };
    let target = lianyin_share::structs::zone_control::ZoneTarget {
        zone_id: "zone-a".into(),
        host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap(),
    };
    let output = rendered(
        &CliCommand::Playback(PlaybackCommand::Status { zone: None, host: None }),
        json!({
            "authority": ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(target.host_endpoint_id),
                authority: ZoneControlAuthorityState::Active { target },
                ..Default::default()
            },
            "name": "Living room", "zone_id": "zone-a",
            "player": PlayerState {
                title: Some("Song".into()), artist: Some("Artist".into()),
                playback_state: Some(PlaybackState::Playing),
                playback_position: Some(PlaybackPosition { current_ms: 83000, total_ms: 245000, ..Default::default() }),
                volume: Some(0.125), ..Default::default()
            },
        }),
    );
    assert!(output.starts_with("Living room · playing\n"), "{output}");
    assert!(output.contains("01:23 / 04:05"), "{output}");
    assert!(!output.contains("zone-a"), "{output}");
}

#[test]
fn cli_ux_control_receipt_identifies_actual_region() {
    let output = rendered(
        &CliCommand::Playback(PlaybackCommand::Pause { zone: None, host: None }),
        json!(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
            zone_id: "zone-a".into()
        }),
    );
    assert!(output.contains("zone-a"), "{output}");
    let mut ctx = Context::default();
    ctx.region_names.insert("zone-a".into(), "Living room".into());
    let named = rendered_in(
        &CliCommand::Playback(PlaybackCommand::Pause { zone: None, host: None }),
        json!(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
            zone_id: "zone-a".into()
        }),
        &ctx,
    );
    assert!(named.contains("Living room"), "{named}");

    let loop_command = CliCommand::Playback(PlaybackCommand::Loop {
        mode: lianyin_share::structs::player_state::PlaybackLoopMode::RepeatOne,
        zone: None,
        host: None,
    });
    let handled = rendered_in(
        &loop_command,
        json!(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
            zone_id: "zone-a".into()
        }),
        &ctx,
    );
    assert_eq!(handled, named);

    use lianyin_share::structs::zone_control::{
        ZoneCommandDomain, ZoneCommandReceipt, ZoneInputSession, ZoneOperationId, ZoneTarget,
    };
    let host = "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0";
    let accepted = rendered(
        &loop_command,
        json!(lianyin_share::structs::invoke::PlaybackReceipt::Accepted {
            source_sharing: None,
            target: ZoneTarget {
                zone_id: "zone-a".into(),
                host_endpoint_id: host.parse().unwrap(),
            },
            receipt: ZoneCommandReceipt {
                operation_id: ZoneOperationId {
                    session: ZoneInputSession {
                        host_runtime_epoch: uuid::Uuid::from_u128(10),
                        membership_id: uuid::Uuid::from_u128(11),
                        session_id: uuid::Uuid::from_u128(12),
                    },
                    domain: ZoneCommandDomain::Parameter,
                    sequence: 1,
                },
                input_id: 23,
            },
        }),
    );
    assert_eq!(accepted, format!("Accepted · zone-a\nHost: {host}\n"));
}

#[test]
fn cli_ux_playback_status_distinguishes_same_named_regions() {
    let ctx = Context::default();
    let data = json!({
        "name": "Room", "zone_id": "room-a", "name_ambiguous": true,
        "player": lianyin_share::structs::player_state::PlayerState::default(),
    });
    let mut out = Vec::new();
    write_playback_status(&mut out, &data, &ctx).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("Room (room-a)"));
}

#[test]
fn cli_ux_region_list_displays_output_names_and_unknown_ids() {
    use lianyin_local_ipc::contract::{CollectionPage, ZoneCommand};
    use lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot;
    let mut ctx = Context::default();
    ctx.output_names
        .insert("speaker-a".into(), "Living room speaker".into());
    let output = rendered_in(
        &CliCommand::Zone(ZoneCommand::List(CollectionPage {
            cursor: None,
            limit: 50,
        })),
        json!({
            "authority": ZoneControlAuthoritySnapshot::default(),
            "items": [{"id":"room", "name":"Room", "devices":["speaker-a", "missing-output"]}],
            "has_more": false
        }),
        &ctx,
    );
    assert!(output.contains("Living room speaker"), "{output}");
    assert!(output.contains("missing-output"), "{output}");
}

#[test]
fn cli_ux_detailed_status_distinguishes_audio_path_and_excluded_outputs() {
    use lianyin_share::structs::player_state::{
        ExcludedDeviceInfo, ExclusionReason, OutputFeedback, PlayerState, PreciseSyncFailure, ZoneSyncSnapshot,
    };
    let mut snapshot = ZoneSyncSnapshot {
        execution_active: true,
        participants: vec!["speaker-a".into()],
        excluded_devices: vec![
            ExcludedDeviceInfo {
                device_id: "speaker-b".into(),
                reason: ExclusionReason::Unavailable,
                feedback: Some(OutputFeedback::HeadphonesDisconnected),
                resume_version: None,
            },
            ExcludedDeviceInfo::new("speaker-c".into(), ExclusionReason::PermissionRevoked),
        ],
        ..Default::default()
    };
    let mut data = json!({"player": PlayerState::default(), "sync": snapshot});
    data["sync"]["audio_path"] = json!({
        "execution_id":"00000000-0000-0000-0000-000000000001",
        "source_id":"00000000-0000-0000-0000-000000000002",
        "supply":"pcm", "rate_hz":96000, "channels":2, "mixing":false,
        "outputs":[{"device_id":"speaker-a\r","device_format":{
            "rate_hz":48000,"channels":2,"sample_format":"i16\u{1b}\n","resampled":true,"channel_conversion":false
        }}]
    });
    let command = CliCommand::Playback(PlaybackCommand::Status { zone: None, host: None });
    let ctx = Context {
        details: true,
        ..Default::default()
    };
    let output = rendered_in(&command, data, &ctx);
    assert!(
        output
            .lines()
            .any(|line| line.contains("speaker-b") && line.contains("headphones disconnected")),
        "{output}"
    );
    assert!(
        output
            .lines()
            .any(|line| line.contains("speaker-c") && line.contains("permission revoked")),
        "{output}"
    );
    assert!(output.contains("Audio path: PCM · 96000 Hz"), "{output}");
    assert!(
        output.contains("speaker-a · i16 · 48000 Hz · 2 ch · resampled"),
        "{output}"
    );

    snapshot.sync_failure = Some(PreciseSyncFailure::TeardownUnproven);
    snapshot.excluded_devices[1].feedback = Some(OutputFeedback::Recovering);
    let failed = rendered_in(
        &command,
        json!({"player": PlayerState::default(), "sync": snapshot}),
        &ctx,
    );
    assert!(failed.contains("output shutdown unconfirmed"), "{failed}");
    assert!(
        failed.contains("headphones disconnected, permission revoked"),
        "{failed}"
    );
    assert!(failed.contains("Excluded: speaker-c · permission revoked"), "{failed}");
}

#[test]
fn cli_playback_volume_uses_the_gui_percentage_scale() {
    use clap::Parser;
    use lianyin_local_ipc::contract::PlaybackCommand;
    use lianyin_share::structs::player_state::{PlayerState, ZoneControlAuthoritySnapshot};

    let args = crate::Cli::try_parse_from(["lianyinctl", "playback", "volume", "50"]).unwrap();
    let command = crate::to_contract(args.group, crate::preferences::Locale::English, false).unwrap();
    let CliCommand::Playback(PlaybackCommand::Volume { volume, zone, .. }) = command else {
        panic!("expected volume command");
    };
    assert_eq!(volume, 0.125);
    assert_eq!(zone, None);

    let args = crate::Cli::try_parse_from([
        "lianyinctl",
        "playback",
        "volume",
        "50",
        "--zone",
        "Room",
        "--output",
        "Desk",
    ])
    .unwrap();
    let command = crate::to_contract(args.group, crate::preferences::Locale::English, false).unwrap();
    assert!(matches!(
        command,
        CliCommand::Playback(PlaybackCommand::Volume { volume, zone: Some(zone), output: Some(output), .. })
            if volume == 0.125 && zone == "Room" && output == "Desk"
    ));

    let host = iroh::SecretKey::generate().public();
    let host_text = host.to_string();
    for action in ["resume", "pause", "stop"] {
        assert!(crate::Cli::try_parse_from(["lianyinctl", action, "--host", &host_text]).is_err());
        let args =
            crate::Cli::try_parse_from(["lianyinctl", action, "--zone", "same-id", "--host", &host_text]).unwrap();
        let command = crate::to_contract(args.group, crate::preferences::Locale::English, false).unwrap();
        let value = serde_json::to_value(command).unwrap();
        assert_eq!(value["playback"][action]["host"], json!(host));
        assert_eq!(value["playback"][action]["zone"], "same-id");
    }
    let pause: PlaybackCommand = serde_json::from_value(json!({"pause":{}})).unwrap();
    assert_eq!(pause, PlaybackCommand::Pause { zone: None, host: None });

    let output = rendered(
        &CliCommand::Playback(PlaybackCommand::Status { zone: None, host: None }),
        json!({
            "authority": ZoneControlAuthoritySnapshot::default(),
            "player": PlayerState { volume: Some(0.125), ..Default::default() },
        }),
    );
    assert!(output.contains("Volume: 50%"), "{output}");
}

#[test]
fn account_summary_uses_the_managers_next_action() {
    use lianyin_local_ipc::contract::CommercialCommand;
    let signed_out = rendered(
        &CliCommand::Commercial(CommercialCommand::Status),
        json!({
            "session": "signed_out", "access": "local_only", "tier": "none", "trial_expires_at": null,
            "current_device_enabled": false, "device_quota": null,
            "online_required_for_account_actions": false, "has_local_account_scope": false, "primary_action": "sign_in"
        }),
    );
    assert!(
        signed_out.contains("node discover") && signed_out.contains("account activate --via"),
        "{signed_out}"
    );
    assert!(!signed_out.contains("account login"));
    let output = rendered(
        &CliCommand::Commercial(CommercialCommand::Status),
        json!({
            "session": "signed_in", "access": "available_to_enable", "tier": "founder", "trial_expires_at": null,
            "current_device_enabled": false, "device_quota": {"active": 2, "limit": 3},
            "online_required_for_account_actions": true, "has_local_account_scope": true, "primary_action": "enable_current"
        }),
    );
    assert!(output.contains("account activate"), "{output}");
    assert!(output.contains("Device slots: 2 / 3"), "{output}");
    assert!(!output.contains("account login"), "{output}");
    let full = rendered(
        &CliCommand::Commercial(CommercialCommand::Status),
        json!({
            "session": "signed_in", "access": "available_to_enable", "tier": "founder", "trial_expires_at": null,
            "current_device_enabled": false, "device_quota": {"active": 3, "limit": 3},
            "online_required_for_account_actions": true, "has_local_account_scope": true, "primary_action": "none"
        }),
    );
    assert!(full.contains("account link devices"), "{full}");
    assert!(!full.contains("account activate"), "{full}");
}

#[test]
fn pending_pair_response_keeps_leading_zero_and_provides_the_scoped_next_command() {
    use lianyin_local_ipc::contract::{AccessCommand, CollectionPage};
    for (status, confirmed, action) in [("CompareCodes", false, "confirm"), ("WaitingForPeer", true, "continue")] {
        let output = rendered_in(
            &CliCommand::Access(AccessCommand::Pending(CollectionPage {
                cursor: None,
                limit: 50,
            })),
            json!({
            "requests": [{"request_id":"00000000-0000-0000-0000-000000000001", "endpoint_id":"peer", "counterparty_display":"Resolving", "message":null, "elapsed_secs":1,
                "kind":{"PairingResponder":{"comparison":{"code":"024164","status":status,"locally_confirmed":confirmed},"pairing_session_id":"00000000-0000-0000-0000-000000000002"}}}],
            "has_more":false, "next_cursor":null
            }),
            &Context {
                program: Some("ctl".into()),
                data_dir: Some("/tmp/music profile".into()),
                ..Context::default()
            },
        );
        assert!(output.contains("024 164"), "{output}");
        assert!(output.contains(&format!("ctl --data-dir '/tmp/music profile' pair {action} --endpoint-id peer --request-id 00000000-0000-0000-0000-000000000001 --session-id 00000000-0000-0000-0000-000000000002")), "{output}");
        assert!(!confirmed || !output.contains("pair confirm"), "{output}");
    }
}

#[test]
fn cli_ux_setup_status_guides_initialization_or_existing_settings() {
    let output = rendered(
        &CliCommand::Setup(SetupCommand::Status),
        json!({
            "display_name": "Music NAS", "sharing_enabled": false,
            "setup_state": {}, "permissions": [{
                "kind":"storage", "required":true, "user_intent":"allow",
                "platform_status":"not_required", "effective_status":"satisfied",
                "setup_session_id":"fixture", "request_generation":0,
                "pending_android_request_id":null, "last_error":null
            }]
        }),
    );
    assert!(
        output.contains("setup set-permission --kind local-network --allow true"),
        "{output}"
    );
    assert!(
        output.contains("setup set-permission --kind media-notifications --allow true"),
        "{output}"
    );
    assert!(!output.contains("setup set-permission --kind storage"), "{output}");
    assert!(output.contains("setup complete --accept-license"), "{output}");

    let output = rendered(&CliCommand::Setup(SetupCommand::Status), json!({"completed": true}));
    assert!(output.contains("Setup complete"), "{output}");
    assert!(output.contains("settings status"), "{output}");
    assert!(!output.contains("setup complete"), "{output}");
    assert!(!output.contains("setup set-permission"), "{output}");
    assert!(!output.contains("setup terms"), "{output}");
}

#[test]
fn cli_release_storage_reports_three_modes_instead_of_only_the_legacy_switch() {
    use lianyin_local_ipc::contract::StorageCommand;
    let command = CliCommand::Storage(StorageCommand::Status);
    let direct = rendered(&command, json!({"audio_retention":"direct", "solidify":false}));
    let cached = rendered(&command, json!({"audio_retention":"cache", "solidify":false}));
    let saved = rendered(
        &CliCommand::Storage(StorageCommand::Retention {
            retention: lianyin_share::structs::settings::AudioRetention::Save,
        }),
        json!({"audio_retention":"save", "main_shared":true}),
    );
    assert!(saved.contains("shared with the main library"), "{saved}");
    assert!(direct.contains("Read directly"), "{direct}");
    assert!(cached.contains("Cache"), "{cached}");
}

#[test]
fn cli_ux_added_library_leads_directly_to_its_scan() {
    let output = rendered(
        &CliCommand::Library(LibraryCommand::Add {
            network_mount: false,
            path: "/music".into(),
        }),
        json!({"library_id":"my-library", "initial_scan":"Started", "message":"created"}),
    );
    assert!(
        output.contains("lianyinctl library scan-wait --library-id my-library"),
        "{output}"
    );
}

#[test]
fn cli_ux_search_next_page_keeps_query_and_limit() {
    let output = rendered(
        &CliCommand::Library(LibraryCommand::Search {
            library_id: Some("my-library".into()),
            keyword: "Blue Moon".into(),
            offset: 0,
            limit: 10,
        }),
        json!({"items":[], "total":20, "has_more":true, "next_offset":10}),
    );
    assert!(
        output
            .contains("lianyinctl library search --library-id my-library --keyword 'Blue Moon' --limit 10 --offset 10"),
        "{output}"
    );
}

#[test]
fn cli_release_human_lifecycle_distinguishes_submission_from_readiness() {
    use lianyin_share::structs::lifecycle::{
        BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError, BlockingStartupErrorKind, StartupRecoveryAction,
    };
    let output = rendered(
        &CliCommand::Setup(SetupCommand::Complete {
            accepted_license_version: None,
        }),
        json!({"activation_submitted": true}),
    );
    assert!(output.contains("Setup saved"), "{output}");
    assert!(output.contains("lianyinctl service status"));
    let failure = BlockingStartupError {
        origin: BlockingErrorOrigin::ProcessStartup,
        stage: BlockingErrorStage::StorageOpen,
        kind: BlockingStartupErrorKind::StorageOpenFailed,
        technical_message: "fixture storage unavailable".into(),
        recovery_actions: vec![StartupRecoveryAction::Exit],
    };
    let output = rendered(
        &CliCommand::Service(ServiceCommand::Status),
        json!({"phase": "startup_failed", "running": true, "ready": false,
            "failure": failure,
            "next_action": "Correct the storage path and restart the backend."}),
    );
    assert!(output.contains("Service: startup_failed"), "{output}");
    assert!(output.contains("fixture storage unavailable"));
    assert!(output.contains("service stop"));
}

#[test]
fn cli_ux_startup_recovery_shows_an_executable_port_command() {
    let status = json!({"phase":"startup_failed", "recovery_available":true,
        "failure":{"technical_message":"port occupied", "recovery_actions":["EditPort", "Retry", "Exit"]}});
    let output = rendered_in(
        &CliCommand::Service(ServiceCommand::Status),
        status,
        &Context {
            program: Some("ctl".into()),
            data_dir: Some("/tmp/music profile".into()),
            ..Context::default()
        },
    );
    assert!(
        output.contains("ctl --data-dir '/tmp/music profile' service retry --port auto"),
        "{output}"
    );
    assert!(!output.contains("service stop"));
    let recovered = rendered(
        &CliCommand::Service(ServiceCommand::Retry {
            port: Some("42001".parse().unwrap()),
        }),
        json!({"phase":"ready"}),
    );
    assert!(recovered.contains("Service: ready"));
}

#[test]
fn cli_release_human_add_preserves_committed_target_when_scan_did_not_start() {
    let output = rendered(
        &CliCommand::Library(LibraryCommand::Add {
            network_mount: false,
            path: "/fixture".into(),
        }),
        json!({"library_id": "local-root", "initial_scan": "StartFailed", "message": "created"}),
    );
    assert!(output.contains("Library created: local-root"), "{output}");
    assert!(output.contains("Scan did not start"));
    assert!(output.contains("lianyinctl library scan --library-id local-root"));
    assert!(!output.contains("library add"));
}

#[test]
fn cli_release_human_local_scan_reports_enumeration_failure_after_content_settles() {
    use lianyin_share::structs::library::{
        RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanOrigin, RootScanPhase, RootScanStatus,
    };
    let snapshot = RootLibraryScrapeStatsSnapshot {
        root_library_id: "local-root".into(),
        can_manual_scan: true,
        ..Default::default()
    };
    let status = RootScanStatus {
        snapshot: snapshot.clone(),
        activity: Some(RootScanActivity {
            activity_id: "scan-a".into(),
            origin: RootScanOrigin::AcceptedScan,
            phase: RootScanPhase::Finished,
            scan_failure: Some("directory enumeration failed".into()),
            scan_stopped: false,
            result: Some(snapshot),
        }),
    };
    let output = rendered(
        &CliCommand::Library(LibraryCommand::ScanStatus {
            library_id: Some("local-root".into()),
            cursor: None,
            limit: 50,
        }),
        serde_json::to_value(status).unwrap(),
    );
    assert!(output.contains("Activity scan-a: Finished"), "{output}");
    assert!(output.contains("Scan failed: directory enumeration failed"), "{output}");
    assert!(
        output.contains("Library content when finished: 0 total, 0 completed, 0 failed"),
        "{output}"
    );
}

fn update_view(phase: CatalogUpdatePhase) -> CatalogUpdateView {
    CatalogUpdateView {
        operation_id: "operation-a".into(),
        request_id: "request-a".into(),
        target: CatalogUpdateTarget::Library("local-root".into()),
        display_name: "Fixture".into(),
        source: CatalogUpdateSource::External {
            library_id: "local-root".into(),
        },
        revision: 7,
        phase,
        counts: CatalogUpdateCounts::default(),
        enumeration_complete: true,
        failure: None,
        differences: vec![],
        failed_scopes: vec![],
    }
}

#[test]
fn cli_release_human_update_shows_comparison_partial_failure_and_explicit_stop() {
    let mut view = update_view(CatalogUpdatePhase::Reviewing);
    let mut current = CatalogMetadata::default();
    current.meta.title = "Local title".into();
    let mut incoming = current.clone();
    incoming.meta.title = "Source title".into();
    view.differences.push(CatalogMetadataDifference {
        music_id: uuid::Uuid::from_u128(1).into(),
        remote_music_id: uuid::Uuid::from_u128(2).into(),
        current,
        incoming,
        known_empty_groups: vec![],
        groups: vec![CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: true,
        }],
    });
    let mut data = serde_json::to_value(&view).unwrap();
    data["differences_count"] = json!(1);
    data["has_more"] = json!(false);
    data["next_cursor"] = Value::Null;
    let output = rendered(
        &CliCommand::Update(UpdateCommand::Diff {
            target: view.target.clone(),
            cursor: None,
            limit: 50,
        }),
        data,
    );
    assert!(output.contains("Awaiting a decision"), "{output}");
    assert!(output.contains("Current: [\"Local title\"]"));
    assert!(output.contains("Source: [\"Source title\"]"));
    assert!(output.contains("protected"));
    assert!(output.contains("--operation-id operation-a --revision 7 --choice"));

    view.phase = CatalogUpdatePhase::Finished;
    view.differences.clear();
    view.counts.failed = 2;
    view.enumeration_complete = false;
    let mut data = serde_json::to_value(&view).unwrap();
    data["differences_count"] = json!(0);
    let output = rendered(
        &CliCommand::Update(UpdateCommand::Status {
            target: view.target.clone(),
        }),
        data,
    );
    assert!(output.contains("Finished with partial results"), "{output}");
    assert!(output.contains("lianyinctl update retry --operation-id operation-a"));

    view.phase = CatalogUpdatePhase::Aborted;
    view.failure = Some(CatalogUpdateFailure::Cancelled);
    let mut data = serde_json::to_value(&view).unwrap();
    data["differences_count"] = json!(0);
    let output = rendered(
        &CliCommand::Update(UpdateCommand::Stop {
            operation_id: "operation-a".into(),
        }),
        data,
    );
    assert!(output.contains("Stopped"), "{output}");
    assert!(
        !output.contains("retry --operation-id"),
        "an explicit stop is not a failed-work retry"
    );
}

#[test]
fn cli_release_human_pages_show_scope_and_exact_continuation_without_full_records() {
    use lianyin_share::structs::{
        invoke::GetLibraryMusicsReturn,
        music::MusicMeta,
        query::{MusicCursor, PaginatedMusics},
        resource::DirectResourceFact,
    };
    let id = uuid::Uuid::from_u128(1).into();
    let page: GetLibraryMusicsReturn = PaginatedMusics {
        items: vec![MusicMeta {
            id,
            title: "标题".into(),
            artist: "Artist".into(),
            resource_facts: vec![DirectResourceFact {
                issuer: "owner-a".into(),
                scope: uuid::Uuid::from_u128(1).into(),
                revision: 1,
                permanent_count: 2,
                single: None,
            }],
            ..Default::default()
        }],
        total: 20,
        display_total: Some(20),
        has_more: true,
        next_cursor: Some(MusicCursor {
            member_id: None,
            sort_value: "标题".into(),
            id: uuid::Uuid::from_u128(1).into(),
        }),
    };
    for search in [true, false] {
        let command = CliCommand::Library(if search {
            LibraryCommand::Search {
                library_id: Some("local-root".into()),
                keyword: "Title".into(),
                offset: 0,
                limit: 50,
            }
        } else {
            LibraryCommand::Tracks {
                library_id: Some("local-root".into()),
                cursor: None,
                limit: 50,
            }
        });
        let mut data = serde_json::to_value(&page).unwrap();
        data["library_id"] = json!("local-root");
        if search {
            data["next_offset"] = json!(1);
            data["next_cursor"] = Value::Null;
        }
        let output = rendered(&command, data);
        assert!(output.contains("Scope: local-root"), "{output}");
        assert!(
            output.contains("00000000-0000-0000-0000-000000000001")
                && output.contains("标题")
                && output.contains("Artist")
        );
        assert!(!output.contains("resource_facts"));
        if search {
            assert!(output.contains("--offset 1"));
        } else {
            let cursor: Value = crate::args::parse_page_cursor(output.split_whitespace().last().unwrap()).unwrap();
            assert_eq!(
                cursor,
                json!({"sort_value":"标题", "id":"00000000-0000-0000-0000-000000000001"})
            );
        }
        assert!(!output.contains("\"private\""));
        assert!(!output.contains("playable"));
    }
}

#[test]
fn cli_release_output_writes_json_envelope_and_unknown_result_recovery_to_separate_streams() {
    let command = CliCommand::Library(LibraryCommand::Add {
        network_mount: false,
        path: "/fixture".into(),
    });
    let response = CliResponse::failure(
        "request-a",
        CliError::new(CliErrorCode::Indeterminate, "connection lost"),
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let success = CliResponse::success(
        "request-success",
        json!({"library_id": "local-root", "initial_scan": "Started", "message":"created"}),
    );
    assert_eq!(
        write_response(
            &mut stdout,
            &mut stderr,
            &success,
            true,
            Some(&command),
            &Context::default()
        ),
        0
    );
    assert_eq!(serde_json::from_slice::<CliResponse>(&stdout).unwrap(), success);
    assert_eq!(stdout.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert!(stderr.is_empty());
    stdout.clear();
    assert_eq!(
        write_response(
            &mut stdout,
            &mut stderr,
            &response,
            true,
            Some(&command),
            &Context::default()
        ),
        3
    );
    assert_eq!(serde_json::from_slice::<CliResponse>(&stdout).unwrap(), response);
    assert_eq!(stdout.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert!(stderr.is_empty());
    stdout.clear();
    assert_eq!(
        write_response(
            &mut stdout,
            &mut stderr,
            &response,
            false,
            Some(&command),
            &Context::default()
        ),
        3
    );
    assert!(stdout.is_empty());
    let output = String::from_utf8(stderr).unwrap();
    assert!(output.contains("connection lost"));
    assert!(output.contains("Check the current state"), "{output}");
    assert!(output.contains("lianyinctl library list"));
}

#[test]
fn cli_release_human_source_and_subscription_pages_keep_scope_cursor_and_peer_failures() {
    use lianyin_local_ipc::contract::{CollectionPage, SourceCommand, SubscriptionCommand};
    use lianyin_share::structs::external_source::{BrowseExternalSourceReturn, ExternalSourceScope};
    let command = CliCommand::Source(SourceCommand::Browse {
        source_id: "source-a".into(),
        path: Some("/音 乐/".into()),
        page: CollectionPage {
            cursor: None,
            limit: 50,
        },
    });
    let scope = BrowseExternalSourceReturn {
        bound_scope_ids: Default::default(),
        current_path: "/音 乐/".into(),
        parent_path: Some("/".into()),
        entries: vec![ExternalSourceScope {
            id: "/音 乐/Album/".into(),
            name: "Album".into(),
        }],
    };
    let mut data = serde_json::to_value(scope).unwrap();
    data["source_id"] = json!("source-a");
    data["has_more"] = json!(true);
    data["next_cursor"] = json!("/音 乐/Album/");
    let output = rendered(&command, data);
    assert!(output.contains("Connection: source-a") && output.contains("Current path: /音 乐/"));
    assert!(
        output.contains("source browse --source-id source-a --path '/音 乐/' --limit 50 --cursor '/音 乐/Album/'"),
        "{output}"
    );
    let command = CliCommand::Subscription(SubscriptionCommand::Browse {
        endpoint_id: None,
        parent_id: None,
        page: CollectionPage {
            cursor: None,
            limit: 50,
        },
    });
    let output = rendered(
        &command,
        json!({"items":[
        {"endpoint_id":"empty-peer", "display_name":"Empty", "status":"empty"},
        {"endpoint_id":"failed-peer", "display_name":"Offline", "status":"failed", "error":"Unavailable"}
    ], "partial":true, "has_more":false, "next_cursor":null}),
    );
    assert!(
        output.contains("Partial results") && output.contains("empty-peer") && output.contains("No shared libraries")
    );
    assert!(output.contains("failed-peer") && output.contains("Read failed: Unavailable"));
}

#[cfg(feature = "desktop-audio-routing")]
#[test]
fn cli_capture_shows_why_the_selected_zone_is_waiting() {
    use lianyin_local_ipc::contract::SettingsCommand;
    let command = CliCommand::Settings(SettingsCommand::Capture {
        enabled: None,
        zone: None,
    });
    let mut ctx = Context::default();
    ctx.region_names.insert("zone-a".into(), "Living room".into());
    let result = rendered_in(
        &command,
        json!({
            "source": {
                "id": lianyin_share::structs::audio_input::LOCAL_CAPTURE_SOURCE_ID,
                "name": "System audio", "location": {"kind": "local_capture", "enabled": true},
                "default_zone_id": "zone-a", "published": false
            },
            "status": "waiting_for_zone"
        }),
        &ctx,
    );
    assert!(result.contains("Waiting") && result.contains("Living room"), "{result}");
}

#[test]
fn cli_release_human_sharing_preserves_runtime_and_restart_requirement() {
    use lianyin_local_ipc::contract::SettingsCommand;
    let sharing = lianyin_share::structs::invoke::NetworkServicesSettingsStatus::new(
        &lianyin_share::structs::settings::BackendSettings {
            network_services_enabled: true,
            ..Default::default()
        },
        lianyin_share::structs::lifecycle::NetworkStatus::Disabled,
        None,
    );
    let output = rendered(
        &CliCommand::Settings(SettingsCommand::SetSharing { enabled: true }),
        json!({"updated":true, "sharing": sharing}),
    );
    let active = rendered(
        &CliCommand::Settings(lianyin_local_ipc::contract::SettingsCommand::Status),
        json!({"fixed_listen_port":null, "sharing":{"runtime":{"Running":{"port":43210}}}}),
    );
    assert!(
        active.contains("Listen port: Automatic") && active.contains("Active port: 43210"),
        "{active}"
    );
    assert!(output.contains("Sharing preference: yes") && output.contains("Sharing runtime: Disabled"));
    assert!(output.contains("Restart the backend") && output.contains("lianyinctl settings status"));
}

#[test]
fn cli_release_unknown_result_recovery_reads_the_affected_owner() {
    use lianyin_local_ipc::contract::SourceCommand;
    for (command, next) in [
        (
            CliCommand::Library(LibraryCommand::ScanStop {
                library_id: "fixture-root".into(),
                activity_id: "fixture-activity".into(),
            }),
            "lianyinctl library scan-wait --library-id fixture-root --activity-id fixture-activity",
        ),
        (
            CliCommand::Setup(SetupCommand::SetName { name: "Fixture".into() }),
            "lianyinctl setup status",
        ),
        (
            CliCommand::Service(ServiceCommand::LogLevel {
                level: Some(lianyin_logging::LogLevel::Debug),
            }),
            "lianyinctl service log-level",
        ),
        (
            CliCommand::Setup(SetupCommand::Complete {
                accepted_license_version: None,
            }),
            "lianyinctl service status",
        ),
        (CliCommand::Service(ServiceCommand::Stop), "lianyinctl service status"),
        (
            CliCommand::Library(LibraryCommand::SetShared {
                library_id: "child-library".into(),
                enabled: true,
            }),
            "lianyinctl library list --id child-library",
        ),
        (
            CliCommand::Source(SourceCommand::UpdateAuth(
                lianyin_share::structs::external_source::UpdateExternalSourceAuthInvoke {
                    source_id: "source-a".into(),
                    password: "unused-fixture-value".into(),
                },
            )),
            "lianyinctl source browse --source-id source-a",
        ),
    ] {
        let response = CliResponse::failure("request-a", CliError::new(CliErrorCode::Indeterminate, "reply lost"));
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        assert_eq!(
            write_response(
                &mut stdout,
                &mut stderr,
                &response,
                false,
                Some(&command),
                &Context::default()
            ),
            3
        );
        assert!(stdout.is_empty());
        let output = String::from_utf8(stderr).unwrap();
        assert!(output.contains(next), "{output}");
        assert!(output.contains("reply lost") && output.contains("Check the current state"));
    }

    // A remote queue receipt captures the affected owner even if the command
    // used the client's default target, which may already have changed.
    use lianyin_local_ipc::contract::CliErrorDetails;
    use lianyin_share::structs::zone_control::{ZoneEditInputFailure, ZoneQueueRef, ZoneTarget};
    let host: iroh::EndpointId = "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
        .parse()
        .unwrap();
    let response = CliResponse::failure(
        "queue-edit",
        CliError::new(CliErrorCode::Indeterminate, "reply lost").with_details(CliErrorDetails::ZoneQueueEdit {
            queue: ZoneQueueRef {
                target: ZoneTarget {
                    host_endpoint_id: host,
                    zone_id: "remote-room".into(),
                },
                queue_id: "shared-queue".into(),
            },
            operation_id: None,
            failure: ZoneEditInputFailure::Unconfirmed("reply lost".into()),
        }),
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        write_response(&mut stdout, &mut stderr, &response, false, None, &Context::default()),
        3
    );
    assert!(stdout.is_empty());
    let output = String::from_utf8(stderr).unwrap();
    assert!(
        output.contains(&format!("queue tracks shared-queue --zone remote-room --host {host}")),
        "{output}"
    );
    let response = CliResponse::failure(
        "workspace-edit",
        CliError::new(CliErrorCode::Indeterminate, "reply lost").with_details(CliErrorDetails::ZoneWorkspaceEdit {
            target: ZoneTarget {
                host_endpoint_id: host,
                zone_id: "remote-room".into(),
            },
            operation_id: None,
            failure: ZoneEditInputFailure::Unconfirmed("reply lost".into()),
        }),
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        write_response(&mut stdout, &mut stderr, &response, false, None, &Context::default()),
        3
    );
    assert!(stdout.is_empty());
    let output = String::from_utf8(stderr).unwrap();
    assert!(
        output.contains(&format!("queue list --zone remote-room --host {host}")),
        "{output}"
    );
}

#[test]
fn cli_ux_suggestions_preserve_executable_and_profile() {
    let ctx = Context {
        program: Some("/opt/Music Tools/lianyinctl".into()),
        data_dir: Some("/srv/My Music".into()),
        ..Context::default()
    };
    let output = rendered_in(
        &CliCommand::Library(LibraryCommand::Add {
            network_mount: false,
            path: "/music".into(),
        }),
        json!({"library_id":"local-root", "initial_scan":"Started"}),
        &ctx,
    );
    assert!(
        output.contains(
            "'/opt/Music Tools/lianyinctl' --data-dir '/srv/My Music' library scan-wait --library-id local-root"
        ),
        "{output}"
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let command = CliCommand::Setup(SetupCommand::Complete {
        accepted_license_version: None,
    });
    let response = CliResponse::failure("fixture", CliError::new(CliErrorCode::Indeterminate, "reply lost"));
    assert_eq!(
        write_response(&mut stdout, &mut stderr, &response, false, Some(&command), &ctx),
        3
    );
    assert!(
        String::from_utf8(stderr)
            .unwrap()
            .contains("--data-dir '/srv/My Music' service status")
    );
}

#[test]
fn cli_locale_localizes_status_and_preserves_user_values_and_json() {
    let ctx = Context {
        locale: crate::preferences::Locale::Chinese,
        data_dir: Some("/tmp/Music NAS".into()),
        ..Context::default()
    };
    let status = rendered_in(
        &CliCommand::Service(ServiceCommand::Status),
        json!({"phase":"ready"}),
        &ctx,
    );
    assert_eq!(status.trim(), "服务：已就绪");
    let retry = rendered_in(
        &CliCommand::Service(ServiceCommand::Status),
        json!({"phase":"startup_failed", "recovery_available":true, "failure":{"technical_message":"test failure", "recovery_actions":["Retry"]}}),
        &ctx,
    );
    assert!(retry.contains("重试启动") && retry.contains("service retry"), "{retry}");
    let name = "Name saved: Shared / 音乐";
    let command = CliCommand::Setup(SetupCommand::SetName { name: name.into() });
    let response = CliResponse::success("locale-fixture", json!({"name": name}));
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    assert_eq!(
        write_response(&mut stdout, &mut stderr, &response, false, Some(&command), &ctx),
        0
    );
    assert_eq!(String::from_utf8(stdout).unwrap().trim(), format!("名称已保存：{name}"));
    let mut json_output = Vec::new();
    assert_eq!(
        write_response(&mut json_output, &mut stderr, &response, true, Some(&command), &ctx),
        0
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&json_output).unwrap(),
        serde_json::to_value(response).unwrap()
    );
}

#[test]
fn cli_ux_next_page_round_trips_through_the_cli_parser() {
    use clap::Parser;
    use lianyin_local_ipc::contract::LibraryListScope;
    let command = CliCommand::Library(LibraryCommand::List {
        ids: vec![],
        scope: LibraryListScope::Parent {
            parent_id: "parent-a".into(),
        },
        cursor: None,
        limit: 10,
    });
    let output = rendered_in(
        &command,
        json!({"items":[], "has_more":true,
        "next_cursor":{"name":"Album \"A\"", "id":"child-a"}}),
        &Context {
            details: true,
            ..Default::default()
        },
    );
    let next = output.lines().find_map(|s| s.strip_prefix("Next page: ")).unwrap();
    let words = next.trim_start_matches("& ").split_whitespace();
    let cli = crate::args::Cli::try_parse_from(words).unwrap();
    assert!(cli.details, "next page keeps the detailed view");
    let parsed = crate::args::to_contract(cli.group, crate::preferences::Locale::English, false).unwrap();
    let CliCommand::Library(LibraryCommand::List {
        scope, cursor, limit, ..
    }) = parsed
    else {
        panic!("expected library page");
    };
    assert_eq!(
        scope,
        LibraryListScope::Parent {
            parent_id: "parent-a".into()
        }
    );
    assert_eq!(limit, 10);
    assert_eq!(
        serde_json::to_value(cursor.unwrap()).unwrap(),
        json!({"name":"Album \"A\"", "id":"child-a"})
    );
    // The continuation binds the queried owner even when the first command
    // relied on the current region/selected queue.
    let page_host = "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0";
    for (command, data, expected) in [
        (
            CliCommand::Queue(QueueCommand::Tracks {
                zone: None,
                host: None,
                expected_version: None,
                queue_id: None,
                offset: 0,
                limit: 2,
            }),
            json!({"items": [], "queue_id":"queue-a", "target":{"zone_id":"zone-a","host_endpoint_id":page_host}, "has_more":true, "next_offset":2}),
            CliCommand::Queue(QueueCommand::Tracks {
                zone: Some("zone-a".into()),
                host: Some(page_host.parse().unwrap()),
                expected_version: None,
                queue_id: Some("queue-a".into()),
                offset: 2,
                limit: 2,
            }),
        ),
        (
            CliCommand::Queue(QueueCommand::List {
                host: None,
                zone: None,
                offset: 0,
                limit: 2,
            }),
            json!({"items": [], "zone_id":"zone-a", "target":{"zone_id":"zone-a","host_endpoint_id":page_host}, "has_more":true, "next_offset":2}),
            CliCommand::Queue(QueueCommand::List {
                host: Some(page_host.parse().unwrap()),
                zone: Some("zone-a".into()),
                offset: 2,
                limit: 2,
            }),
        ),
        (
            CliCommand::Playback(PlaybackCommand::CollectionTracks {
                collection_id: "collection-a".into(),
                offset: 0,
                limit: 2,
            }),
            json!({"items": [], "has_more":true, "next_offset":2}),
            CliCommand::Playback(PlaybackCommand::CollectionTracks {
                collection_id: "collection-a".into(),
                offset: 2,
                limit: 2,
            }),
        ),
    ] {
        let output = rendered(&command, data);
        let next = output.lines().find_map(|s| s.strip_prefix("Next page: ")).unwrap();
        let cli = crate::args::Cli::try_parse_from(next.trim_start_matches("& ").split_whitespace()).unwrap();
        let parsed = crate::args::to_contract(cli.group, crate::preferences::Locale::English, false).unwrap();
        assert_eq!(parsed, expected);
    }
}

#[test]
fn cli_ux_zone_pending_output_preserves_request_and_incomplete_usage() {
    use lianyin_local_ipc::contract::{OutputCommand, ZoneCommand};
    use lianyin_share::structs::zone_control::{ZoneJoinRequest, ZoneJoinStatus, ZoneTarget};
    let host = iroh::SecretKey::generate().public();
    use clap::Parser;
    let host_text = host.to_string();
    let parsed =
        crate::args::Cli::try_parse_from(["lianyinctl", "zone", "select", "room", "--host", &host_text]).unwrap();
    assert_eq!(
        crate::args::to_contract(parsed.group, crate::preferences::Locale::English, false).unwrap(),
        CliCommand::Zone(ZoneCommand::Select {
            zone: "room".into(),
            host: Some(host)
        })
    );
    assert!(crate::args::Cli::try_parse_from(["lianyinctl", "zone", "join", "room"]).is_err());
    let allowed = crate::args::Cli::try_parse_from([
        "lianyinctl",
        "zone",
        "add-output",
        "room",
        "speaker",
        "--allow-provider-view",
    ])
    .unwrap();
    let command = crate::args::to_contract(allowed.group, crate::preferences::Locale::English, false).unwrap();
    assert!(matches!(
        &command,
        CliCommand::Zone(ZoneCommand::AddOutput {
            allow_provider_view: true,
            ..
        })
    ));
    let hint = rendered(&command, json!({"status":"provider_view_consent_required"}));
    assert!(hint.contains("--allow-provider-view"), "{hint}");
    let request_id = uuid::Uuid::from_u128(41);
    let request = ZoneJoinRequest {
        invitation: false,
        initial_capabilities: Default::default(),
        request_id,
        target: ZoneTarget {
            host_endpoint_id: host,
            zone_id: "room".into(),
        },
        zone_name: "Room".into(),
        client_endpoint_id: host,
        output: None,
        host_consented: false,
        client_consented: true,
        status: ZoneJoinStatus::AwaitingConsent,
        output_result: None,
    };
    let peer = iroh::SecretKey::generate().public();
    let invite = crate::args::Cli::try_parse_from([
        "lianyinctl",
        "zone",
        "invite",
        "room",
        "--host",
        &host_text,
        "--client",
        &peer.to_string(),
        "--allow",
        "seek",
    ])
    .unwrap();
    let command = crate::args::to_contract(invite.group, crate::preferences::Locale::English, false).unwrap();
    let CliCommand::Zone(ZoneCommand::Invite {
        initial_capabilities, ..
    }) = &command
    else {
        panic!("expected invitation")
    };
    let invitation = ZoneJoinRequest {
        client_endpoint_id: peer,
        invitation: true,
        host_consented: true,
        client_consented: false,
        initial_capabilities: *initial_capabilities,
        ..request.clone()
    };
    let text = rendered(&command, json!(invitation));
    assert!(text.contains("Awaiting invitee") && text.contains("seek"), "{text}");
    let output = rendered(
        &CliCommand::Zone(ZoneCommand::AddOutput {
            allow_provider_view: false,
            zone: "room".into(),
            device_id: "speaker".into(),
        }),
        json!({"status":"pending_approval","request":request}),
    );
    assert!(output.contains(&request_id.to_string()), "{output}");
    assert!(output.contains("join-status") && output.contains("--host"), "{output}");
    assert!(!output.contains("Added") && !output.contains("已添加"), "{output}");
    let usage = rendered(
        &CliCommand::Output(OutputCommand::Usage {
            device_id: "speaker".into(),
        }),
        json!({"zones":[],"unavailable":true}),
    );
    assert!(usage.contains("incomplete"), "{usage}");
}

#[test]
fn cli_ux_zone_members_show_known_names_and_keep_ids_available() {
    use lianyin_local_ipc::contract::ZoneCommand;
    use lianyin_share::structs::{
        player_state::{PlaybackState, ZoneInfo},
        zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneMemberDetails, ZoneTarget},
    };
    let host = iroh::SecretKey::generate().public();
    let known = iroh::SecretKey::generate().public();
    let unknown = iroh::SecretKey::generate().public();
    let target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "room".into(),
    };
    let membership = uuid::Uuid::from_u128(42);
    let details = ZoneMemberDetails {
        target: target.clone(),
        revision: 1,
        info: ZoneInfo {
            id: "room".into(),
            name: "Room".into(),
            playback_state: PlaybackState::Stopped,
            current_track: None,
            volume: 0.5,
            devices: vec!["speaker".into()],
            output_device_names: Default::default(),
            sort_order: 0,
        },
        output_levels: Default::default(),
        output_channels: serde_json::from_value(serde_json::json!({"speaker":{"1":["L","R"],"2":["FC"]}})).unwrap(),
        output_device_names: Default::default(),
        members: vec![
            ZoneClientMembership {
                endpoint_id: known,
                relationship_epoch: 1,
                membership_id: membership,
                capabilities: ZoneCapabilities::default(),
            },
            ZoneClientMembership {
                endpoint_id: unknown,
                relationship_epoch: 1,
                membership_id: uuid::Uuid::from_u128(43),
                capabilities: ZoneCapabilities::default(),
            },
        ],
        joins: vec![],
    };
    let command = CliCommand::Zone(ZoneCommand::Details { target });
    let mut ctx = Context::default();
    ctx.member_names.insert(known.to_string(), "Laptop".into());
    let result = serde_json::to_value(details).unwrap();
    let summary = rendered_in(&command, result.clone(), &ctx);
    assert!(
        summary.contains("speaker") && summary.contains("1 ← L + R") && summary.contains("2 ← FC"),
        "{summary}"
    );
    assert!(summary.contains("Laptop · read only"), "{summary}");
    assert!(!summary.contains(&membership.to_string()), "{summary}");
    assert!(summary.contains(&unknown.to_string()), "{summary}");
    ctx.details = true;
    let expanded = rendered_in(&command, result, &ctx);
    assert!(
        expanded.contains(&known.to_string()) && expanded.contains(&membership.to_string()),
        "{expanded}"
    );
}

#[test]
fn cli_source_sharing_hint_survives_human_and_json_success_and_failure() {
    use lianyin_share::structs::zone_control::ZoneSourceSharingHint;
    let target = lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap(),
        zone_id: "room".into(),
    };
    let hint = ZoneSourceSharingHint {
        target: target.clone(),
        host_name: "Living room".into(),
        missing_permissions: true,
        unshared_music_count: 2,
    };
    let success = CliResponse::success(
        "hint",
        json!({
            "status": "accepted", "target": target,
            "receipt": { "input_id": 7, "operation_id": { "domain": "transport", "sequence": 1,
                "session": { "host_runtime_epoch": uuid::Uuid::nil(), "session_id": uuid::Uuid::nil(), "membership_id": uuid::Uuid::nil() } } },
            "source_sharing": hint,
        }),
    );
    let mut error = CliError::new(CliErrorCode::Indeterminate, "completion unavailable");
    error.source_sharing = Some(hint.clone());
    let failure = CliResponse::failure("hint", error);
    let command = CliCommand::Playback(PlaybackCommand::Resume { zone: None, host: None });
    let ctx = Context::default();
    for response in [success, failure] {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let exit = write_response(&mut out, &mut err, &response, false, Some(&command), &ctx);
        assert_eq!(exit, super::super::response_exit_code(&response));
        let human = String::from_utf8(if response.ok { out } else { err }).unwrap();
        assert!(
            human.contains("Living room")
                && human.contains("2 tracks")
                && human.contains("Network settings")
                && human.contains("Library / Playlists"),
            "{human}"
        );
        let mut out = Vec::new();
        let mut err = Vec::new();
        let json_exit = write_response(&mut out, &mut err, &response, true, Some(&command), &ctx);
        assert_eq!(json_exit, exit);
        assert!(err.is_empty());
        let wire: Value = serde_json::from_slice(&out).unwrap();
        let field = if response.ok { "data" } else { "error" };
        assert_eq!(wire[field]["source_sharing"], json!(hint));
        if !response.ok {
            assert_eq!(wire["error"]["code"], "indeterminate");
        }
    }
}
