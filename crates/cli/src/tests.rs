#[test]
fn cli_ux_common_management_commands_accept_interactive_selection() {
    use super::args::Cli;
    use clap::Parser;
    for args in [
        vec!["lianyinctl", "output", "rename", "--name", "Speaker"],
        vec!["lianyinctl", "output", "set-delay", "--milliseconds", "10"],
        vec!["lianyinctl", "queue", "delete"],
        vec!["lianyinctl", "queue", "rename"],
        vec!["lianyinctl", "queue", "rename", "queue-a", "Music"],
        vec!["lianyinctl", "queue", "save"],
        vec!["lianyinctl", "queue", "save", "queue-a", "Saved queue"],
        vec!["lianyinctl", "queue", "copy", "--to-zone", "Room"],
        vec!["lianyinctl", "output", "claim"],
    ] {
        assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
    }
    let host = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let version = r#"{"baseline_revision":2,"working_order":null}"#;
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "queue",
        "save",
        "queue-a",
        "Saved queue",
        "--zone",
        "room-a",
        "--host",
        host,
        "--expected-version",
        version,
    ])
    .expect("explicit remote save accepts a captured read version");
    let Some(Group::Queue(args)) = &cli.group else {
        panic!("queue arguments")
    };
    assert!(!args.needs_selection(), "explicit save does not require a picker");
    let command = super::args::to_contract(cli.group, super::preferences::Locale::English, false).unwrap();
    assert!(matches!(
        command,
        CliCommand::Queue(lianyin_local_ipc::contract::QueueCommand::Save { .. })
    ));
    assert!(Cli::try_parse_from(["lianyinctl", "queue", "save", "--host", host]).is_err());
    assert!(Cli::try_parse_from(["lianyinctl", "queue", "save", "--expected-version", "not-a-version"]).is_err());
    let cli = Cli::try_parse_from(["lianyinctl", "--json", "output", "claim"]).unwrap();
    assert!(super::args::to_contract(cli.group, super::preferences::Locale::English, false).is_err());
}
#[test]
fn cli_connect_flow_accepts_discovery_and_overview_without_changing_explicit_pair() {
    Cli::try_parse_from(["lianyinctl", "status"]).expect("daily overview");
    Cli::try_parse_from(["lianyinctl", "pair", "start"]).expect("interactive device selection");
    let explicit = Cli::try_parse_from(["lianyinctl", "--json", "pair", "start", "--endpoint-id", "peer-a"])
        .expect("explicit automation remains available");
    assert!(
        matches!(to_contract(explicit.group, preferences::Locale::English, false).unwrap(),
        CliCommand::Pair(lianyin_local_ipc::contract::PairCommand::Start { endpoint_id }) if endpoint_id == "peer-a")
    );
    let missing = Cli::try_parse_from(["lianyinctl", "--json", "pair", "start"]).unwrap();
    assert!(to_contract(missing.group, preferences::Locale::English, false).is_err());
}

#[test]
fn cli_library_flow_accepts_source_selection_and_explicit_no_wait() {
    Cli::try_parse_from(["lianyinctl", "library", "add"]).expect("interactive add can select its source");
    let submitted = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "add",
        "--path",
        "/synthetic/music",
        "--no-wait",
    ])
    .expect("human callers can explicitly skip observation");
    assert!(submitted.no_wait);
}

#[test]
fn cli_host_accepts_start_and_restart_with_selected_profile() {
    for action in ["start", "restart"] {
        Cli::try_parse_from([
            "lianyinctl",
            "--data-dir",
            "synthetic-profile",
            "--json",
            "service",
            action,
        ])
        .expect("local lifecycle commands work before IPC is available");
    }
}

#[test]
fn cli_wizard_accepts_no_command_and_explicit_setup() {
    Cli::try_parse_from(["lianyinctl"]).expect("no command enters the interactive dispatcher");
    Cli::try_parse_from(["lianyinctl", "setup"]).expect("setup can enter the wizard");
}

#[test]
fn cli_locale_accepts_interactive_and_explicit_language_selection() {
    for args in [
        vec!["lianyinctl", "language"],
        vec!["lianyinctl", "language", "zh-CN"],
        vec!["lianyinctl", "--data-dir", "synthetic-profile", "language", "en"],
    ] {
        Cli::try_parse_from(args).expect("local language command");
    }
    assert!(Cli::try_parse_from(["lianyinctl", "language", "unsupported"]).is_err());
}

#[test]
fn cli_release_reports_product_version() {
    let product_manifest: toml::Value = include_str!("../../lianyin/Cargo.toml")
        .parse()
        .expect("release-owner product manifest");
    let expected = product_manifest["package"]["version"].as_str().unwrap();
    let version = Cli::try_parse_from(["lianyinctl", "--version"]).expect_err("version exits before running CLI");
    assert_eq!(version.kind(), clap::error::ErrorKind::DisplayVersion);
    let edition = if cfg!(feature = "local-preview") {
        " (local preview)"
    } else {
        ""
    };
    assert_eq!(version.to_string(), format!("lianyinctl {expected}{edition}\n"));
}

#[test]
fn cli_release_data_dir_is_a_global_instance_selector() {
    use clap::CommandFactory;

    for args in [
        vec!["lianyinctl", "--data-dir", "isolated-profile", "service", "status"],
        vec!["lianyinctl", "service", "status", "--data-dir", "isolated-profile"],
    ] {
        let matches = Cli::command()
            .try_get_matches_from(args)
            .expect("explicit instance selector");
        assert_eq!(
            matches.get_one::<std::path::PathBuf>("data_dir"),
            Some(&std::path::PathBuf::from("isolated-profile"))
        );
    }
    assert!(Cli::try_parse_from(["lianyinctl", "service", "status", "--data-dir"]).is_err());
}

#[test]
fn cli_release_subscription_pages_accept_scope_and_continuation() {
    for parent in [None, Some("remote-parent")] {
        let mut args = vec![
            "lianyinctl",
            "subscription",
            "browse",
            "--endpoint-id",
            "peer-a",
            "--cursor",
            "previous-entry",
            "--limit",
            "3",
        ];
        if let Some(parent) = parent {
            args.extend(["--parent", parent]);
        }
        let cli = Cli::try_parse_from(args).expect("subscription continuation arguments");
        assert_eq!(
            serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
            json!({"subscription": {"browse": {
                "endpoint_id": "peer-a", "parent_id": parent, "cursor": "previous-entry", "limit": 3
            }}})
        );
    }
}

#[test]
fn cli_release_control_pages_accept_cursor_and_limit() {
    let default = Cli::try_parse_from(["lianyinctl", "source", "list"]).unwrap();
    assert_eq!(
        serde_json::to_value(to_contract(default.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"source": {"list": {"cursor": null, "limit": 50}}})
    );
    for limit in ["0", "2001"] {
        assert!(Cli::try_parse_from(["lianyinctl", "source", "list", "--limit", limit]).is_err());
    }
    assert!(Cli::try_parse_from(["lianyinctl", "source", "list", "--limit", "2000"]).is_ok());
    for (group, verb, key, extra) in [
        ("source", "list", "list", vec![]),
        (
            "source",
            "browse",
            "browse",
            vec!["--source-id", "source-a", "--path", "/Music/"],
        ),
        ("node", "list", "list", vec![]),
        ("access", "pending", "pending", vec![]),
    ] {
        let mut args = vec!["lianyinctl", group, verb];
        args.extend(extra);
        args.extend(["--limit", "3", "--cursor", "previous-id"]);
        let cli = Cli::try_parse_from(args).expect("collection continuation arguments");
        let value =
            serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
        assert_eq!(value[group][key]["limit"], 3);
        assert_eq!(value[group][key]["cursor"], "previous-id");
        if verb == "browse" {
            assert_eq!(value[group][key]["source_id"], "source-a");
            assert_eq!(value[group][key]["path"], "/Music/");
        }
    }
}

#[test]
fn cli_release_library_pages_accept_cursor_and_limit_for_lists_and_scans() {
    for (command, key) in [("list", "list"), ("scan-status", "scan_status")] {
        let cli = Cli::try_parse_from([
            "lianyinctl",
            "library",
            command,
            "--limit",
            "3",
            "--cursor",
            r#"{"name":"Same name","id":"root-b"}"#,
        ])
        .expect("library continuation arguments");
        let value =
            serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
        assert_eq!(value["library"][key]["limit"], 3);
        assert_eq!(
            value["library"][key]["cursor"],
            json!({"name":"Same name","id":"root-b"})
        );
    }
}

#[test]
fn cli_release_sources_library_scope_and_settings_require_explicit_values() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "add-external",
        "--source-id",
        "source-a",
        "--webdav-path",
        "/music/",
        "--auto-update",
        "false",
    ])
    .expect("select a saved source scope");
    let command =
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
    assert_eq!(
        command["library"]["add_external"]["scope"],
        json!({"kind": "web_dav", "path": "/music/"})
    );
    assert_eq!(command["library"]["add_external"]["auto_update"], false);
    assert!(
        Cli::try_parse_from([
            "lianyinctl",
            "library",
            "add-external",
            "--source-id",
            "source-a",
            "--webdav-path",
            "/music/",
            "--navidrome-all",
        ])
        .is_err(),
        "scope selection must be unambiguous"
    );
    assert!(
        Cli::try_parse_from(["lianyinctl", "library", "add-external", "--source-id", "source-a",]).is_err(),
        "a missing scope must fail without interactive waiting"
    );
    assert!(
        Cli::try_parse_from(["lianyinctl", "library", "set-scan-policy", "--library-id", "root-a",]).is_err(),
        "policy changes need an explicit value"
    );
    let settings = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "set-scan-policy",
        "--library-id",
        "root-a",
        "--network-mount",
        "true",
        "--retention",
        "inherit",
        "--auto-watch",
        "false",
    ])
    .unwrap();
    let command =
        serde_json::to_value(to_contract(settings.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
    assert_eq!(command["library"]["set_scan_policy"]["network_mount"], true);
    assert_eq!(command["library"]["set_scan_policy"]["retention"], "inherit");
    assert_eq!(command["library"]["set_scan_policy"]["auto_watch"], false);
    assert!(command["library"]["set_scan_policy"]["basic_mode"].is_null());
}

#[test]
fn cli_release_sources_password_file_preserves_spaces_without_exposing_secret() {
    let directory = tempfile::tempdir().expect("isolated input");
    let password_file = directory.path().join("password");
    std::fs::write(&password_file, "  fixture-password  \r\n").expect("synthetic credential");
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "source",
        "add",
        "--kind",
        "webdav",
        "--name",
        "Test source",
        "--url",
        "https://fixture.invalid/music/",
        "--username",
        "listener",
        "--password-file",
        password_file.to_str().expect("test path"),
    ])
    .expect("source can be added without putting the password in argv");
    let command =
        to_contract(cli.group, crate::preferences::Locale::English, false).expect("read selected credential file");
    assert!(!format!("{command:?}").contains("fixture-password"));
    let value = serde_json::to_value(command).expect("local IPC command");
    assert_eq!(value["source"]["add"]["connection"]["password"], "  fixture-password  ");
    assert_eq!(value["source"]["add"]["connection"]["kind"], "web_dav");
    assert!(
        Cli::try_parse_from([
            "lianyinctl",
            "source",
            "update-auth",
            "--source-id",
            "test",
            "--password-file",
            password_file.to_str().unwrap(),
            "--password-stdin",
        ])
        .is_err(),
        "select exactly one credential input"
    );
}

// Default desktop T2: temporary lock plus isolated socket/random pipe. The
// transport/lock/dispatcher status handoff needs these real components and
// cannot be verified by a lower-level parser or pure state test.
#[test]
fn runtime_settings_cli_accepts_explicit_changes() {
    for (args, expected) in [
        (
            vec!["lianyinctl", "settings", "status"],
            serde_json::json!({"settings": "status"}),
        ),
        (
            vec!["lianyinctl", "settings", "set-name", "--name", "Music NAS"],
            serde_json::json!({"settings": {"set_name": {"name": "Music NAS"}}}),
        ),
        (
            vec!["lianyinctl", "settings", "set-sharing", "--enabled", "false"],
            serde_json::json!({"settings": {"set_sharing": {"enabled": false}}}),
        ),
    ] {
        let cli = Cli::try_parse_from(args).expect("runtime settings command");
        let command =
            to_contract(cli.group, crate::preferences::Locale::English, false).expect("runtime settings contract");
        assert_eq!(serde_json::to_value(command).expect("serialize"), expected);
    }
    assert!(Cli::try_parse_from(["lianyinctl", "settings", "set-sharing"]).is_err());
    for (argument, wire) in [
        ("accept-source", "accept_source"),
        ("keep-local", "keep_local"),
        ("ask", "ask"),
    ] {
        let cli = Cli::try_parse_from(["lianyinctl", "settings", "set-update-policy", "--policy", argument]).unwrap();
        assert_eq!(
            serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
            serde_json::json!({"settings": {"set_update_policy": {"policy": wire}}})
        );
    }
    assert!(Cli::try_parse_from(["lianyinctl", "settings", "set-update-policy"]).is_err());
}

use super::*;
use lianyin_local_ipc::contract::{LibraryCommand, SetupCommand};

#[test]
fn account_cli_supports_local_and_recipient_activation() {
    for (args, expected) in [
        (vec!["account", "activate"], json!({"commercial": "activate_device"})),
        (
            vec!["commercial", "activate-device"],
            json!({"commercial": "activate_device"}),
        ),
        (
            vec!["account", "activate", "--via", "helper"],
            json!({"commercial": {"activation_start": {"endpoint_id": "helper"}}}),
        ),
        (
            vec!["account", "activation", "status"],
            json!({"commercial": "activation_status"}),
        ),
        (vec!["account", "start-trial"], json!({"commercial": "start_trial"})),
        (
            vec!["account", "link", "devices"],
            json!({"commercial": {"page_url": {"page": "devices"}}}),
        ),
        (
            vec!["node", "discover"],
            json!({"node": {"discover": {"cursor": null, "limit": 50}}}),
        ),
        (
            vec![
                "access",
                "request",
                "--endpoint-id",
                "peer",
                "--role",
                "library",
                "--relation",
                "friend",
            ],
            json!({"access": {"request": {"endpoint_id": "peer", "role": "library", "relation": "friend", "message": null}}}),
        ),
    ] {
        let cli = Cli::try_parse_from(std::iter::once("lianyinctl").chain(args)).expect("account journey parses");
        assert_eq!(
            serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
            expected
        );
    }
}

#[test]
fn setup_cli_accepts_explicit_permission_intent() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "setup",
        "set-permission",
        "--kind",
        "local-network",
        "--allow",
        "true",
    ])
    .expect("setup permission can be granted without a GUI");
    let command = to_contract(cli.group, crate::preferences::Locale::English, false).expect("permission contract");
    assert_eq!(
        serde_json::to_value(command).expect("serialize permission command"),
        json!({"setup": {"set_permission": {"kind": "local_network", "allowed": true}}})
    );
    assert!(
        Cli::try_parse_from(["lianyinctl", "setup", "set-permission", "--kind", "storage",]).is_err(),
        "the command must require an explicit decision"
    );
}

#[test]
fn service_retry_accepts_an_optional_port_for_startup_recovery() {
    for (args, port) in [
        (vec!["lianyinctl", "service", "retry"], serde_json::Value::Null),
        (vec!["lianyinctl", "service", "retry", "--port", "42001"], json!(42001)),
        (vec!["lianyinctl", "service", "retry", "--port", "auto"], json!("auto")),
    ] {
        let cli = Cli::try_parse_from(args).expect("startup recovery command");
        let command = to_contract(cli.group, crate::preferences::Locale::English, false).expect("recovery contract");
        assert!(command.is_mutation());
        assert_eq!(
            serde_json::to_value(command).unwrap(),
            json!({"service": {"retry": {"port": port}}})
        );
    }
    assert!(Cli::try_parse_from(["lianyinctl", "service", "retry", "--port", "0"]).is_err());
}

#[test]
fn process_logging_cli_parses_query_and_levels_without_accepting_unknown_values() {
    let cli = Cli::try_parse_from(["lianyinctl", "service", "log-level"]).unwrap();
    assert_eq!(
        to_contract(cli.group, crate::preferences::Locale::English, false).unwrap(),
        CliCommand::Service(ServiceCommand::LogLevel { level: None })
    );
    for (value, expected) in [
        ("off", lianyin_logging::LogLevel::Off),
        ("error", lianyin_logging::LogLevel::Error),
        ("warn", lianyin_logging::LogLevel::Warn),
        ("info", lianyin_logging::LogLevel::Info),
        ("debug", lianyin_logging::LogLevel::Debug),
        ("trace", lianyin_logging::LogLevel::Trace),
    ] {
        let cli = Cli::try_parse_from(["lianyinctl", "service", "log-level", value]).unwrap();
        let command = to_contract(cli.group, crate::preferences::Locale::English, false).unwrap();
        assert_eq!(
            command,
            CliCommand::Service(ServiceCommand::LogLevel { level: Some(expected) })
        );
        assert!(command.is_mutation());
    }
    assert!(Cli::try_parse_from(["lianyinctl", "service", "log-level", "verbose"]).is_err());
    assert!(!CliCommand::Service(ServiceCommand::LogLevel { level: None }).is_mutation());
}

#[test]
fn license_cli_accepts_explicit_version_and_offline_terms() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "setup",
        "complete",
        "--accept-license",
        "personal-use-2026-09-23",
    ])
    .expect("explicit version accepted by CLI");
    assert_eq!(
        to_contract(cli.group, crate::preferences::Locale::English, false).expect("setup contract"),
        CliCommand::Setup(SetupCommand::Complete {
            accepted_license_version: Some("personal-use-2026-09-23".into()),
        })
    );
    Cli::try_parse_from(["lianyinctl", "setup", "terms", "--language", "zh-cn"])
        .expect("offline Chinese terms command");
    Cli::try_parse_from(["lianyinctl", "setup", "terms", "--language", "en"]).expect("offline English terms command");
}

#[test]
fn parse_service_status() {
    let cli = Cli::try_parse_from(["lianyinctl", "service", "status"]).expect("parse service status");
    assert_eq!(
        to_contract(cli.group, crate::preferences::Locale::English, false).expect("map service status"),
        CliCommand::Service(ServiceCommand::Status)
    );
}

#[test]
fn cli_release_update_commands_require_a_target_and_explicit_review_revision() {
    for (arguments, expected, mutation) in [
        (
            vec!["update", "start", "--library-id", "library"],
            json!({"start": {"target": {"Library": "library"}}}),
            true,
        ),
        (
            vec!["update", "status", "--musiclist-id", "playlist"],
            json!({"status": {"target": {"Musiclist": "playlist"}}}),
            false,
        ),
        (
            vec!["update", "diff", "--library-id", "library"],
            json!({"diff": {"target": {"Library": "library"}, "cursor": null, "limit": 50}}),
            false,
        ),
        (
            vec![
                "update",
                "diff",
                "--library-id",
                "library",
                "--limit",
                "2",
                "--cursor",
                r#"{"operation_id":"operation","revision":7,"offset":2}"#,
            ],
            json!({"diff": {"target": {"Library": "library"}, "cursor": {"operation_id": "operation", "revision": 7, "offset": 2}, "limit": 2}}),
            false,
        ),
        (
            vec![
                "update",
                "decide",
                "--operation-id",
                "operation",
                "--revision",
                "7",
                "--choice",
                "accept-source",
            ],
            json!({"decide": {"operation_id": "operation", "view_revision": 7, "choice": "accept_source"}}),
            true,
        ),
        (
            vec![
                "update",
                "decide",
                "--operation-id",
                "operation",
                "--revision",
                "8",
                "--choice",
                "keep-local",
            ],
            json!({"decide": {"operation_id": "operation", "view_revision": 8, "choice": "keep_local"}}),
            true,
        ),
        (
            vec!["update", "stop", "--operation-id", "operation"],
            json!({"stop": {"operation_id": "operation"}}),
            true,
        ),
        (
            vec!["update", "retry", "--operation-id", "operation"],
            json!({"retry": {"operation_id": "operation"}}),
            true,
        ),
    ] {
        let cli = Cli::try_parse_from(std::iter::once("lianyinctl").chain(arguments)).expect("update command");
        let command = to_contract(cli.group, crate::preferences::Locale::English, false).unwrap();
        let value = serde_json::to_value(&command).unwrap();
        let update = value.get("update").expect("update command contract");
        assert_eq!(update, &expected);
        assert_eq!(command.is_mutation(), mutation);
    }
    assert!(Cli::try_parse_from(["lianyinctl", "update", "start"]).is_err());
    assert!(
        Cli::try_parse_from([
            "lianyinctl",
            "update",
            "start",
            "--library-id",
            "a",
            "--musiclist-id",
            "b"
        ])
        .is_err()
    );
    assert!(
        Cli::try_parse_from([
            "lianyinctl",
            "update",
            "decide",
            "--operation-id",
            "a",
            "--choice",
            "keep-local"
        ])
        .is_err()
    );
}

#[test]
fn cli_release_queries_browse_one_level_and_accept_scoped_pages() {
    use lianyin_local_ipc::contract::LibraryListScope;
    let cli = Cli::try_parse_from(["lianyinctl", "library", "list"]).unwrap();
    assert_eq!(
        to_contract(cli.group, crate::preferences::Locale::English, false).unwrap(),
        CliCommand::Library(LibraryCommand::List {
            ids: vec![],
            scope: LibraryListScope::Root,
            cursor: None,
            limit: 50,
        })
    );
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "tracks",
        "--library-id",
        "selected",
        "--limit",
        "1",
    ])
    .expect("bounded library page");
    let command =
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
    assert_eq!(command["library"]["tracks"]["library_id"], "selected");
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "search",
        "--keyword",
        "track",
        "--library-id",
        "selected",
    ])
    .expect("scoped library search");
    let command =
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap();
    assert_eq!(command["library"]["search"]["library_id"], "selected");
}

#[test]
fn parse_library_search_with_offset_limit_defaults_and_bounds() {
    let cli =
        Cli::try_parse_from(["lianyinctl", "library", "search", "--keyword", "hello"]).expect("parse library search");
    assert_eq!(
        to_contract(cli.group, crate::preferences::Locale::English, false).expect("map command"),
        CliCommand::Library(LibraryCommand::Search {
            library_id: None,
            keyword: "hello".to_string(),
            offset: 0,
            limit: 50,
        })
    );
    assert!(Cli::try_parse_from(["lianyinctl", "library", "search", "--keyword", "hello", "--limit", "0",]).is_err());
}

#[test]
fn parser_rejects_conflicting_library_scope() {
    let error = Cli::try_parse_from(["lianyinctl", "library", "list", "--root", "--parent", "library-a"])
        .expect_err("scope flags conflict");
    assert_eq!(error.exit_code(), 2);
}

#[test]
fn parse_pair_confirm_requires_all_session_fields_and_status_is_read_only() {
    let fields = [
        ["--endpoint-id", "endpoint-a"],
        ["--request-id", "request-a"],
        ["--session-id", "session-a"],
    ];
    for command in ["confirm", "continue", "status", "cancel"] {
        for omitted in 0..fields.len() {
            let inputs = ["lianyinctl", "pair", command].into_iter().chain(
                fields
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| *index != omitted)
                    .flat_map(|(_, field)| field),
            );
            assert_eq!(
                Cli::try_parse_from(inputs)
                    .expect_err("all three fields are required")
                    .exit_code(),
                2
            );
        }
        let args = Cli::try_parse_from(
            ["lianyinctl", "pair", command]
                .into_iter()
                .chain(fields.into_iter().flatten()),
        )
        .unwrap();
        let command_type = to_contract(args.group, preferences::Locale::English, false).unwrap();
        assert_eq!(command_type.is_mutation(), command != "status");
        assert_eq!(
            serde_json::to_value(command_type).unwrap()["pair"][command],
            json!({
                "endpoint_id": "endpoint-a", "request_id": "request-a", "session_id": "session-a"
            })
        );
    }
    assert!(Cli::try_parse_from(["lianyinctl", "pair", "submit"]).is_err());
}

#[test]
fn cli_output_settings_map_to_typed_contract() {
    let args = Cli::try_parse_from([
        "lianyinctl",
        "output",
        "set-delay",
        "speaker-a",
        "--milliseconds",
        "12.5",
    ])
    .expect("output delay command");
    let command = to_contract(args.group, preferences::Locale::English, false).expect("contract");
    assert!(command.is_mutation());
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({"output": {"set_delay": {"device_id": "speaker-a", "milliseconds": 12.5}}})
    );
}

#[test]
fn cli_output_auto_approval_uses_existing_global_setting() {
    let args = Cli::try_parse_from(["lianyinctl", "output", "set-auto-approve", "--enabled", "true"])
        .expect("output auto approval command");
    let command = to_contract(args.group, preferences::Locale::English, false).unwrap();
    assert!(command.is_mutation());
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({"output": {"set_auto_approve": {"enabled": true}}})
    );
}

#[test]
fn cli_zone_channels_sends_one_named_batch_and_distinguishes_silent_from_auto() {
    let batch = r#"{"desk":{"1":["R","L","L"],"2":["FC"]},"remote:peer:left":{},"phone":null}"#;
    let args = Cli::try_parse_from(["lianyinctl", "zone", "set-channels", "客厅", batch]).unwrap();
    let cmd = to_contract(args.group, preferences::Locale::English, false).unwrap();
    assert!(cmd.is_mutation());
    assert_eq!(
        serde_json::to_value(cmd).unwrap(),
        json!({"zone":{"set_channels":{"zone":"客厅","changes":{
            "desk":{"1":["L","R"],"2":["FC"]},"remote:peer:left":{},"phone":null
        }}}})
    );
}

#[test]
fn cli_zone_selection_maps_all_preferences_to_the_named_zone() {
    for preference in ["host-local-first", "quality-first"] {
        let args = Cli::try_parse_from(["lianyinctl", "zone", "set-source", "客厅", preference]).unwrap();
        let command = to_contract(args.group, preferences::Locale::English, false).unwrap();
        assert_eq!(
            serde_json::to_value(command).unwrap(),
            json!({"zone":{"set_source":{"zone":"客厅","preference": preference.replace('-',"_")}}})
        );
    }
    for preference in ["raw", "pcm", "opus"] {
        let args = Cli::try_parse_from(["lianyinctl", "zone", "set-transport", "客厅", preference]).unwrap();
        let command = to_contract(args.group, preferences::Locale::English, false).unwrap();
        assert_eq!(
            serde_json::to_value(command).unwrap(),
            json!({"zone": {"set_transport": {"zone": "客厅", "preference": preference}}})
        );
    }
}

#[test]
fn cli_zone_selection_preserves_name_and_list_is_read_only() {
    let args = Cli::try_parse_from(["lianyinctl", "zone", "select", "客厅"]).expect("zone select");
    let command = to_contract(args.group, preferences::Locale::English, false).expect("contract");
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({"zone": {"select": {"zone": "客厅"}}})
    );
    let args = Cli::try_parse_from(["lianyinctl", "zone", "list"]).expect("zone list");
    assert!(
        !to_contract(args.group, preferences::Locale::English, false)
            .unwrap()
            .is_mutation()
    );
}

#[test]
fn cli_ux_short_controls_keep_existing_target_semantics() {
    for (words, expected) in [
        (vec!["pause"], json!({"playback": {"pause": {"zone": null}}})),
        (
            vec!["next", "--zone", "客厅"],
            json!({"playback": {"next": {"zone": "客厅"}}}),
        ),
        (
            vec!["volume", "50"],
            json!({"playback": {"volume": {"zone": null, "volume": 0.125}}}),
        ),
    ] {
        let cli = Cli::try_parse_from(std::iter::once("lianyinctl").chain(words)).expect("daily command");
        let command = to_contract(cli.group, preferences::Locale::English, false).unwrap();
        assert_eq!(serde_json::to_value(command).unwrap(), expected);
    }
    let cli = Cli::try_parse_from(["lianyinctl", "pause", "--zone", "客厅"]).expect("explicit pause");
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"playback": {"pause": {"zone": "客厅"}}})
    );
    assert!(Cli::try_parse_from(["lianyinctl", "play", "a song title"]).is_err());
}

#[test]
fn cli_ux_missing_objects_parse_but_require_a_selection_before_submission() {
    for words in [
        vec!["play"],
        vec!["queue", "add"],
        vec!["queue", "remove"],
        vec!["queue", "move"],
        vec!["queue", "select"],
        vec!["zone", "add-output", "客厅"],
        vec!["zone", "remove-output", "客厅"],
    ] {
        let cli = Cli::try_parse_from(std::iter::once("lianyinctl").chain(words)).expect("interactive task");
        let error = to_contract(cli.group, preferences::Locale::English, false).expect_err("no implicit target");
        assert_eq!(error.code, CliErrorCode::InvalidArgument);
    }
}

#[test]
fn cli_ux_queries_and_complete_commands_skip_host_preparation() {
    for words in [
        vec!["status"],
        vec!["play", "--resource", "Station"],
        vec!["zone", "list"],
        vec!["zone", "select", "room-id"],
        vec!["output", "list"],
        vec!["pair", "start", "--endpoint-id", "device-id"],
        vec!["zone", "add-output", "room-id", "speaker-id"],
        vec!["zone", "remove-output", "room-id", "speaker-id"],
    ] {
        let cli = Cli::try_parse_from(std::iter::once("lianyinctl").chain(words)).unwrap();
        assert!(!home_flow::needs_host(&cli.group));
    }
}

#[test]
fn cli_playback_current_and_direct_controls_have_distinct_targets() {
    let cli = Cli::try_parse_from(["lianyinctl", "playback", "pause"]).expect("current pause");
    let command = to_contract(cli.group, preferences::Locale::English, false).unwrap();
    assert!(command.is_mutation());
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({"playback": {"pause": {"zone": null}}})
    );
    let cli = Cli::try_parse_from(["lianyinctl", "playback", "next", "--zone", "客厅"]).expect("direct next");
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"playback": {"next": {"zone": "客厅"}}})
    );
    let host = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let cli = Cli::try_parse_from(["lianyinctl", "playback", "pause", "--zone", "客厅", "--host", host]).unwrap();
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"playback": {"pause": {"zone": "客厅", "host": host}}})
    );
    assert!(Cli::try_parse_from(["lianyinctl", "playback", "pause", "--host", host]).is_err());
}

#[test]
fn cli_queue_move_uses_entry_identity_and_one_destination() {
    let entry = "0192c61f-4bbb-7000-8000-000000000001";
    let before = "0192c61f-4bbb-7000-8000-000000000002";
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "queue",
        "move",
        entry,
        "--queue-id",
        "queue-a",
        "--before",
        before,
    ])
    .expect("entry move");
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"queue": {"move": {"zone": null, "host": null, "context": null,
            "queue_id": "queue-a", "entry_id": entry, "target": {"Before": before}}}})
    );
    let conflict = Cli::try_parse_from([
        "lianyinctl",
        "queue",
        "move",
        entry,
        "--queue-id",
        "queue-a",
        "--first",
        "--last",
    ])
    .expect_err("destinations are mutually exclusive");
    assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn cli_playback_collection_entry_retains_source_and_rejects_mixed_sources() {
    let entry = "0192c61f-4bbb-7000-8000-000000000003";
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "playback",
        "play",
        "--collection-id",
        "collection-a",
        "--entry-id",
        entry,
    ])
    .expect("play an exact collection entry");
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"playback": {"play": {"source": {"collection": {
            "collection_id": "collection-a", "track": {"entry": entry}
        }}}}})
    );
    let conflict = Cli::try_parse_from([
        "lianyinctl",
        "playback",
        "play",
        "--collection-id",
        "collection-a",
        "--queue-id",
        "queue-a",
        "--entry-id",
        entry,
    ])
    .expect_err("playback sources are mutually exclusive");
    assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);
    assert!(Cli::try_parse_from(["lianyinctl", "playback", "play", "--entry-id", entry]).is_err());
}

#[test]
fn cli_queue_track_paging_keeps_offset_and_is_read_only() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "queue",
        "tracks",
        "queue-a",
        "--offset",
        "2",
        "--limit",
        "3",
    ])
    .expect("ordered queue page");
    let command = to_contract(cli.group, preferences::Locale::English, false).unwrap();
    assert!(!command.is_mutation());
    assert_eq!(
        serde_json::to_value(command).unwrap(),
        json!({"queue": {"tracks": {"queue_id": "queue-a", "offset": 2, "limit": 3}}})
    );
}

#[test]
fn parser_rejects_unknown_device_group() {
    assert!(Cli::try_parse_from(["lianyinctl", "device", "list"]).is_err());
}

#[test]
fn json_parser_failure_uses_invalid_argument_envelope() {
    let error = Cli::try_parse_from(["lianyinctl", "library", "search", "--keyword", "hello", "--limit", "0"])
        .expect_err("limit is invalid");
    let response = invalid_cli_response("request-a".to_string(), &error);

    assert_eq!(response_exit_code(&response), 2);
    assert_eq!(
        response.error.expect("parser error").code,
        CliErrorCode::InvalidArgument
    );
}

#[test]
fn parse_commercial_status_verify_activate_and_logout() {
    assert!(Cli::try_parse_from(["lianyinctl", "account", "login"]).is_err());
    let cases = [
        ("status", CommercialCommand::Status),
        ("verify", CommercialCommand::Verify),
        ("activate-device", CommercialCommand::ActivateDevice),
        ("logout", CommercialCommand::Logout),
    ];

    for (name, expected) in cases {
        let cli = Cli::try_parse_from(["lianyinctl", "commercial", name]).expect("parse commercial command");
        assert_eq!(
            to_contract(cli.group, crate::preferences::Locale::English, false).expect("map commercial command"),
            CliCommand::Commercial(expected)
        );
    }
}

#[test]
fn stable_errors_map_to_documented_exit_codes_without_text_classification() {
    let unavailable = CliResponse::failure(
        "request-a",
        CliError::new(CliErrorCode::Unavailable, "arbitrary backend wording"),
    );
    let backend = CliResponse::failure(
        "request-b",
        CliError::new(CliErrorCode::BackendError, "unrelated wording"),
    );

    assert_eq!(response_exit_code(&unavailable), 3);
    assert_eq!(response_exit_code(&backend), 5);
}

#[test]
fn mutation_timeout_maps_to_indeterminate_without_retry() {
    let response = transport_failure(
        "request-a".to_string(),
        true,
        CliTransportError::Submitted(anyhow::anyhow!("timeout")),
    );

    assert_eq!(
        response.error.expect("transport error").code,
        CliErrorCode::Indeterminate
    );
}
