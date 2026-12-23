//! T2: the actual source readers must preserve occurrence/source identity
//! without creating a local playback Queue. Reuse the original hermetic Handler
//! graph for the final cross-Zone selection; no device or network access.
use super::*;
use futures_util::FutureExt;
use lianyin_share::structs::{
    invoke::{PlayLibraryInvoke, PlayPlaylistInvoke},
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
                .submit_selection_content(&crate::handler::selection::SelectionInput::Music(LianYinInvoke {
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
