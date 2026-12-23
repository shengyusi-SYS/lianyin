use super::*;
use crate::db::{AcquiredMusicResourceInput, AppDb};
use lianyin_share::structs::{
    invoke::{MusicFileDetailTarget, ResourceFileDeleteOutcome},
    music_list::MusicList,
    resource::ResourceRetention,
};

fn cache(db: &AppDb, directory: &std::path::Path, music: &Music) -> (std::path::PathBuf, ResourceObservation) {
    let path = directory.join("cached.wav");
    std::fs::write(&path, b"retention-test-bytes").unwrap();
    db.register_acquired_music_resource(&AcquiredMusicResourceInput {
        music_id: music.meta.id.clone(),
        library_id: None,
        retention: ResourceRetention::Cache,
        local_path: lianyin_share::normalize_path(&path),
        file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap(),
        content_key: FileContentKey::from_blake3_hex(blake3::hash(b"retention-test-bytes").to_hex().as_str()).unwrap(),
    })
    .unwrap();
    let observation = db
        .get_music_resource_detail(&MusicFileDetailTarget::Music(music.meta.id.clone()))
        .unwrap()
        .unwrap()
        .resources
        .iter()
        .find(|resource| resource.local_path == lianyin_share::normalize_path(&path))
        .unwrap()
        .observation;
    (path, observation)
}

#[test]
fn resource_main_library_cleanup_preserves_references_other_copies_and_temporary_files() {
    use lianyin_share::structs::library::Library;
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main");
    let outside = directory.path().join("outside");
    std::fs::create_dir_all(main.join("child")).unwrap();
    std::fs::create_dir_all(main.join(".tmp")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut library = Library::new("main".into(), &main).unwrap();
    library.private.is_default = true;
    db.create_library(&library).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let queue = MusicList {
        id: "kept-queue".into(),
        ..Default::default()
    };
    db.create_music_list_tx(&queue, &[music.meta.id.clone()]).unwrap();
    let (registered, _) = cache(&db, &main, &music);
    let (other_copy, _) = cache(&db, &outside, &music);
    let unregistered = main.join("child/saved.mp3");
    std::fs::write(&unregistered, b"audio").unwrap();
    let note = main.join("notes.txt");
    let part = main.join(".tmp/writing.part");
    std::fs::write(&note, b"note").unwrap();
    std::fs::write(&part, b"partial").unwrap();
    assert_eq!(db.main_library_audio_stats().unwrap().files, 2);
    let result = db.clear_main_library_audio().unwrap();
    assert_eq!(result.deleted_files, 2);
    assert!(!registered.exists());
    assert!(!unregistered.exists());
    assert!(other_copy.exists() && note.exists() && part.exists());
    assert_eq!(db.get_list_music_ids(&queue.id).unwrap(), vec![music.meta.id.clone()]);
    assert!(db.get_music_file_detail(&music.meta.id).unwrap().is_some());
    assert_eq!(db.main_library_audio_stats().unwrap().files, 0);
}

#[test]
fn resource_audio_cache_cleanup_counts_and_removes_unregistered_completed_audio() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    std::fs::create_dir_all(db.audio_cache_dir()).unwrap();
    let orphan = db.audio_cache_dir().join("completed.wav");
    std::fs::write(&orphan, b"audio").unwrap();
    assert_eq!(db.audio_cache_stats().unwrap().bytes, 5);
    let result = db.clear_audio_cache().unwrap();
    assert_eq!((result.deleted_files, result.deleted_bytes), (1, 5));
    assert!(!orphan.exists());
}

#[test]
fn resource_retention_actual_reader_blocks_cleanup_until_file_is_dropped() {
    // T2: only the real reader File and AppDb filesystem/transaction handoff can
    // prove busy versus actual freed bytes; there is no mock lease registry.
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Kept title".into();
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let queue = MusicList {
        id: "retained-queue".into(),
        ..Default::default()
    };
    db.create_music_list_tx(&queue, &[music.meta.id.clone(), music.meta.id.clone()])
        .unwrap();
    let entries = db.get_list_entry_ids(&queue.id).unwrap();
    let (path, observation) = cache(&db, directory.path(), &music);
    let identity = crate::resource_reader::LocalResourceReadIdentity {
        origin: Default::default(),
        observation_revision: None,
        requested_music_id: music.meta.id.clone(),
        instance_id: observation.instance_id,
        content_key: None,
        file_version: Some(observation.file_version),
    };
    let file = crate::resource_reader::open_selected_file(&db, &path, &identity).unwrap();
    let result = db.clear_audio_cache().unwrap();
    assert_eq!(result.busy, 1);
    assert_eq!(result.deleted_bytes, 0);
    assert!(path.exists());
    drop(file);
    let result = db.clear_audio_cache().unwrap();
    assert_eq!((result.deleted_files, result.deleted_bytes), (1, 20));
    assert!(!path.exists());
    assert_eq!(db.get_list_entry_ids(&queue.id).unwrap(), entries);
    assert_eq!(
        db.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        "Kept title"
    );
    assert!(
        db.get_music_resource_detail(&MusicFileDetailTarget::Music(music.meta.id))
            .unwrap()
            .unwrap()
            .resources
            .is_empty()
    );
    assert_eq!(db.audio_cache_stats().unwrap().bytes, 0);
}

#[test]
fn resource_file_delete_observation_changes_and_missing_are_not_successful_freed_bytes() {
    // T2: a real changed file must remain, then a real missing file retires only
    // its precise resource while catalog data remains readable.
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let (path, observation) = cache(&db, directory.path(), &music);
    std::fs::write(&path, b"changed length").unwrap();
    let result = db.delete_music_resource_file(observation).unwrap();
    assert_eq!(result.outcome, ResourceFileDeleteOutcome::Changed);
    assert_eq!(result.deleted_bytes, 0);
    assert!(path.exists());
    assert_eq!(result.detail.unwrap().resources.len(), 1);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let failed = db.delete_music_resource_file(observation).unwrap();
    assert_eq!(failed.outcome, ResourceFileDeleteOutcome::Failed);
    assert_eq!(failed.deleted_bytes, 0);
    assert_eq!(failed.detail.unwrap().resources.len(), 1);
    std::fs::remove_dir(&path).unwrap();
    let result = db.delete_music_resource_file(observation).unwrap();
    assert_eq!(result.outcome, ResourceFileDeleteOutcome::AlreadyMissing);
    assert_eq!(result.deleted_bytes, 0);
    assert!(result.detail.unwrap().resources.is_empty());
    assert!(db.get_music_file_detail(&music.meta.id).unwrap().is_some());
    let repeated = db.delete_music_resource_file(observation).unwrap();
    assert_eq!(repeated.outcome, ResourceFileDeleteOutcome::AlreadyMissing);
    assert_eq!(repeated.deleted_bytes, 0);
}

#[test]
fn resource_file_delete_removes_only_selected_retained_copy_and_accounts_library() {
    // T2: physical unlink, exact resource retirement and library statistics
    // must agree while user references and the other actual file survive.
    use lianyin_share::structs::{invoke::ParentFilter, library::Library};
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    db.create_library(&Library::new("main".into(), directory.path()).unwrap())
        .unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Retained catalog".into();
    db.batch_insert_music(vec![music.clone()]).unwrap();
    db.set_music_liked(&music.meta.id, true).unwrap();
    let mut observations = Vec::new();
    for name in ["a.wav", "b.wav"] {
        let path = directory.path().join(name);
        std::fs::write(&path, b"copy").unwrap();
        db.register_acquired_music_resource(&AcquiredMusicResourceInput {
            music_id: music.meta.id.clone(),
            library_id: Some("main".into()),
            retention: ResourceRetention::Solidified,
            local_path: lianyin_share::normalize_path(&path),
            file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap())
                .unwrap(),
            content_key: FileContentKey::from_blake3_hex(blake3::hash(b"copy").to_hex().as_str()).unwrap(),
        })
        .unwrap();
        observations.push(
            db.get_music_resource_detail(&MusicFileDetailTarget::Music(music.meta.id.clone()))
                .unwrap()
                .unwrap()
                .resources
                .into_iter()
                .find(|file| file.local_path == lianyin_share::normalize_path(&path))
                .unwrap()
                .observation,
        );
    }
    let before = db.clear_audio_cache().unwrap();
    assert_eq!(before.deleted_files, 0);
    let result = db.delete_music_resource_file(observations[0]).unwrap();
    assert_eq!(result.outcome, ResourceFileDeleteOutcome::Deleted);
    assert_eq!(result.deleted_bytes, 4);
    assert!(!directory.path().join("a.wav").exists());
    assert_eq!(std::fs::read(directory.path().join("b.wav")).unwrap(), b"copy");
    let detail = result.detail.unwrap();
    assert_eq!(detail.resources.len(), 1);
    assert_eq!(detail.resources[0].observation, observations[1]);
    assert_eq!(detail.music.meta.title, "Retained catalog");
    let repeated = db.delete_music_resource_file(observations[0]).unwrap();
    assert_eq!(repeated.outcome, ResourceFileDeleteOutcome::AlreadyMissing);
    assert_eq!(repeated.deleted_bytes, 0);
    assert!(repeated.detail.is_none());
    let authoritative = db
        .get_music_resource_detail(&MusicFileDetailTarget::Music(music.meta.id.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(authoritative.resources.len(), 1);
    assert_eq!(authoritative.resources[0].observation, observations[1]);
    assert_eq!(std::fs::read(directory.path().join("b.wav")).unwrap(), b"copy");
    let library = db
        .get_list_library(Some(vec!["main".into()]), &ParentFilter::Any)
        .unwrap()
        .remove(0);
    assert_eq!(library.stats.total_size, 4);
    assert_eq!(library.stats.music_count, 1);
    assert_eq!(
        db.cleanup_catalog(&lianyin_share::structs::invoke::CleanupCatalogInvoke {
            library_id: None,
            limit: 20
        })
        .unwrap()
        .deleted,
        0
    );
}

#[test]
fn resource_retention_visible_part_creation_excludes_cleanup_on_another_connection() {
    // T2: the production creation path pauses precisely before its first File
    // lock. A second real connection runs ordinary cleanup with no busy wait.
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let cleaner = AppDb::new_for_test(directory.path()).unwrap();
    cleaner
        .sqlite
        .conn
        .lock()
        .unwrap()
        .busy_timeout(std::time::Duration::ZERO)
        .unwrap();
    let temporary = db.audio_cache_dir().join(".tmp");
    std::fs::create_dir_all(&temporary).unwrap();
    let mut file = db
        .sqlite
        .create_locked_audio_part_with_observer(&temporary, |path| {
            assert!(path.exists());
            let result = cleaner.clear_audio_cache().unwrap();
            assert_eq!(
                result.failed, 1,
                "SQLite writer barrier excludes cleanup before the first File lock"
            );
            assert_eq!(result.deleted_files, 0);
            assert!(path.exists());
        })
        .unwrap();
    use std::io::Write;
    file.write_all(b"complete bytes").unwrap();
    file.flush().unwrap();
    assert_eq!(cleaner.clear_audio_cache().unwrap().busy, 1);
    db.prepare_completed_audio_for_publication(file.as_file()).unwrap();
    assert_eq!(std::fs::read(file.path()).unwrap(), b"complete bytes");
    let (_, path) = file.keep().unwrap();
    let result = cleaner.clear_audio_cache().unwrap();
    assert_eq!((result.deleted_files, result.deleted_bytes), (1, 14));
    assert!(!path.exists());
}

#[test]
fn complete_copy_lifecycle_part_cleanup_preserves_user_files_and_unselected_roots() {
    use lianyin_share::structs::library::Library;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let main = directory.path().join("main");
    let ordinary = directory.path().join("ordinary");
    let disabled = directory.path().join("disabled");
    for (name, root, enabled, is_default) in [
        ("main", &main, true, true),
        ("ordinary", &ordinary, true, false),
        ("disabled", &disabled, false, false),
    ] {
        std::fs::create_dir_all(root.join(".tmp")).unwrap();
        let mut library = Library::new(name.into(), root).unwrap();
        library.private.enabled = enabled;
        library.private.is_default = is_default;
        db.create_library(&library).unwrap();
    }
    let cache_tmp = db.audio_cache_dir().join(".tmp");
    std::fs::create_dir_all(&cache_tmp).unwrap();
    let selected = [cache_tmp.clone(), main.join(".tmp")];
    let mut user_files = Vec::new();
    let mut abandoned = Vec::new();
    for temporary in &selected {
        let unknown = temporary.join("download.part");
        std::fs::write(&unknown, b"user download").unwrap();
        user_files.push(unknown);
        let file = db.create_locked_audio_part(temporary).unwrap();
        let (file, path) = file.keep().unwrap();
        drop(file);
        abandoned.push(path);
    }
    let active = db.create_locked_audio_part(&cache_tmp).unwrap();
    let relay = db.create_relay_scratch().unwrap();
    let buffer = relay.path().with_extension("part-relay-a12Bc3");
    std::fs::write(&buffer, b"active playback").unwrap();
    let protected = db.create_locked_audio_part(&main.join(".tmp")).unwrap();
    let (protected_file, protected_path) = protected.keep().unwrap();
    drop(protected_file);
    let outside = [
        ordinary.join(".tmp/resource-outside.part"),
        disabled.join(".tmp/resource-disabled.part"),
    ];
    for path in &outside {
        std::fs::write(path, b"not a current acquisition target").unwrap();
    }
    // Protection is supplied by the receipt owner; its parsing/startup behavior
    // is separately exercised by the actual PublicationWork startup regressions.
    db.cleanup_incomplete_audio_parts(&[protected_path.clone()]).unwrap();
    assert!(abandoned.iter().all(|path| !path.exists()));
    assert!(active.path().exists() && protected_path.exists());
    for path in &user_files {
        assert_eq!(std::fs::read(path).unwrap(), b"user download");
    }
    assert!(outside.iter().all(|path| path.exists()));
    let explicit = db.clear_audio_cache().unwrap();
    assert_eq!(explicit.busy, 2, "one acquisition and one relay");
    assert!(buffer.exists());
    let (lease, abandoned_marker) = relay.keep().unwrap();
    drop(lease);
    db.cleanup_incomplete_audio_parts(&[]).unwrap();
    assert!(!abandoned_marker.exists() && !buffer.exists());
    assert_eq!(
        explicit.deleted_files, 1,
        "explicit cleanup may remove the inactive protected application part"
    );
    assert!(!protected_path.exists());
    assert!(active.path().exists());
    for path in &user_files {
        assert_eq!(std::fs::read(path).unwrap(), b"user download");
    }
    assert!(outside.iter().all(|path| path.exists()));
    db.update_library("main".into(), |mut library| {
        library.private.enabled = false;
        Ok(library)
    })
    .unwrap();
    let file = db.create_locked_audio_part(&main.join(".tmp")).unwrap();
    let (file, disabled_default_part) = file.keep().unwrap();
    drop(file);
    db.cleanup_incomplete_audio_parts(&[]).unwrap();
    db.clear_audio_cache().unwrap();
    assert!(
        disabled_default_part.exists(),
        "a disabled default is not an automatic or temporary-cache cleanup target"
    );
}

#[test]
fn complete_copy_lifecycle_part_enumeration_does_not_hold_database_lock() {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let temporary = db.audio_cache_dir().join(".tmp");
    std::fs::create_dir_all(&temporary).unwrap();
    let file = db.create_locked_audio_part(&temporary).unwrap();
    let (file, path) = file.keep().unwrap();
    drop(file);
    let cleaner = db.sqlite.clone();
    let query_db = db.sqlite.clone();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let cleanup = std::thread::spawn(move || {
        cleaner.cleanup_incomplete_audio_parts_with_observer(&[], |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        })
    });
    let entered = entered_rx.recv_timeout(std::time::Duration::from_secs(5));
    let (queried_tx, queried_rx) = std::sync::mpsc::channel();
    let query = std::thread::spawn(move || {
        queried_tx.send(query_db.find_default_library()).unwrap();
    });
    let queried = queried_rx.recv_timeout(std::time::Duration::from_secs(5));
    // Always release the filesystem boundary before asserting, even if a
    // regression holds the connection and prevents the independent query.
    release_tx.send(()).unwrap();
    cleanup.join().unwrap().unwrap();
    query.join().unwrap();
    assert!(entered.is_ok(), "cleanup must reach directory enumeration");
    assert!(
        queried.is_ok(),
        "directory enumeration must not monopolize the DB connection"
    );
    assert!(queried.unwrap().unwrap().is_none());
    assert!(
        !path.exists(),
        "the candidate is still deleted under its narrow writer barrier"
    );
}

#[test]
fn resource_main_cleanup_rejects_unregistered_scan_observations_but_allows_new_observation() {
    // T2: exercise the actual file deletion and SQLite admission barrier together;
    // an in-memory guard test cannot prove the physical cleanup invalidates a scan.
    use lianyin_share::structs::library::Library;
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut library = Library::new("main".into(), &main).unwrap();
    library.private.is_default = true;
    db.create_library(&library).unwrap();
    let path = main.join("new.wav");
    std::fs::write(&path, b"unregistered audio").unwrap();
    let normalized = lianyin_share::normalize_path(&path);
    let mut page = db.get_music_scan_page(std::slice::from_ref(&normalized)).unwrap();
    assert!(page.existing.is_empty());
    let old_guard = page.new_paths.remove(&normalized).unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
    let mut music = lianyin_media::metadata::get_basic_music_info_from_version(&path, version);
    music.private.library_id = Some(library.meta.id.clone());

    assert_eq!(db.clear_main_library_audio().unwrap().deleted_files, 1);
    assert!(!path.exists());
    // Cover both page admission and the delayed Parse / Move fallback entry.
    assert!(
        !db.observe_scan_page(&[(music.clone(), version, None, Some(old_guard.clone()))])
            .unwrap()
            .observed
    );
    assert!(!db.observe_scan_resource(&music, version, &old_guard).unwrap().observed);
    assert!(db.get_music_file_detail(&music.meta.id).unwrap().is_none());

    std::fs::write(&path, b"new audio after cleanup").unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
    let mut music = lianyin_media::metadata::get_basic_music_info_from_version(&path, version);
    music.private.library_id = Some(library.meta.id.clone());
    let mut page = db.get_music_scan_page(std::slice::from_ref(&normalized)).unwrap();
    let fresh_guard = page.new_paths.remove(&normalized).unwrap();
    assert!(
        db.observe_scan_resource(&music, version, &fresh_guard)
            .unwrap()
            .observed
    );
    assert!(db.get_music_file_detail(&music.meta.id).unwrap().is_some());
    assert!(!db.observe_scan_resource(&music, version, &old_guard).unwrap().observed);

    drop(fresh_guard);
    drop(old_guard);
    assert!(!db.sqlite.scan_path_guards.lock().unwrap().contains_key(&normalized));
}
