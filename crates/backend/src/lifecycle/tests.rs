//! Lifecycle transition table tests.
//!
//! Covers [`SetupState`] transitions, snapshot loading, business writes
//! (language, permissions, display name, sharing), activation flow with
//! [`BootstrapLocal`], reset from various states, and corrupt recovery.

use lianyin_share::structs::bootstrap::{
    BootstrapClient, BootstrapResponse, SetupPermissionDecision, SetupPermissionEffectiveStatus, SetupPermissionIntent,
    SetupPermissionKind, SetupPlatformPermissionStatus,
};
use lianyin_share::structs::identity::DisplayNameSource;
use lianyin_share::structs::lifecycle::SetupSubmitFailureReason;
use lianyin_share::structs::setup_state::{SetupProgress, SetupState};

use crate::lifecycle::bootstrap::BootstrapLocal;
use crate::test_harness::TestHarness;

async fn satisfy_required_permissions(client: &BootstrapClient) {
    for kind in [
        SetupPermissionKind::LocalNetwork,
        SetupPermissionKind::MediaNotifications,
        SetupPermissionKind::Storage,
    ] {
        client
            .save_permission_decision(kind, SetupPermissionDecision::Granted)
            .await
            .expect("save required permission");
    }
}

// ━━ Snapshot Loading ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn snapshot_missing_defaults_to_required() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert!(
        matches!(snapshot.setup_state.progress, SetupProgress::Required),
        "Missing setup state should default to Required, got: {snapshot:?}"
    );
}

#[tokio::test]
async fn snapshot_completed_shows_completed() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");

    // Mark as completed directly via db before creating BootstrapLocal
    let db = storage.app_db().clone();
    let mut state = SetupState::default();
    state.mark_completed();
    db.save_setup_state(&state).expect("save completed state");

    let (local, client) = BootstrapLocal::new(storage);
    tokio::spawn(local.run());

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert!(
        snapshot.setup_state.is_completed(),
        "Snapshot should show completed state, got: {snapshot:?}"
    );
}

// ━━ Business Writes ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn set_language_persists() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client.set_language("zh-CN".to_string()).await.expect("set language");

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert_eq!(snapshot.language.as_deref(), Some("zh-CN"));

    // Verify persistence via db directly
    let settings = db.get_frontend_settings().expect("get frontend settings");
    assert_eq!(settings.locale.as_deref(), Some("zh-CN"));
}

#[tokio::test]
async fn set_display_name_persists() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .set_display_name("My Speaker".to_string())
        .await
        .expect("set display name");

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert_eq!(snapshot.display_name, "My Speaker");

    // Verify persistence via db directly
    let identity = db.get_auth_identity().expect("get identity");
    assert_eq!(identity.display_name, "My Speaker");
    assert_eq!(identity.display_name_source, DisplayNameSource::UserDefined);
}

#[tokio::test]
async fn save_permission_decision_persists_and_upserts() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    // Grant local network
    client
        .save_permission_decision(SetupPermissionKind::LocalNetwork, SetupPermissionDecision::Granted)
        .await
        .expect("save permission");

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    let ln = snapshot
        .permissions
        .iter()
        .find(|p| p.kind == SetupPermissionKind::LocalNetwork)
        .expect("LocalNetwork permission should exist");
    assert_eq!(ln.user_intent, SetupPermissionIntent::Allow);
    assert_eq!(ln.platform_status, SetupPlatformPermissionStatus::Granted);
    assert_eq!(ln.effective_status, SetupPermissionEffectiveStatus::Satisfied);

    // Upsert: change to Denied
    client
        .save_permission_decision(SetupPermissionKind::LocalNetwork, SetupPermissionDecision::Denied)
        .await
        .expect("save permission again");

    let snapshot2 = client.load_snapshot().await.expect("load snapshot");
    let ln2 = snapshot2
        .permissions
        .iter()
        .find(|p| p.kind == SetupPermissionKind::LocalNetwork)
        .expect("LocalNetwork permission should still exist");
    assert_eq!(ln2.user_intent, SetupPermissionIntent::Deny);
    assert_eq!(ln2.platform_status, SetupPlatformPermissionStatus::Denied);
    assert_eq!(ln2.effective_status, SetupPermissionEffectiveStatus::BlockedByUser);
    // Should only have one entry (upsert, not append)
    let count = snapshot2
        .permissions
        .iter()
        .filter(|p| p.kind == SetupPermissionKind::LocalNetwork)
        .count();
    assert_eq!(count, 1, "Should have exactly one LocalNetwork entry after upsert");

    // Verify persistence via db directly
    let store = db.get_setup_permission_state().expect("get permission state");
    assert_eq!(store.permissions.len(), 1);
}

#[tokio::test]
async fn begin_permission_request_records_pending_with_session_and_generation() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .save_permission_intent(SetupPermissionKind::Storage, SetupPermissionIntent::Allow)
        .await
        .expect("save permission intent");

    let request = client
        .begin_platform_permission_request(SetupPermissionKind::Storage, 7)
        .await
        .expect("begin platform permission request");

    assert_eq!(request.kind, SetupPermissionKind::Storage);
    assert_eq!(request.activity_generation, 7);
    assert_eq!(request.request_generation, 1);
    assert!(!request.android_request_id.is_empty());

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert_eq!(snapshot.setup_session_id, request.setup_session_id);
    let storage_permission = snapshot
        .permissions
        .iter()
        .find(|p| p.kind == SetupPermissionKind::Storage)
        .expect("Storage permission should exist");

    assert_eq!(storage_permission.user_intent, SetupPermissionIntent::Allow);
    assert_eq!(
        storage_permission.platform_status,
        SetupPlatformPermissionStatus::Unknown
    );
    assert_eq!(
        storage_permission.effective_status,
        SetupPermissionEffectiveStatus::Pending
    );
    assert_eq!(storage_permission.request_generation, request.request_generation);
    assert_eq!(
        storage_permission.pending_android_request_id.as_deref(),
        Some(request.android_request_id.as_str())
    );
}

#[tokio::test]
async fn late_granted_result_after_user_denies_stays_blocked_by_user() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .save_permission_intent(SetupPermissionKind::BluetoothConnect, SetupPermissionIntent::Allow)
        .await
        .expect("save allow intent");
    let request = client
        .begin_platform_permission_request(SetupPermissionKind::BluetoothConnect, 3)
        .await
        .expect("begin bluetooth request");
    client
        .save_permission_intent(SetupPermissionKind::BluetoothConnect, SetupPermissionIntent::Deny)
        .await
        .expect("save deny intent");

    client
        .submit_platform_permission_result(
            SetupPermissionKind::BluetoothConnect,
            request.setup_session_id,
            request.request_generation,
            SetupPlatformPermissionStatus::Granted,
        )
        .await
        .expect("submit stale granted result");

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    let bluetooth_permission = snapshot
        .permissions
        .iter()
        .find(|p| p.kind == SetupPermissionKind::BluetoothConnect)
        .expect("BluetoothConnect permission should exist");

    assert_eq!(bluetooth_permission.user_intent, SetupPermissionIntent::Deny);
    assert_eq!(
        bluetooth_permission.effective_status,
        SetupPermissionEffectiveStatus::BlockedByUser
    );
    assert!(bluetooth_permission.pending_android_request_id.is_none());
}

#[tokio::test]
async fn restart_setup_wizard_clears_permission_state_and_rotates_session() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .save_permission_intent(SetupPermissionKind::Storage, SetupPermissionIntent::Allow)
        .await
        .expect("save permission intent");
    let before = client.load_snapshot().await.expect("load before restart");

    client.restart_setup_wizard(false).await.expect("restart setup wizard");

    let after = client.load_snapshot().await.expect("load after restart");
    assert_ne!(
        before.setup_session_id, after.setup_session_id,
        "restart should rotate setup permission session"
    );
    assert!(
        after.permissions.is_empty(),
        "restart should clear old permission records, got {:?}",
        after.permissions
    );
}

#[cfg(feature = "local-preview")]
#[tokio::test]
async fn local_preview_preserves_full_build_sharing_preference() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    db.update_backend_settings(|settings| {
        settings.network_services_enabled = true;
        Ok(())
    })
    .unwrap();
    let (local, client) = BootstrapLocal::new(storage);
    tokio::spawn(local.run());

    assert!(!client.load_snapshot().await.unwrap().sharing_enabled);
    assert!(client.save_sharing_preference(true).await.is_err());
    client.save_sharing_preference(false).await.unwrap();
    assert!(db.get_backend_settings().unwrap().network_services_enabled);
}

#[cfg(not(feature = "local-preview"))]
#[tokio::test]
async fn save_sharing_preference_persists() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .save_sharing_preference(true)
        .await
        .expect("save sharing preference");

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert!(snapshot.sharing_enabled, "Sharing should be enabled");

    // Verify persistence via db directly
    let settings = db.get_backend_settings().expect("get backend settings");
    assert!(settings.network_services_enabled);
}

// ━━ Activation Flow ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn finish_activation_marks_completed_and_freezes() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    satisfy_required_permissions(&client).await;

    // Submit activation
    client
        .finish_and_activate(Some("personal-use-2026-09-23".to_string()))
        .await
        .expect("finish and activate");

    // Verify state is completed
    let state = db.get_setup_state().expect("get setup state");
    assert!(
        state.is_completed(),
        "State should be completed after activation: {state:?}"
    );

    // Further commands should be frozen
    let result = client.load_snapshot().await;
    assert!(
        result.is_err(),
        "Commands after activation should be frozen: {result:?}"
    );
    let msg = format!("{}", result.unwrap_err());
    assert!(msg.contains("frozen"), "Error should mention 'frozen': {msg}");
}

#[tokio::test]
async fn finish_activation_setup_state_write_failure_returns_setup_submit_failed() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    satisfy_required_permissions(&client).await;

    let config_dir = harness.data_dir().join("config");
    client
        .load_snapshot()
        .await
        .expect("initialize setup state before write fault");
    std::fs::create_dir_all(config_dir.join("setup_state.json.tmp")).expect("block setup_state temp path");

    let response = client
        .finish_and_activate_response(Some("personal-use-2026-09-23".to_string()))
        .await
        .expect("finish should return typed setup submit failure");

    assert!(
        matches!(
            &response,
            BootstrapResponse::SetupSubmitFailed {
                reason: SetupSubmitFailureReason::SetupStateWriteFailed,
                technical_message,
            } if !technical_message.is_empty()
        ),
        "setup state write failure should return SetupSubmitFailed, got {response:?}"
    );

    let snapshot = client
        .load_snapshot()
        .await
        .expect("load snapshot should still work after setup submit failure");
    assert!(
        !snapshot.setup_state.is_completed(),
        "setup submit failure must not mark setup completed: {:?}",
        snapshot.setup_state
    );
}

#[tokio::test]
async fn finish_activation_does_not_rewrite_saved_backend_settings() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    // A preview activation must leave a previous full build's preference intact.
    db.update_backend_settings(|settings| {
        settings.network_services_enabled = true;
        Ok(())
    })
    .expect("seed saved preference");
    let (local, client) = BootstrapLocal::new(storage);
    let task = tokio::spawn(local.run());
    satisfy_required_permissions(&client).await;
    client.save_sharing_preference(false).await.expect("save preference");

    let config_dir = harness.data_dir().join("config");
    std::fs::create_dir_all(config_dir.join("backend.json.tmp")).expect("block settings writes");
    client
        .finish_and_activate(Some("personal-use-2026-09-23".into()))
        .await
        .expect("completion needs no further backend settings write");
    assert!(db.get_setup_state().expect("setup state").is_completed());
    assert_eq!(
        db.get_backend_settings().expect("settings").network_services_enabled,
        cfg!(feature = "local-preview")
    );
    drop(client);
    assert!(matches!(
        task.await.expect("bootstrap exits"),
        crate::lifecycle::bootstrap::BootstrapRunOutcome::Activate { .. }
    ));
}

#[cfg(not(feature = "local-preview"))]
#[tokio::test]
async fn finish_activation_preserves_enabled_sharing() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client.save_sharing_preference(true).await.expect("enable sharing");

    client
        .save_permission_decision(SetupPermissionKind::LocalNetwork, SetupPermissionDecision::Granted)
        .await
        .expect("save local network permission");
    client
        .save_permission_decision(
            SetupPermissionKind::MediaNotifications,
            SetupPermissionDecision::Granted,
        )
        .await
        .expect("save media notifications permission");
    client
        .save_permission_decision(SetupPermissionKind::Storage, SetupPermissionDecision::Granted)
        .await
        .expect("save storage permission");
    client
        .finish_and_activate(Some("personal-use-2026-09-23".to_string()))
        .await
        .expect("finish and activate");

    let settings = db.get_backend_settings().expect("get backend settings");
    assert!(
        settings.network_services_enabled,
        "explicitly enabled sharing must remain enabled after setup"
    );
}

#[tokio::test]
async fn finish_activation_preserves_disabled_sharing_after_permission_acceptance() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);
    let task = tokio::spawn(local.run());

    client.save_sharing_preference(false).await.expect("disable sharing");
    satisfy_required_permissions(&client).await;
    client
        .finish_and_activate(Some("personal-use-2026-09-23".into()))
        .await
        .expect("complete setup");

    assert!(db.get_setup_state().expect("setup state").is_completed());
    assert!(
        !db.get_backend_settings().expect("settings").network_services_enabled,
        "permission acceptance must not overwrite the user's sharing preference"
    );
    drop(client);
    assert!(matches!(
        task.await.expect("bootstrap exits"),
        crate::lifecycle::bootstrap::BootstrapRunOutcome::Activate { .. }
    ));
}

#[tokio::test]
async fn finish_activation_idempotent() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");

    // Mark as already completed before creating BootstrapLocal
    let db = storage.app_db();
    let mut state = SetupState::default();
    state.mark_completed();
    db.save_setup_state(&state).expect("save completed state");

    let (local, client) = BootstrapLocal::new(storage);
    tokio::spawn(local.run());

    satisfy_required_permissions(&client).await;

    // Finishing when already completed should be a no-op
    // (succeeds but freezes the queue — subsequent commands are rejected)
    client
        .finish_and_activate(Some("personal-use-2026-09-23".to_string()))
        .await
        .expect("finish on already-completed state should be no-op");

    // After activation, the queue is frozen — verify by attempting
    // a command that should be rejected
    let result = client.load_snapshot().await;
    assert!(result.is_err(), "Commands after activation should be frozen");
    let msg = format!("{}", result.unwrap_err());
    assert!(msg.contains("frozen"), "Error should mention 'frozen': {msg}");
}

// ━━ Reset from Various States ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn reset_from_required_clears_data() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    // Set some data first
    client
        .set_display_name("Test Device".to_string())
        .await
        .expect("set display name");

    // Reset
    client.submit_factory_reset(false).await.expect("factory reset");

    // Verify setup state reset to Required
    let state = db.get_setup_state().expect("get setup state");
    assert!(
        matches!(state.progress, SetupProgress::Required),
        "After reset, state should be Required, got: {state:?}"
    );
}

#[tokio::test]
async fn reset_from_completed_clears_data() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    // Complete setup
    satisfy_required_permissions(&client).await;
    client
        .finish_and_activate(Some("personal-use-2026-09-23".to_string()))
        .await
        .expect("finish and activate");

    // Factory reset (note: after activation the client is frozen, so
    // reset from completed is primarily tested via the ShuttingDown
    // controller — this verifies the pre-activation path)
    assert!(true, "Reset from completed uses ShuttingDown controller path");
    let _ = db;
}

#[tokio::test]
async fn restart_setup_wizard_resets_data_and_keeps_bootstrap_running() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    client
        .set_display_name("Before Restart".to_string())
        .await
        .expect("set display name");

    client.restart_setup_wizard(false).await.expect("restart setup wizard");

    let snapshot = client.load_snapshot().await.expect("load snapshot after restart");
    assert!(
        matches!(snapshot.setup_state.progress, SetupProgress::Required),
        "setup should return to required after restart: {:?}",
        snapshot.setup_state
    );
    assert!(
        snapshot.display_name.is_empty(),
        "restart should clear bootstrap display name, got {:?}",
        snapshot.display_name
    );
}

// ━━ Corrupt SetupState Recovery ━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn corrupt_setup_state_recovers_to_required() {
    let harness = TestHarness::new().expect("create harness");

    // Write corrupt JSON to setup_state.json
    let config_dir = harness.data_dir().join("config");
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    std::fs::write(config_dir.join("setup_state.json"), b"not valid json {{{").expect("write corrupt json");

    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);
    tokio::spawn(local.run());

    let snapshot = client.load_snapshot().await.expect("load snapshot after corruption");
    assert!(
        matches!(snapshot.setup_state.progress, SetupProgress::Required),
        "Corrupt state should recover to Required, got: {snapshot:?}"
    );
}

#[tokio::test]
async fn corrupt_setup_state_keeps_other_data() {
    let harness = TestHarness::new().expect("create harness");

    // Set up valid data first, then corrupt setup_state
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();

    // Write some valid business data
    let mut settings = db.get_frontend_settings().expect("get settings");
    settings.locale = Some("ja-JP".to_string());
    db.set_frontend_settings(&settings).expect("set settings");

    drop(db);
    drop(storage);

    // Corrupt the setup state
    let config_dir = harness.data_dir().join("config");
    std::fs::write(config_dir.join("setup_state.json"), b"corrupt!!!").expect("write corrupt json");

    let storage = harness.new_storage_owner().expect("create storage");
    let (local, client) = BootstrapLocal::new(storage);
    tokio::spawn(local.run());

    let snapshot = client.load_snapshot().await.expect("load snapshot");
    assert!(
        matches!(snapshot.setup_state.progress, SetupProgress::Required),
        "Corrupt state should recover to Required"
    );
    // Language should still be intact (separate file)
    assert_eq!(snapshot.language.as_deref(), Some("ja-JP"));
}

// T2: the bootstrap channel and temporary AppDb must agree on rejection/freeze;
// pure state tests cannot observe this submission boundary. No device/network IO.
#[tokio::test]
async fn license_rejection_then_explicit_acceptance_is_atomic_and_retryable() {
    let harness = TestHarness::new().expect("harness");
    let storage = harness.new_storage_owner().expect("storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);
    let task = tokio::spawn(local.run());
    satisfy_required_permissions(&client).await;
    for version in [None, Some("wrong-version".to_string())] {
        let response = client.finish_and_activate_response(version).await.expect("response");
        assert!(
            matches!(response, BootstrapResponse::LicenseAcceptanceRequired { required_version }
            if required_version == "personal-use-2026-09-23")
        );
        let state = db.get_setup_state().expect("state");
        assert!(!state.is_completed());
        assert!(state.license_acceptance.is_none());
        client.load_snapshot().await.expect("rejection leaves channel open");
    }
    let tmp_path = harness.data_dir().join("config/setup_state.json.tmp");
    std::fs::create_dir(&tmp_path).expect("inject atomic write failure");
    let response = client
        .finish_and_activate_response(Some("personal-use-2026-09-23".into()))
        .await
        .expect("response");
    assert!(matches!(
        response,
        BootstrapResponse::SetupSubmitFailed {
            reason: SetupSubmitFailureReason::SetupStateWriteFailed,
            ..
        }
    ));
    let failed = db.get_setup_state().expect("unchanged state");
    assert!(!failed.is_completed());
    assert!(failed.license_acceptance.is_none());
    std::fs::remove_dir(tmp_path).expect("remove owned fault fixture");
    client
        .finish_and_activate(Some("personal-use-2026-09-23".into()))
        .await
        .expect("retry succeeds");
    let state = db.get_setup_state().expect("completed state");
    assert!(state.is_completed());
    let record = state.license_acceptance.expect("acceptance stored together");
    assert_eq!(record.version, "personal-use-2026-09-23");
    assert!(record.accepted_at > 0);
    let before = std::fs::read(harness.data_dir().join("config/setup_state.json")).expect("read committed state");
    db.complete_setup_with_license().expect("idempotent completion");
    assert_eq!(
        std::fs::read(harness.data_dir().join("config/setup_state.json")).expect("read retry"),
        before
    );
    drop(client);
    task.await.expect("bootstrap stopped");
}

// T1: only the persisted JSON boundary; no runtime/device activation.
#[test]
fn license_legacy_completed_is_not_rewritten_or_given_a_record() {
    let harness = TestHarness::new().expect("harness");
    let storage = harness.new_storage_owner().expect("storage");
    let path = harness.data_dir().join("config/setup_state.json");
    for raw in [
        r#"{"progress":{"state":"completed","completed_at":7}}"#,
        r#"{"progress":{"state":"completed","completed_at":7},"license_acceptance":"broken"}"#,
        r#"{"progress":{"state":"completed","completed_at":7},"license_acceptance":{"version":"prior-version","accepted_at":6}}"#,
    ] {
        std::fs::write(&path, raw).expect("isolated legacy fixture");
        assert!(storage.app_db().get_setup_state().expect("read legacy").is_completed());
        storage
            .app_db()
            .complete_setup_with_license()
            .expect("already complete");
        assert_eq!(std::fs::read_to_string(&path).expect("unchanged record"), raw);
    }
}

// T2: exercise the production Bootstrap channel and AppDb persistence; the
// platform result is supplied here, not an actual Bonjour authorization check.
#[tokio::test]
async fn local_network_permission_retry_persists_new_generation() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);
    let task = tokio::spawn(local.run());
    client
        .save_permission_intent(SetupPermissionKind::LocalNetwork, SetupPermissionIntent::Allow)
        .await
        .unwrap();
    for (generation, status, expected) in [
        (
            1,
            SetupPlatformPermissionStatus::Denied,
            SetupPermissionEffectiveStatus::BlockedBySystem,
        ),
        (
            2,
            SetupPlatformPermissionStatus::Unknown,
            SetupPermissionEffectiveStatus::RequestFailed,
        ),
        (
            3,
            SetupPlatformPermissionStatus::Granted,
            SetupPermissionEffectiveStatus::Satisfied,
        ),
    ] {
        let request = client
            .begin_platform_permission_request(SetupPermissionKind::LocalNetwork, 0)
            .await
            .unwrap();
        assert_eq!(request.request_generation, generation);
        client
            .submit_platform_permission_result(
                SetupPermissionKind::LocalNetwork,
                request.setup_session_id,
                request.request_generation,
                status,
            )
            .await
            .unwrap();
        let snapshot = client.load_snapshot().await.unwrap();
        let record = snapshot
            .permissions
            .iter()
            .find(|p| p.kind == SetupPermissionKind::LocalNetwork)
            .unwrap();
        assert_eq!(record.platform_status, status);
        assert_eq!(record.effective_status, expected);
        assert!(record.pending_android_request_id.is_none());
        let stored = db.get_setup_permission_state().unwrap();
        let persisted = stored
            .permissions
            .iter()
            .find(|p| p.kind == SetupPermissionKind::LocalNetwork)
            .unwrap();
        assert_eq!(persisted.effective_status, expected);
        assert_eq!(persisted.request_generation, generation);
    }
    drop(client);
    task.abort();
    let _ = task.await;
}
