//! T2: durable handoff and restart use real locked files and AppDb.
use super::*;
use crate::music_player::audio_input::test_samples::decode_fixture_samples;
use lianyin_share::structs::{library::Library, music::Music};

// T2: a committed choice must be visible to playback even if rebuilding
// unrelated library metadata is temporarily unavailable.
#[test]
fn audio_retention_commit_does_not_depend_on_reloading_the_library_summary() {
    use lianyin_share::structs::{
        invoke::SetLibraryScanPolicyInvoke,
        settings::AudioRetention::{Direct, Save},
    };
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    db.create_library(&Library::new("mount".into(), dir.path()).unwrap())
        .unwrap();
    db.set_audio_retention(Save).unwrap();
    let patch = |choice| SetLibraryScanPolicyInvoke {
        library_id: "mount".into(),
        network_mount: Some(true),
        retention: Some(choice),
        ..Default::default()
    };
    db.set_library_scan_policy(&patch(Some(Save))).unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("lianyin.db")).unwrap();
    let view: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name='catalog_library_summary'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute_batch("DROP VIEW catalog_library_summary").unwrap();
    db.set_audio_retention(Direct).unwrap();
    let sender = db.complete_copy_sender();
    assert!(sender.policy_for(None).is_none());
    assert_eq!(sender.library_retention(Some("mount")).selected, Some(Save));
    let applied = db.set_library_scan_policy(&patch(None)).unwrap();
    assert_eq!(applied.retention.effective(), Direct);
    assert!(sender.policy_for(Some("mount")).is_none());
    conn.execute_batch(&view).unwrap();
    sender.refresh_policy(&db);
    assert!(sender.policy_for(Some("mount")).is_none());
}

fn wave() -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&40u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8000u32.to_le_bytes());
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&4u32.to_le_bytes());
    bytes.extend_from_slice(&[0, 0, 0, 32]);
    bytes
}
fn fixture() -> (tempfile::TempDir, AppDb, MusicId, CacheWriter) {
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Retained title".into();
    let id = music.meta.id.clone();
    db.batch_insert_music(vec![music]).unwrap();
    let writer = CacheWriter::new(db.clone(), Some(id.clone()), None, wave().len() as u64, None).unwrap();
    (directory, db, id, writer)
}
fn local_path(db: &AppDb, id: &MusicId) -> PathBuf {
    db.resolve_music_resources(id)
        .unwrap()
        .into_iter()
        .find_map(|candidate| {
            if let ResourceLocator::LocalFile { path } = candidate.locator {
                Some(path.into())
            } else {
                None
            }
        })
        .expect("complete original reference must resolve locally")
}

#[test]
fn ios_file_container_receipt_recovers_renamed_complete_audio_after_update() {
    use crate::platform::ios_container_paths::ManagedContainerPaths;
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("00000000-0000-4000-8000-000000000001");
    let home = temp.path().join("00000000-0000-4000-8000-000000000002");
    let profile_suffix = "Library/Application Support/lianyin";
    let profile = old.join(profile_suffix);
    let db = AppDb::new_for_test(&profile).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    let id = music.meta.id.clone();
    db.batch_insert_music(vec![music]).unwrap();
    let bytes = wave();
    let mut writer = CacheWriter::new(db.clone(), Some(id.clone()), None, bytes.len() as u64, None).unwrap();
    writer.write_chunk(0, &bytes);
    let (file, receipt_path) = persist_completion(&mut writer).unwrap();
    let mut receipt: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
    let final_path = receipt.library_dir.join("completed.wav");
    std::fs::rename(&receipt.part_path, &final_path).unwrap();
    receipt.final_path = Some(final_path);
    save_receipt(&receipt_path, &receipt).unwrap();
    drop(file);
    drop(writer);
    drop(db);
    std::fs::rename(&old, &home).unwrap();
    let profile = home.join(profile_suffix);
    let db = AppDb::new_for_test(&profile).unwrap();
    let paths = ManagedContainerPaths::new(&home, &profile).unwrap();
    db.relocate_ios_managed_paths(&paths).unwrap();
    let receipt_path = home.join(receipt_path.strip_prefix(&old).unwrap());
    let mut receipt: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
    relocate_receipt(&receipt_path, &mut receipt, &paths).unwrap();
    recover_pending(&db);
    let published = local_path(&db, &id);
    assert_eq!(std::fs::read(&published).unwrap(), bytes);
    assert_eq!(
        decode_fixture_samples(File::open(&published).unwrap(), None).samples,
        [0.0, 0.25]
    );
    let mut saved: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
    assert!(
        !saved.relocate(&paths),
        "saved receipt is already in the current container"
    );
    assert!(saved.library_dir.starts_with(&home));
    assert!(saved.part_path.starts_with(&home));
    assert!(saved.final_path.unwrap().starts_with(&home));
    recover_pending(&db);
    assert_eq!(local_path(&db, &id), published);
}

#[test]
fn complete_copy_lifecycle_restart_recovers_nonsequential_complete_bytes_and_cleanup_is_terminal() {
    let (directory, db, id, mut writer) = fixture();
    let bytes = wave();
    writer.write_chunk(24, &bytes[24..]);
    writer.write_chunk(24, &bytes[24..]);
    assert!(!writer.is_complete(), "overlap cannot substitute for missing bytes");
    writer.write_chunk(0, &bytes[..24]);
    assert!(writer.is_complete());
    let (file, receipt) = persist_completion(&mut writer).unwrap();
    drop(file);
    drop(writer);
    drop(db);
    let reopened = AppDb::new_for_test(directory.path()).unwrap();
    recover_pending(&reopened);
    let path = local_path(&reopened, &id);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        decode_fixture_samples(File::open(&path).unwrap(), None).samples,
        [0.0, 0.25]
    );
    recover_pending(&reopened);
    assert_eq!(local_path(&reopened, &id), path, "restart replay must be idempotent");
    // The real default notifier retains the receipt without a ready scheduler.
    assert!(receipt.exists());
    let cleared = reopened.clear_audio_cache().unwrap();
    assert_eq!(cleared.deleted_files, 1);
    assert!(!path.exists());
    assert!(!receipt.exists());
    assert!(!recover_pending(&reopened));
    assert!(reopened.resolve_music_resources(&id).unwrap().is_empty());
    assert_eq!(
        reopened.get_list_music(vec![id]).unwrap()[0].meta.title,
        "Retained title"
    );
}

#[test]
fn complete_copy_lifecycle_recovery_distinguishes_filter_from_disabled_library() {
    for filtered in [true, false] {
        let (directory, db, id, _) = fixture();
        let root = directory.path().join("solidified");
        std::fs::create_dir(&root).unwrap();
        let mut library = Library::new("frozen".into(), &root).unwrap();
        library.private.is_default = true;
        let library_id = library.meta.id.clone();
        db.create_library(&library).unwrap();
        db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
            .unwrap();
        db.set_skip_lossy_upscales(filtered).unwrap();
        let bytes = wave();
        let mut writer = CacheWriter::new(db.clone(), Some(id.clone()), None, bytes.len() as u64, None).unwrap();
        writer.facts.derivation = lianyin_share::structs::resource::FileDerivation {
            lossy_source: Some(true),
            upscaled: Some(true),
        };
        writer.write_chunk(0, &bytes);
        let (file, _) = persist_completion(&mut writer).unwrap();
        drop(file);
        db.set_skip_lossy_upscales(!filtered).unwrap();
        if !filtered {
            db.update_library(library_id, |mut library| {
                library.private.enabled = false;
                Ok(library)
            })
            .unwrap();
        }
        recover_pending(&db);
        drop(db);
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let path = local_path(&db, &id);
        assert!(path.starts_with(db.audio_cache_dir()));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let candidate = db.resolve_music_resources(&id).unwrap().remove(0);
        assert_eq!(candidate.retention, Some(ResourceRetention::Cache));
        let facts = db
            .acquired_file_facts(
                candidate.observation.unwrap().instance_id,
                &candidate.content_key.unwrap(),
            )
            .unwrap();
        assert_eq!(facts[0].1.filtered_on_acquisition, Some(filtered));
    }
}

#[test]
fn cache_publish_selected_peer_key_mismatch_is_terminal() {
    let (_directory, db, id, _) = fixture();
    let bytes = wave();
    let expected = FileContentKey::from_blake3_hex(blake3::hash(b"different original file").to_hex().as_str()).unwrap();
    let mut writer = CacheWriter::new(db.clone(), Some(id.clone()), None, bytes.len() as u64, Some(expected)).unwrap();
    writer.write_chunk(0, &bytes);
    assert!(writer.try_finalize().is_none());
    assert!(matches!(writer.verification.get(), Some(Verification::Mismatch)));
    assert!(db.music_resource_content_key(&id).unwrap().is_none());
    assert!(db.resolve_music_resources(&id).unwrap().is_empty());
    assert!(
        !recover_pending(&db),
        "a proven content mismatch cannot recover with another retry"
    );
    assert!(db.resolve_music_resources(&id).unwrap().is_empty());
}

#[tokio::test]
async fn cache_publish_last_received_bytes_settle_only_eligible_plays() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Release {
        BeforeReceipt,
        DuringWrite,
        FirstReportDuringWrite,
    }
    use Release::*;
    for release in [BeforeReceipt, DuringWrite, FirstReportDuringWrite] {
        let (directory, db, id, mut writer) = fixture();
        let root = directory.path().join("main");
        std::fs::create_dir(&root).unwrap();
        let mut library = Library::new("main".into(), &root).unwrap();
        library.private.is_default = true;
        db.create_library(&library).unwrap();
        db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
            .unwrap();
        let mut owner = PublicationWork::new(&db);
        let shared = PlaybackEligibility::default();
        let original = Arc::new(());
        if release != FirstReportDuringWrite {
            shared.presented(&original, &db.complete_copy_sender().retention());
        }
        db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Cache)
            .unwrap();
        let other = Arc::new(());
        shared.presented(&other, &db.complete_copy_sender().retention());
        let bytes = wave();
        writer.write_chunk(0, &bytes[..30]);
        if release == BeforeReceipt {
            drop(original);
            shared.receiving()
        } else {
            shared.receiving();
            if release == FirstReportDuringWrite {
                // The final speaker report can establish eligibility after
                // network receipt, before the queued write reaches disk.
                db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
                    .unwrap();
                shared.presented(&original, &db.complete_copy_sender().retention());
            }
            drop(original);
        };
        writer.write_chunk(30, &bytes[30..]);
        shared.seal(&mut Some(writer));
        owner.drain().await;
        let path = local_path(&db, &id);
        assert_eq!(path.starts_with(&root), release != BeforeReceipt, "{release:?}");
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(db.resolve_music_resources(&id).unwrap().len(), 1);
        if release == BeforeReceipt {
            db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
                .unwrap();
            shared.presented(&Arc::new(()), &db.complete_copy_sender().retention());
            owner.drain().await;
            assert!(local_path(&db, &id).starts_with(&root));
            assert_eq!(db.resolve_music_resources(&id).unwrap().len(), 1);
        }
    }
}

#[test]
fn cache_publish_unverified_legacy_receipt_stays_out_of_retries() {
    let (_directory, db, id, mut writer) = fixture();
    writer.write_chunk(0, &wave());
    let (file, path) = persist_completion(&mut writer).unwrap();
    drop(file);
    let mut receipt: Receipt = serde_json::from_reader(File::open(&path).unwrap()).unwrap();
    receipt.facts = None;
    save_receipt(&path, &receipt).unwrap();
    assert!(!recover_pending(&db));
    db.cleanup_incomplete_audio_parts(&protected_parts(&db).unwrap())
        .unwrap();
    assert!(db.resolve_music_resources(&id).unwrap().is_empty());
    assert_eq!(std::fs::read(&receipt.part_path).unwrap(), wave());
}

#[tokio::test]
async fn complete_copy_lifecycle_owner_finishes_without_reader_drop_or_active_runtime() {
    let (_directory, db, id, writer) = fixture();
    let mut owner = PublicationWork::new(&db);
    let mut writer = Some(writer);
    writer.as_mut().unwrap().write_chunk(0, &wave());
    CacheWriter::handoff_complete(&mut writer);
    assert!(writer.is_none());
    // Shutdown also drains accepted work if startup dispatch has not run yet.
    owner.shutdown().await;
    assert_eq!(std::fs::read(local_path(&db, &id)).unwrap(), wave());
}

#[test]
fn complete_copy_lifecycle_explicit_pending_cleanup_cannot_republish() {
    let (_directory, db, id, mut writer) = fixture();
    writer.write_chunk(0, &wave());
    let (file, receipt) = persist_completion(&mut writer).unwrap();
    drop(file);
    assert_eq!(db.clear_audio_cache().unwrap().deleted_files, 1);
    assert!(!receipt.exists());
    assert!(!recover_pending(&db));
    assert!(db.resolve_music_resources(&id).unwrap().is_empty());
}

#[test]
fn complete_copy_lifecycle_restart_between_rename_and_sql_keeps_one_file() {
    let (directory, db, id, mut writer) = fixture();
    writer.write_chunk(0, &wave());
    let (file, receipt_path) = persist_completion(&mut writer).unwrap();
    let mut receipt: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
    let final_path = db.audio_cache_dir().join("interrupted-publication.wav");
    receipt.final_path = Some(final_path.clone());
    save_receipt(&receipt_path, &receipt).unwrap();
    std::fs::rename(&receipt.part_path, &final_path).unwrap();
    drop(file);
    drop(writer);
    drop(db);
    let reopened = AppDb::new_for_test(directory.path()).unwrap();
    assert!(reopened.resolve_music_resources(&id).unwrap().is_empty());
    recover_pending(&reopened);
    assert_eq!(local_path(&reopened, &id), final_path);
    assert_eq!(std::fs::read(&final_path).unwrap(), wave());
    recover_pending(&reopened);
    assert_eq!(reopened.resolve_music_resources(&id).unwrap().len(), 1);
}

#[test]
fn complete_copy_lifecycle_user_deleted_catalog_is_not_recreated_by_recovery() {
    let (_directory, db, id, mut writer) = fixture();
    writer.write_chunk(0, &wave());
    let (file, _) = persist_completion(&mut writer).unwrap();
    drop(file);
    db.delete_music_by_ids(&[id.as_str().to_owned()]).unwrap();
    recover_pending(&db);
    assert!(db.get_list_music(vec![id.clone()]).unwrap().is_empty());
    assert!(db.resolve_music_resources(&id).unwrap().is_empty());
}

#[tokio::test]
async fn complete_copy_lifecycle_startup_does_not_clean_parts_when_receipt_is_corrupt() {
    let (_directory, db, _id, mut writer) = fixture();
    writer.write_chunk(0, &wave());
    let (file, receipt) = persist_completion(&mut writer).unwrap();
    let part = file.path().to_owned();
    drop(file);
    std::fs::write(&receipt, b"{interrupted receipt").unwrap();
    let mut work = PublicationWork::new(&db);
    work.start(db);
    // Joining the real owner also joins startup recovery and automatic cleanup.
    work.shutdown().await;
    assert_eq!(std::fs::read(part).unwrap(), wave());
    assert!(receipt.exists());
}

#[tokio::test]
async fn complete_copy_lifecycle_recovery_rebuilds_committed_redirects_for_list_notification() {
    use crate::{emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use lianyin_share::structs::{
        emit::Emt,
        music_list::{ListKind, MusicList},
    };
    for local_registration_committed in [false, true] {
        let (_directory, db, requested, mut writer) = fixture();
        let mut canonical = Music::default();
        canonical.meta.id = MusicId::new();
        canonical.meta.title = "Canonical retained title".into();
        let effective = canonical.meta.id.clone();
        db.batch_insert_music(vec![canonical]).unwrap();
        let bytes = wave();
        let mut canonical_writer =
            CacheWriter::new(db.clone(), Some(effective.clone()), None, bytes.len() as u64, None).unwrap();
        canonical_writer.write_chunk(0, &bytes);
        canonical_writer.try_finalize().unwrap();
        // The pre-existing copy already completed its delivery in the earlier run.
        // Leave only the interrupted acquisition receipt for this recovery assertion.
        for entry in std::fs::read_dir(receipt_dir(&db)).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "json") {
                std::fs::remove_file(path).unwrap();
            }
        }
        db.create_music_list_tx(
            &MusicList {
                id: "notification-queue".into(),
                kind: ListKind::Queue,
                ..Default::default()
            },
            &[requested.clone()],
        )
        .unwrap();
        writer.write_chunk(0, &bytes);
        let (file, receipt_path) = persist_completion(&mut writer).unwrap();
        drop(file);
        let key = FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap();
        let candidate = db.local_resources_for_content_key(&key).unwrap().remove(0);
        // Same committed alias boundary as an external source confirmation; lose
        // its in-memory result before the independent local publication registers.
        db.adopt_readable_resource(&requested, candidate.observation.unwrap(), &key)
            .unwrap();
        let receipt: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
        assert!(receipt.confirmation.is_none());
        if local_registration_committed {
            let mut receipt = receipt;
            let published = db.audio_cache_dir().join("committed-before-receipt.wav");
            receipt.final_path = Some(published.clone());
            save_receipt(&receipt_path, &receipt).unwrap();
            std::fs::rename(&receipt.part_path, &published).unwrap();
            db.register_acquired_music_resource(&crate::db::AcquiredMusicResourceInput {
                music_id: requested.clone(),
                library_id: receipt.library_id.clone(),
                retention: receipt.retention,
                local_path: lianyin_share::normalize_path(&published),
                file_version: receipt.file_version,
                content_key: key.clone(),
            })
            .unwrap();
            // Crash boundary: SQL is committed, the persisted receipt still has no
            // confirmation. Registration replay cannot rely on its empty delta.
            let stored: Receipt = serde_json::from_reader(File::open(&receipt_path).unwrap()).unwrap();
            assert!(stored.confirmation.is_none());
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let scheduler = ScrapeScheduler::new(db.clone(), Arc::new(EmitSender { emt_tx: tx }), shutdown.clone(), None);
        scheduler.prepare().await.unwrap();
        let mut work = PublicationWork::new(&db);
        work.start(db.clone());
        let update = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(Emt::MusicMetadataUpdated(update)) = rx.recv().await {
                    if update
                        .redirects
                        .iter()
                        .any(|route| route.previous_id == requested && route.effective_id == effective)
                    {
                        break update;
                    }
                }
            }
        })
        .await
        .expect("durable recovery must deliver the old requested ID to list consumers");
        let raw = db.get_list_music_ids("notification-queue").unwrap().remove(0);
        assert_eq!(raw, requested);
        // The actual emitted contract contains both halves required by the existing
        // projected_metadata consumer: raw-reference route and final display row.
        let route = update.redirects.iter().find(|route| route.previous_id == raw).unwrap();
        let displayed = update.metas.iter().find(|meta| meta.id == route.effective_id).unwrap();
        assert_eq!(displayed.title, "Canonical retained title");
        assert_eq!(displayed.content_key.as_ref(), Some(&key));
        assert_eq!(route.effective_id, effective);
        work.shutdown().await;
        shutdown.cancel();
    }
}

#[test]
fn complete_copy_lifecycle_interrupted_promotion_releases_only_unregistered_destination() {
    let (directory, db, id, mut writer) = fixture();
    let main = directory.path().join("main");
    std::fs::create_dir(&main).unwrap();
    let mut library = Library::new("old-main".into(), &main).unwrap();
    library.private.is_default = true;
    db.create_library(&library).unwrap();
    writer.write_chunk(0, &wave());
    let cached = writer.try_finalize().unwrap();
    drop(writer);
    let source = db.resolve_music_resources(&id).unwrap().remove(0);
    let observation = source.observation.unwrap();
    let mut receipt = Receipt {
        music_id: id.clone(),
        library_id: Some(library.meta.id.clone()),
        library_dir: main,
        retention: ResourceRetention::Solidified,
        promoting: Some(observation),
        part_path: cached.clone(),
        file_version: observation.file_version,
        content_key: source.content_key.clone(),
        expected_key: source.content_key,
        facts: Some(Default::default()),
        skip_lossy_upscales: false,
        final_path: None,
        final_version: None,
        external: None,
        confirmation: None,
    };
    let path = receipt_dir(&db).join("interrupted.json");
    placement::place(&db, &path, &mut receipt, &cached, &File::open(&cached).unwrap(), None).unwrap();
    let placed = receipt.final_path.unwrap();
    assert!(placed.exists());
    db.update_library(library.meta.id, |mut library| {
        library.private.enabled = false;
        Ok(library)
    })
    .unwrap();
    drop(db);
    let reopened = AppDb::new_for_test(directory.path()).unwrap();
    // The initial cache receipt still awaits its scheduler notification.
    recover_pending(&reopened);
    assert!(!placed.exists() && !path.exists());
    assert_eq!(std::fs::read(local_path(&reopened, &id)).unwrap(), wave());
}

/// T2: use the published file, real policy, and a replay grant at the host's
/// presentation boundary. The transport path is covered by the shared-list journey.
#[tokio::test]
async fn cache_management_replay_filters_only_known_lossy_upscales_and_manual_save_keeps_evidence() {
    use lianyin_share::structs::{
        invoke::{GetAudioCachePageInvoke, MusicFileDetailTarget, SaveToLibraryInvoke},
        resource::FileDerivation,
    };
    for upscaled in [false, true] {
        let (directory, db, id, mut writer) = fixture();
        let main = directory.path().join("main");
        std::fs::create_dir(&main).unwrap();
        let mut library = Library::new("main".into(), &main).unwrap();
        library.private.is_default = true;
        db.create_library(&library).unwrap();
        let facts = FileDerivation {
            lossy_source: Some(true),
            upscaled: Some(upscaled),
        };
        writer.facts.derivation = facts;
        writer.write_chunk(0, &wave());
        writer.try_finalize().unwrap();
        drop(writer);
        let mut work = PublicationWork::new(&db);
        db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
            .unwrap();
        let page = || {
            db.audio_cache_page(GetAudioCachePageInvoke { offset: 0, limit: 1 })
                .unwrap()
        };
        let cached = page().items.into_iter().next().unwrap().file;
        let sender = db.complete_copy_sender();
        sender.replay(&db, cached.observation, &cached.content_key, &sender.retention());
        work.drain().await;
        assert_eq!(page().total, u32::from(upscaled));
        if upscaled {
            let detail = db
                .get_music_resource_detail(&MusicFileDetailTarget::Resource(cached.observation.instance_id))
                .unwrap()
                .unwrap();
            let action = detail
                .resources
                .into_iter()
                .find(|f| f.observation == cached.observation)
                .and_then(|f| f.save_to_library)
                .unwrap();
            assert_eq!(action, SaveToLibraryInvoke::Cache(cached.clone()));
            save_to_library(&db, action).unwrap();
            assert_eq!(page().total, 0);
        }
        assert_eq!(db.clear_audio_cache().unwrap().deleted_files, 0);
        work.shutdown().await;
        drop(db);
        let db = AppDb::new_for_test(directory.path()).unwrap();
        assert!(local_path(&db, &id).starts_with(&main));
        assert_eq!(db.file_derivation(&cached.content_key).unwrap(), facts);
    }
}

#[test]
fn cache_management_selected_copy_keeps_the_original_for_main_library_membership() {
    use lianyin_share::structs::invoke::{MusicFileDetailTarget, SaveToLibraryInvoke};
    // T2: an explicit file selection must keep the entry that opened the detail.
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let main = dir.path().join("main");
    std::fs::create_dir(&main).unwrap();
    let mut library = Library::new("main".into(), &main).unwrap();
    library.private.is_default = true;
    db.create_library(&library).unwrap();
    let album = main.join("album");
    std::fs::create_dir(&album).unwrap();
    let mut child = Library::new("album".into(), &album).unwrap();
    child.parent_id = Some("main".into());
    db.create_library(&child).unwrap();
    let original = MusicId::new();
    let key = FileContentKey::from_blake3_hex(blake3::hash(&wave()).to_hex().as_str()).unwrap();
    let [a, b] = [
        (original.clone(), dir.path().join("other.wav"), None),
        (MusicId::new(), album.join("saved.wav"), Some("album".into())),
    ]
    .map(|(id, path, library_id)| {
        let mut music = Music::default();
        music.meta.id = id;
        music.private.library_id = library_id;
        music.private.local_path = lianyin_share::normalize_path(&path);
        std::fs::write(&path, wave()).unwrap();
        let version = lianyin_media::file_identity::resource_file_version(&path.metadata().unwrap()).unwrap();
        let file = db.observe_local_resources(&[(music, version)]).unwrap()[0];
        db.confirm_resource_content(file, &key).unwrap();
        file
    });
    let from_music = db
        .get_music_resource_detail(&MusicFileDetailTarget::Music(original.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(from_music.selected_resource, Some(a.instance_id));
    let expected = SaveToLibraryInvoke::Existing {
        selection: None,
        original_id: original.clone(),
        content_key: key.clone(),
    };
    assert!(
        from_music
            .resources
            .iter()
            .any(|file| file.save_to_library.as_ref() == Some(&expected))
    );
    let select = || {
        db.get_music_resource_detail_for(&MusicFileDetailTarget::Resource(b.instance_id), Some(&original))
            .unwrap()
            .unwrap()
    };
    let action = select().selected_file().unwrap().save_to_library.clone();
    assert_eq!(action.as_ref(), Some(&expected));
    save_to_library(&db, action.unwrap()).unwrap();
    assert!(select().selected_file().unwrap().save_to_library.is_none());
    assert_eq!(db.acquired_file_facts(b.instance_id, &key).unwrap()[0].0, original);
}

#[test]
fn catalog_correction_saves_and_publishes_only_the_selected_original_for_existing_bytes() {
    use crate::db::RemoteMusicLocalizationInput;
    use lianyin_share::structs::{
        invoke::{
            CatalogEditOutcome::{Applied, Stale},
            CorrectCatalogPositionInvoke::{Merge, Split},
            MusicFileDetailTarget,
        },
        music::MusicMeta,
    };
    let dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(dir.path()).unwrap();
    let main = dir.path().join("main");
    std::fs::create_dir(&main).unwrap();
    let mut library = Library::new("main".into(), &main).unwrap();
    library.private.is_default = true;
    library.private.shared = true;
    db.create_library(&library).unwrap();

    let path = main.join("saved.wav");
    std::fs::write(&path, wave()).unwrap();
    let key = FileContentKey::from_blake3_hex(blake3::hash(&wave()).to_hex().as_str()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.private.local_path = lianyin_share::normalize_path(&path);
    music.private.library_id = Some("main".into());
    let version = lianyin_media::file_identity::resource_file_version(&path.metadata().unwrap()).unwrap();
    let file = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
    db.confirm_resource_content(file, &key).unwrap();
    let summaries = ["Original", "Compilation", "Private"].map(|album| {
        let id = MusicId::new();
        RemoteMusicLocalizationInput {
            requested_music_id: id.clone(),
            resolved_music_id: id.clone(),
            meta: MusicMeta {
                id,
                content_key: Some(key.clone()),
                title: "Song".into(),
                album: album.into(),
                track_number: 1,
                ..Default::default()
            },
        }
    });
    let ids = db
        .localize_remote_music_batch("issuer", &summaries)
        .unwrap()
        .local_music_ids;
    assert!(ids.iter().all(|id| id == &music.meta.id));
    let detail = || {
        db.get_music_resource_detail(&MusicFileDetailTarget::Music(music.meta.id.clone()))
            .unwrap()
            .unwrap()
    };
    let original = detail();
    assert_eq!(original.positions.len(), 3);
    let entry = |name: &str| {
        original
            .positions
            .iter()
            .map(|g| &g.entries[0])
            .find(|e| e.basis.album == name)
            .unwrap()
    };
    let source = entry("Compilation");
    let old = source.save_to_library.clone().unwrap();
    let target = entry("Original").selection.clone();
    assert_eq!(
        db.correct_catalog_position(Merge {
            source: source.selection.clone(),
            target
        })
        .unwrap(),
        Applied
    );
    assert_eq!(save_to_library(&db, old).unwrap(), Stale);
    let result = detail();
    assert_eq!(result.positions.len(), 2);
    let merged = result.positions.iter().find(|p| p.entries.len() == 2).unwrap();
    assert_eq!(merged.entries[0].basis.album, "Original");
    let action = merged.entries[1].save_to_library.clone().unwrap();
    let stats = || {
        db.get_list_library(
            Some(vec!["main".into()]),
            &lianyin_share::structs::invoke::ParentFilter::Any,
        )
        .unwrap()
        .remove(0)
        .stats
    };
    let bytes = stats().total_size;
    for _ in 0..2 {
        assert_eq!(save_to_library(&db, action.clone()).unwrap(), Applied);
    }
    assert_eq!(db.acquired_file_facts(file.instance_id, &key).unwrap().len(), 1);
    use lianyin_share::structs::music_list::{SortField, SortOrder};
    let personal = || {
        db.query_library_musics(
            "",
            None,
            10,
            &SortField::Title,
            &SortOrder::Asc,
            crate::db::CatalogRange::Personal,
            true,
        )
        .unwrap()
    };
    let before = personal();
    assert_eq!(before.total, 1);
    assert_eq!(
        before.items[0].selection.as_ref().unwrap().member_id,
        source.selection.member_id
    );
    assert_eq!((stats().music_count, stats().total_size), (1, bytes));
    assert_eq!(
        db.query_ordered_music_ids_for_library_scope("main", false, &SortField::Title, &SortOrder::Asc, false)
            .unwrap(),
        vec![music.meta.id.clone()]
    );
    let shared = db
        .get_public_exact_music_scopes(std::slice::from_ref(&music.meta.id))
        .unwrap()
        .remove(0);
    let sources = shared.catalog_metadata.meta.position_sources.unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].album, "Compilation");
    assert_eq!(
        sources[0].origin.as_ref().unwrap().entry,
        summaries[1].requested_music_id
    );
    // Saving changes the visible locations. Split the refreshed occurrence.
    let selected = detail()
        .positions
        .into_iter()
        .flat_map(|p| p.entries)
        .find(|e| e.selection.member_id == source.selection.member_id)
        .unwrap()
        .selection;
    assert_eq!(
        db.correct_catalog_position(Split { source: selected }).unwrap(),
        Applied
    );
    assert_eq!(personal().total, 1, "splitting must not admit the unselected edition");
    let second = detail()
        .positions
        .into_iter()
        .flat_map(|p| p.entries)
        .find(|e| e.basis.album == "Original")
        .unwrap();
    assert_eq!(save_to_library(&db, second.save_to_library.unwrap()).unwrap(), Applied);
    assert_eq!(db.acquired_file_facts(file.instance_id, &key).unwrap().len(), 2);
    assert_eq!((stats().music_count, stats().total_size), (2, bytes));
    let physical = db.main_library_audio_stats().unwrap();
    assert_eq!((physical.files, physical.bytes), (1, wave().len() as u64));
    assert_eq!(stats().total_size, physical.bytes);
    let visible = personal();
    assert_eq!(visible.total, 2);
    assert_eq!(
        visible
            .items
            .into_iter()
            .map(|m| m.selection.unwrap().member_id)
            .collect::<std::collections::BTreeSet<_>>(),
        [source.selection.member_id, second.selection.member_id].into()
    );
    assert_eq!(
        db.query_ordered_music_ids_for_library_scope("main", false, &SortField::Title, &SortOrder::Asc, false)
            .unwrap(),
        vec![music.meta.id.clone(), music.meta.id.clone()]
    );
    // A remote album page and an album search hit may grant only that
    // edition, even if the exact file is available from both albums.
    use lianyin_share::structs::query::{AlbumSortField, GetAlbumTracksQuery};
    let albums = db
        .query_public_shared_library_albums("main", 0, 10, false, &AlbumSortField::Name, &SortOrder::Asc)
        .unwrap();
    assert_eq!(
        albums.items.iter().map(|a| a.album.as_str()).collect::<Vec<_>>(),
        ["Compilation", "Original"]
    );
    let receiving_dir = tempfile::tempdir().unwrap();
    let receiver = AppDb::new_for_test(receiving_dir.path()).unwrap();
    for album in albums.items {
        let page = db
            .public_catalog_album_detail(&GetAlbumTracksQuery {
                object_id: album.object_id,
                scope: album.scope,
                ..Default::default()
            })
            .unwrap();
        let search = db.search_public_shared_musics(&album.album, 0, 10).unwrap();
        for items in [page.tracks, search.items] {
            assert_eq!(items.len(), 1);
            let meta = &items[0];
            assert_eq!(meta.album, album.album);
            let localized = receiver
                .localize_remote_music_batch(
                    "host",
                    &[RemoteMusicLocalizationInput {
                        requested_music_id: meta.id.clone(),
                        resolved_music_id: meta.id.clone(),
                        meta: meta.clone(),
                    }],
                )
                .unwrap();
            let visible = receiver.project_catalog_response(items, &localized.admitted).unwrap();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].meta.album, album.album);
        }
    }
    let both = db.get_public_exact_music_scopes(&[music.meta.id]).unwrap().remove(0);
    assert_eq!(
        both.catalog_metadata
            .meta
            .position_sources
            .unwrap()
            .into_iter()
            .map(|basis| basis.origin.unwrap().entry)
            .collect::<std::collections::BTreeSet<_>>(),
        [
            summaries[0].requested_music_id.clone(),
            summaries[1].requested_music_id.clone()
        ]
        .into()
    );
}
