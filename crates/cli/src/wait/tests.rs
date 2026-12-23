use super::*;
use crate::args::{Cli, Group, to_contract};
use clap::Parser;
use lianyin_local_ipc::contract::CliErrorCode;
use lianyin_share::structs::catalog_metadata::{
    CatalogUpdateCounts, CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateSource,
};
use lianyin_share::structs::library::{
    RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanOrigin, RootScanPhase, RootScanStatus,
};
use serde_json::{Value, json};
use std::future::{pending, ready};

fn snapshot(phase: CatalogUpdatePhase) -> CatalogUpdateSummary {
    CatalogUpdateSummary {
        operation_id: "operation-a".into(),
        request_id: "start-a".into(),
        target: CatalogUpdateTarget::Library("library-a".into()),
        display_name: "Fixture library".into(),
        source: CatalogUpdateSource::Peer {
            endpoint_id: "peer-a".into(),
        },
        revision: 2,
        phase,
        counts: CatalogUpdateCounts::default(),
        enumeration_complete: phase == CatalogUpdatePhase::Finished,
        failure: None,
        differences_count: 0,
        failed_scopes: vec![],
    }
}

fn options() -> WaitOptions {
    WaitOptions {
        timeout: Duration::from_secs(10),
        expected_id: None,
    }
}

// T1: use the production observer; a file command returns on start, not EOF.
#[tokio::test(start_paused = true)]
async fn zone_audio_input_wait_reports_start_or_execution_failure() {
    use lianyin_share::structs::audio_input::{
        AudioInputPurpose, AudioInputRequest, AudioInputRequestStatus as Status, AudioInputResult,
    };
    let id = Uuid::from_u128(7);
    for (terminal, exit) in [
        (Status::Running, 0),
        (
            Status::Ended {
                result: AudioInputResult::ExecutionFailed {
                    message: "No output is available".into(),
                },
            },
            5,
        ),
    ] {
        let mut request = AudioInputRequest {
            track_id: None,
            target: None,
            source_id: None,
            source_endpoint_id: None,
            id,
            zone_id: "zone-b".into(),
            title: "voice.wav".into(),
            purpose: AudioInputPurpose::Overlay,
            status: Status::Preparing,
        };
        let initial = CliResponse::success("prepare", serde_json::to_value(&request).unwrap());
        request.status = terminal;
        let final_response = CliResponse::success("result", serde_json::to_value(&request).unwrap());
        let mut responses = [initial, final_response.clone()].into_iter();
        let result = observe(
            &crate::output::Context::default(),
            "wait".into(),
            Target::AudioInput {
                host: None,
                zone: "zone-b".into(),
                id,
                until_end: false,
            },
            options(),
            |_, command| {
                assert_eq!(
                    command,
                    CliCommand::Playback(lianyin_local_ipc::contract::PlaybackCommand::Input {
                        host: None,
                        zone: "zone-b".into(),
                        id
                    })
                );
                ready(responses.next().expect("stop observing when preparation settles"))
            },
            pending(),
            |_| {},
        )
        .await;
        assert_eq!(result.exit, exit);
        assert_eq!(result.response, final_response);
    }
}

// T1: the real observer consumes manager snapshots, including a still-pending
// recipient while the helper-side projection has already finished.
#[tokio::test(start_paused = true)]
async fn account_activation_wait_requires_recipient_installation() {
    use lianyin_share::structs::commercial_authorization::{
        AssistedActivationFailure, AssistedActivationOperationView, AssistedActivationPhase, AssistedActivationRole,
        AssistedActivationView,
    };
    let id = Uuid::from_u128(1);
    for (phase, expected_exit) in [
        (AssistedActivationPhase::Installed, 0),
        (AssistedActivationPhase::Failed, 5),
    ] {
        let operation = AssistedActivationOperationView {
            operation_id: id,
            endpoint_id: "helper".into(),
            display_name: "Helper".into(),
            role: AssistedActivationRole::Recipient,
            phase: AssistedActivationPhase::Waiting,
            deadline: 450,
            account_ref: None,
            failure: None,
        };
        let mut view = AssistedActivationView {
            revision: 1,
            local_activation_in_progress: true,
            outgoing: Some(operation.clone()),
            incoming: Some(AssistedActivationOperationView {
                role: AssistedActivationRole::Helper,
                phase: AssistedActivationPhase::CredentialSent,
                ..operation
            }),
        };
        let initial = CliResponse::success("initial", serde_json::to_value(&view).unwrap());
        view.local_activation_in_progress = false;
        view.outgoing.as_mut().unwrap().phase = phase;
        if phase == AssistedActivationPhase::Failed {
            view.outgoing.as_mut().unwrap().failure = Some(AssistedActivationFailure::Refused);
        }
        let terminal = CliResponse::success("terminal", serde_json::to_value(view).unwrap());
        let mut responses = [initial, terminal.clone()].into_iter();
        let result = observe(
            &crate::output::Context::default(),
            "wait".into(),
            Target::AssistedActivation,
            WaitOptions {
                timeout: Duration::from_secs(10),
                expected_id: Some(id.to_string()),
            },
            |_, command| {
                assert_eq!(command, CliCommand::Commercial(CommercialCommand::ActivationStatus));
                assert!(!command.is_mutation());
                ready(responses.next().expect("only reads until recipient settles"))
            },
            pending(),
            |_| {},
        )
        .await;
        assert_eq!(result.exit, expected_exit);
        assert_eq!(result.response, terminal);
        assert!(responses.next().is_none());
    }
}

#[test]
fn cli_release_wait_parses_as_read_only_status() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "update",
        "wait",
        "--library-id",
        "library-a",
        "--operation-id",
        "operation-a",
        "--timeout",
        "30",
    ])
    .expect("wait accepts a target and optional operation identity");
    let Some(Group::Update(ref args)) = cli.group else {
        panic!("update group")
    };
    let options = args.wait_options().expect("client-side wait options are retained");
    assert_eq!(options.timeout, Duration::from_secs(30));
    assert_eq!(options.expected_id.as_deref(), Some("operation-a"));
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"update": {"status": {"target": {"Library": "library-a"}}}})
    );
    assert!(Cli::try_parse_from(["lianyinctl", "update", "wait", "--library-id", "a", "--timeout", "0"]).is_err());
}

#[test]
fn cli_release_scan_wait_parses_as_exact_root_status() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "scan-wait",
        "--library-id",
        "root-a",
        "--activity-id",
        "scan-a",
        "--timeout",
        "30",
    ])
    .expect("local scan wait accepts the submitted activity ID");
    let Some(Group::Library(ref args)) = cli.group else {
        panic!("library group")
    };
    let options = args.wait_options().expect("client-side scan wait options are retained");
    assert_eq!(options.timeout, Duration::from_secs(30));
    assert_eq!(options.expected_id.as_deref(), Some("scan-a"));
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"library": {"scan_status": {"library_id": "root-a", "cursor": null, "limit": 50}}})
    );
    assert!(
        Cli::try_parse_from([
            "lianyinctl",
            "library",
            "scan-wait",
            "--library-id",
            "root-a",
            "--timeout",
            "0"
        ])
        .is_err()
    );
}

#[test]
fn cli_release_local_scan_stop_requires_activity_receipt() {
    let cli = Cli::try_parse_from([
        "lianyinctl",
        "library",
        "scan-stop",
        "--library-id",
        "root-a",
        "--activity-id",
        "scan-a",
    ])
    .expect("stop accepts the exact submitted scan receipt");
    assert_eq!(
        serde_json::to_value(to_contract(cli.group, crate::preferences::Locale::English, false).unwrap()).unwrap(),
        json!({"library": {"scan_stop": {"library_id": "root-a", "activity_id": "scan-a"}}})
    );
    assert!(Cli::try_parse_from(["lianyinctl", "library", "scan-stop", "--library-id", "root-a"]).is_err());
}

fn scan_snapshot(phase: RootScanPhase) -> RootScanStatus {
    let content = RootLibraryScrapeStatsSnapshot {
        root_library_id: "root-a".into(),
        total_count: 1,
        direct_count: 1,
        completed_count: 1,
        can_manual_scan: true,
        ..Default::default()
    };
    RootScanStatus {
        snapshot: content.clone(),
        activity: Some(RootScanActivity {
            activity_id: "scan-a".into(),
            origin: RootScanOrigin::AcceptedScan,
            phase,
            scan_failure: None,
            scan_stopped: false,
            result: (phase == RootScanPhase::Finished).then_some(content),
        }),
    }
}

// T1: only short request replies and the OS signal boundary are substituted.
// Real shared DTOs and the CLI writer cover observation through final output.
#[tokio::test(start_paused = true)]
async fn cli_release_scan_wait_uses_bound_result_instead_of_current_idle_or_counts() {
    let mut failed_scan = scan_snapshot(RootScanPhase::Finished);
    let mut stopped_scan = scan_snapshot(RootScanPhase::Finished);
    stopped_scan.activity.as_mut().unwrap().scan_stopped = true;
    failed_scan.activity.as_mut().unwrap().scan_failure = Some("directory enumeration failed".into());
    let mut failed_content = scan_snapshot(RootScanPhase::Finished);
    failed_content
        .activity
        .as_mut()
        .unwrap()
        .result
        .as_mut()
        .unwrap()
        .failed_count = 1;
    failed_content
        .activity
        .as_mut()
        .unwrap()
        .result
        .as_mut()
        .unwrap()
        .completed_count = 0;
    for (mut terminal, expected_exit) in [
        (scan_snapshot(RootScanPhase::Finished), 0),
        (failed_scan, 5),
        (failed_content, 5),
        (stopped_scan, 5),
    ] {
        // Current content can change after settlement; only the frozen result
        // and phase1 failure belong to the activity we are observing.
        terminal.snapshot.is_busy = true;
        terminal.snapshot.total_count = 10;
        terminal.snapshot.direct_count = 10;
        terminal.snapshot.completed_count = 0;
        terminal.snapshot.failed_count = 9;
        let expected = serde_json::to_value(&terminal).unwrap();
        let mut replies = [
            serde_json::to_value(scan_snapshot(RootScanPhase::Enumerating)).unwrap(),
            serde_json::to_value(scan_snapshot(RootScanPhase::Stopping)).unwrap(),
            serde_json::to_value(scan_snapshot(RootScanPhase::Scraping)).unwrap(),
            expected.clone(),
        ]
        .into_iter();
        let command = CliCommand::Library(LibraryCommand::ScanStatus {
            library_id: Some("root-a".into()),
            cursor: None,
            limit: 50,
        });
        let mut options = options();
        options.expected_id = Some("scan-a".into());
        let mut progress = 0;
        let result = observe(
            &crate::output::Context::default(),
            "wait-scan".into(),
            Target::LocalScan("root-a".into()),
            options,
            |id, requested| {
                assert_eq!(requested, command);
                ready(CliResponse::success(
                    id,
                    replies.next().expect("stop after the bound result"),
                ))
            },
            pending(),
            |_| progress += 1,
        )
        .await;
        assert_eq!(result.exit, expected_exit);
        assert!(result.response.ok, "successful query retains its envelope");
        assert_eq!(result.response.data, Some(expected));
        assert_eq!(progress, 3, "neither idle nor a stop request is a completed activity");
        for json_output in [false, true] {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            assert_eq!(
                crate::output::write_wait_result(
                    &mut stdout,
                    &mut stderr,
                    &result,
                    json_output,
                    &command,
                    &crate::output::Context::default()
                ),
                expected_exit
            );
            assert!(stderr.is_empty());
            if json_output {
                assert_eq!(
                    serde_json::from_slice::<Value>(&stdout).unwrap(),
                    serde_json::to_value(&result.response).unwrap()
                );
            } else if terminal.activity.as_ref().unwrap().scan_stopped {
                assert!(String::from_utf8(stdout).unwrap().contains("File discovery stopped"));
            } else if terminal.activity.as_ref().unwrap().scan_failure.is_some() {
                assert!(
                    String::from_utf8(stdout)
                        .unwrap()
                        .contains("directory enumeration failed")
                );
            }
        }
    }
}

// T1: exercise the CLI observer with real wire DTOs at its sole request boundary.
// The backend task and OS signal are not under test; no network or real time is used.
#[tokio::test(start_paused = true)]
async fn cli_release_wait_preserves_results_and_distinguishes_decision_partial_and_stop() {
    let mut partial = snapshot(CatalogUpdatePhase::Finished);
    partial.counts.failed = 1;
    let mut stopped = snapshot(CatalogUpdatePhase::Aborted);
    stopped.failure = Some(CatalogUpdateFailure::Cancelled);
    for (terminal, expected_exit) in [
        (snapshot(CatalogUpdatePhase::Finished), 0),
        (snapshot(CatalogUpdatePhase::Reviewing), 4),
        (partial, 5),
        (stopped, 5),
    ] {
        let expected = serde_json::to_value(&terminal).unwrap();
        let mut replies = [
            serde_json::to_value(snapshot(CatalogUpdatePhase::Fetching)).unwrap(),
            expected.clone(),
        ]
        .into_iter();
        let mut options = options();
        if expected_exit == 0 {
            options.expected_id = Some("operation-a".into());
        }
        let result = observe(
            &crate::output::Context::default(),
            "wait-a".into(),
            Target::Update(CatalogUpdateTarget::Library("library-a".into())),
            options,
            |request_id, command| {
                assert_eq!(
                    command,
                    CliCommand::Update(UpdateCommand::Status {
                        target: CatalogUpdateTarget::Library("library-a".into())
                    })
                );
                ready(CliResponse::success(
                    request_id,
                    replies.next().expect("observer must stop at the result"),
                ))
            },
            pending(),
            |_| {},
        )
        .await;
        assert_eq!(result.exit, expected_exit);
        assert_eq!(result.bound_id.as_deref(), Some("operation-a"));
        assert_eq!(
            result.response.data,
            Some(expected),
            "return the backend's final snapshot, not the initial submission"
        );
        assert!(
            result.response.ok,
            "ok describes the status request; wait exit describes the task result"
        );
        let command = CliCommand::Update(UpdateCommand::Status {
            target: terminal.target.clone(),
        });
        for json_output in [false, true] {
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            assert_eq!(
                crate::output::write_wait_result(
                    &mut stdout,
                    &mut stderr,
                    &result,
                    json_output,
                    &command,
                    &crate::output::Context::default()
                ),
                expected_exit
            );
            assert!(stderr.is_empty());
            if json_output {
                assert_eq!(
                    serde_json::from_slice::<Value>(&stdout).unwrap(),
                    serde_json::to_value(&result.response).unwrap()
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cli_release_wait_does_not_follow_replaced_or_disappeared_operations() {
    let mut replacement = snapshot(CatalogUpdatePhase::Finished);
    replacement.operation_id = "operation-b".into();
    let mut replacement_scan = scan_snapshot(RootScanPhase::Finished);
    replacement_scan.activity.as_mut().unwrap().activity_id = "scan-b".into();
    let mut missing_scan = scan_snapshot(RootScanPhase::Finished);
    missing_scan.activity = None;
    for (target, active, replacement, missing, original_id, other_id, hint) in [
        (
            Target::Update(CatalogUpdateTarget::Library("library-a".into())),
            serde_json::to_value(snapshot(CatalogUpdatePhase::Fetching)).unwrap(),
            serde_json::to_value(replacement).unwrap(),
            Value::Null,
            "operation-a",
            "operation-b",
            "update status --library-id library-a",
        ),
        (
            Target::LocalScan("root-a".into()),
            serde_json::to_value(scan_snapshot(RootScanPhase::Scraping)).unwrap(),
            serde_json::to_value(replacement_scan).unwrap(),
            serde_json::to_value(missing_scan).unwrap(),
            "scan-a",
            "scan-b",
            "library scan-status --library-id root-a",
        ),
    ] {
        for (next, pinned) in [(missing, None), (replacement, None), (active.clone(), Some(other_id))] {
            let mut replies = [active.clone(), next].into_iter();
            let mut options = options();
            options.expected_id = pinned.map(str::to_owned);
            let result = observe(
                &crate::output::Context::default(),
                "wait-a".into(),
                target.clone(),
                options,
                |id, command| {
                    assert!(!command.is_mutation());
                    ready(CliResponse::success(
                        id,
                        replies.next().expect("do not follow a replacement"),
                    ))
                },
                pending(),
                |_| {},
            )
            .await;
            assert_eq!(result.exit, 3);
            let error = result.response.error.as_ref().unwrap();
            assert_eq!(error.code, CliErrorCode::Unavailable);
            assert!(error.message.contains(pinned.unwrap_or(original_id)));
            assert_recovery_hint(&result, &target.command(), hint);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cli_release_wait_timeout_and_interrupt_do_not_cancel_backend_work() {
    for (target, status, hint) in [
        (
            Target::Update(CatalogUpdateTarget::Library("library-a".into())),
            CliCommand::Update(UpdateCommand::Status {
                target: CatalogUpdateTarget::Library("library-a".into()),
            }),
            "update status --library-id library-a",
        ),
        (
            Target::LocalScan("root-a".into()),
            CliCommand::Library(LibraryCommand::ScanStatus {
                library_id: Some("root-a".into()),
                cursor: None,
                limit: 50,
            }),
            "library scan-status --library-id root-a",
        ),
    ] {
        for interrupt in [false, true] {
            let (signal, received) = tokio::sync::oneshot::channel();
            let mut signal = Some(signal);
            let mut requests = 0;
            let began = tokio::time::Instant::now();
            let result = tokio::time::timeout(
                Duration::from_secs(20),
                observe(
                    &crate::output::Context::default(),
                    "wait-a".into(),
                    target.clone(),
                    options(),
                    |_, command| {
                        assert_eq!(command, status);
                        requests += 1;
                        if interrupt {
                            signal.take().unwrap().send(()).unwrap();
                        }
                        pending()
                    },
                    async {
                        received.await.unwrap();
                        Ok(())
                    },
                    |_| {},
                ),
            )
            .await
            .expect("observer must handle its timeout or interrupt during a pending request");
            assert_eq!(began.elapsed(), Duration::from_secs(if interrupt { 0 } else { 10 }));
            assert_eq!(requests, 1);
            assert_eq!(result.exit, if interrupt { 130 } else { 3 });
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            assert_eq!(
                crate::output::write_wait_result(
                    &mut stdout,
                    &mut stderr,
                    &result,
                    true,
                    &status,
                    &crate::output::Context::default()
                ),
                if interrupt { 130 } else { 3 }
            );
            assert!(stderr.is_empty());
            assert_eq!(
                serde_json::from_slice::<Value>(&stdout).unwrap(),
                serde_json::to_value(&result.response).unwrap()
            );
            let error = result.response.error.as_ref().unwrap();
            assert_eq!(error.code, CliErrorCode::Unavailable);
            assert_recovery_hint(&result, &status, hint);
        }
    }
}

fn assert_recovery_hint(result: &WaitResult, command: &CliCommand, hint: &str) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ctx = crate::output::Context {
        program: None,
        data_dir: Some("/fixture/profile".into()),
        ..Default::default()
    };
    assert_eq!(
        crate::output::write_wait_result(&mut stdout, &mut stderr, result, false, command, &ctx),
        result.exit
    );
    assert!(stdout.is_empty());
    let output = String::from_utf8(stderr).unwrap();
    assert!(
        output.contains(&format!("--data-dir /fixture/profile {hint}")),
        "{output}"
    );
}
