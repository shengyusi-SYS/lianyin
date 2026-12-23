//! T1: one SQLite owner verifies defaults, inheritance and durable policy gates.
use super::*;
use lianyin_share::structs::{
    external_source::ExternalSourceKind,
    library::Library,
    music::{Music, MusicId, ScrapeStatus},
    resource::ResourceFileVersion,
};

#[test]
fn library_scan_policy_defaults_inherit_and_explicit_values_survive_reopen_and_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let key = iroh::SecretKey::generate().public();
    let store = SqliteStore::new(&path, key).unwrap();
    let mut root = Library::empty(uuid::Uuid::now_v7().to_string());
    root.meta.id = "local-root".into();
    root.meta.name = "Local test library".into();
    root.meta.path = dir.path().to_string_lossy().into_owned();
    store.create_library(&root).unwrap();
    let mut child = Library::empty(uuid::Uuid::now_v7().to_string());
    child.meta.id = "local-child".into();
    child.parent_id = Some(root.meta.id.clone());
    store.create_library(&child).unwrap();
    let local = store.library_scan_policy(&root.meta.id).unwrap();
    assert!(!local.basic_mode);
    assert!(local.auto_watch);
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    ))]
    assert!(
        local.watch_supported,
        "local roots expose automatic updates on supported app platforms"
    );
    for (id, kind) in [
        ("dav", ExternalSourceKind::WebDav),
        ("navidrome", ExternalSourceKind::Navidrome),
    ] {
        let mut remote = Library::empty(uuid::Uuid::now_v7().to_string());
        remote.meta.id = id.into();
        store.create_external_library(&remote, kind, false).unwrap();
        assert!(store.library_scan_policy(id).unwrap().basic_mode);
        assert!(!store.external_library_summary(id).unwrap().unwrap().1.auto_update);
    }
    let mut subscription = Library::empty(uuid::Uuid::now_v7().to_string());
    subscription.meta.id = "subscription".into();
    subscription.private.source = Some(lianyin_share::structs::sharing::ContentSource {
        origin_endpoint_id: "test-peer".into(),
        origin_id: "shared-library".into(),
        mode: lianyin_share::structs::sharing::SharedContentMode::Favorited,
        auto_update: false,
        ..Default::default()
    });
    store.create_library(&subscription).unwrap();
    assert!(store.library_scan_policy("subscription").unwrap().basic_mode);
    let mount = |id: &str, network| lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
        library_id: id.into(),
        network_mount: Some(network),
        ..Default::default()
    };
    assert!(store.set_library_scan_policy(&mount("subscription", true)).is_err());
    let (network, _) = store.set_library_scan_policy(&mount(&root.meta.id, true)).unwrap();
    assert!(network.network_mount && network.basic_mode);
    assert_eq!(store.library_scan_policy(&child.meta.id).unwrap(), network);
    let (local, _) = store.set_library_scan_policy(&mount(&root.meta.id, false)).unwrap();
    assert!(!local.basic_mode);
    store
        .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: root.meta.id.to_string(),
            basic_mode: Some(true),
            auto_watch: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(store.library_scan_policy(&child.meta.id).unwrap().basic_mode);
    assert!(!store.library_scan_policy(&child.meta.id).unwrap().auto_watch);
    assert!(
        store
            .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
                library_id: child.meta.id.to_string(),
                basic_mode: Some(false),
                auto_watch: None,
                ..Default::default()
            })
            .unwrap_err()
            .is::<LibraryScanPolicyError>()
    );
    store
        .update_library(root.meta.id.clone(), |_| Ok(root.clone()))
        .unwrap();
    drop(store);
    let reopened = SqliteStore::new(&path, key).unwrap();
    assert!(reopened.library_scan_policy(&root.meta.id).unwrap().basic_mode);
    assert!(!reopened.library_scan_policy(&root.meta.id).unwrap().auto_watch);
    assert!(reopened.library_scan_policy(&child.meta.id).unwrap().basic_mode);
    let mut rows = reopened
        .get_list_library(
            Some(vec![child.meta.id.clone(), "dav".into(), child.meta.id.clone()]),
            &lianyin_share::structs::invoke::ParentFilter::Any,
        )
        .unwrap();
    let roots = reopened.attach_library_settings(&mut rows).unwrap();
    assert_eq!(rows.len(), 3);
    for index in [0, 2] {
        assert!(rows[index].private.scan_policy.basic_mode);
        assert!(!rows[index].private.scan_policy.auto_watch);
        assert!(rows[index].private.external.is_none());
    }
    assert_eq!(roots.get("dav").map(String::as_str), Some("dav"));
    assert_eq!(
        rows[1].private.external.as_ref().unwrap().kind,
        ExternalSourceKind::WebDav
    );
    assert!(!rows[1].private.external.as_ref().unwrap().auto_update);
}

#[test]
fn library_scan_policy_deferred_hash_is_version_bound_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let key = iroh::SecretKey::generate().public();
    let store = SqliteStore::new(&path, key).unwrap();
    let root = Library::empty(uuid::Uuid::now_v7().to_string());
    store.create_library(&root).unwrap();
    store
        .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: root.meta.id.to_string(),
            basic_mode: Some(true),
            auto_watch: None,
            ..Default::default()
        })
        .unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.private.library_id = Some(root.meta.id.clone());
    music.private.local_path = dir.path().join("deferred.wav").to_string_lossy().into_owned();
    music.private.scrape_status = ScrapeStatus::Completed;
    let version = ResourceFileVersion {
        size: 100,
        modified_ns: Some(101),
    };
    let first = store.observe_local_resource(&music, version).unwrap();
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert!(store.request_completed_resource_hash(first).unwrap());
    drop(store);
    let store = SqliteStore::new(&path, key).unwrap();
    store.reset_in_progress_resource_hashes().unwrap();
    let mut options = lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
        library_id: root.meta.id.clone(),
        network_mount: Some(true),
        basic_mode: Some(false),
        ..Default::default()
    };
    let (network, _) = store.set_library_scan_policy(&options).unwrap();
    assert!(network.network_mount && !network.basic_mode);
    let origin = &store.playback_file_origins(&[first.instance_id]).unwrap()[&first.instance_id];
    assert!(origin.network_mount && !origin.independent());
    assert_eq!(origin.root.as_ref(), Some(&root.meta.id));
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert!(!store.request_completed_resource_hash(first).unwrap());
    options.network_mount = Some(false);
    options.basic_mode = Some(true);
    store.set_library_scan_policy(&options).unwrap();
    let claim = store.claim_next_resource_hash().unwrap().unwrap();
    assert_eq!(claim.observation, first);
    let changed = ResourceFileVersion {
        modified_ns: Some(102),
        ..version
    };
    assert!(store.prepare_resource_hash(&claim, changed).unwrap().is_none());
    assert!(!store.request_completed_resource_hash(first).unwrap());
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    store
        .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: root.meta.id.to_string(),
            basic_mode: Some(false),
            auto_watch: None,
            ..Default::default()
        })
        .unwrap();
    let claim = store.claim_next_resource_hash().unwrap().unwrap();
    assert_eq!(claim.observation.file_version, changed);
    assert!(claim.observation.revision > first.revision);
}

#[test]
fn library_scan_policy_unknown_technical_values_only_retain_current_file_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), iroh::SecretKey::generate().public()).unwrap();
    let root = Library::empty(uuid::Uuid::now_v7().to_string());
    store.create_library(&root).unwrap();
    store
        .set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
            library_id: root.meta.id.to_string(),
            basic_mode: Some(true),
            auto_watch: None,
            ..Default::default()
        })
        .unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Current file".into();
    music.meta.artist = "Synthetic artist".into();
    music.meta.duration_ms = 2_400;
    music.detail.bitrate = 128;
    music.private.local_path = dir.path().join("same.wav").to_string_lossy().into_owned();
    music.private.library_id = Some(root.meta.id.clone());
    music.private.scrape_status = ScrapeStatus::Pending;
    let version = ResourceFileVersion {
        size: 100,
        modified_ns: Some(100),
    };
    let original = store.observe_local_resource(&music, version).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    let task = store.commit_resource_metadata(&task, &music).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();

    // The same version's tags-only refresh preserves still-applicable values.
    let mut basic = music.clone();
    basic.meta.duration_ms = 0;
    basic.detail.bitrate = 0;
    let task = store.claim_resource_metadata_for_refresh(original).unwrap().unwrap();
    let task = store.commit_resource_metadata(&task, &basic).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();
    let current = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(current.meta.duration_ms, 2_400);
    assert_eq!(current.detail.bitrate, 128);

    // Unique-source continuity keeps MusicId, but cannot keep a previous
    // version's unknown technical properties. Current playback can fill them.
    let changed = store
        .observe_local_resource(
            &basic,
            ResourceFileVersion {
                modified_ns: Some(200),
                ..version
            },
        )
        .unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    let task = store.commit_resource_metadata(&task, &basic).unwrap().unwrap();
    assert_eq!(task.music_id, music.meta.id);
    store.finish_resource_metadata(&task, true).unwrap();
    let current = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(current.meta.duration_ms, 0);
    assert_eq!(current.detail.bitrate, 0);
    assert!(
        store
            .fill_resource_playback_duration(original, 3_200)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.fill_resource_playback_duration(changed, 3_200).unwrap(),
        Some(music.meta.id.clone())
    );
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .meta
            .duration_ms,
        3_200
    );
}
