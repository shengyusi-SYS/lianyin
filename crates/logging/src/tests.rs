use super::*;
use std::{fs, process::Command};

// T3: subscriber installation and the log facade are process-global. A short,
// hermetic child owns both, with explicit temp paths and per-command RUST_LOG;
// local dispatch alone cannot validate the production host's installation chain.
#[test]
fn t3_process_logging_host_lifetime_bridge_reload_and_restart() {
    const CHILD: &str = "LIANYIN_LOGGING_TEST_CHILD";
    const DIRECTORY: &str = "LIANYIN_LOGGING_TEST_DIRECTORY";
    if let Ok(mode) = std::env::var(CHILD) {
        let directory = PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
        let mut runtime = if mode.starts_with("saved-") {
            let path = directory.parent().unwrap().join("preferences.json");
            LogRuntime::start_with_preferences(directory, path).unwrap()
        } else {
            LogRuntime::start(directory).unwrap()
        };
        let control = runtime.control();
        let initial = control.state();
        match mode.as_str() {
            "saved-write" => {
                control.set_level(LogLevel::Debug).unwrap();
                control.set_reset_on_restart(false).unwrap();
                tracing::debug!(target: "lianyin_backend::lifecycle", "saved-debug");
            }
            "saved-restore" => {
                assert_eq!(initial.source, LogSource::Saved);
                assert_eq!(initial.level, Some(LogLevel::Debug));
                tracing::debug!(target: "lianyin_backend::lifecycle", "saved-debug");
                control.set_reset_on_restart(true).unwrap();
                assert_eq!(control.state().level, Some(LogLevel::Debug));
            }
            "saved-reset" => {
                assert_eq!(initial.level, Some(LogLevel::Info));
                assert!(initial.reset_on_restart);
                tracing::info!(target: "lianyin", "restored-default");
            }
            "custom" => {
                assert_eq!(initial.source, LogSource::Environment);
                assert_eq!(initial.level, None);
                tracing::info!(target: "lianyin", "hidden-by-environment");
                tracing::debug!(target: "lianyin::sync_diagnostics", "custom-clock-detail");
                log::debug!(target: "selectors::matching", "custom-selector-detail");
                control.set_level(LogLevel::Debug).unwrap();
                log::debug!(target: "lianyin_backend::endpoint_client", "environment-overridden");
                tracing::debug!(target: "lianyin::sync_diagnostics", "hidden-clock-after-reset");
            }
            "fallback" => {
                assert_eq!(initial.source, LogSource::Default);
                assert_eq!(initial.level, Some(LogLevel::Info));
                tracing::info!(target: "lianyin", "fallback-info");
            }
            "no-file" => {
                assert!(!initial.file_output_available);
                assert!(control.files().is_some());
                tracing::info!(target: "lianyin", "platform-survives-file-failure");
            }
            _ => {
                assert_eq!(initial.level, Some(LogLevel::Info));
                tracing::info!(target: "lianyin", "before-ui");
                log::debug!(target: "lianyin_backend", "hidden-initial-debug");
                log::warn!(target: "symphonia_format_isomp4::demuxer", "hidden-symphonia-in-info");
                let ui = control.clone();
                assert_eq!(ui.set_level(LogLevel::Debug).unwrap().level, Some(LogLevel::Debug));
                log::debug!(target: "lianyin_backend::endpoint_client", "facade-debug-once");
                tracing::debug!(target: "lianyin_frontend::lifecycle", "tracing-debug-once");
                tracing::debug!(target: "cpal::host", "cpal-debug-once");
                log::warn!(target: "symphonia_format_isomp4::demuxer", "symphonia-warn-once");
                log::debug!(target: "symphonia_format_isomp4::demuxer", "hidden-symphonia-debug");
                log::trace!(target: "sendspin::synced_player", "hidden-sendspin-in-debug");
                ui.set_level(LogLevel::Trace).unwrap();
                log::trace!(target: "sendspin::synced_player", "hidden-sendspin-frame");
                log::trace!(target: "lianyin::sync_diagnostics::output", "output-trace-once");
                ui.set_level(LogLevel::Warn).unwrap();
                tracing::debug!(target: "cpal::host", "hidden-cpal-after-warn");
                log::debug!(target: "symphonia_format_isomp4::demuxer", "hidden-symphonia-after-warn");
                log::trace!(target: "sendspin::synced_player", "hidden-sendspin-after-warn");
                tracing::info!(target: "lianyin", "hidden-after-warn");
                log::info!(target: "lianyin_backend", "hidden-facade-after-warn");
                drop(ui);
                tracing::warn!(target: "lianyin_backend", "after-ui-backend-shutdown");
                // A second install must fail without replacing or closing the first.
                let another = tempfile::tempdir().unwrap();
                assert!(LogRuntime::start(another.path().into()).is_err());
                tracing::warn!(target: "lianyin", "original-still-live");
            }
        }
        runtime.shutdown();
        runtime.shutdown();
        assert!(!control.state().file_output_available);
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    for (mode, rust_log) in [
        ("default", None),
        (
            "custom",
            Some("error,lianyin::sync_diagnostics=debug,selectors::matching=debug"),
        ),
        ("fallback", Some("lianyin=invalid")),
        ("restart", None),
        ("no-file", None),
        ("saved-write", None),
        ("saved-restore", None),
        ("saved-reset", None),
    ] {
        let path = directory.path().join(mode);
        if mode == "no-file" {
            fs::write(&path, b"not a directory").unwrap();
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "tests::t3_process_logging_host_lifetime_bridge_reload_and_restart",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .env(DIRECTORY, &path)
            .env_remove("RUST_LOG");
        if let Some(rules) = rust_log {
            command.env("RUST_LOG", rules);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let platform = String::from_utf8_lossy(&output.stderr);
        if mode == "no-file" {
            assert!(platform.contains("platform-survives-file-failure"));
            continue;
        }
        let files: Vec<_> = fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        let content = fs::read_to_string(&files[0]).unwrap();
        match mode {
            "saved-write" | "saved-restore" => assert!(content.contains("saved-debug")),
            "saved-reset" => assert!(content.contains("restored-default")),
            "custom" => {
                for expected in [
                    "environment-overridden",
                    "custom-clock-detail",
                    "custom-selector-detail",
                ] {
                    assert!(content.contains(expected), "{content}");
                }
                assert!(!content.contains("hidden-"), "{content}");
            }
            "fallback" => {
                assert!(content.contains("fallback-info"));
                assert_eq!(content.matches("Invalid RUST_LOG").count(), 1);
            }
            _ => {
                for expected in [
                    "before-ui",
                    "facade-debug-once",
                    "tracing-debug-once",
                    "cpal-debug-once",
                    "symphonia-warn-once",
                    "output-trace-once",
                    "after-ui-backend-shutdown",
                    "original-still-live",
                ] {
                    assert_eq!(content.matches(expected).count(), 1, "{content}");
                    assert_eq!(platform.matches(expected).count(), 1, "{platform}");
                }
                assert!(!content.contains("hidden-"), "{content}");
                assert!(!platform.contains("hidden-"), "{platform}");
            }
        }
    }
}

#[test]
fn process_logging_failed_reload_preserves_last_successful_receipt() {
    let initial = filter::initial(None);
    let effective_filter = initial.filter.to_string();
    let (layer, handle) = reload::Layer::new(initial.filter);
    let subscriber = tracing_subscriber::registry().with(layer);
    let control = LogControl {
        inner: Arc::new(ControlInner {
            filter: handle,
            state: Mutex::new(LogState {
                level: Some(LogLevel::Info),
                source: LogSource::Default,
                effective_filter,
                file_output_available: false,
                dropped_records: 0,
                reset_on_restart: true,
            }),
            files: None,
            mutation: Mutex::new(()),
            preferences_path: None,
        }),
    };
    let before = control.state();
    drop(subscriber);
    assert!(matches!(control.set_level(LogLevel::Debug), Err(LogError::Reload(_))));
    assert_eq!(control.state(), before);
}

#[test]
fn process_logging_restart_policy_keeps_current_level_and_save_failure_keeps_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config/logging.json");
    let mut runtime = LogRuntime::start_with_preferences(directory.path().join("log"), path.clone()).unwrap();
    let control = runtime.control();
    control.set_level(LogLevel::Debug).unwrap();
    control.set_reset_on_restart(false).unwrap();
    assert_eq!(
        preferences::Preferences::load(&path).unwrap().initial(None).level,
        Some(LogLevel::Debug)
    );
    control.set_reset_on_restart(true).unwrap();
    assert_eq!(control.state().level, Some(LogLevel::Debug));
    assert_eq!(
        preferences::Preferences::load(&path).unwrap().initial(None).level,
        Some(LogLevel::Info)
    );
    control.set_reset_on_restart(false).unwrap();
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
    fs::write(path.parent().unwrap(), b"not a directory").unwrap();
    assert!(control.set_level(LogLevel::Warn).is_err());
    assert_eq!(control.state().level, Some(LogLevel::Debug));
    assert!(control.set_reset_on_restart(true).is_err());
    assert!(!control.state().reset_on_restart);
    tracing::debug!(target: "lianyin_backend::lifecycle", "debug-survives-save-failure");
    runtime.shutdown();
    let output: String = fs::read_dir(directory.path().join("log"))
        .unwrap()
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(output.contains("debug-survives-save-failure"));
}
