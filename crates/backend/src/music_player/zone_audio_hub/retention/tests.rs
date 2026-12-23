use super::*;

#[tokio::test]
async fn cache_publish_preload_is_not_a_played_copy() {
    use crate::{
        external_source::{http::ExternalReadTarget, tests::ProtocolFixture},
        music_player::file_range::RangeTarget,
        resource_publication::PublicationWork,
    };
    use futures_util::StreamExt;
    use lianyin_share::structs::{
        external_source::ExternalSourceKind,
        resource::ResourceRetention::{Cache, Solidified},
    };

    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 480).await;
    fixture.omit_etag.store(true, std::sync::atomic::Ordering::SeqCst);
    let directory = tempfile::tempdir().unwrap();
    let host = AppDb::new_for_test(directory.path()).unwrap();
    let root = directory.path().join("main");
    std::fs::create_dir(&root).unwrap();
    let mut library = lianyin_share::structs::library::Library::new("main".into(), &root).unwrap();
    library.private.is_default = true;
    host.create_library(&library).unwrap();
    let mut work = PublicationWork::new(&host);
    let entry = fixture.admit(&host, "preloaded").await;
    let target = ExternalReadTarget::open(
        &host,
        entry.music_id.clone(),
        entry.instance_id,
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let file = PlaybackFileDownload::prepare(
        host.clone(),
        RangeTarget::External {
            db: host.clone(),
            target: target.clone(),
        },
        target.music_id,
        None,
        target.resource,
        target.file_size,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    let mut preload = file.open(0..=target.file_size - 1).await.unwrap().body;
    while let Some(chunk) = preload.next().await {
        chunk.unwrap();
    }
    assert!(!file.reusable());
    let start = |origin_us, operation, previous| {
        Presentation::bind(
            host.clone(),
            Selected::Original(file.clone()),
            Boundary::File,
            origin_us,
            operation,
            previous,
        )
    };
    let (skipped, _) = start(1_000_000, PreciseOperationKind::Play, None);
    skipped.observe(&[]);
    drop(skipped);
    let (next, decision) = start(2_000_000, PreciseOperationKind::TrackReplacement, None);
    next.observe(&[RenderedMediaSpan {
        start_us: 1_999_000,
        end_us: 2_000_000,
    }]);
    work.drain().await;
    let copies = |retention| {
        host.resolve_music_resources(&entry.music_id)
            .unwrap()
            .into_iter()
            .filter(|item| item.retention == Some(retention))
            .count()
    };
    assert_eq!(copies(Cache), 0);
    let first = RenderedMediaSpan {
        start_us: 2_000_000,
        end_us: 2_000_021,
    };
    next.observe(&[first]);
    next.observe(&[first]);
    drop(next);
    work.drain().await;
    assert_eq!(copies(Cache), 1);
    host.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
        .unwrap();
    let (seek, decision) = start(2_000_000, PreciseOperationKind::Seek, Some(decision));
    seek.observe(&[first]);
    drop(seek);
    work.drain().await;
    assert_eq!(copies(Cache), 1, "seeking must retain the first presentation's policy");
    let (replay, _) = start(2_000_000, PreciseOperationKind::Play, Some(decision));
    replay.observe(&[first]);
    work.shutdown().await;
    assert_eq!(copies(Cache), 0);
    assert_eq!(copies(Solidified), 1);
}

// T2: one mounted file through acquisition, presentation, receipt, restart and replay.
// An existing matching original must not satisfy an independent copy request.
#[tokio::test]
async fn audio_retention_folder_copy_replays_offline_under_its_own_root_policy() {
    use crate::{
        music_player::{
            http_range_reader::cache_writer_tests::minimal_wav_payload, local_resource::resolve_local_source,
        },
        resource_publication::PublicationWork,
    };
    use futures_util::StreamExt;
    use lianyin_share::structs::{
        invoke::{GetAudioCachePageInvoke, SetLibraryScanPolicyInvoke},
        library::Library,
        music::{Music, MusicId},
        resource::{ResourceReadConstraint, ResourceRetention},
        settings::AudioRetention::{Cache, Direct, Save},
    };
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let root = directory.path().join("recommendations");
    let main = directory.path().join("main");
    for (id, path, primary) in [("folder", &root, false), ("main", &main, true)] {
        std::fs::create_dir(path).unwrap();
        let mut library = Library::new(id.into(), path).unwrap();
        library.private.is_default = primary;
        library.private.shared = primary;
        db.create_library(&library).unwrap();
    }
    let mut work = PublicationWork::new(&db);
    let path = root.join("daily.wav");
    let bytes = minimal_wav_payload();
    std::fs::write(&path, &bytes).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Daily".into();
    music.private.library_id = Some("folder".into());
    music.private.local_path = lianyin_share::normalize_path(&path);
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
    let observation = db.observe_local_resources(&[(music.clone(), version)]).unwrap()[0];
    let task = db.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    let task = db.commit_resource_metadata(&task, &music).unwrap().unwrap();
    db.finish_resource_metadata(&task, true).unwrap();
    let acquire = |db: AppDb| {
        let id = music.meta.id.clone();
        async move {
            let mut selected = resolve_local_source(db.clone(), id, Default::default())
                .await
                .unwrap()
                .unwrap();
            PlaybackFileDownload::enable(&db, &mut selected).await;
            let LoadSource::LocalFile { acquisition, .. } = selected else {
                panic!("expected file")
            };
            acquisition
        }
    };
    assert!(acquire(db.clone()).await.is_none());
    let policy = |db: &AppDb, network_mount, retention| {
        db.set_library_scan_policy(&SetLibraryScanPolicyInvoke {
            library_id: "folder".into(),
            network_mount,
            retention,
            ..Default::default()
        })
        .unwrap()
        .retention
    };
    assert_eq!(policy(&db, Some(true), Some(Some(Cache))).effective(), Cache);
    db.set_audio_retention(Direct).unwrap();
    let file = acquire(db.clone()).await.unwrap();
    assert!(!file.reusable(), "a mount timestamp is not a version validator");
    let first = [RenderedMediaSpan {
        start_us: 0,
        end_us: 21,
    }];
    let played = |db: &AppDb, selected| {
        let (presentation, _) = Presentation::bind(
            db.clone(),
            selected,
            Boundary::File,
            0,
            PreciseOperationKind::Play,
            None,
        );
        presentation.observe(&first);
        presentation
    };
    // A changed preference applies before the first audible span. Future
    // direct opens must leave the folder on its regular decoder path.
    policy(&db, None, Some(None));
    let direct = played(&db, Selected::Original(file.clone()));
    assert!(!file.retaining());
    assert!(acquire(db.clone()).await.is_none());
    drop((direct, file));
    policy(&db, None, Some(Some(Cache)));
    let file = acquire(db.clone()).await.unwrap();
    let presented = played(&db, Selected::Original(file.clone()));
    let mut response = file.open(0..=version.size - 1).await.unwrap().body;
    let mut read = Vec::new();
    while let Some(next) = response.next().await {
        read.extend_from_slice(&next.unwrap());
    }
    assert_eq!(read, bytes);
    drop((presented, response, file));
    work.shutdown().await;
    let page = |db: &AppDb| {
        db.audio_cache_page(GetAudioCachePageInvoke { offset: 0, limit: 10 })
            .unwrap()
            .items
    };
    let cached = page(&db).pop().expect("a private copy survives the mounted file");
    let origin = |db: &AppDb| {
        let detail = db
            .get_music_resource_detail_for(
                &lianyin_share::structs::invoke::MusicFileDetailTarget::Resource(cached.file.observation.instance_id),
                None,
            )
            .unwrap()
            .unwrap();
        detail.selected_file().unwrap().cache_origin.clone().unwrap()
    };
    assert_eq!(origin(&db).source_library.as_deref(), Some("recommendations"));
    assert_eq!(origin(&db).retention, Cache);
    drop((work, db));
    std::fs::remove_file(&path).unwrap();

    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut work = PublicationWork::new(&db);
    let updated = policy(&db, None, Some(Some(Save)));
    assert!(updated.main_shared);
    assert_eq!(origin(&db).retention, Save);
    let cached_source = resolve_local_source(
        db.clone(),
        music.meta.id.clone(),
        ResourceReadConstraint {
            instance_id: Some(cached.file.observation.instance_id),
            content_key: Some(cached.file.content_key.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    let selection = Selected::from_source(&cached_source).unwrap();
    drop(cached_source);
    let _playback = played(&db, selection);
    work.shutdown().await;
    assert!(page(&db).is_empty());
    let saved = db
        .resolve_music_resources(&music.meta.id)
        .unwrap()
        .into_iter()
        .find(|r| r.retention == Some(ResourceRetention::Solidified))
        .unwrap();
    assert_eq!(saved.library_id.as_deref(), Some("main"));
    assert_eq!(
        std::fs::read(std::fs::read_dir(&main).unwrap().next().unwrap().unwrap().path()).unwrap(),
        bytes
    );
    db.remove_library_subtree_tx("folder").unwrap();
    assert_eq!(
        db.complete_copy_sender().library_retention(Some("folder")).effective(),
        Direct
    );
}
