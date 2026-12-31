//! T2: the actual source readers must preserve occurrence/source identity
//! without creating a local playback Queue. Reuse the original hermetic Handler
//! graph for the final cross-Zone selection; no device or network access.
use super::*;
use futures_util::FutureExt;
use lianyin_share::structs::{
    invoke::{PlayLibraryInvoke, PlayPlaylistInvoke, PlayResourceFileInvoke, ResourceFileTarget},
    query::PlayCursor,
    resource::ResourceReadConstraint,
    zone_control::{ZoneQueueRef, ZoneQueueSourceReference, ZoneQueueSubmissionEntry},
};

#[tokio::test]
#[serial]
async fn zone_shared_content_collectors_and_cross_zone_play_keep_occurrences() {
    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("shared-content-entrances", true).await;
    let journey = std::panic::AssertUnwindSafe(async {
        let source_zone = context.create_zone("source-zone").await;
        let target_zone = context.create_zone("target-zone").await;
        context.seed_persisted_zone(&source_zone).unwrap();
        context.seed_persisted_zone(&target_zone).unwrap();
        context.seed_active_authority(&target_zone).await;
        let mut a = Music::default();
        a.meta.id = MusicId::new();
        a.meta.title = "A".into();
        a.private.local_path = context.temp_dir.join("a.wav").to_string_lossy().into_owned();
        let mut b = Music::default();
        b.meta.id = MusicId::new();
        b.meta.title = "B".into();
        b.private.local_path = context.temp_dir.join("b.wav").to_string_lossy().into_owned();
        context
            .handler
            .db
            .batch_insert_music(vec![a.clone(), b.clone()])
            .unwrap();
        let ids = vec![a.meta.id.clone(), b.meta.id.clone(), a.meta.id.clone()];
        let original = ZoneQueueSourceReference {
            source: RemoteSource {
                endpoint_id: SecretKey::from_bytes(&[51; 32]).public().to_string(),
                remote_id: MusicId::new(),
            },
            resource: ResourceReadConstraint::default(),
        };
        // Replaying a saved contribution also retains its former submitter's
        // direct resources as originals. This journey checks C's occurrence
        // binding independently of those valid B references.
        let provider_sources = |sources: &[ZoneQueueSourceReference]| {
            sources
                .iter()
                .filter(|source| source.source.endpoint_id == original.source.endpoint_id)
                .cloned()
                .collect::<Vec<_>>()
        };
        let content = context
            .handler
            .prepare_zone_queue_submission(
                ids.iter()
                    .enumerate()
                    .map(|(index, music)| ZoneQueueSubmissionEntry {
                        local_member_id: None,
                        origin: None,
                        file: None,
                        music_id: music.clone(),
                        direct_candidates: Vec::new(),
                        original_sources: if index == 2 { vec![original.clone()] } else { Vec::new() },
                        audio_source: None,
                    })
                    .collect(),
            )
            .unwrap();
        let local = context.handler.local_endpoint_id().parse().unwrap();
        let collection = MusicList {
            id: "source-collection".into(),
            kind: ListKind::Collection,
            name: "Occurrences".into(),
            sort_by: SortField::SortOrder,
            ..Default::default()
        };
        context
            .handler
            .db
            .replace_list_submission_tx(&collection, &content, local)
            .unwrap();
        let collection_entries = context.handler.db.get_list_entry_ids(&collection.id).unwrap();
        let guard = crate::test_harness::current_playback_guard(&context.handler.db);
        let (_, submitted, selected, point_source) = context
            .handler
            .collect_music_selection_content(&LianYinInvoke {
                selection: None,
                music_id: a.meta.id.clone(),
                guard: guard.clone(),
                source_context: PlaySourceContext::Musiclist {
                    musiclist_id: collection.id.clone(),
                    entry_id: Some(collection_entries[2].clone()),
                },
                source_descriptor: None,
                remote_context: None,
            })
            .await
            .unwrap();
        assert_eq!(selected, 2, "the second occurrence of A must not resolve to the first");
        assert_eq!(point_source.endpoint_id, local);
        assert_eq!(
            point_source.source_filter,
            serde_json::json!({"musiclist_id": collection.id})
        );
        assert_eq!(
            point_source.reuse_policy,
            crate::handler::playlist::SourceQueueReusePolicy::SameBaselineSequence
        );

        assert_eq!(
            submitted
                .entries
                .iter()
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            provider_sources(&submitted.entries[2].original_sources),
            vec![original.clone()]
        );
        assert!(provider_sources(&submitted.entries[0].original_sources).is_empty());
        let (_, whole, selected, _) = context
            .handler
            .collect_musiclist_selection_content(&collection.id, None)
            .unwrap();
        assert_eq!(selected, 0);
        assert_eq!(
            whole
                .entries
                .iter()
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            provider_sources(&whole.entries[2].original_sources),
            vec![original.clone()]
        );
        assert!(provider_sources(&whole.entries[0].original_sources).is_empty());
        assert!(whole.entries.iter().all(|entry| !entry.direct_candidates.is_empty()));
        let library_request = PlayLibraryInvoke {
            guard: guard.clone(),
            library_id: "all-songs".into(),
            include_children: false,
            music_ids: vec![b.meta.id.clone()],
            source_descriptor: Some(CompleteSourceDescriptor::AllSongs {
                filter: String::new(),
                personal: false,
                sort: SourceSortDescriptor {
                    field: SortField::Title,
                    order: SortOrder::Asc,
                },
                visible_music_ids_hint: vec![b.meta.id.clone()],
            }),
            remote_context: None,
        };
        let (_, all, selected, _) = context
            .handler
            .collect_library_selection_content(&library_request)
            .await
            .unwrap();
        assert_eq!(selected, 0);
        assert_eq!(
            all.entries
                .iter()
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
            vec![a.meta.id, b.meta.id]
        );
        assert!(
            context
                .handler
                .db
                .read_zone_queue_directory(guard.target.clone())
                .unwrap()
                .queues
                .is_empty()
        );
        assert!(
            context
                .handler
                .music_player_controller
                .get_player_state_snapshot(target_zone.clone())
                .await
                .unwrap()
                .music_list_id
                .is_none()
        );

        let source_queue = MusicList {
            id: "shared-source-queue".into(),
            kind: ListKind::Queue,
            ..collection.clone()
        };
        context
            .handler
            .db
            .replace_list_submission_tx(&source_queue, &content, local)
            .unwrap();
        let entries = context.handler.db.get_list_entry_ids(&source_queue.id).unwrap();
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(source_zone.clone(), source_queue.id.clone(), false)
            .await;
        context
            .handler
            .persist_zone_workspace_state(&source_zone)
            .await
            .unwrap();
        let source = ZoneQueueRef {
            target: crate::test_harness::zone_target(source_zone.clone()),
            queue_id: source_queue.id.clone(),
        };
        let (_, copied, selected) = context
            .handler
            .collect_queue_selection_content(
                source_queue.name.clone(),
                source.clone(),
                None,
                Some(entries[2].clone()),
            )
            .await
            .unwrap();
        assert_eq!(selected, 2);
        assert_eq!(
            copied
                .entries
                .iter()
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(
            provider_sources(&copied.entries[2].original_sources),
            vec![original.clone()]
        );
        assert!(provider_sources(&copied.entries[0].original_sources).is_empty());
        assert!(copied.entries.iter().all(|entry| !entry.direct_candidates.is_empty()));
        let source_before = context
            .handler
            .db
            .read_zone_queue_directory(source.target.clone())
            .unwrap();
        let request = PlayPlaylistInvoke {
            guard,
            source,
            expected_version: None,
            entry_id: Some(entries[2].clone()),
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            context.handler.play_playlist(request),
        )
        .await
        .expect("content admission must not wait for its own completion")
        .unwrap();
        let state = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let state = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(target_zone.clone())
                    .await
                    .unwrap();
                if state.music_list_id.is_some() && state.play_cursor.is_some() {
                    break state;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cross-Zone preparation stages the selected occurrence");
        let created = state.music_list_id.unwrap();
        assert_ne!(created, source_queue.id);
        let created_entries = context.handler.db.get_list_entry_ids(&created).unwrap();
        assert_eq!(
            state.play_cursor,
            Some(PlayCursor::ExplicitEntry {
                entry_id: created_entries[2].clone()
            })
        );
        assert_eq!(context.handler.db.get_list_music_ids(&created).unwrap(), ids);
        let bindings = context
            .handler
            .db
            .get_queue_entry_sources(&created, &created_entries)
            .unwrap();
        assert_eq!(
            provider_sources(&bindings[&created_entries[2]].original_sources),
            vec![original.clone()]
        );
        assert_eq!(
            context.handler.db.get_list_entry_ids(&source_queue.id).unwrap(),
            entries
        );
        assert_eq!(
            context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(source_zone))
                .unwrap(),
            source_before
        );
        assert_eq!(
            context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(target_zone.clone()))
                .unwrap()
                .queues
                .len(),
            1
        );
        // This is the same content submission used by remote selections. Exercise
        // collection -> typed submission -> hosted commit without a second network graph.
        let current_guard = crate::test_harness::current_playback_guard(&context.handler.db);
        let mut selected = Vec::new();
        for music_id in &ids[..2] {
            let (entry, _) = context
                .handler
                .submit_selection_content(crate::handler::selection::SelectionInput::Music(LianYinInvoke {
                    selection: None,
                    music_id: music_id.clone(),
                    guard: current_guard.clone(),
                    source_context: PlaySourceContext::AllSongs { music_ids: ids.clone() },
                    source_descriptor: None,
                    remote_context: None,
                }))
                .await
                .unwrap();
            assert_eq!(
                context
                    .handler
                    .db
                    .resolve_zone_queue_entry(&entry.queue_id, &entry.entry_id)
                    .unwrap()
                    .music_id,
                *music_id
            );
            selected.push(entry);
        }
        assert_eq!(selected[0].queue_id, selected[1].queue_id);
        assert_ne!(selected[0].entry_id, selected[1].entry_id);
        assert_eq!(
            context
                .handler
                .db
                .read_zone_queue_directory(current_guard.target)
                .unwrap()
                .queues
                .len(),
            2
        );

        // Only paths were seeded. The full queue must already be staged when opening the file fails.
        use lianyin_share::structs::request::{PlaybackSourceFailure, PlaybackSourceScope};
        let error = context.handler.play_library(library_request).await.unwrap_err();
        assert!(
            error.chain().any(|cause| cause
                .downcast_ref::<PlaybackSourceFailure>()
                .is_some_and(|failure| failure.scope == PlaybackSourceScope::LocalFileOpen)),
            "{error:#}"
        );
        let staged = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(target_zone.clone())
            .await
            .unwrap();
        let library = staged.music_list_id.expect("library queue staged before file open");
        assert_eq!(context.handler.db.get_list_music_ids(&library).unwrap(), ids[..2]);

        {
            use lianyin_share::structs::{
                invoke::{
                    CompleteSourceDescriptor, QueueSourceDescriptor, SearchWindowDescriptor, SourceSortDescriptor,
                },
                music::{CatalogTrackRef, MusicMeta},
                music_list::{SortField, SortOrder},
                resource::FileContentKey,
            };
            // A display ID alone cannot find the clicked occurrence in either window.
            let input = |album: &str| {
                let id = MusicId::new();
                crate::db::RemoteMusicLocalizationInput {
                    requested_music_id: id.clone(),
                    resolved_music_id: id.clone(),
                    meta: MusicMeta {
                        id,
                        title: "Voyager".into(),
                        artist: "Ensemble".into(),
                        album: album.into(),
                        album_artist: "Ensemble".into(),
                        disc_number: 1,
                        track_number: 1,
                        duration_ms: 123000,
                        content_key: Some(FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap()),
                        ..Default::default()
                    },
                }
            };
            context
                .handler
                .db
                .localize_remote_music_batch(
                    &SecretKey::generate().public().to_string(),
                    &[input("First"), input("Second")],
                )
                .unwrap();
            let hits = context.handler.db.search_musics("Voyager", 0, 4).unwrap().items;
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].id, hits[1].id);
            assert_ne!(hits[0].selection, hits[1].selection);
            let chosen = &hits[1];
            let member = chosen.selection.as_ref().unwrap().member_id;
            let mut request = LianYinInvoke {
                guard: crate::test_harness::current_playback_guard(&context.handler.db),
                music_id: chosen.id.clone(),
                selection: chosen.selection.clone(),
                source_context: PlaySourceContext::Search {
                    keyword: "Voyager".into(),
                    endpoint_id: None,
                    match_mode: Default::default(),
                    target: Default::default(),
                    music_ids: vec![],
                },
                source_descriptor: Some(QueueSourceDescriptor::SearchWindow(SearchWindowDescriptor {
                    keyword: "Voyager".into(),
                    endpoint_id: None,
                    match_mode: Default::default(),
                    target: Default::default(),
                    tracks: hits.iter().map(CatalogTrackRef::from).collect(),
                })),
                remote_context: None,
            };
            let (_, mut window, selected, _) = context.handler.collect_music_selection_content(&request).await.unwrap();
            assert_eq!(selected, 1);
            assert_eq!(window.entries[selected].local_member_id, Some(member));
            request.source_context = PlaySourceContext::AllSongs { music_ids: vec![] };
            request.source_descriptor = Some(QueueSourceDescriptor::Complete(CompleteSourceDescriptor::AllSongs {
                filter: String::new(),
                personal: false,
                sort: SourceSortDescriptor {
                    field: SortField::Album,
                    order: SortOrder::Asc,
                },
                visible_music_ids_hint: vec![],
            }));
            let (_, catalog, selected, _) = context.handler.collect_music_selection_content(&request).await.unwrap();
            assert_eq!(catalog.entries.iter().filter(|e| e.music_id == chosen.id).count(), 2);
            assert_eq!(catalog.entries[selected].local_member_id, Some(member));
            // Keep the source, MusicId and count constant. Only the middle
            // occurrence changes edition when the same queue is opened again.
            window.entries.push(window.entries[0].clone());
            let mut previous = None;
            for middle in [1, 0] {
                window.entries[1] = window.entries[middle].clone();
                let (queue, _permit) = context
                    .handler
                    .reuse_or_create_source_queue(
                        &target_zone,
                        "Voyager".into(),
                        SourceType::Explicit,
                        serde_json::json!({"playlist_id": "voyager"}),
                        &window,
                        SourceQueueReusePolicy::SameMembers,
                    )
                    .await
                    .unwrap();
                if let Some(id) = previous.replace(queue.id.clone()) {
                    assert_eq!(id, queue.id);
                } else {
                    context
                        .handler
                        .queue_working_order_runtime
                        .add_workspace_queue(target_zone.clone(), queue.id.clone(), false)
                        .await;
                }
                let rows = context.handler.db.get_all_playlist_tracks(&queue.id).unwrap();
                assert_eq!(rows[1].music.selection, hits[middle].selection);
            }
        }
    })
    .catch_unwind()
    .await;
    context.cleanup().await;
    if let Err(panic) = journey {
        std::panic::resume_unwind(panic);
    }
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/content_selection.rs");

fn opened_request(db: &AppDb, files: Vec<PathBuf>) -> PlayResourceFileInvoke {
    PlayResourceFileInvoke {
        guard: crate::test_harness::current_playback_guard(db),
        file: ResourceFileTarget::Opened(lianyin_share::frontend_wake::ForegroundActivation {
            files,
            ..Default::default()
        }),
        selection: None,
        queue_name: "Opened".into(),
    }
}

// Commit the real workspace without starting a network receiver for the sample addresses.
async fn submit_files(
    handler: &Handler,
    files: Vec<PathBuf>,
) -> anyhow::Result<lianyin_share::structs::zone_control::ZoneEntryRef> {
    let input = handler
        .prepare_file_selection(opened_request(&handler.db, files))
        .await?;
    handler
        .submit_selection_content(input)
        .await
        .map(|(selected, _)| selected)
}

// T2: file manager, exact resource binding and edits share the real workspace.
#[tokio::test]
#[serial]
async fn opened_audio_files_keep_catalog_identity_and_only_reuse_an_unedited_queue() {
    use lianyin_share::structs::{invoke::RenamePlaylistInvoke, library::Library, zone_control::ZoneSelectedFile};

    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("opened-audio-files", true).await;
    let journey = std::panic::AssertUnwindSafe(async {
        let zone = context.create_zone("files").await;
        context.seed_persisted_zone(&zone).unwrap();
        context.seed_active_authority(&zone).await;
        let handler = &context.handler;
        let db = &handler.db;
        let dir = context.temp_dir.join("managed");
        fs::create_dir(&dir).unwrap();
        db.create_library(&Library::new("library".into(), &dir).unwrap())
            .unwrap();
        let a = context.temp_dir.join("Ordinary song.wav");
        let b = dir.join("Ordinary song.wav");
        let wav = crate::music_player::audio_input::test_wav_mono(48_000, std::iter::repeat_n(0, 96_000));
        fs::write(&a, wav).unwrap();
        fs::write(&b, b"second").unwrap();
        let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&b).unwrap()).unwrap();
        let mut known = lianyin_media::metadata::get_basic_music_info_from_version(&b, version);
        known.private.library_id = Some("library".into());
        let known_id = known.meta.id.clone();
        db.observe_local_resources(&[(known, version)]).unwrap();

        let first = submit_files(handler, vec![a.clone()]).await.unwrap();
        let standalone = db.find_music_scan_entry_by_local_path(&a).unwrap().unwrap();
        assert!(standalone.library_id.is_none());
        let matches = db.search_musics("Ordinary", 0, 10).unwrap().items;
        assert_eq!(matches.len(), 2, "same filename, distinct resources");
        let id = matches.into_iter().find(|item| item.id != known_id).unwrap().id;
        assert_eq!(db.get_list_music_ids(&first.queue_id).unwrap(), [id.clone()]);
        let second = submit_files(handler, vec![b.clone(), dir.clone(), a.clone(), b.clone()])
            .await
            .unwrap();
        assert_eq!(second.queue_id, first.queue_id);
        assert_eq!(
            db.get_list_music_ids(&second.queue_id).unwrap(),
            [known_id.clone(), id, known_id]
        );
        assert_eq!(
            db.find_music_scan_entry_by_local_path(&b)
                .unwrap()
                .unwrap()
                .library_id
                .as_deref(),
            Some("library")
        );
        let entries = db.get_list_entry_ids(&second.queue_id).unwrap();
        assert_eq!(entries[0], second.entry_id);
        let bindings = db.get_queue_entry_sources(&second.queue_id, &entries).unwrap();
        assert!(matches!(
            &bindings[&entries[1]].file,
            Some(ZoneSelectedFile::Instance { instance_id, .. }) if *instance_id == standalone.observation.instance_id
        ));
        assert!(submit_files(handler, vec![dir]).await.is_err());
        handler
            .rename_playlist(RenamePlaylistInvoke {
                zone_target: second.target.clone(),
                remote: None,
                playlist_id: second.queue_id.clone(),
                expected_name: "Opened".into(),
                name: "Keep".into(),
            })
            .await
            .unwrap()
            .receipt
            .result
            .unwrap();
        // Exercise the actual playback admission with a readable WAV. A user
        // rename detaches the old queue even when the source is the same.
        handler.play_resource_file(opened_request(db, vec![a])).await.unwrap();
        let queues = db.read_zone_queue_directory(second.target).unwrap().queues;
        let third = queues.iter().find(|queue| queue.name == "Opened").unwrap();
        assert_ne!(third.id, second.queue_id);
        assert_eq!(queues.len(), 2);
        assert_eq!(db.get_list_entry_ids(&second.queue_id).unwrap(), entries);
    })
    .catch_unwind()
    .await;
    context.cleanup().await;
    if let Err(panic) = journey {
        std::panic::resume_unwind(panic);
    }
}

// One ordinary Zone queue can carry exact files and independent network sources.
#[tokio::test]
#[serial]
async fn opened_playlist_preserves_occurrences_and_refreshes_only_its_own_queue() {
    use lianyin_share::structs::{
        audio_input::QueueAudioSource,
        invoke::{PlaybackActionFailure, SavePlaylistAsMusiclistInvoke},
    };

    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("opened-playlist", true).await;
    let journey = std::panic::AssertUnwindSafe(async {
        let zone = context.create_zone("files").await;
        context.seed_persisted_zone(&zone).unwrap();
        context.seed_active_authority(&zone).await;
        let handler = &context.handler;
        let db = &handler.db;
        let path = context.temp_dir.join("Trip.m3u8");
        let song = context.temp_dir.join("First song.wav");
        let other = context.temp_dir.join("sub");
        fs::create_dir(&other).unwrap();
        let copy = other.join("Trip.m3u8");
        let wav = crate::music_player::audio_input::test_wav_mono(48_000, std::iter::repeat_n(0, 96_000));
        fs::write(&song, wav).unwrap();
        fs::write(
            &path,
            concat!(
                "\u{feff}#EXTM3U\nmissing.wav\nFirst song.wav\n",
                "#EXTINF:-1,Live\nhttps://example.org/a.m3u8\n",
                "./First song.wav\nhttps://example.org/a.m3u8\n",
            ),
        )
        .unwrap();
        fs::write(&copy, "First song.wav\n").unwrap();
        let first = submit_files(handler, vec![path.clone()]).await.unwrap();
        let ids = db.get_list_music_ids(&first.queue_id).unwrap();
        assert_eq!(ids.len(), 4);
        assert_eq!(ids[0..2], ids[2..]);
        let entries = db.get_list_entry_ids(&first.queue_id).unwrap();
        assert_eq!(first.entry_id, entries[0]);
        assert_ne!(entries[0], entries[2]);
        let sources = db.get_queue_entry_sources(&first.queue_id, &entries).unwrap();
        assert!(sources[&entries[0]].file.is_some());
        assert!(matches!(&sources[&entries[1]].audio_source,
            Some(QueueAudioSource::Link { url }) if url == "https://example.org/a.m3u8"));
        assert_eq!(
            db.read_zone_queue_source_music(&ids[1..2]).unwrap()[0].meta.title,
            "Live"
        );
        assert_eq!(db.get_music_list(&first.queue_id).unwrap().unwrap().name, "Trip");
        let saved = handler
            .save_playlist_as_musiclist(SavePlaylistAsMusiclistInvoke {
                queue: ZoneQueueRef {
                    target: first.target.clone(),
                    queue_id: first.queue_id.clone(),
                },
                name: "Saved".into(),
                expected_version: None,
            })
            .await
            .unwrap();
        assert_eq!(db.get_list_music_ids(&saved.musiclist.id).unwrap(), ids);
        let saved_entries = db.get_list_entry_ids(&saved.musiclist.id).unwrap();
        let saved_sources = db.get_queue_entry_sources(&saved.musiclist.id, &saved_entries).unwrap();
        assert_eq!(
            saved_sources[&saved_entries[1]].audio_source,
            sources[&entries[1]].audio_source
        );
        let second = submit_files(handler, vec![copy.clone()]).await.unwrap();
        assert_ne!(second.queue_id, first.queue_id, "same name in different directories");
        assert_eq!(
            db.get_list_music_ids(&second.queue_id).unwrap(),
            ids[..1],
            "exported bare name"
        );
        let mix = submit_files(handler, vec![song, path.clone(), copy]).await.unwrap();
        assert_ne!(mix.queue_id, first.queue_id);
        assert_eq!(
            db.get_list_music_ids(&mix.queue_id).unwrap(),
            [&ids[..1], &ids[..], &ids[..1]].concat()
        );
        fs::write(&path, "#EXTINF:-1,New name\nhttps://example.org/a.m3u8\n").unwrap();
        let refreshed = submit_files(handler, vec![path.clone()]).await.unwrap();
        assert_eq!(refreshed.queue_id, first.queue_id);
        assert_eq!(db.get_list_music_ids(&first.queue_id).unwrap(), ids[1..2]);
        assert_eq!(
            db.read_zone_queue_source_music(&ids[1..2]).unwrap()[0].meta.title,
            "New name"
        );
        fs::write(&path, "#EXTM3U\n#EXT-X-TARGETDURATION:10\nFirst song.wav\n").unwrap();
        let stem = "A".repeat(lianyin_share::user_text::NAME_MAX_CHARACTERS);
        let local = context.temp_dir.join(format!("{stem}B.m3u"));
        fs::write(&local, "Trip.m3u8\nFirst song.wav\n").unwrap();
        handler
            .play_resource_file(opened_request(db, vec![local]))
            .await
            .unwrap();
        let queues = db.read_zone_queue_directory(first.target).unwrap().queues;
        let playing = queues.iter().find(|q| q.name == stem).unwrap();
        assert_eq!(db.get_list_music_ids(&playing.id).unwrap(), ids[..1]);
        let error = handler
            .play_resource_file(opened_request(db, vec![path]))
            .await
            .unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&PlaybackActionFailure::LocalHlsManifest));
        assert_eq!(db.get_list_music_ids(&first.queue_id).unwrap(), ids[1..2]);
    })
    .catch_unwind()
    .await;
    context.cleanup().await;
    if let Err(panic) = journey {
        std::panic::resume_unwind(panic);
    }
}
