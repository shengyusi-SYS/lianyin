//! Reset flow tests.
//!
//! Covers setup reset, activated storage cleanup and interrupted reset recovery.

use crate::lifecycle::bootstrap::{BootstrapLocal, BootstrapRunOutcome};
use crate::lifecycle::shutdown::finish_storage;
use crate::test_harness::TestHarness;
use lianyin_share::structs::library::Library;
use lianyin_share::structs::setup_state::{SetupProgress, SetupState};

// ━━ Reset from Setup (BootstrapLocal) ━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn reset_from_setup_clears_to_required() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    // Set a display name
    client
        .set_display_name("Test Device".to_string())
        .await
        .expect("set name");

    // Factory reset
    client.submit_factory_reset(false).await.expect("reset");

    // Verify setup state is back to Required
    let state = db.get_setup_state().expect("get setup state");
    assert!(
        matches!(state.progress, SetupProgress::Required),
        "After reset from setup, state should be Required: {state:?}"
    );
}

#[tokio::test]
async fn reset_from_setup_keep_covers() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();
    let (local, client) = BootstrapLocal::new(storage);

    tokio::spawn(local.run());

    // Reset with keep_covers=true
    client.submit_factory_reset(true).await.expect("reset with keep_covers");

    let state = db.get_setup_state().expect("get setup state");
    assert!(
        matches!(state.progress, SetupProgress::Required),
        "Reset with keep_covers should still reset to Required"
    );
}

// T2: an accepted reset can fail after SQL cleanup but before JSON cleanup.
#[tokio::test]
async fn accepted_setup_reset_exits_on_cleanup_failure_and_recovers_on_reopen() {
    let harness = TestHarness::new().expect("isolated profile");
    let storage = harness.new_storage_owner().expect("open fixture profile");
    let config = harness.data_dir().join("config");
    let blocker = config.join("frontend.json");
    std::fs::create_dir(&blocker).expect("obstruct removal of a profile JSON file");
    let marker = config.join("reset_in_progress");
    let (local, client) = BootstrapLocal::new(storage);
    let session = tokio::spawn(local.run());

    assert!(client.restart_setup_wizard(false).await.is_err());
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), session)
        .await
        .expect("setup must stop after the accepted cleanup failed")
        .expect("bootstrap session exits cleanly");
    assert!(matches!(outcome, BootstrapRunOutcome::Reset { .. }));
    assert!(marker.is_file());
    assert!(client.set_display_name("New setup".into()).await.is_err());
    drop(outcome);

    std::fs::remove_dir(&blocker).expect("remove temporary obstruction");
    let recovered = harness.new_storage_owner().expect("reopen and finish original reset");
    assert!(!marker.exists());
    assert!(matches!(
        recovered.app_db().get_setup_state().expect("recovered setup").progress,
        SetupProgress::Required
    ));
}

// ━━ Reset after activated storage handoff ━━━━━━━━━━━━━━━━━━

// T2: both normal shutdown and recovery before storage opens consume the same intent.
#[tokio::test]
async fn settings_reset_preserves_only_the_selected_profile_data() {
    use std::fs;

    use lianyin_share::structs::{commercial_authorization::CommercialAuthorizationState, invoke::FactoryResetMode};

    for mode in [FactoryResetMode::Basic, FactoryResetMode::Full] {
        for finish_before_reopen in [true, false] {
            let case = format!("{mode:?}, graceful={finish_before_reopen}");
            let keep_profile_data = mode == FactoryResetMode::Basic;
            let harness = TestHarness::new().expect("isolated profile");
            let profile = harness.data_dir();
            let storage = harness.new_storage_owner().expect("open fixture profile");
            let config = profile.join("config");
            let marker = config.join("reset_in_progress");
            let identity = config.join("identity.json");
            let authorization = config.join("commercial_authorization.json");
            let authorization_bytes =
                serde_json::to_vec(&CommercialAuthorizationState::default()).expect("local authorization fixture");
            fs::write(&authorization, &authorization_bytes).expect("persist local authorization fixture");

            let external_dir = tempfile::tempdir().expect("external library directory");
            let external = external_dir.path().join("track.flac");
            let cover = profile.join("covers/aaa/cover.webp");
            let main = profile.join("library/subfolder/track.flac");
            let audio_cache = profile.join("audio-cache/track.part");
            for path in [&cover, &main, &audio_cache, &external] {
                fs::create_dir_all(path.parent().expect("parent")).expect("create fixture directory");
                fs::write(path, b"fixture").expect("write fixture file");
            }

            let db = storage.app_db();
            let mut setup = SetupState::default();
            setup.mark_completed();
            db.save_setup_state(&setup).expect("complete setup in the fixture");
            let library = Library::new("external".into(), external_dir.path()).expect("external library fixture");
            db.create_library(&library)
                .expect("persist external library registration");
            let original_key = db.get_auth_identity().expect("original identity").public_key;

            db.request_factory_reset(mode).expect("record reset intent");
            let first_intent = fs::read(&marker).expect("read persisted intent");
            let other_mode = if keep_profile_data {
                FactoryResetMode::Full
            } else {
                FactoryResetMode::Basic
            };
            db.request_factory_reset(other_mode)
                .expect("accept only the first reset intent");
            assert_eq!(fs::read(&marker).expect("first intent"), first_intent, "{case}");
            assert!(main.is_file() && cover.is_file() && authorization.is_file(), "{case}");

            if finish_before_reopen {
                finish_storage(&storage).expect("complete graceful reset");
                assert!(!marker.exists(), "{case}");
                assert_eq!(identity.is_file(), keep_profile_data, "{case}");
                assert_eq!(main.is_file(), keep_profile_data, "{case}");
                assert!(!audio_cache.exists(), "{case}");
            }
            drop(storage);

            let reopened = harness.new_storage_owner().expect("reopen same profile");
            let db = reopened.app_db();
            let reopened_key = db.get_auth_identity().expect("identity after reopen").public_key;
            assert_eq!(reopened_key == original_key, keep_profile_data, "{case}");
            assert_eq!(db.get_peers().expect("self peer")[0].public_key, reopened_key, "{case}");
            assert_eq!(db.table_count("library").expect("library count"), 0, "{case}");
            assert_eq!(
                db.get_setup_state().expect("setup after reset").is_completed(),
                keep_profile_data,
                "{case}"
            );
            assert_eq!(cover.is_file(), keep_profile_data, "{case}");
            assert_eq!(main.is_file(), keep_profile_data, "{case}");
            assert_eq!(authorization.is_file(), keep_profile_data, "{case}");
            if keep_profile_data {
                assert_eq!(
                    fs::read(&authorization).expect("retained authorization"),
                    authorization_bytes,
                    "{case}"
                );
            }
            assert!(!audio_cache.exists(), "{case}");
            assert!(external.is_file(), "{case}");
            assert!(!marker.exists(), "{case}");
        }
    }
}

// ━━ Reset Recovery After Crash Marker ━━━━━━━━━━━━━━━━━━━━━━

#[tokio::test]
async fn reset_recovery_after_crash_marker() {
    let harness = TestHarness::new().expect("create harness");

    // Simulate an activated profile interrupted before cleanup.
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db();
    let mut state = SetupState::default();
    state.mark_completed();
    db.save_setup_state(&state).expect("save completed state");
    let library = Library::new("fixture".to_string(), &harness.data_dir().join("fixture")).expect("library fixture");
    db.create_library(&library).expect("persist library fixture");
    db.begin_factory_reset_marker().expect("write reset marker");
    drop(storage);

    // Opening storage is the production startup recovery boundary.
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db();
    let state = db.get_setup_state().expect("load recovered setup state");
    assert!(
        matches!(state.progress, SetupProgress::Required),
        "After crash-marker recovery, state should be Required: {state:?}"
    );
    assert_eq!(db.table_count("library").expect("count recovered libraries"), 0);
    assert!(!db.recover_factory_reset_if_needed().expect("marker must be cleared"));
}

#[tokio::test]
async fn double_reset_is_idempotent() {
    let harness = TestHarness::new().expect("create harness");
    let storage = harness.new_storage_owner().expect("create storage");
    let db = storage.app_db().clone();

    // First reset session
    {
        let (local, client) = BootstrapLocal::new(storage);
        tokio::spawn(local.run());
        client.submit_factory_reset(false).await.expect("first reset");
    } // run() exits with Reset, storage dropped

    // Second reset session — verify idempotency after restart
    let storage = harness.new_storage_owner().expect("create storage");
    {
        let (local, client) = BootstrapLocal::new(storage);
        tokio::spawn(local.run());
        client.submit_factory_reset(false).await.expect("second reset");
    }

    let state = db.get_setup_state().expect("get setup state");
    assert!(
        matches!(state.progress, SetupProgress::Required),
        "Double reset should still be Required"
    );
}
