use super::SourceQueueReusePolicy;
mod content_selection;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use iroh::SecretKey;
use tokio::sync::{Mutex as AsyncMutex, mpsc::unbounded_channel};

use super::{
    Handler, prefixed_queue_name, queue_name_for_album, queue_name_for_all_songs, queue_name_for_artist,
    queue_name_for_library, queue_name_for_library_all, queue_name_for_library_scope, queue_name_for_musiclist,
    queue_name_for_remote_library, queue_name_for_remote_library_all, queue_name_for_remote_library_scope,
    queue_name_for_search, search_playback_source_filter,
};
use crate::db::{AppDb, QueueMoveWriteAuthority, RemoteMusicLocalizationInput, album_queue_source_filter};
use crate::device_access::DeviceAccessCoordinator;
use crate::emit_sender::{EmitSender, EmitSenderArc};
use crate::handler::RemoteLibraryReadRuntime;
use crate::handler::cover_download::CoverDownloadManager;
use crate::handler::relay::RemoteStreamRelayStore;
use crate::handler::scrape::ScrapeScheduler;
use crate::music_player::MusicPlayerController;
use crate::music_player::types::{SupervisorMessage, VolumeMessage, ZoneMessage, ZoneStartupRestoreInput};
use crate::pending_requests::PendingRequestStore;
use crate::queue_working_order::QueueWorkingOrderRuntime;
use lianyin_share::structs::invoke::{
    AddSearchMusicToPlaylistInvoke, CompleteSourceDescriptor, CopyPlaylistVisibleOrderToZoneInvoke, LianYinInvoke,
    LibraryPlayScope, PlaySourceContext, QueueInsertPosition, QueueSourceDescriptor, SearchWindowDescriptor,
    SetZoneWorkspaceCurrentQueueInvoke, SourceSortDescriptor,
};
use lianyin_share::structs::music::{Music, MusicId, MusicMeta, MusicPrivate};
use lianyin_share::structs::music_list::{ListKind, MusicList, SortField, SortOrder, SourceType};
use lianyin_share::structs::player_state::{
    PlaybackLoopMode, PlaybackOrderMode, PlaybackState, QueuePlaybackState, ZoneControlAuthorityState,
    ZoneTransportPreference,
};
use lianyin_share::structs::playlist_order::{ResolvedPlaylistTrackOrderView, WorkingBaseKind, WorkingOrderOrigin};
use lianyin_share::structs::query::{SearchMatchMode, SearchTarget};
use lianyin_share::structs::sharing::{MusicOrigin, RemoteSource};
use serial_test::serial;

fn handler_test_lock() -> &'static AsyncMutex<()> {
    static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| AsyncMutex::new(()))
}

// T2: saving the real queue preserves duplicate entries and their retained
// targets even when content confirmation redirects the displayed metadata.
#[tokio::test]
async fn cli_queue_save_and_restore_preserve_retained_targets_after_content_confirmation() {
    use lianyin_share::structs::{
        invoke::SavePlaylistAsMusiclistInvoke,
        query::PlayCursor,
        resource::{FileContentKey, ResourceFileVersion},
        zone_control::{ZoneQueueSourceReference, ZoneQueueSubmissionEntry},
    };
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("cli-save-retained-targets", true).await;
    let zone_id = context.create_zone("cli-save-zone").await;
    context.seed_active_authority(&zone_id).await;
    let result: anyhow::Result<()> = async {
        let mut first = Music::default();
        first.meta.id = MusicId::new();
        first.private.local_path = context.temp_dir.join("first.flac").to_string_lossy().into_owned();
        let mut second = first.clone();
        second.meta.id = MusicId::new();
        second.private.local_path = context.temp_dir.join("second.flac").to_string_lossy().into_owned();
        let version = ResourceFileVersion {
            size: 0,
            modified_ns: Some(100),
        };
        let observations = context
            .handler
            .db
            .observe_local_resources(&[(first.clone(), version), (second.clone(), version)])?;
        let key = FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262")?;
        for observation in observations {
            context.handler.db.confirm_resource_content(observation, &key)?;
        }
        let ids = vec![second.meta.id.clone(), first.meta.id.clone(), second.meta.id.clone()];
        let queue = MusicList {
            id: "cli-save-queue".into(),
            kind: ListKind::Queue,
            ..Default::default()
        };
        let original_source = ZoneQueueSourceReference {
            source: RemoteSource {
                endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".into(),
                remote_id: second.meta.id.clone(),
            },
            resource: lianyin_share::structs::resource::ResourceReadConstraint {
                content_key: Some(key.clone()),
                ..Default::default()
            },
        };
        let content = context.handler.prepare_zone_queue_submission(
            ids.iter()
                .enumerate()
                .map(|(index, id)| ZoneQueueSubmissionEntry {
                    local_member_id: None,
                    origin: None,
                    file: None,
                    music_id: id.clone(),
                    direct_candidates: Vec::new(),
                    original_sources: if index == 0 {
                        vec![original_source.clone()]
                    } else {
                        Vec::new()
                    },
                    audio_source: None,
                })
                .collect(),
        )?;
        context.handler.db.replace_list_submission_tx(
            &queue,
            &content,
            context.handler.local_endpoint_id().parse()?,
        )?;
        context.handler.db.ensure_queue_working_order_initialized(&queue.id)?;
        context.seed_persisted_zone(&zone_id)?;
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(zone_id.clone(), queue.id.clone(), false)
            .await;
        context.handler.persist_zone_workspace_state(&zone_id).await?;
        let saved = context
            .handler
            .save_playlist_as_musiclist(SavePlaylistAsMusiclistInvoke {
                queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: lianyin_share::structs::zone_control::ZoneTarget {
                        zone_id: zone_id.clone(),
                        host_endpoint_id: context.handler.local_endpoint_id().parse()?,
                    },
                    queue_id: queue.id.clone(),
                },
                name: "Saved".into(),
                expected_version: None,
            })
            .await?;
        assert_eq!(context.handler.db.get_list_music_ids(&saved.musiclist.id)?, ids);
        let saved_entries = context.handler.db.get_list_entry_ids(&saved.musiclist.id)?;
        let saved_sources = context
            .handler
            .db
            .get_queue_entry_sources(&saved.musiclist.id, &saved_entries)?;
        assert_eq!(saved_sources.len(), 3);
        for (entry, retained) in saved_entries.iter().zip(&ids) {
            assert_eq!(saved_sources[entry].submitter.remote_id, *retained);
        }
        // Playing a saved collection retains occurrence sources, even though its
        // metadata resolves to another canonical ID. It uses the same preparation
        // path as a single-row click and whole-collection playback.
        let saved_members = context.handler.db.get_list_entries(&saved.musiclist.id)?;
        let (replayed, cursor, permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone_id, &saved.musiclist, &saved_members, Some(&saved_entries[2]))
            .await?;
        let replayed_entries = context.handler.db.get_list_entry_ids(&replayed.id)?;
        assert_eq!(context.handler.db.get_list_music_ids(&replayed.id)?, ids);
        assert_eq!(
            cursor,
            Some(PlayCursor::ExplicitEntry {
                entry_id: replayed_entries[2].clone()
            })
        );
        let replayed_sources = context
            .handler
            .db
            .get_queue_entry_sources(&replayed.id, &replayed_entries)?;
        for (saved_entry, replayed_entry) in saved_entries.iter().zip(&replayed_entries) {
            let saved_source = &saved_sources[saved_entry];
            for candidate in &saved_source.direct_candidates {
                assert!(replayed_sources[replayed_entry].original_sources.contains(
                    &lianyin_share::structs::zone_control::ZoneQueueSourceReference {
                        source: saved_source.submitter.clone(),
                        resource: candidate.resource.clone(),
                    }
                ));
            }
        }
        drop(permit);
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(zone_id.clone(), replayed.id.clone(), false)
            .await;
        let (unchanged, _, permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone_id, &saved.musiclist, &saved_members, None)
            .await?;
        assert_eq!(unchanged.id, replayed.id);
        assert_eq!(context.handler.db.get_list_entry_ids(&unchanged.id)?, replayed_entries);
        drop(permit);

        // A different provider hint cannot replace the queue's occurrences.
        let mut changed_content = context
            .handler
            .db
            .read_list_submission_entries(&saved.musiclist.id)?
            .into_iter()
            .map(|(_, entry)| entry)
            .collect::<Vec<_>>();
        let reference = changed_content[0]
            .original_sources
            .iter_mut()
            .find(|reference| **reference == original_source)
            .expect("saved entry retains its original provider");
        reference.source.endpoint_id = iroh::SecretKey::generate().public().to_string();
        let new_provider = reference.clone();
        let changed_content = context.handler.prepare_zone_queue_submission(changed_content)?;
        context.handler.db.replace_list_submission_tx(
            &saved.musiclist,
            &changed_content,
            context.handler.local_endpoint_id().parse()?,
        )?;
        let changed_members = context.handler.db.get_list_entries(&saved.musiclist.id)?;
        let (reused, _, permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone_id, &saved.musiclist, &changed_members, None)
            .await?;
        assert_eq!(reused.id, replayed.id);
        assert_eq!(context.handler.db.get_list_entry_ids(&reused.id)?, replayed_entries);
        let refreshed = context
            .handler
            .db
            .get_queue_entry_sources(&reused.id, &replayed_entries)?;
        assert!(refreshed[&replayed_entries[0]].original_sources.contains(&new_provider));
        drop(permit);
        let entries = context.handler.db.get_list_entry_ids(&queue.id)?;
        let actor = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}")).unwrap();
        let input = ZoneStartupRestoreInput {
            music_list: Some(queue),
            play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: entries[2].clone(),
            }),
            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_order_mode: PlaybackOrderMode::Sequential,
            playback_hint: PlaybackState::Stopped,
            volume: 1.0,
            position: None,
        };
        ractor::call!(actor, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
        let (restored_ids, restored_cursors) = context
            .handler
            .music_player_controller
            .get_queue_runtime_order_for_test(zone_id)
            .await?;
        assert_eq!(restored_ids, ids);
        assert_eq!(
            restored_cursors.unwrap(),
            entries
                .into_iter()
                .map(|entry_id| lianyin_share::structs::query::PlayCursor::ExplicitEntry { entry_id })
                .collect::<Vec<_>>()
        );
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

// T2: database order changes become player state only after the Zone accepts them.
#[tokio::test]
async fn cli_playback_query_keeps_the_owner_snapshot_until_publication() {
    use lianyin_share::structs::query::PlayCursor;
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("cli-player-snapshot", true).await;
    let result: anyhow::Result<()> = async {
        let zone_id = context.create_zone("snapshot-zone").await;
        let songs: Vec<_> = (0..2)
            .map(|_| Music {
                meta: MusicMeta {
                    id: MusicId::new(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        let ids = songs.iter().map(|music| music.meta.id.clone()).collect::<Vec<_>>();
        context.handler.db.batch_insert_music(songs)?;
        let queue = context.queue("player-snapshot-queue", &ids);
        context.handler.db.ensure_queue_working_order_initialized(&queue.id)?;
        let entries = context.handler.db.get_list_entry_ids(&queue.id)?;
        let actor = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{zone_id}")).unwrap();
        let input = ZoneStartupRestoreInput {
            music_list: Some(queue.clone()),
            play_cursor: Some(PlayCursor::ExplicitEntry {
                entry_id: entries[0].clone(),
            }),
            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_order_mode: PlaybackOrderMode::Sequential,
            playback_hint: PlaybackState::Stopped,
            volume: 1.0,
            position: None,
        };
        ractor::call!(actor, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
        let owner = context
            .handler
            .music_player_controller
            .get_zone_startup_playback_seed(zone_id.clone())
            .await?
            .player_state;
        context.handler.db.upsert_queue_playback_state(&QueuePlaybackState {
            queue_id: queue.id,
            order_mode: PlaybackOrderMode::Shuffle,
            current_entry_id: Some(entries[1].clone()),
            last_entry_id: None,
            shuffle_seed: Some(123),
            shuffle_base_kind: Some(WorkingBaseKind::DefaultBaseline),
        })?;
        let queried = context.handler.player_state_with_playlist_order_view(zone_id).await?;
        assert_eq!(queried.play_cursor, owner.play_cursor);
        assert_eq!(queried.playback_order_mode, owner.playback_order_mode);
        assert_eq!(queried.active_queue_playback_state, owner.active_queue_playback_state);
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

// T2: hold the existing order-publication boundary while a real Handler query
// pauses, then commit one deletion. Rows and their edit state must share a read.
#[tokio::test]
async fn cli_queue_tracks_keep_one_snapshot_when_deletion_commits_during_query() {
    use lianyin_share::structs::{invoke::GetPlaylistTracksInvoke, playlist_order::WorkingOrderBuildTarget};

    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("cli-queue-query-snapshot").await;
    let result: anyhow::Result<()> = async {
        let songs: Vec<_> = (0..2)
            .map(|_| Music {
                meta: MusicMeta {
                    id: MusicId::new(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        let ids = songs.iter().map(|music| music.meta.id.clone()).collect::<Vec<_>>();
        context.handler.db.batch_insert_music(songs)?;
        let queue = context.queue("snapshot-queue", &ids);
        context.handler.db.ensure_queue_working_order_initialized(&queue.id)?;
        let entry_ids = context.handler.db.get_list_entry_ids(&queue.id)?;
        context.handler.db.upsert_queue_playback_state(&QueuePlaybackState {
            queue_id: queue.id.clone(),
            order_mode: PlaybackOrderMode::Sequential,
            current_entry_id: Some(entry_ids[0].clone()),
            last_entry_id: None,
            shuffle_seed: None,
            shuffle_base_kind: None,
        })?;
        let meta = context
            .handler
            .db
            .get_queue_working_order_meta(&queue.id)?
            .expect("ready queue");
        let runtime = context.handler.queue_working_order_runtime.clone();
        let target = WorkingOrderBuildTarget::BaselineMirrored;
        let pending = runtime
            .begin_build(
                queue.id.clone(),
                target.clone(),
                meta.current_epoch,
                meta.baseline_revision,
            )
            .await;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut release_tx = Some(release_tx);
        let handle = tokio::runtime::Handle::current();
        let db = context.handler.db.clone();
        let removed_entry = entry_ids[0].clone();
        let task_queue_id = queue.id.clone();
        let promotion = tokio::task::spawn_blocking(move || {
            handle.block_on(runtime.promote_if_current(
                &task_queue_id,
                pending.build_generation.expect("pending build generation"),
                &target,
                meta.current_epoch,
                || {
                    entered_tx
                        .send(())
                        .map_err(|_| anyhow::anyhow!("query observer closed"))?;
                    release_rx.recv_timeout(std::time::Duration::from_secs(5))?;
                    db.remove_visible_queue_entry_tx(&task_queue_id, &removed_entry)?;
                    Ok(true)
                },
            ))
        });
        let query_result: anyhow::Result<_> = async {
            entered_rx.await?;
            let query = context.handler.get_playlist_tracks(GetPlaylistTracksInvoke {
                playlist_id: queue.id.clone(),
                offset: 0,
                limit: 10,
                view: None,
            });
            tokio::pin!(query);
            anyhow::ensure!(
                futures_util::poll!(query.as_mut()).is_pending(),
                "query must await order publication"
            );
            release_tx.take().unwrap().send(())?;
            query.await
        }
        .await;
        if let Some(release_tx) = release_tx {
            let _ = release_tx.send(());
        }
        let promotion_result = promotion.await;
        let before = query_result?;
        anyhow::ensure!(promotion_result??, "the controlled deletion must commit");
        anyhow::ensure!(
            before.items.iter().map(|entry| &entry.entry_id).collect::<Vec<_>>()
                == entry_ids.iter().collect::<Vec<_>>(),
            "in-flight query must retain its original rows"
        );
        anyhow::ensure!(
            before
                .queue_playback_state
                .as_ref()
                .and_then(|state| state.current_entry_id.as_ref())
                == Some(&entry_ids[0]),
            "in-flight query combined original rows with a later playback cursor"
        );
        let after = context
            .handler
            .get_playlist_tracks(GetPlaylistTracksInvoke {
                playlist_id: queue.id,
                offset: 0,
                limit: 10,
                view: None,
            })
            .await?;
        anyhow::ensure!(
            after.items.len() == 1 && after.items[0].entry_id == entry_ids[1],
            "next query must see deletion"
        );
        anyhow::ensure!(
            after
                .queue_playback_state
                .as_ref()
                .and_then(|state| state.current_entry_id.as_ref())
                == Some(&entry_ids[1]),
            "next query must see the deletion's cursor"
        );
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

// T2: copying commits membership and occurrence memory without rewriting unrelated JSON restore choices.
#[tokio::test]
async fn cli_queue_copy_commits_without_rewriting_restore_choices() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("cli-copy-committed-outcome", true).await;
    let result: anyhow::Result<()> = async {
        let source = context.create_zone("copy-source").await;
        let target = context.create_zone("copy-target").await;
        context.seed_active_authority(&source).await;
        context.seed_persisted_zone(&source).unwrap();
        context.seed_persisted_zone(&target).unwrap();
        let mut songs = vec![remote_music("a"), remote_music("b")];
        for song in &mut songs {
            if let MusicOrigin::Remote { endpoints } = &mut song.private.origin {
                endpoints[0].endpoint_id = iroh::SecretKey::from([37; 32]).public().to_string();
            }
        }
        context.handler.db.batch_insert_music(songs)?;
        let visible_ids = vec![test_music_id("a"), test_music_id("b"), test_music_id("a")];
        let mut ids = visible_ids.clone();
        ids.push(test_music_id("metadata-unavailable"));
        let queue = context.queue("copy-source-queue", &ids);
        let entries = context.handler.db.get_list_entry_ids(&queue.id)?;
        let mut playback = context.handler.db.get_queue_playback_state(&queue.id)?.unwrap();
        playback.current_entry_id = Some(entries[2].clone());
        context.handler.db.upsert_queue_playback_state(&playback)?;
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(source.clone(), queue.id.clone(), true)
            .await;
        context.handler.persist_zone_workspace_state(&source).await?;
        fs::create_dir(context.temp_dir.join("config/zones.json.tmp"))?;

        let copied = context
            .handler
            .copy_playlist_visible_order_to_zone(copy_to_zone_invoke(&context, &source, &queue.id, &target))
            .await;
        let workspace = context
            .handler
            .queue_working_order_runtime
            .build_persisted_workspace_state(&target)
            .await;
        anyhow::ensure!(
            workspace.items.len() == 1,
            "copy did not enter the target workspace: {copied:?}"
        );
        let copied_id = &workspace.items[0].queue_id;
        anyhow::ensure!(context.handler.db.get_list_music_ids(copied_id)? == ids);
        let copied_entries = context.handler.db.get_list_entry_ids(copied_id)?;
        anyhow::ensure!(
            context
                .handler
                .db
                .get_queue_playback_state(copied_id)?
                .unwrap()
                .current_entry_id
                == Some(copied_entries[2].clone()),
            "duplicate cursor must map to the copied third entry"
        );
        let copied = copied?;
        anyhow::ensure!(copied.receipt.result?.created_queue.unwrap().queue.id == *copied_id);
        anyhow::ensure!(copied.issues.is_empty(), "copy should not rewrite JSON restore choices");
        anyhow::ensure!(workspace.current_queue_id.is_none() && workspace.last_active_queue_id.is_none());
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

// T2: shared order commits without rewriting unchanged JSON restore choices.
#[tokio::test]
async fn cli_queue_workspace_move_commits_without_rewriting_restore_choices() {
    use lianyin_share::structs::invoke::MoveZoneWorkspaceQueueInvoke;
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("cli-workspace-committed-outcome", true).await;
    let result: anyhow::Result<()> = async {
        let zone = context.create_zone("workspace-owner").await;
        context.seed_active_authority(&zone).await;
        context.seed_persisted_zone(&zone)?;
        let ids = vec![test_music_id("song")];
        let first = context.queue("workspace-first", &ids);
        let last = context.queue("workspace-last", &ids);
        for queue in [&first, &last] {
            context
                .handler
                .queue_working_order_runtime
                .add_workspace_queue(zone.clone(), queue.id.clone(), true)
                .await;
        }
        context.handler.persist_zone_workspace_state(&zone).await?;
        let config_file = context.temp_dir.join("config/zones.json");
        let persisted = fs::read(&config_file)?;
        fs::create_dir(context.temp_dir.join("config/zones.json.tmp"))?;
        let moved = context
            .handler
            .move_zone_workspace_queue(MoveZoneWorkspaceQueueInvoke {
                zone_target: crate::test_harness::zone_target(zone.clone()),
                remote: None,
                expected_revision: context
                    .handler
                    .db
                    .read_zone_queue_directory(crate::test_harness::zone_target(zone.clone()))
                    .unwrap()
                    .revision,
                playlist_id: last.id.clone(),
                before_queue_id: Some(first.id.clone()),
            })
            .await;
        let workspace = context
            .handler
            .queue_working_order_runtime
            .build_persisted_workspace_state(&zone)
            .await;
        anyhow::ensure!(
            workspace
                .items
                .iter()
                .map(|item| item.queue_id.as_str())
                .collect::<Vec<_>>()
                == vec![last.id.as_str(), first.id.as_str()],
            "workspace order was already applied"
        );
        anyhow::ensure!(
            fs::read(&config_file)? == persisted,
            "moving the shared list must leave playback restore choices unchanged"
        );
        let receipt = moved?;
        anyhow::ensure!(
            receipt.receipt.target.zone_id == zone
                && receipt.receipt.result.as_ref().is_ok_and(|commit| commit.changed)
        );
        anyhow::ensure!(
            !receipt.issues.iter().any(|issue|
                issue.kind == lianyin_share::structs::invoke::QueueMutationIssueKind::WorkspacePersistence),
            "shared order does not require a JSON write"
        );
        anyhow::ensure!(
            context
                .handler
                .db
                .get_zone_config(zone.clone())?
                .unwrap()
                .workspace_state
                .unwrap()
                .items
                == workspace.items,
            "the applied order must also be the persisted order"
        );
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

struct HandlerTestContext {
    handler: Handler,
    temp_dir: PathBuf,
    _app_db_override: AppDbOverrideGuard,
    emit_sender: EmitSenderArc,
    playback: Option<crate::music_player::HermeticPlaybackFixture>,
}

struct AppDbOverrideGuard {
    previous_global_db: Option<AppDb>,
}

impl AppDbOverrideGuard {
    fn install(db: AppDb) -> Self {
        let previous_global_db = {
            let mut guard = crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned");
            std::mem::replace(&mut *guard, Some(db))
        };
        Self { previous_global_db }
    }
}

impl Drop for AppDbOverrideGuard {
    fn drop(&mut self) {
        *crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned") = self.previous_global_db.take();
    }
}

impl HandlerTestContext {
    async fn new(name: &str) -> Self {
        Self::new_with_playback(name, false).await
    }

    async fn new_with_playback(name: &str, hermetic: bool) -> Self {
        let temp_dir =
            std::env::temp_dir().join(format!("lianyin-playlist-handler-test-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&temp_dir).unwrap();
        let db = AppDb::new_for_test(&temp_dir).unwrap();
        let app_db_override = AppDbOverrideGuard::install(db.clone());
        let endpoint_server = crate::test_harness::handler_endpoint(&db, !cfg!(feature = "local-preview")).await;
        let (emt_tx, _emt_rx) = unbounded_channel();
        let emit_sender = Arc::new(EmitSender { emt_tx });
        let playback = if hermetic {
            Some(
                crate::music_player::HermeticPlaybackFixture::spawn_with_live_zones()
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let music_player_controller = match &playback {
            Some(playback) => playback.controller(),
            None => MusicPlayerController::new().await.unwrap(),
        };
        music_player_controller
            .set_emit_sender(emit_sender.clone())
            .await
            .unwrap();
        let handler = Handler::new(
            db.clone(),
            endpoint_server.clone(),
            endpoint_server
                .as_ref()
                .map(|server| crate::lifecycle::network::NetworkRuntimeCell::active(server.clone(), 0))
                .unwrap_or_else(crate::lifecycle::network::NetworkRuntimeCell::disabled),
            db.get_auth_identity().unwrap().public_key.to_string(),
            endpoint_server.as_ref().map_or(0, |server| server.owner_epoch()),
            emit_sender.clone(),
            music_player_controller,
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
            Arc::new(CoverDownloadManager::new(emit_sender.clone())),
            RemoteLibraryReadRuntime::default(),
            crate::handler::new_lyrics_auth_epoch_runtime(),
        );
        Self {
            handler,
            temp_dir,
            _app_db_override: app_db_override,
            emit_sender,
            playback,
        }
    }

    fn queue(&self, id: &str, music_ids: &[MusicId]) -> MusicList {
        let queue = MusicList {
            id: id.to_string(),
            kind: ListKind::Queue,
            name: format!("Queue {id}"),
            source_type: SourceType::Explicit,
            sort_by: SortField::SortOrder,
            sort_order: SortOrder::Asc,
            shared: false,
            is_visible: true,
            ..Default::default()
        };
        self.handler.db.create_music_list_tx(&queue, music_ids).unwrap();
        queue
    }

    async fn create_zone(&self, id: &str) -> String {
        self.handler
            .music_player_controller
            .create_zone(Some(id), &format!("Zone {id}"), Vec::new())
            .await
            .unwrap()
    }

    fn seed_persisted_zone(&self, id: &str) -> anyhow::Result<()> {
        self.handler
            .db
            .save_zone_config(lianyin_share::structs::player_state::ZoneConfig {
                mixing: Default::default(),
                output_levels: Default::default(),
                output_channels: Default::default(),
                output_device_names: Default::default(),
                id: id.into(),
                name: id.into(),
                device_ids: Vec::new(),
                remote_device_relations: Vec::new(),
                collaboration: Default::default(),
                transport_preference: ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                volume: 1.0,
                loop_mode: PlaybackLoopMode::RepeatQueue,
                playback_position: None,
                playback_state: PlaybackState::Stopped,
                play_cursor: None,
                workspace_state: None,
                sort_order: 0,
                manual_delay_ms: 0.0,
            })
    }

    async fn seed_active_authority(&self, zone_id: &str) {
        self.handler
            .music_player_controller
            .set_current_zone(zone_id.to_string())
            .await
            .unwrap();
        self.handler
            .build_and_persist_control_authority_snapshot_with_authority(ZoneControlAuthorityState::Active {
                target: crate::test_harness::zone_target(zone_id.to_string()),
            })
            .await
            .unwrap();
    }

    async fn cleanup(mut self) {
        if let Some(playback) = self.playback.take() {
            playback.shutdown().await.expect("stop hermetic playback");
        } else {
            let _ = self.handler.music_player_controller.shutdown().await;
        }
        if let Some(supervisor) = ractor::ActorRef::<SupervisorMessage>::where_is("music_player_supervisor".to_string())
        {
            let _ = supervisor
                .stop_and_wait(None, Some(std::time::Duration::from_secs(2)))
                .await;
        }
        if let Some(volume_controller) = ractor::ActorRef::<VolumeMessage>::where_is("volume_controller".to_string()) {
            let _ = volume_controller
                .stop_and_wait(None, Some(std::time::Duration::from_secs(2)))
                .await;
        }
        let _ = fs::remove_dir_all(self.temp_dir);
        drop(self.emit_sender);
    }
}

fn copy_to_zone_invoke(
    context: &HandlerTestContext,
    source_zone_id: &str,
    source_queue_id: &str,
    target_zone_id: &str,
) -> CopyPlaylistVisibleOrderToZoneInvoke {
    let target = crate::test_harness::zone_target(target_zone_id);
    CopyPlaylistVisibleOrderToZoneInvoke {
        source: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::test_harness::zone_target(source_zone_id),
            queue_id: source_queue_id.into(),
        },
        expected_version: Some(
            context
                .handler
                .db
                .query_zone_queue_window(source_queue_id, 0, 0, None)
                .unwrap()
                .read_version,
        ),
        expected_revision: context
            .handler
            .db
            .read_zone_queue_directory(target.clone())
            .unwrap()
            .revision,
        target,
        remote: None,
        name: Some("Copied Queue".into()),
    }
}

#[tokio::test]
async fn copy_to_zone_handler_fail_closes_when_source_queue_no_longer_belongs_to_authority_zone() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("source-queue-left-authority-zone").await;
    let source_zone_id = context.create_zone("zone-a").await;
    let target_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&source_zone_id).await;
    context.seed_persisted_zone(&source_zone_id).unwrap();
    context.seed_persisted_zone(&target_zone_id).unwrap();

    let music_ids = vec![test_music_id("track-a"), test_music_id("track-b")];
    let queue = context.queue("queue-a", &music_ids);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(source_zone_id.clone(), queue.id.clone(), false)
        .await;
    context
        .handler
        .persist_zone_workspace_state(&source_zone_id)
        .await
        .unwrap();
    let mut workspace = context
        .handler
        .queue_working_order_runtime
        .build_persisted_workspace_state(&source_zone_id)
        .await;
    workspace.items.clear();
    context.handler.db.commit_zone_workspace_state(&workspace).unwrap();
    // The SQL owner has removed membership; a lagging runtime view cannot
    // grant it back to the copying caller.
    assert!(
        context
            .handler
            .queue_working_order_runtime
            .workspace_contains_queue(&source_zone_id, &queue.id)
            .await
    );

    let err = context
        .handler
        .copy_playlist_visible_order_to_zone(copy_to_zone_invoke(
            &context,
            &source_zone_id,
            &queue.id,
            &target_zone_id,
        ))
        .await
        .unwrap_err();

    assert_eq!(
        err.downcast_ref::<lianyin_share::structs::zone_control::ZoneAccessError>(),
        Some(&lianyin_share::structs::zone_control::ZoneAccessError::InvalidRequest)
    );
    context.cleanup().await;
}

#[tokio::test]
async fn copy_to_zone_handler_fail_closes_when_visible_order_snapshot_is_stale() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("copy-to-zone-stale-visible-order").await;
    let source_zone_id = context.create_zone("zone-a").await;
    let target_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&source_zone_id).await;
    context.seed_persisted_zone(&source_zone_id).unwrap();
    context.seed_persisted_zone(&target_zone_id).unwrap();

    let actual_music_ids = vec![test_music_id("track-a"), test_music_id("track-b")];
    let queue = context.queue("queue-a", &actual_music_ids);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(source_zone_id.clone(), queue.id.clone(), false)
        .await;
    context
        .handler
        .persist_zone_workspace_state(&source_zone_id)
        .await
        .unwrap();

    let stale_request = copy_to_zone_invoke(&context, &source_zone_id, &queue.id, &target_zone_id);
    let entries = context.handler.db.get_list_entry_ids(&queue.id).unwrap();
    context
        .handler
        .db
        .replace_queue_working_order_with_entries(
            &queue.id,
            &[entries[1].clone(), entries[0].clone()],
            WorkingOrderOrigin::Custom,
        )
        .unwrap();
    let err = context
        .handler
        .copy_playlist_visible_order_to_zone(stale_request)
        .await
        .unwrap_err();

    assert_eq!(
        err.downcast_ref::<lianyin_share::structs::zone_control::ZoneAccessError>(),
        Some(&lianyin_share::structs::zone_control::ZoneAccessError::StaleRevision)
    );
    context.cleanup().await;
}

#[tokio::test]
async fn set_zone_workspace_current_queue_rejects_queue_outside_current_zone_workspace() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("workspace-current-rejects-outside-zone").await;
    let current_zone_id = context.create_zone("zone-a").await;
    let other_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&current_zone_id).await;

    let queue = context.queue("queue-owned-by-other-zone", &[test_music_id("track-a")]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(other_zone_id, queue.id.clone(), false)
        .await;

    let err = context
        .handler
        .set_zone_workspace_current_queue(SetZoneWorkspaceCurrentQueueInvoke {
            zone_id: current_zone_id,
            playlist_id: queue.id,
        })
        .await
        .unwrap_err();

    assert!(err.to_string().contains("zone_workspace_queue_not_found"));
    context.cleanup().await;
}

#[tokio::test]
async fn set_zone_workspace_current_queue_rejects_non_authority_zone() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("workspace-current-rejects-non-authority").await;
    let current_zone_id = context.create_zone("zone-a").await;
    let other_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&current_zone_id).await;

    let queue = context.queue("queue-in-other-zone", &[test_music_id("track-a")]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(other_zone_id.clone(), queue.id.clone(), false)
        .await;

    let err = context
        .handler
        .set_zone_workspace_current_queue(SetZoneWorkspaceCurrentQueueInvoke {
            zone_id: other_zone_id,
            playlist_id: queue.id,
        })
        .await
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("zone_workspace_current_queue_authority_mismatch")
    );
    context.cleanup().await;
}

#[tokio::test]
async fn search_playlist_add_handler_writes_exact_non_authority_zone_queue() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("search-add-exact-non-authority-target").await;
    let authority_zone_id = context.create_zone("zone-a").await;
    let selected_zone_id = context.create_zone("zone-b").await;
    context.seed_persisted_zone(&selected_zone_id).unwrap();
    context.seed_active_authority(&authority_zone_id).await;

    let queue_a = context.queue("queue-a", &[test_music_id("queue-a-existing")]);
    let queue_b = context.queue("queue-b", &[test_music_id("queue-b-existing")]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(authority_zone_id, queue_a.id.clone(), false)
        .await;
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(selected_zone_id.clone(), queue_b.id.clone(), false)
        .await;
    context
        .handler
        .persist_zone_workspace_state(&selected_zone_id)
        .await
        .unwrap();
    let mut added = remote_music("search-result-local");
    added.private.origin = MusicOrigin::Local;
    let added_id = added.meta.id.clone();
    context.handler.db.batch_insert_music(vec![added]).unwrap();

    let outcome = context
        .handler
        .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
            source: lianyin_share::structs::invoke::ZoneQueueAddSource::Music {
                selection: None,
                music_id: added_id.clone(),
                endpoint_id: None,
            },
            zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: selected_zone_id,
                host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
            },
            remote: None,
            queue_id: queue_b.id.clone(),
            position: QueueInsertPosition::End,
        })
        .await
        .unwrap();
    assert!(outcome.receipt.result.is_ok(), "{outcome:?}");

    assert_eq!(
        context.handler.db.get_list_music_ids(&queue_a.id).unwrap(),
        vec![test_music_id("queue-a-existing")]
    );
    assert_eq!(
        context.handler.db.get_list_music_ids(&queue_b.id).unwrap(),
        vec![test_music_id("queue-b-existing"), added_id]
    );
    context.cleanup().await;
}

#[tokio::test]
async fn search_playlist_add_handler_refreshes_non_selected_active_queue_holder_while_stopped() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("search-add-refreshes-active-holder", true).await;
    let active_zone_id = context.create_zone("zone-a").await;
    let selected_zone_id = context.create_zone("zone-b").await;
    context.seed_persisted_zone(&selected_zone_id).unwrap();

    let existing = remote_music("active-holder-existing");
    let mut added = remote_music("active-holder-added");
    added.private.origin = MusicOrigin::Local;
    let existing_id = existing.meta.id.clone();
    let added_id = added.meta.id.clone();
    context.handler.db.batch_insert_music(vec![existing, added]).unwrap();
    let queue = context.queue("shared-active-holder", std::slice::from_ref(&existing_id));
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(selected_zone_id.clone(), queue.id.clone(), false)
        .await;
    context
        .handler
        .persist_zone_workspace_state(&selected_zone_id)
        .await
        .unwrap();
    let initial_entries = context
        .handler
        .ordered_entries_for_view(&queue.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
        .await
        .unwrap();
    // Restore a stopped holder through the production startup owner.
    let zone = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{active_zone_id}")).unwrap();
    let input = ZoneStartupRestoreInput {
        music_list: Some(queue.clone()),
        play_cursor: Some(context.handler.explicit_play_cursors_for_entries(&initial_entries)[0].clone()),
        loop_mode: PlaybackLoopMode::RepeatQueue,
        playback_order_mode: PlaybackOrderMode::Sequential,
        playback_hint: PlaybackState::Stopped,
        volume: 1.0,
        position: None,
    };
    ractor::call!(zone, |reply| ZoneMessage::ReconcileStartup { input, reply })
        .unwrap()
        .unwrap();
    context.seed_active_authority(&active_zone_id).await;
    let before = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(active_zone_id.clone())
        .await
        .unwrap();
    assert_eq!(before.music_list_id.as_deref(), Some(queue.id.as_str()));
    assert_eq!(before.playback_state, Some(PlaybackState::Stopped));
    assert!(before.play_cursor.is_some(), "initial refresh selects a concrete entry");

    let outcome = context
        .handler
        .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
            source: lianyin_share::structs::invoke::ZoneQueueAddSource::Music {
                selection: None,
                music_id: added_id.clone(),
                endpoint_id: None,
            },
            zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: selected_zone_id,
                host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
            },
            remote: None,
            queue_id: queue.id.clone(),
            position: QueueInsertPosition::End,
        })
        .await
        .unwrap();
    assert!(outcome.receipt.result.is_ok(), "{outcome:?}");

    let after = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(active_zone_id.clone())
        .await
        .unwrap();
    let working_meta = context
        .handler
        .db
        .get_queue_working_order_meta(&queue.id)
        .unwrap()
        .unwrap();
    assert_eq!(after.music_list_id.as_deref(), Some(queue.id.as_str()));
    assert_eq!(after.play_cursor, before.play_cursor);
    assert_eq!(after.playback_state, before.playback_state);
    assert_eq!(
        after.active_working_order.map(|summary| summary.baseline_revision),
        Some(working_meta.baseline_revision)
    );
    assert_eq!(
        context.handler.db.get_list_music_ids(&queue.id).unwrap(),
        vec![existing_id.clone(), added_id.clone()]
    );
    let (runtime_music_ids, runtime_play_cursors) = context
        .handler
        .music_player_controller
        .get_queue_runtime_order_for_test(active_zone_id)
        .await
        .unwrap();
    assert_eq!(runtime_music_ids, vec![existing_id, added_id]);
    assert_eq!(runtime_play_cursors.map(|cursors| cursors.len()), Some(2));
    context.cleanup().await;
}

#[tokio::test]
async fn search_playlist_add_handler_uses_existing_remote_mapping_for_exact_target() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("search-add-existing-remote-mapping").await;
    let authority_zone_id = context.create_zone("zone-a").await;
    let selected_zone_id = context.create_zone("zone-b").await;
    context.seed_persisted_zone(&selected_zone_id).unwrap();
    context.seed_active_authority(&authority_zone_id).await;

    let queue_a = context.queue("queue-a", &[test_music_id("queue-a-existing")]);
    let queue_b = context.queue("queue-b", &[test_music_id("queue-b-existing")]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(authority_zone_id, queue_a.id.clone(), false)
        .await;
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(selected_zone_id.clone(), queue_b.id.clone(), false)
        .await;
    context
        .handler
        .persist_zone_workspace_state(&selected_zone_id)
        .await
        .unwrap();
    let provider = SecretKey::from_bytes(&[17; 32]).public().to_string();
    let content_key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
    let requested_remote_id = test_music_id("search-result-remote-id");
    let resolved_remote_id = test_music_id("search-result-resolved-id");
    let localized = context
        .handler
        .db
        .localize_remote_music_batch(
            &provider,
            &[RemoteMusicLocalizationInput {
                requested_music_id: requested_remote_id.clone(),
                resolved_music_id: resolved_remote_id.clone(),
                meta: MusicMeta {
                    id: resolved_remote_id,
                    hash: "hash-search-result-remote".to_string(),
                    title: "Remote search result".to_string(),
                    content_key: Some(content_key.clone()),
                    origin_type: "Remote".to_string(),
                    ..Default::default()
                },
            }],
        )
        .unwrap()
        .local_music_ids
        .remove(0);

    let outcome = context
        .handler
        .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
            source: lianyin_share::structs::invoke::ZoneQueueAddSource::Music {
                selection: None,
                music_id: requested_remote_id.clone(),
                endpoint_id: Some(provider.clone()),
            },
            zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: selected_zone_id.clone(),
                host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
            },
            remote: None,
            queue_id: queue_b.id.clone(),
            position: QueueInsertPosition::End,
        })
        .await
        .unwrap();
    assert!(outcome.receipt.result.is_ok(), "{outcome:?}");

    let inserted = &outcome.receipt.result.as_ref().unwrap().inserted_entries;
    let bindings = context
        .handler
        .db
        .get_queue_entry_sources(&queue_b.id, inserted)
        .unwrap();
    let references = &bindings[&inserted[0]].original_sources;
    assert!(
        references
            .iter()
            .any(|reference| reference.source.remote_id == requested_remote_id)
    );
    assert!(
        references
            .iter()
            .filter(|reference| reference.source.endpoint_id == provider)
            .all(|reference| reference.resource.content_key.as_ref() == Some(&content_key)),
        "the explicit source must not bypass the localized content constraint"
    );

    assert_eq!(
        context.handler.db.get_list_music_ids(&queue_a.id).unwrap(),
        vec![test_music_id("queue-a-existing")]
    );
    assert_eq!(
        context.handler.db.get_list_music_ids(&queue_b.id).unwrap(),
        vec![test_music_id("queue-b-existing"), localized.clone()]
    );
    // Resubmitting a displayed occurrence reuses its bound provider, even when
    // its host catalog ID differs from the provider's requested identity.
    use lianyin_share::structs::zone_control::{ZoneEntryRef, ZoneQueueRef};
    let queue = ZoneQueueRef {
        target: lianyin_share::structs::zone_control::ZoneTarget {
            zone_id: selected_zone_id,
            host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
        },
        queue_id: queue_b.id.clone(),
    };
    let previous_entries = context.handler.db.get_list_entry_ids(&queue_b.id).unwrap();
    let original_entry = previous_entries.last().unwrap().clone();
    let copied = context
        .handler
        .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
            source: lianyin_share::structs::invoke::ZoneQueueAddSource::Entry {
                entry: ZoneEntryRef {
                    target: queue.target.clone(),
                    queue_id: queue.queue_id.clone(),
                    entry_id: original_entry.clone(),
                },
            },
            zone_target: queue.target,
            remote: None,
            queue_id: queue.queue_id,
            position: QueueInsertPosition::End,
        })
        .await
        .unwrap();
    let commit = copied.receipt.result.unwrap();
    assert_eq!(commit.inserted_entries.len(), 1);
    assert_ne!(commit.inserted_entries[0], original_entry);
    let sources = context
        .handler
        .db
        .get_queue_entry_sources(&queue_b.id, &commit.inserted_entries)
        .unwrap();
    let copied_source = &sources[&commit.inserted_entries[0]];
    assert!(
        copied_source.direct_candidates.is_empty(),
        "a peer reference is not this host's direct source"
    );
    assert!(
        copied_source
            .original_sources
            .iter()
            .any(|source| { source.source.endpoint_id == provider && source.source.remote_id == requested_remote_id })
    );
    assert_eq!(
        context.handler.db.get_list_music_ids(&queue_b.id).unwrap(),
        vec![test_music_id("queue-b-existing"), localized.clone(), localized]
    );
    context.cleanup().await;
}

#[tokio::test]
async fn search_playlist_add_handler_rejects_queue_outside_selected_zone_without_writing() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("search-add-rejects-zone-queue-mismatch").await;
    let authority_zone_id = context.create_zone("zone-a").await;
    let selected_zone_id = context.create_zone("zone-b").await;
    context.seed_persisted_zone(&selected_zone_id).unwrap();
    context.seed_active_authority(&authority_zone_id).await;

    let queue = context.queue("queue-a-only", &[test_music_id("existing")]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(authority_zone_id, queue.id.clone(), false)
        .await;
    let mut added = remote_music("search-result-rejected");
    added.private.origin = MusicOrigin::Local;
    let added_id = added.meta.id.clone();
    context.handler.db.batch_insert_music(vec![added]).unwrap();

    let outcome = context
        .handler
        .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
            source: lianyin_share::structs::invoke::ZoneQueueAddSource::Music {
                selection: None,
                music_id: added_id,
                endpoint_id: None,
            },
            zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: selected_zone_id,
                host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
            },
            remote: None,
            queue_id: queue.id.clone(),
            position: QueueInsertPosition::End,
        })
        .await
        .unwrap();

    assert_eq!(
        outcome.receipt.result,
        Err(lianyin_share::structs::zone_control::ZoneAccessError::InvalidRequest.into())
    );
    assert_eq!(
        context.handler.db.get_list_music_ids(&queue.id).unwrap(),
        vec![test_music_id("existing")]
    );
    context.cleanup().await;
}

fn test_music_id(seed: &str) -> MusicId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in seed.bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).into()
}

fn remote_music(seed: &str) -> Music {
    let id = test_music_id(seed);
    Music {
        meta: MusicMeta {
            id: id.clone(),
            hash: format!("hash-{seed}"),
            title: seed.to_string(),
            origin_type: "Remote".to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            origin: MusicOrigin::Remote {
                endpoints: vec![RemoteSource {
                    endpoint_id: "endpoint-a".to_string(),
                    remote_id: id,
                }],
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

// Hold the real queue publication boundary, before Zone receives LoadMusicList.
// The user must already see the selected track and be able to cancel here.
#[tokio::test]
#[serial]
async fn playback_selection_queue_wait_publishes_selection_and_pause_cancels_successor() {
    use futures_util::FutureExt;
    use lianyin_share::structs::emit::Emt;
    use lianyin_share::structs::invoke::PauseZoneInvoke;
    use std::{panic::AssertUnwindSafe, time::Duration};

    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("selection-before-queue", true).await;
    let (emt_tx, mut emt_rx) = unbounded_channel();
    context
        .handler
        .music_player_controller
        .set_emit_sender(Arc::new(EmitSender { emt_tx }))
        .await
        .unwrap();
    let zone_id = context.create_zone("selection-zone").await;
    context.seed_active_authority(&zone_id).await;
    let music = remote_music("selection-waiting-track");
    let music_id = music.meta.id.clone();
    context.handler.db.batch_insert_music(vec![music]).unwrap();
    let queue = context.queue("selection-held-queue", std::slice::from_ref(&music_id));
    let outcome = AssertUnwindSafe(async {
        let permit = context
            .handler
            .queue_working_order_runtime
            .acquire_publication_permit(&queue.id)
            .await;
        let play = context.handler.play_music(LianYinInvoke {selection:None,
            guard: crate::test_harness::current_playback_guard(&context.handler.db),
            music_id: music_id.clone(),
            source_context: PlaySourceContext::Playlist {
                source: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                    queue_id: queue.id.clone(),
                },
                expected_version: None,
                entry_id: None,
            },
            source_descriptor: None,
            remote_context: None,
        });
        tokio::pin!(play);
        let accepted = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                tokio::select! {
                    result = &mut play => panic!("queue permit must still hold preparation: {result:?}"),
                    event = emt_rx.recv() => {
                        if let Some(Emt::PlayerStateChanged(state)) = event
                            && state.zone_id == zone_id
                            && state.music_id.as_ref() == Some(&music_id)
                            && state.playback_control.is_some_and(|control| control.waiting_for_playback)
                        {
                            break state;
                        }
                    }
                }
            }
        })
        .await
        .expect("selected track and waiting feedback must precede queue preparation");
        assert_eq!(accepted.title.as_deref(), Some("selection-waiting-track"));
        context
            .handler
            .pause_zone(PauseZoneInvoke {
                guard: crate::handler::playback::playback_test_guard(zone_id.clone()),
            })
            .await
            .unwrap();
        // The snapshot call is an owner-mailbox barrier after the Pause cast.
        let paused = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(zone_id.clone())
            .await
            .unwrap();
        assert!(!paused.playback_control.unwrap().waiting_for_playback);
        let result = tokio::time::timeout(Duration::from_secs(3), &mut play).await.unwrap();
        let error = result.expect_err("Pause must cancel the original request before its later Load/Play");
        assert!(
            error
                .chain()
                .any(|cause| cause.is::<lianyin_share::structs::invoke::PlaybackActionCancelled>())
        );
        let other_zone = context.create_zone("selection-other-zone").await;
        context.seed_active_authority(&other_zone).await;
        context.seed_active_authority(&zone_id).await;
        let resume = context.handler.play_zone(lianyin_share::structs::invoke::PlayZoneInvoke { guard: crate::handler::playback::playback_test_guard(zone_id.clone())});
        tokio::pin!(resume);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                tokio::select! {
                    result = &mut resume => panic!("retry must still await the same queue permit: {result:?}"),
                    event = emt_rx.recv() => {
                        if let Some(Emt::PlayerStateChanged(state)) = event
                            && state.music_id.as_ref() == Some(&music_id)
                            && state.selection.map(|selection| selection.request_id) > accepted.selection.map(|selection| selection.request_id)
                            && state.playback_control.is_some_and(|control| control.waiting_for_playback)
                        { break; }
                    }
                }
            }
        }).await.expect("Play retries the new choice before queue preparation finishes");
        context.handler.stop_zone(lianyin_share::structs::invoke::StopZoneInvoke { guard: crate::handler::playback::playback_test_guard(zone_id.clone())}).await.unwrap();
        let stopped = context.handler.music_player_controller.get_player_state_snapshot(zone_id.clone()).await.unwrap();
        assert_eq!(stopped.music_id, Some(music_id));
        assert!(!stopped.playback_control.unwrap().waiting_for_playback);
        drop(permit);
        assert!(tokio::time::timeout(Duration::from_secs(3), resume).await.unwrap().is_err());
    })
    .catch_unwind()
    .await;
    context.cleanup().await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[serial]
async fn playback_selection_new_click_revokes_old_preparation_and_rejects_late_delivery() {
    use futures_util::FutureExt;
    use lianyin_share::structs::{emit::Emt, invoke::next_playback_request_id};
    use std::{panic::AssertUnwindSafe, time::Duration};
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("selection-order", true).await;
    let (emt_tx, mut emt_rx) = unbounded_channel();
    context
        .handler
        .music_player_controller
        .set_emit_sender(Arc::new(EmitSender { emt_tx }))
        .await
        .unwrap();
    let zone_id = context.create_zone("selection-order-zone").await;
    context.seed_active_authority(&zone_id).await;
    let songs = [remote_music("selection-first"), remote_music("selection-last")];
    let ids = songs.iter().map(|song| song.meta.id.clone()).collect::<Vec<_>>();
    context.handler.db.batch_insert_music(songs.to_vec()).unwrap();
    let queue = context.queue("selection-order-queue", &ids);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(zone_id.clone(), queue.id.clone(), true)
        .await;
    context.handler.persist_zone_workspace_state(&zone_id).await.unwrap();
    let request_ids = [next_playback_request_id(), next_playback_request_id()];
    let params = |index: usize| LianYinInvoke {
        selection: None,
        guard: crate::test_harness::current_playback_guard(&context.handler.db),
        music_id: ids[index].clone(),
        source_context: PlaySourceContext::Playlist {
            source: lianyin_share::structs::zone_control::ZoneQueueRef {
                target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                queue_id: queue.id.clone(),
            },
            expected_version: None,
            entry_id: None,
        },
        source_descriptor: None,
        remote_context: None,
    };
    let mut running = Vec::new();
    let journey = AssertUnwindSafe(async {
        let permit = context
            .handler
            .queue_working_order_runtime
            .acquire_publication_permit(&queue.id)
            .await;
        for index in 0..2 {
            let mut handler = context.handler.clone();
            handler.music_player_controller = handler
                .music_player_controller
                .with_request_sequence(request_ids[index]);
            let request = params(index);
            running.push(tokio::spawn(async move { handler.play_music(request).await }));
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(Emt::PlayerStateChanged(state)) = emt_rx.recv().await
                        && state
                            .selection
                            .is_some_and(|selection| selection.request_id == request_ids[index])
                        && state
                            .playback_control
                            .is_some_and(|control| control.waiting_for_playback)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("accepted selection precedes held queue publication");
        }
        let old = tokio::time::timeout(Duration::from_secs(3), &mut running[0])
            .await
            .unwrap();
        drop(running.remove(0));
        let old = old.unwrap().unwrap_err();
        assert!(
            old.chain()
                .any(|error| error.is::<lianyin_share::structs::invoke::PlaybackActionCancelled>())
        );
        let mut late = context.handler.clone();
        late.music_player_controller = late.music_player_controller.with_request_sequence(request_ids[0]);
        let error = tokio::time::timeout(Duration::from_secs(3), late.play_music(params(0)))
            .await
            .unwrap()
            .unwrap_err();
        assert!(
            error
                .chain()
                .any(|error| error.is::<lianyin_share::structs::invoke::PlaybackActionCancelled>())
        );
        let state = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(zone_id.clone())
            .await
            .unwrap();
        assert_eq!(state.music_id, Some(ids[1].clone()));
        assert!(state.playback_control.unwrap().waiting_for_playback);
        context
            .handler
            .stop_zone(lianyin_share::structs::invoke::StopZoneInvoke {
                guard: crate::handler::playback::playback_test_guard(zone_id.clone()),
            })
            .await
            .unwrap();
        drop(permit);
        let stopped = tokio::time::timeout(Duration::from_secs(3), &mut running[0])
            .await
            .unwrap();
        drop(running.remove(0));
        assert!(stopped.unwrap().is_err());

        // A deletion already waiting on publication can win before the newly
        // accepted selection installs its queue. Exercise the real Handler path.
        let permit = context
            .handler
            .queue_working_order_runtime
            .acquire_publication_permit(&queue.id)
            .await;
        let deletion = context
            .handler
            .delete_playlist(lianyin_share::structs::invoke::DeletePlaylistInvoke {
                zone_target: crate::test_harness::zone_target(zone_id.clone()),
                remote: None,
                expected_revision: context
                    .handler
                    .db
                    .read_zone_queue_directory(crate::test_harness::zone_target(zone_id.clone()))
                    .unwrap()
                    .revision,
                playlist_id: queue.id.clone(),
            });
        tokio::pin!(deletion);
        assert!(futures_util::poll!(&mut deletion).is_pending());
        let play = context.handler.play_music(params(1));
        tokio::pin!(play);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                tokio::select! {
                    result = &mut play => panic!("publication is still held: {result:?}"),
                    event = emt_rx.recv() => {
                        if let Some(Emt::PlayerStateChanged(state)) = event
                            && state.selection.is_some_and(|selection| selection.request_id > request_ids[1])
                            && state.playback_control.is_some_and(|control| control.waiting_for_playback)
                        { break; }
                    }
                }
            }
        })
        .await
        .expect("new selection is accepted before queued deletion commits");
        drop(permit);
        let (deleted, played) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(&mut deletion, &mut play) })
                .await
                .expect("deletion settles the unfinished selection");
        assert!(deleted.unwrap().issues.is_empty());
        assert!(played.is_err());
        let deleted = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(zone_id.clone())
            .await
            .unwrap();
        assert_eq!(deleted.playback_state, Some(PlaybackState::Stopped));
        assert!(deleted.music_id.is_none());
        assert!(!deleted.playback_control.unwrap().waiting_for_playback);
        assert!(!deleted.selection.unwrap().can_navigate);
    })
    .catch_unwind()
    .await;
    for task in running {
        task.abort();
        let _ = task.await;
    }
    context.cleanup().await;
    if let Err(panic) = journey {
        std::panic::resume_unwind(panic);
    }
}

fn local_album_track(seed: &str, album_artist: &str, disc_number: u32, track_number: u32) -> Music {
    Music {
        meta: MusicMeta {
            id: test_music_id(seed),
            hash: format!("hash-{seed}"),
            title: seed.to_string(),
            album: "Shared Name".to_string(),
            album_artist: album_artist.to_string(),
            disc_number,
            track_number,
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: format!("/tmp/lianyin-album-fixture-{}/{seed}.flac", uuid::Uuid::now_v7()),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
#[serial]
async fn search_window_fallback_selected_target_failure_remains_error_before_window_validation() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("search-target-before-window").await;
    let zone_id = context.create_zone("zone-a").await;
    context.seed_active_authority(&zone_id).await;
    let selected_id = test_music_id("selected-remote-search-result");

    let error = context
        .handler
        .play_music(LianYinInvoke {
            selection: None,
            guard: crate::test_harness::current_playback_guard(&context.handler.db),
            music_id: selected_id.clone(),
            source_context: PlaySourceContext::Search {
                keyword: "remote search".to_string(),
                endpoint_id: Some("unavailable-endpoint".to_string()),
                match_mode: SearchMatchMode::Fuzzy,
                target: SearchTarget::Music,
                music_ids: vec![selected_id],
            },
            source_descriptor: Some(QueueSourceDescriptor::SearchWindow(SearchWindowDescriptor {
                keyword: "remote search".to_string(),
                endpoint_id: Some("unavailable-endpoint".to_string()),
                match_mode: SearchMatchMode::Fuzzy,
                target: SearchTarget::Music,
                tracks: Vec::new(),
            })),
            remote_context: None,
        })
        .await
        .expect_err("selected target localization must fail before the invalid window is inspected");

    assert!(
        error.to_string().contains("远端资料请求失败"),
        "unexpected error: {error:#}"
    );
    assert!(!error.to_string().contains("search_window_descriptor_out_of_bounds"));
    context.cleanup().await;
}

#[test]
#[serial]
fn queue_names_use_short_prefixes() {
    assert_eq!(queue_name_for_library("收藏库"), "Lib: 收藏库");
    assert_eq!(queue_name_for_library_all("收藏库"), "Lib: 收藏库-ALL");
    assert_eq!(
        queue_name_for_library_scope("收藏库", LibraryPlayScope::AllSubtree),
        "Lib: 收藏库-ALL"
    );
    assert_eq!(queue_name_for_remote_library("Phone/收藏库"), "RLib: Phone/收藏库");
    assert_eq!(
        queue_name_for_remote_library_all("Phone/收藏库"),
        "RLib: Phone/收藏库-ALL"
    );
    assert_eq!(
        queue_name_for_remote_library_scope("Phone/收藏库", LibraryPlayScope::AllSubtree),
        "RLib: Phone/收藏库-ALL"
    );
    assert_eq!(queue_name_for_musiclist("晚安歌单"), "ML: 晚安歌单");
    assert_eq!(queue_name_for_all_songs(), "All: 全部歌曲");
    assert_eq!(queue_name_for_album("Album A"), "Alb: Album A");
    assert_eq!(queue_name_for_artist("Artist A"), "Art: Artist A");
    assert_eq!(queue_name_for_search("jazz"), "Search: jazz");
}

#[test]
#[serial]
fn empty_queue_label_falls_back_to_prefix_only() {
    assert_eq!(prefixed_queue_name("Search", "   "), "Search");
}

#[test]
#[serial]
fn queue_name_prefixing_is_idempotent_for_same_prefix() {
    assert_eq!(prefixed_queue_name("ML", "ML:Focus Mix"), "ML:Focus Mix");
    assert_eq!(prefixed_queue_name("Lib", "Lib: 收藏库"), "Lib: 收藏库");
}

#[test]
#[serial]
fn playback_context_search_filter_uses_full_session_key() {
    let filter =
        search_playback_source_filter(" jay ", Some("endpoint-a"), SearchMatchMode::Exact, SearchTarget::Album);

    assert_eq!(
        filter,
        serde_json::json!({
            "purpose": "PlaybackContext",
            "keyword": "jay",
            "endpoint_id": "endpoint-a",
            "match_mode": SearchMatchMode::Exact,
            "target": SearchTarget::Album,
        })
    );
}

#[test]
fn source_queue_occurrence_matching_preserves_duplicates_and_respects_sequence() {
    let snapshot = ["a", "a", "b"];
    let shuffled = ["a", "b", "a"];
    assert_eq!(
        SourceQueueReusePolicy::SameMembers.matched_indices(&snapshot, &shuffled),
        Some(vec![0, 2, 1])
    );
    assert_eq!(
        SourceQueueReusePolicy::SameBaselineSequence.matched_indices(&snapshot, &shuffled),
        None
    );
    assert_eq!(
        SourceQueueReusePolicy::SameMembers.matched_indices(&snapshot, &["a", "b", "b"]),
        None
    );
}

#[test]
fn source_queue_candidate_requires_exclusive_ownership() {
    let candidates = [vec![], vec!["B"], vec!["A", "B"], vec!["A"]]
        .into_iter()
        .enumerate()
        .map(|(i, holders)| {
            (
                MusicList {
                    id: i.to_string(),
                    ..Default::default()
                },
                holders.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert!(Handler::select_source_queue_candidate("A", candidates[..3].iter().cloned()).is_none());
    assert_eq!(Handler::select_source_queue_candidate("A", candidates).unwrap().id, "3");
}

// T2: Collection entry -> materialized Queue entry uses the retained source
// snapshot and the real reuse/rebuild owner, independently of working order.
#[tokio::test]
async fn cli_queue_collection_entry_maps_duplicates_and_preserves_working_order() {
    use lianyin_share::structs::{playlist_order::PlaylistMoveTarget, query::PlayCursor};
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("cli-collection-entry").await;
    let result: anyhow::Result<()> = async {
        let zone = context.create_zone("collection-zone").await;
        context.seed_active_authority(&zone).await;
        let ids = [MusicId::new(), MusicId::new(), MusicId::new()];
        context.handler.db.batch_insert_music(
            ids.iter()
                .map(|id| Music {
                    meta: MusicMeta {
                        id: id.clone(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect(),
        )?;
        let source_ids = vec![ids[0].clone(), ids[1].clone(), ids[0].clone(), ids[2].clone()];
        let collection = MusicList {
            id: "collection-with-duplicates".into(),
            kind: ListKind::Collection,
            ..Default::default()
        };
        context.handler.db.create_music_list_tx(&collection, &source_ids)?;
        let entries = context.handler.db.get_list_entries(&collection.id)?;
        let (queue, cursor, permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone, &collection, &entries, Some(&entries[2].0))
            .await?;
        let baseline = context.handler.db.get_list_entry_ids(&queue.id)?;
        assert_eq!(
            cursor,
            Some(PlayCursor::ExplicitEntry {
                entry_id: baseline[2].clone()
            })
        );
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(zone.clone(), queue.id.clone(), true)
            .await;
        let working = baseline.iter().rev().cloned().collect::<Vec<_>>();
        context
            .handler
            .db
            .replace_queue_working_order_with_entries(&queue.id, &working, WorkingOrderOrigin::Custom)?;
        drop(permit);
        let (reused, repeated_cursor, permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone, &collection, &entries, Some(&entries[2].0))
            .await?;
        assert_eq!(reused.id, queue.id);
        assert_eq!(repeated_cursor, cursor);
        assert_eq!(
            context
                .handler
                .db
                .query_queue_working_order_tracks(&queue.id, 0, 10)?
                .0
                .into_iter()
                .map(|entry| entry.entry_id)
                .collect::<Vec<_>>(),
            working
        );
        context.handler.db.move_queue_entry_with_authority(
            &queue.id,
            &baseline[1],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::DefaultBaseline,
        )?;
        drop(permit);
        let (rebuilt, selected, _permit) = context
            .handler
            .get_or_create_queue_for_musiclist(&zone, &collection, &entries, Some(&entries[2].0))
            .await?;
        assert_eq!(rebuilt.id, queue.id);
        assert_eq!(context.handler.db.get_list_music_ids(&rebuilt.id)?, source_ids);
        let rebuilt_entries = context.handler.db.get_list_entry_ids(&rebuilt.id)?;
        assert_eq!(
            selected,
            Some(PlayCursor::ExplicitEntry {
                entry_id: rebuilt_entries[2].clone()
            })
        );
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

#[tokio::test]
async fn reuse_or_create_source_queue_forks_other_zone_candidate_without_rebuild() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("other-zone-source-queue-fork").await;
    let current_zone_id = context.create_zone("zone-a").await;
    let other_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&current_zone_id).await;

    let source_filter = serde_json::json!({ "purpose": "owner-boundary-contract" });
    let original_ids = vec![test_music_id("track-a")];
    let updated_ids = vec![test_music_id("track-b")];
    context
        .handler
        .db
        .batch_insert_music(
            updated_ids
                .iter()
                .map(|id| Music {
                    meta: MusicMeta {
                        id: id.clone(),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect(),
        )
        .unwrap();
    let existing = MusicList {
        id: "queue-other-zone-source".to_string(),
        kind: ListKind::Queue,
        name: "Other Zone Source".to_string(),
        source_type: SourceType::Explicit,
        source_filter: Some(source_filter.clone()),
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };
    context
        .handler
        .db
        .create_music_list_tx(&existing, &original_ids)
        .unwrap();
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(other_zone_id.clone(), existing.id.clone(), false)
        .await;

    let (result, _permit) = context
        .handler
        .reuse_or_create_source_queue(
            &current_zone_id,
            "Current Zone Queue".to_string(),
            SourceType::Explicit,
            source_filter,
            &context.handler.prepare_zone_music_ids(&updated_ids).unwrap(),
            SourceQueueReusePolicy::SameMembers,
        )
        .await
        .unwrap();

    assert_ne!(result.id, existing.id);
    assert_eq!(
        context.handler.db.get_list_music_ids(&existing.id).unwrap(),
        original_ids
    );
    assert_eq!(context.handler.db.get_list_music_ids(&result.id).unwrap(), updated_ids);
    context.cleanup().await;
}

#[tokio::test]
#[serial]
async fn album_exact_empty_queue_snapshot_rematerialization_uses_source_identity_contract() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("album-exact-empty-rematerialization").await;
    let empty_disc_two = local_album_track("empty-disc-two", "", 2, 1);
    let empty_disc_one = local_album_track("empty-disc-one", "", 1, 2);
    let named_artist = local_album_track("named-artist", "Artist B", 1, 1);
    let expected_ids = vec![empty_disc_one.meta.id.clone(), empty_disc_two.meta.id.clone()];
    context
        .handler
        .db
        .batch_insert_music(vec![empty_disc_two, empty_disc_one, named_artist])
        .unwrap();

    let queue = MusicList {
        id: "album-exact-empty-rematerialization".to_string(),
        kind: ListKind::Queue,
        name: "Exact empty album".to_string(),
        source_type: SourceType::Album,
        source_filter: Some(album_queue_source_filter(
            "Shared Name",
            Some(""),
            serde_json::json!({ "field": "album", "order": "asc" }),
        )),
        ..Default::default()
    };
    context.handler.db.create_music_list(&queue).unwrap();

    assert_eq!(
        context.handler.get_or_materialize_queue_snapshot_ids(&queue).unwrap(),
        expected_ids
    );
    assert_eq!(context.handler.db.get_list_music_ids(&queue.id).unwrap(), expected_ids);
    context.cleanup().await;
}

// T2: only the remote catalog and the local workspace together distinguish
// reopening a captured queue from requesting the library again.
#[cfg(not(feature = "local-preview"))]
#[tokio::test]
#[serial]
async fn remote_library_replay_refreshes_members_without_refreshing_an_open_queue() {
    use crate::handler::access::tests::{AccessHandlerTestContext, approve_output_access, connect_pair};
    use lianyin_share::structs::{library::Library, permission::UserRelation};

    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("library-replay", true).await;
    let zone = context.create_zone("library-zone").await;
    let player = Arc::new(context.handler.clone());
    let source = AccessHandlerTestContext::with_outputs("library-source", true, None).await;
    let peer = source.handler();
    let routers = connect_pair(&player, peer);
    approve_output_access(&player, peer, UserRelation::Family).await;

    let mut root = Library::new("root".into(), &context.temp_dir).unwrap();
    root.private.shared = true;
    peer.db.create_library(&root).unwrap();
    let add_track = |title: &str, library_id: &str, number| {
        let mut music = local_album_track(title, "artist", 1, number);
        music.private.library_id = Some(library_id.into());
        peer.db.batch_insert_music(vec![music]).unwrap();
    };
    add_track("B", "root", 2);
    let descriptor = CompleteSourceDescriptor::RemoteLibrary {
        endpoint_id: peer.local_endpoint_id().to_string(),
        library_id: root.meta.id.clone(),
        library_name: root.meta.name,
        include_children: true,
        play_scope: LibraryPlayScope::AllSubtree,
        sort: SourceSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
        },
        visible_tracks: Vec::new(),
    };
    let (queue, _) = player
        .materialize_complete_source_queue(&zone, &descriptor)
        .await
        .unwrap();
    player
        .queue_working_order_runtime
        .add_workspace_queue(zone.clone(), queue.id.clone(), false)
        .await;
    let captured = player.get_or_materialize_queue_snapshot_ids(&queue).unwrap();
    assert_eq!(captured.len(), 1);

    let mut child = Library::new("child".into(), &context.temp_dir.join("child")).unwrap();
    child.parent_id = Some(root.meta.id);
    peer.db.create_library(&child).unwrap();
    add_track("A", "child", 1);
    assert_eq!(player.get_or_materialize_queue_snapshot_ids(&queue).unwrap(), captured);
    let (replayed, _) = player
        .materialize_complete_source_queue(&zone, &descriptor)
        .await
        .unwrap();
    assert_eq!(replayed.id, queue.id);
    let updated = player.get_or_materialize_queue_snapshot_ids(&replayed).unwrap();
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[1], captured[0]);

    for router in routers {
        router.shutdown().await.unwrap();
    }
    source.cleanup().await;
    context.cleanup().await;
}

#[tokio::test]
#[serial]
async fn catalog_identification_object_complete_source_materializes_full_ordered_queue() {
    // T2: real Handler + database + queue materialization proves the production CompleteSource boundary.
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("album-complete-source-exact-empty", true).await;
    let zone_id = context.create_zone("zone-a").await;
    let mut empty_disc_two = local_album_track("empty-disc-two", "", 2, 1);
    let mut empty_disc_one = local_album_track("empty-disc-one", "", 1, 2);
    let named_artist = local_album_track("named-artist", "Artist B", 1, 1);
    for root in ["catalog-a", "catalog-b"] {
        let mut library = lianyin_share::structs::library::Library::default();
        library.meta.id = root.into();
        library.meta.name = root.into();
        context.handler.db.create_library(&library).unwrap();
    }
    empty_disc_one.private.library_id = Some("catalog-a".into());
    empty_disc_two.private.library_id = Some("catalog-a".into());
    let mut outside = local_album_track("outside-scope", "", 1, 1);
    outside.private.library_id = Some("catalog-b".into());
    // One reliable release identity spans both roots: ignoring scope adds Outside.
    for music in [&mut empty_disc_one, &mut empty_disc_two, &mut outside] {
        music
            .meta
            .release
            .identifiers
            .push(lianyin_share::structs::music::CatalogIdentifier {
                kind: lianyin_share::structs::music::CatalogIdentifierKind::Release,
                authority: "musicbrainz".into(),
                value: "45604c41-bc23-4b75-8fc4-f0c36250ffb4".into(),
            });
    }
    let expected_ids = vec![empty_disc_one.meta.id.clone(), empty_disc_two.meta.id.clone()];
    context
        .handler
        .db
        .batch_insert_music(vec![empty_disc_two, empty_disc_one, named_artist, outside])
        .unwrap();
    let albums = context
        .handler
        .db
        .query_albums(
            "catalog-a",
            0,
            20,
            true,
            &lianyin_share::structs::query::AlbumSortField::Name,
            &SortOrder::Asc,
        )
        .unwrap();
    let album = albums
        .items
        .into_iter()
        .find(|album| album.album_artist.is_empty())
        .unwrap();
    let expected_reference = lianyin_share::structs::query::CatalogObjectRef {
        object_id: album.object_id.clone(),
        scope: album.scope.clone(),
    };
    let descriptor = CompleteSourceDescriptor::Album {
        catalog: Some(lianyin_share::structs::query::CatalogObjectRef {
            object_id: album.object_id,
            scope: album.scope,
        }),
        album_name: "Shared Name".to_string(),
        album_artist: Some(String::new()),
        sort: SourceSortDescriptor {
            field: SortField::Album,
            order: SortOrder::Asc,
        },
        visible_music_ids_hint: expected_ids.clone(),
    };

    let (queue, permit) = context
        .handler
        .materialize_complete_source_queue(&zone_id, &descriptor)
        .await
        .expect("exact-empty album CompleteSource materializes");

    assert_eq!(queue.source_type, SourceType::Album);
    let source_filter = queue
        .source_filter
        .as_ref()
        .expect("album queue persists its source filter");
    assert_eq!(
        source_filter["catalog"],
        serde_json::to_value(&expected_reference).unwrap()
    );
    assert_eq!(source_filter["album"], serde_json::json!("Shared Name"));
    assert_eq!(source_filter["album_artist"], serde_json::json!(""));
    assert_eq!(source_filter["album_artist_exact"], serde_json::json!(true));
    assert_eq!(source_filter["sort"]["field"], serde_json::json!("album"));
    assert_eq!(source_filter["sort"]["order"], serde_json::json!("asc"));
    assert_eq!(context.handler.db.get_list_music_ids(&queue.id).unwrap(), expected_ids);
    assert_eq!(
        context
            .handler
            .db
            .find_queue_by_source(&SourceType::Album, source_filter)
            .unwrap()
            .expect("the exact source identity finds the materialized queue")
            .id,
        queue.id
    );

    drop(permit);
    // Legacy empty-ID play contexts are complete-source business calls, not
    // detail-page requests. The live Zone fixture has no hardware/output.
    context.seed_active_authority(&zone_id).await;
    let mut complete = (1..=201)
        .map(|number| {
            let mut music = local_album_track(&format!("complete-{number}"), "Complete Artist", 1, number);
            music.meta.id = MusicId::new();
            music.meta.album = "Complete Release".into();
            music.meta.artist = "Complete Artist".into();
            music.meta.artists = vec!["Complete Artist".into()];
            music.private.local_path = context
                .temp_dir
                .join(format!("absent-{number}.flac"))
                .to_string_lossy()
                .into_owned();
            music
        })
        .collect::<Vec<_>>();
    let complete_ids = complete.iter().map(|music| music.meta.id.clone()).collect::<Vec<_>>();
    complete.reverse();
    context.handler.db.batch_insert_music(complete).unwrap();
    for (source_type, source_context, filter) in [
        (
            SourceType::Album,
            PlaySourceContext::Album {
                album_name: "Complete Release".into(),
                music_ids: vec![],
            },
            serde_json::json!({"album":"Complete Release","album_artist":""}),
        ),
        (
            SourceType::Artist,
            PlaySourceContext::Artist {
                artist_name: "Complete Artist".into(),
                music_ids: vec![],
            },
            serde_json::json!({"artist":"Complete Artist"}),
        ),
    ] {
        let result = context
            .handler
            .play_music(LianYinInvoke {
                selection: None,
                guard: crate::test_harness::current_playback_guard(&context.handler.db),
                music_id: complete_ids[0].clone(),
                source_context,
                source_descriptor: None,
                remote_context: None,
            })
            .await;
        // Absent synthetic bytes may fail downstream preparation. Only that
        // controlled outcome is allowed; query/admission errors must fail here.
        if let Err(error) = result {
            assert!(
                matches!(
                    error.downcast_ref::<crate::music_player::types::PreciseCommitError>(),
                    Some(
                        crate::music_player::types::PreciseCommitError::SourceFailureReported(_)
                            | crate::music_player::types::PreciseCommitError::SourceFailure(_)
                            | crate::music_player::types::PreciseCommitError::PlaybackSource(_)
                    )
                ),
                "unexpected play failure: {error:#}"
            );
        }
        let materialized = context
            .handler
            .db
            .find_queue_by_source(&source_type, &filter)
            .unwrap()
            .unwrap();
        assert_eq!(
            context.handler.db.get_list_music_ids(&materialized.id).unwrap(),
            complete_ids
        );
    }
    // Source reconstruction never edits the earlier explicit object snapshot.
    assert_eq!(context.handler.db.get_list_music_ids(&queue.id).unwrap(), expected_ids);
    context.cleanup().await;
}

#[tokio::test]
#[serial]
async fn album_exact_empty_fork_does_not_pollute_other_zone_candidate() {
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("album-exact-empty-other-zone-fork").await;
    let current_zone_id = context.create_zone("zone-a").await;
    let other_zone_id = context.create_zone("zone-b").await;
    context.seed_active_authority(&current_zone_id).await;

    let empty_track = local_album_track("empty-artist", "", 1, 1);
    let named_artist = local_album_track("named-artist", "Artist B", 1, 2);
    let expected_ids = vec![empty_track.meta.id.clone()];
    context
        .handler
        .db
        .batch_insert_music(vec![empty_track, named_artist])
        .unwrap();
    let source_filter = album_queue_source_filter(
        "Shared Name",
        Some(""),
        serde_json::json!({ "field": "album", "order": "asc" }),
    );
    let existing = MusicList {
        id: "album-exact-empty-other-zone".to_string(),
        kind: ListKind::Queue,
        name: "Other Zone Exact Empty Album".to_string(),
        source_type: SourceType::Album,
        source_filter: Some(source_filter.clone()),
        ..Default::default()
    };
    context.handler.db.create_music_list(&existing).unwrap();
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(other_zone_id, existing.id.clone(), false)
        .await;

    let (forked, _permit) = context
        .handler
        .reuse_or_create_source_queue(
            &current_zone_id,
            "Current Zone Exact Empty Album".to_string(),
            SourceType::Album,
            source_filter,
            &context.handler.prepare_zone_music_ids(&expected_ids).unwrap(),
            SourceQueueReusePolicy::SameMembers,
        )
        .await
        .unwrap();

    assert_ne!(forked.id, existing.id);
    assert!(context.handler.db.get_list_music_ids(&existing.id).unwrap().is_empty());
    assert_eq!(context.handler.db.get_list_music_ids(&forked.id).unwrap(), expected_ids);
    context.cleanup().await;
}

// T2: sorting a browsed workspace Queue must not select it for playback or
// discard retained occurrences whose optional catalog metadata is unavailable.
#[tokio::test]
async fn zone_shared_queue_sort_preserves_other_playback_and_occurrences() {
    use lianyin_share::structs::invoke::ReorderPlaylistInvoke;
    let _guard = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("sort-background-queue", true).await;
    let result: anyhow::Result<()> = async {
        let zone = context.create_zone("sort-zone").await;
        context.seed_active_authority(&zone).await;
        context.seed_persisted_zone(&zone)?;
        let mut a = remote_music("sort-a");
        a.meta.title = "Alpha".into();
        let mut z = remote_music("sort-z");
        z.meta.title = "Zulu".into();
        context.handler.db.batch_insert_music(vec![a.clone(), z.clone()])?;
        let playing = context.queue("sort-playing", std::slice::from_ref(&a.meta.id));
        let missing = test_music_id("sort-metadata-unavailable");
        let baseline = vec![z.meta.id.clone(), a.meta.id.clone(), z.meta.id.clone(), missing];
        let browsed = context.queue("sort-browsed", &baseline);
        let original_entries = context.handler.db.get_list_entry_ids(&browsed.id)?;
        for queue in [&browsed, &playing] {
            context
                .handler
                .queue_working_order_runtime
                .add_workspace_queue(zone.clone(), queue.id.clone(), true)
                .await;
        }
        let playing_entries = context
            .handler
            .ordered_entries_for_view(&playing.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
            .await?;
        let actor = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{zone}")).unwrap();
        let input = ZoneStartupRestoreInput {
            music_list: Some(playing.clone()),
            play_cursor: Some(context.handler.explicit_play_cursors_for_entries(&playing_entries)[0].clone()),
            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_order_mode: PlaybackOrderMode::Sequential,
            playback_hint: PlaybackState::Stopped,
            volume: 1.0,
            position: None,
        };
        ractor::call!(actor, |reply| ZoneMessage::ReconcileStartup { input, reply })??;
        context.handler.persist_zone_workspace_state(&zone).await?;
        let before = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(zone.clone())
            .await?;
        anyhow::ensure!(
            before.music_list_id.as_deref() == Some(playing.id.as_str()) && before.play_cursor.is_some(),
            "fixture must select Queue A"
        );
        let workspace_before = context
            .handler
            .queue_working_order_runtime
            .build_persisted_workspace_state(&zone)
            .await;
        anyhow::ensure!(
            workspace_before.current_queue_id.as_deref() == Some(playing.id.as_str())
                && workspace_before.last_active_queue_id.as_deref() == Some(playing.id.as_str())
        );
        let config_file = context.temp_dir.join("config/zones.json");
        let config_before = fs::read(&config_file)?;
        let outcome = context
            .handler
            .reorder_playlist(ReorderPlaylistInvoke {
                zone_target: crate::test_harness::zone_target(zone.clone()),
                remote: None,
                expected_version: context
                    .handler
                    .db
                    .query_zone_queue_window(&browsed.id, 0, 0, None)?
                    .read_version,
                playlist_id: browsed.id.clone(),
                sort_field: SortField::Title,
                sort_order: SortOrder::Asc,
            })
            .await?;
        anyhow::ensure!(
            outcome.receipt.result.as_ref().is_ok_and(|commit| commit.changed),
            "sort must commit: {:?}",
            outcome.receipt.result
        );
        anyhow::ensure!(
            outcome.issues.is_empty(),
            "background sort should commit without follow-up failures: {:?}",
            outcome.issues
        );
        let workspace_after = context
            .handler
            .queue_working_order_runtime
            .build_persisted_workspace_state(&zone)
            .await;
        anyhow::ensure!(
            workspace_after.current_queue_id == workspace_before.current_queue_id
                && workspace_after.last_active_queue_id == workspace_before.last_active_queue_id,
            "sorting Queue B must preserve Queue A's workspace restore choices"
        );
        anyhow::ensure!(
            fs::read(&config_file)? == config_before,
            "sorting must not rewrite persisted playback restore choices"
        );
        let after = context
            .handler
            .music_player_controller
            .get_player_state_snapshot(zone.clone())
            .await?;
        anyhow::ensure!(
            after.music_list_id == before.music_list_id
                && after.play_cursor == before.play_cursor
                && after.playback_state == before.playback_state,
            "sorting Queue B changed Queue A playback selection"
        );
        anyhow::ensure!(context.handler.db.get_list_music_ids(&browsed.id)? == baseline);
        anyhow::ensure!(context.handler.db.get_list_entry_ids(&browsed.id)? == original_entries);
        let sorted = context.handler.db.read_queue_sorted_baseline_entry_ids(&browsed.id)?;
        anyhow::ensure!(
            sorted.len() == 4
                && sorted.iter().collect::<std::collections::HashSet<_>>()
                    == original_entries.iter().collect::<std::collections::HashSet<_>>(),
            "sorting must retain both Zulu occurrences and the missing-metadata occurrence"
        );
        let known = sorted
            .iter()
            .filter(|id| *id != &original_entries[3])
            .cloned()
            .collect::<Vec<_>>();
        anyhow::ensure!(
            known
                == vec![
                    original_entries[1].clone(),
                    original_entries[0].clone(),
                    original_entries[2].clone()
                ],
            "known titles must sort Alpha/Zulu/Zulu with stable duplicate order"
        );
        let snapshot = context.handler.db.read_queue_submission_entries(
            &lianyin_share::structs::zone_control::ZoneQueueContentRequest {
                queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: crate::test_harness::zone_target(zone),
                    queue_id: browsed.id,
                },
                read: lianyin_share::structs::zone_control::ZoneQueueContentRead::CopySnapshot,
                expected_version: None,
            },
        )?;
        anyhow::ensure!(
            snapshot.copy_state.unwrap().working_entry_ids == sorted,
            "working order must retain the complete sorted occurrence baseline"
        );
        Ok(())
    }
    .await;
    context.cleanup().await;
    result.unwrap();
}

// T2: real Handler transaction and stopped controller; no user database/network.
#[tokio::test]
#[serial]
async fn queue_deletion_committed_db_survives_unavailable_runtime() {
    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new("queue-deletion-runtime-unavailable").await;
    let first = remote_music("queue-delete-first");
    let second = remote_music("queue-delete-second");
    context
        .handler
        .db
        .batch_insert_music(vec![first.clone(), second.clone()])
        .unwrap();
    let queue = context.queue("queue-deletion-runtime-unavailable", &[first.meta.id, second.meta.id]);
    let entries = context.handler.db.get_list_entry_ids(&queue.id).unwrap();
    let zone_id = context.create_zone("unavailable-owner").await;
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(zone_id.clone(), queue.id.clone(), true)
        .await;
    context.handler.persist_zone_workspace_state(&zone_id).await.unwrap();
    context
        .handler
        .db
        .remove_visible_queue_entry_tx(&queue.id, &entries[0])
        .unwrap();
    context.handler.music_player_controller.shutdown().await.unwrap();
    let outcome = context
        .handler
        .finish_queue_deletion(queue.id.clone(), Some(entries[0].clone()), false)
        .await;
    assert_eq!(
        context.handler.db.get_list_entry_ids(&queue.id).unwrap(),
        vec![entries[1].clone()]
    );
    assert!(
        outcome
            .issues
            .iter()
            .any(|issue| issue.kind == lianyin_share::structs::invoke::QueueMutationIssueKind::PlaybackHandoff)
    );
    let fresh_remove = context
        .handler
        .remove_playlist_track(lianyin_share::structs::invoke::RemovePlaylistTrackInvoke {
            zone_target: crate::test_harness::zone_target(zone_id.clone()),
            remote: None,
            playlist_id: queue.id.clone(),
            entry_id: entries[1].clone(),
        })
        .await;
    assert!(
        fresh_remove.is_err(),
        "fresh entry deletion requires the Zone admission owner"
    );
    assert_eq!(
        context.handler.db.get_list_entry_ids(&queue.id).unwrap(),
        vec![entries[1].clone()]
    );
    let deletion = context
        .handler
        .delete_playlist(lianyin_share::structs::invoke::DeletePlaylistInvoke {
            zone_target: crate::test_harness::zone_target(zone_id.clone()),
            remote: None,
            expected_revision: context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(zone_id.clone()))
                .unwrap()
                .revision,
            playlist_id: queue.id.clone(),
        })
        .await;
    assert!(
        deletion.is_err(),
        "a fresh shared deletion requires the Zone admission owner"
    );
    assert!(context.handler.db.get_music_list(&queue.id).unwrap().is_some());
    context.cleanup().await;
}

// T2: only the real Handler -> workspace/SQLite -> deletion owner composition can
// establish that managing lists preserves playback and survives workspace restore.
#[tokio::test]
#[serial]
async fn queue_management_workspace_rename_move_and_delete_journey() {
    use lianyin_share::structs::invoke::{
        DeleteOtherZoneQueuesInvoke, DeletePlaylistInvoke, GetZoneWorkspaceSnapshotInvoke,
        MoveZoneWorkspaceQueueInvoke, RenamePlaylistInvoke,
    };
    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("queue-management", true).await;
    let zone = context.create_zone("management-zone").await;
    let other_zone = context.create_zone("independent-zone").await;
    context.seed_active_authority(&zone).await;
    let song = remote_music("management-song");
    context.handler.db.batch_insert_music(vec![song.clone()]).unwrap();
    let ids = vec![song.meta.id.clone(), song.meta.id.clone()];
    let first = context.queue("management-first", &ids);
    let keep = context.queue("management-keep", &ids);
    let last = context.queue("management-last", &ids);
    let independent = context.queue("management-independent", &ids);
    for queue in [&first, &keep, &last] {
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(zone.clone(), queue.id.clone(), true)
            .await;
    }
    context.handler.persist_zone_workspace_state(&zone).await.unwrap();
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(other_zone.clone(), independent.id.clone(), true)
        .await;
    context.handler.persist_zone_workspace_state(&other_zone).await.unwrap();
    let entries = context
        .handler
        .ordered_entries_for_view(&first.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
        .await
        .unwrap();
    let actor = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{zone}")).unwrap();
    let input = ZoneStartupRestoreInput {
        music_list: Some(first.clone()),
        play_cursor: Some(context.handler.explicit_play_cursors_for_entries(&entries)[1].clone()),
        loop_mode: PlaybackLoopMode::RepeatQueue,
        playback_order_mode: PlaybackOrderMode::Sequential,
        playback_hint: PlaybackState::Stopped,
        volume: 1.0,
        position: None,
    };
    ractor::call!(actor, |reply| ZoneMessage::ReconcileStartup { input, reply })
        .unwrap()
        .unwrap();
    context
        .handler
        .set_zone_workspace_current_queue(SetZoneWorkspaceCurrentQueueInvoke {
            zone_id: zone.clone(),
            playlist_id: keep.id.clone(),
        })
        .await
        .unwrap();
    let before = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(zone.clone())
        .await
        .unwrap();
    let renamed = context
        .handler
        .rename_playlist(RenamePlaylistInvoke {
            zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                zone_id: zone.clone(),
                host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap(),
            },
            remote: None,
            playlist_id: keep.id.clone(),
            expected_name: keep.name.clone(),
            name: "  保留列表 🎵  ".into(),
        })
        .await
        .unwrap();
    assert!(renamed.issues.is_empty());
    assert!(renamed.receipt.result.is_ok());
    let renamed = context
        .handler
        .get_zone_workspace_snapshot(GetZoneWorkspaceSnapshotInvoke { zone_id: zone.clone() })
        .await
        .unwrap();
    assert_eq!(renamed.current_queue_id.as_deref(), Some(keep.id.as_str()));
    assert_eq!(
        renamed.queues.iter().find(|q| q.id == keep.id).unwrap().name,
        "保留列表 🎵"
    );
    assert!(
        context
            .handler
            .rename_playlist(RenamePlaylistInvoke {
                zone_target: lianyin_share::structs::zone_control::ZoneTarget {
                    zone_id: zone.clone(),
                    host_endpoint_id: context.handler.local_endpoint_id().parse().unwrap()
                },
                remote: None,
                playlist_id: keep.id.clone(),
                expected_name: "保留列表 🎵".into(),
                name: "\n".into()
            })
            .await
            .unwrap()
            .receipt
            .result
            .is_err()
    );
    let moved = context
        .handler
        .move_zone_workspace_queue(MoveZoneWorkspaceQueueInvoke {
            zone_target: crate::test_harness::zone_target(zone.clone()),
            remote: None,
            expected_revision: context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(zone.clone()))
                .unwrap()
                .revision,
            playlist_id: last.id.clone(),
            before_queue_id: Some(first.id.clone()),
        })
        .await
        .unwrap();
    assert!(moved.issues.is_empty());
    assert!(moved.receipt.result.as_ref().is_ok_and(|commit| commit.changed));
    let moved = context
        .handler
        .get_zone_workspace_snapshot(GetZoneWorkspaceSnapshotInvoke { zone_id: zone.clone() })
        .await
        .unwrap();
    assert_eq!(
        moved.queues.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(),
        vec![last.id.as_str(), first.id.as_str(), keep.id.as_str()]
    );
    assert_eq!(moved.current_queue_id.as_deref(), Some(keep.id.as_str()));
    context
        .handler
        .refresh_workspace_state_for_zones([zone.clone()])
        .await
        .unwrap();
    let snapshot = context
        .handler
        .get_zone_workspace_snapshot(GetZoneWorkspaceSnapshotInvoke { zone_id: zone.clone() })
        .await
        .unwrap();
    assert_eq!(snapshot.current_queue_id, Some(keep.id.clone()));
    let after = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(zone.clone())
        .await
        .unwrap();
    assert_eq!(after.music_list_id, before.music_list_id);
    assert_eq!(after.play_cursor, before.play_cursor);
    assert_eq!(after.playback_state, before.playback_state);
    assert_eq!(context.handler.db.get_list_music_ids(&keep.id).unwrap(), ids);
    let persisted = context
        .handler
        .db
        .get_zone_config(zone.clone())
        .unwrap()
        .unwrap()
        .workspace_state
        .unwrap();
    let restored = QueueWorkingOrderRuntime::from_persisted_workspaces([persisted]);
    let restored = restored
        .build_zone_workspace_snapshot(
            &zone,
            &context.handler.db.get_queues().unwrap(),
            before.music_list_id.as_deref(),
            None,
        )
        .await;
    assert_eq!(restored.current_queue_id, Some(keep.id.clone()));
    assert_eq!(
        restored.queues.iter().map(|q| &q.id).collect::<Vec<_>>(),
        moved.queues.iter().map(|q| &q.id).collect::<Vec<_>>()
    );
    let deleted = context
        .handler
        .delete_other_zone_queues(DeleteOtherZoneQueuesInvoke {
            zone_target: crate::test_harness::zone_target(zone.clone()),
            remote: None,
            expected_revision: context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(zone.clone()))
                .unwrap()
                .revision,
            keep_playlist_id: keep.id.clone(),
        })
        .await
        .unwrap();
    // Invalid legacy members are filtered during import; the authoritative
    // workspace can only reference actual Queues through its SQLite FK.
    assert!(deleted.issues.is_empty(), "{:?}", deleted.issues);
    let committed = deleted.receipt.result.unwrap();
    assert_eq!(committed.deleted_queue_ids.len(), 2);
    let remaining = context
        .handler
        .get_zone_workspace_snapshot(GetZoneWorkspaceSnapshotInvoke { zone_id: zone.clone() })
        .await
        .unwrap();
    assert_eq!(
        remaining.queues.iter().map(|q| &q.id).collect::<Vec<_>>(),
        vec![&keep.id]
    );
    assert!(context.handler.db.get_music_list(&independent.id).unwrap().is_some());
    let stopped = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(zone.clone())
        .await
        .unwrap();
    assert!(stopped.music_list_id.is_none());
    context
        .handler
        .delete_playlist(DeletePlaylistInvoke {
            zone_target: crate::test_harness::zone_target(zone.clone()),
            remote: None,
            expected_revision: context
                .handler
                .db
                .read_zone_queue_directory(crate::test_harness::zone_target(zone.clone()))
                .unwrap()
                .revision,
            playlist_id: keep.id.clone(),
        })
        .await
        .unwrap();
    let empty = context
        .handler
        .get_zone_workspace_snapshot(GetZoneWorkspaceSnapshotInvoke { zone_id: zone.clone() })
        .await
        .unwrap();
    assert!(empty.queues.is_empty());
    assert!(empty.current_queue_id.is_none());
    assert!(
        context
            .handler
            .db
            .get_zone_config(zone)
            .unwrap()
            .unwrap()
            .workspace_state
            .is_some_and(|workspace| workspace.items.is_empty()
                && workspace.current_queue_id.is_none()
                && workspace.last_active_queue_id.is_none())
    );
    context.cleanup().await;
}

// T2: duplicate MusicIds require the production copy entry mapping, persisted
// playback memory and actual Zone loading path; a cursor helper test is insufficient.
#[tokio::test]
#[serial]
async fn queue_management_copy_duplicate_entry_resume_and_explicit_override() {
    use lianyin_share::structs::{invoke::PlayPlaylistInvoke, query::PlayCursor};
    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("queue-management-copy", true).await;
    let source = context.create_zone("copy-source").await;
    let target = context.create_zone("copy-target").await;
    context.seed_active_authority(&source).await;
    context.seed_persisted_zone(&source).unwrap();
    context.seed_persisted_zone(&target).unwrap();
    // Use the existing local-source fixture with deliberately absent bytes.
    // Remote fixtures require a Zone EndpointServer and would fail on missing
    // infrastructure before producing the controlled source failure used here.
    let mut songs = [
        local_album_track("copy-repeat", "Copy Artist", 1, 1),
        local_album_track("copy-other", "Copy Artist", 1, 2),
    ];
    for (index, song) in songs.iter_mut().enumerate() {
        song.private.local_path = context
            .temp_dir
            .join(format!("absent-copy-{index}.flac"))
            .to_string_lossy()
            .into_owned();
    }
    context.handler.db.batch_insert_music(songs.to_vec()).unwrap();
    let ids = vec![
        songs[0].meta.id.clone(),
        songs[1].meta.id.clone(),
        songs[0].meta.id.clone(),
    ];
    let original = context.queue("copy-original", &ids);
    let target_existing = context.queue("copy-target-existing", &ids[..1]);
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(source.clone(), original.id.clone(), true)
        .await;
    context.handler.persist_zone_workspace_state(&source).await.unwrap();
    context
        .handler
        .queue_working_order_runtime
        .add_workspace_queue(target.clone(), target_existing.id.clone(), true)
        .await;
    context.handler.persist_zone_workspace_state(&target).await.unwrap();
    let original_ids = context.handler.db.get_list_entry_ids(&original.id).unwrap();
    context
        .handler
        .db
        .upsert_queue_playback_state(&QueuePlaybackState {
            queue_id: original.id.clone(),
            order_mode: PlaybackOrderMode::Sequential,
            current_entry_id: Some(original_ids[2].clone()),
            last_entry_id: Some(original_ids[1].clone()),
            shuffle_seed: None,
            shuffle_base_kind: None,
        })
        .unwrap();
    let existing_entries = context
        .handler
        .ordered_entries_for_view(&target_existing.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
        .await
        .unwrap();
    let target_actor = ractor::ActorRef::<ZoneMessage>::where_is(format!("zone_{target}")).unwrap();
    let input = ZoneStartupRestoreInput {
        music_list: Some(target_existing.clone()),
        play_cursor: Some(context.handler.explicit_play_cursors_for_entries(&existing_entries)[0].clone()),
        loop_mode: PlaybackLoopMode::RepeatQueue,
        playback_order_mode: PlaybackOrderMode::Sequential,
        playback_hint: PlaybackState::Stopped,
        volume: 1.0,
        position: None,
    };
    ractor::call!(target_actor, |reply| ZoneMessage::ReconcileStartup { input, reply })
        .unwrap()
        .unwrap();
    let before = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(target.clone())
        .await
        .unwrap();
    // The page labels its selected queue Ready even when it has never played.
    // Copy must preserve its remembered entry without requiring active playback.
    let copy_request = copy_to_zone_invoke(&context, &source, &original.id, &target);
    let copied = context
        .handler
        .copy_playlist_visible_order_to_zone(copy_request)
        .await
        .unwrap();
    let copied = copied.receipt.result.unwrap().created_queue.unwrap();
    let target_ids = context.handler.db.get_list_entry_ids(&copied.queue.id).unwrap();
    let memory = context
        .handler
        .db
        .get_queue_playback_state(&copied.queue.id)
        .unwrap()
        .unwrap();
    assert_eq!(memory.current_entry_id, Some(target_ids[2].clone()));
    assert_eq!(memory.last_entry_id, Some(target_ids[1].clone()));
    assert_ne!(target_ids[2], original_ids[2]);
    let after = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(target.clone())
        .await
        .unwrap();
    assert_eq!(after.music_list_id, before.music_list_id);
    assert_eq!(after.play_cursor, before.play_cursor);
    assert_eq!(after.playback_state, before.playback_state);
    // Reorder after copying: restore by entry identity, never the old numeric index.
    context
        .handler
        .db
        .replace_queue_working_order_with_entries(
            &copied.queue.id,
            &[target_ids[0].clone(), target_ids[2].clone(), target_ids[1].clone()],
            WorkingOrderOrigin::Custom,
        )
        .unwrap();
    let reordered_entries = context
        .handler
        .ordered_entries_for_view(&copied.queue.id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
        .await
        .unwrap();
    let mut fallback_memory = memory.clone();
    fallback_memory.current_entry_id = Some(original_ids[2].clone());
    assert_eq!(
        Handler::queue_resume_entry(&reordered_entries, Some(&fallback_memory))
            .unwrap()
            .entry_id,
        target_ids[1]
    );
    fallback_memory.last_entry_id = None;
    assert_eq!(
        Handler::queue_resume_entry(&reordered_entries, Some(&fallback_memory))
            .unwrap()
            .entry_id,
        target_ids[0]
    );
    context.seed_active_authority(&target).await;
    let result = context
        .handler
        .play_playlist(PlayPlaylistInvoke {
            guard: crate::test_harness::current_playback_guard(&context.handler.db),
            source: lianyin_share::structs::zone_control::ZoneQueueRef {
                target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                queue_id: copied.queue.id.clone(),
            },
            expected_version: None,
            entry_id: None,
        })
        .await;
    if let Err(error) = result {
        assert!(
            matches!(
                error.downcast_ref::<crate::music_player::types::PreciseCommitError>(),
                Some(
                    crate::music_player::types::PreciseCommitError::SourceFailureReported(_)
                        | crate::music_player::types::PreciseCommitError::SourceFailure(_)
                        | crate::music_player::types::PreciseCommitError::PlaybackSource(_)
                )
            ),
            "unexpected preparation error: {error:#}"
        );
    }
    let resumed = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(target.clone())
        .await
        .unwrap();
    assert_eq!(
        resumed.play_cursor,
        Some(PlayCursor::ExplicitEntry {
            entry_id: target_ids[2].clone()
        })
    );
    let explicit = context
        .handler
        .play_music(LianYinInvoke {
            selection: None,
            guard: crate::test_harness::current_playback_guard(&context.handler.db),
            music_id: ids[0].clone(),
            source_context: PlaySourceContext::Playlist {
                source: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                    queue_id: copied.queue.id.clone(),
                },
                expected_version: None,
                entry_id: Some(target_ids[0].clone()),
            },
            source_descriptor: None,
            remote_context: None,
        })
        .await;
    if let Err(error) = explicit {
        assert!(
            matches!(
                error.downcast_ref::<crate::music_player::types::PreciseCommitError>(),
                Some(
                    crate::music_player::types::PreciseCommitError::SourceFailureReported(_)
                        | crate::music_player::types::PreciseCommitError::SourceFailure(_)
                        | crate::music_player::types::PreciseCommitError::PlaybackSource(_)
                )
            ),
            "unexpected explicit selection error: {error:#}"
        );
    }
    let explicit = context
        .handler
        .music_player_controller
        .get_player_state_snapshot(target)
        .await
        .unwrap();
    assert_eq!(
        explicit.play_cursor,
        Some(PlayCursor::ExplicitEntry {
            entry_id: target_ids[0].clone()
        })
    );
    assert_eq!(
        context
            .handler
            .db
            .get_queue_playback_state(&original.id)
            .unwrap()
            .unwrap()
            .current_entry_id,
        Some(original_ids[2].clone())
    );
    context.cleanup().await;
}

// T2: the real Handler -> selected request -> queue staging -> failure projection
// must retain the clicked identity; a start-index helper alone cannot prove that.
#[tokio::test]
#[serial]
async fn playback_selection_unavailable_track_never_becomes_first_queue_entry() {
    let _lock = handler_test_lock().lock().await;
    let context = HandlerTestContext::new_with_playback("unavailable-selection", true).await;
    let mut songs = [
        local_album_track("unavailable-first", "Fixture Artist", 1, 1),
        local_album_track("unavailable-clicked", "Fixture Artist", 1, 2),
    ];
    for (index, song) in songs.iter_mut().enumerate() {
        song.private.local_path = context
            .temp_dir
            .join(format!("absent-{index}.flac"))
            .to_string_lossy()
            .into_owned();
    }
    context.handler.db.batch_insert_music(songs.to_vec()).unwrap();
    let ids: Vec<_> = songs.iter().map(|song| song.meta.id.clone()).collect();
    // First, an existing entry whose bytes are unavailable. Then an outdated
    // queue snapshot that no longer contains the explicitly requested song.
    for (mode_index, mode) in [ZoneTransportPreference::Raw, ZoneTransportPreference::Pcm]
        .into_iter()
        .enumerate()
    {
        let zone = context
            .create_zone(&format!("unavailable-selection-{mode_index}"))
            .await;
        context.seed_active_authority(&zone).await;
        let revision = context
            .handler
            .db
            .get_committed_authority_bundle()
            .unwrap()
            .unwrap()
            .snapshot
            .control_authority_revision;
        assert!(matches!(
            context
                .handler
                .set_zone_preference(lianyin_share::structs::invoke::SetZonePreferenceInvoke {
                    zone_id: zone.clone(),
                    preference: lianyin_share::structs::player_state::ZonePreference::Transport(mode),
                    control_authority_revision: revision,
                })
                .await
                .unwrap(),
            lianyin_share::structs::invoke::SetZonePreferenceOutcome::Accepted { .. }
        ));
        for present in [true, false] {
            let queue = context.queue(
                &format!("unavailable-queue-{mode_index}-{present}"),
                if present { &ids } else { &ids[..1] },
            );
            let result = context
                .handler
                .play_music(LianYinInvoke {
                    selection: None,
                    guard: crate::test_harness::current_playback_guard(&context.handler.db),
                    music_id: ids[1].clone(),
                    source_context: PlaySourceContext::Playlist {
                        source: lianyin_share::structs::zone_control::ZoneQueueRef {
                            target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                            queue_id: queue.id.clone(),
                        },
                        expected_version: None,
                        entry_id: None,
                    },
                    source_descriptor: None,
                    remote_context: None,
                })
                .await;
            assert!(result.is_err(), "unavailable selection must fail");
            let snapshot = context
                .handler
                .music_player_controller
                .get_player_state_snapshot(zone.clone())
                .await
                .unwrap();
            assert_eq!(
                snapshot.music_id.as_ref(),
                Some(&ids[1]),
                "never project the first entry as the requested song"
            );
            assert_eq!(snapshot.title.as_deref(), Some("unavailable-clicked"));
            // Missing bytes pause for a retry. A stale queue fails before a source is opened.
            let expected = if present {
                PlaybackState::Paused
            } else {
                PlaybackState::Error
            };
            assert_eq!(
                snapshot.playback_state,
                Some(expected),
                "queue contains selection: {present}"
            );
            assert!(!snapshot.playback_control.unwrap().waiting_for_playback);
            assert!(context.handler.db.get_music_list(&queue.id).unwrap().is_some());
            assert_eq!(context.handler.db.get_list_music(ids.clone()).unwrap().len(), 2);
        }
    }
    context.cleanup().await;
}

// T2: real Handler -> queue permit -> source worker -> Zone deletion/finish.
// A held production result makes the control interleaving deterministic; no audio/network device is used.
#[tokio::test]
#[serial]
async fn playback_selection_source_wait_allows_queue_delete_and_zone_switch() {
    use futures_util::FutureExt;
    use lianyin_share::structs::invoke::{RemovePlaylistTrackInvoke, SetZonePreferenceInvoke};
    use std::{panic::AssertUnwindSafe, time::Duration};
    let _lock = handler_test_lock().lock().await;
    for delete in [false, true] {
        let context = HandlerTestContext::new_with_playback("selection-source-handoff", true).await;
        let zone = context.create_zone("source-zone").await;
        let other = context.create_zone("other-zone").await;
        context.seed_active_authority(&zone).await;
        let revision = context
            .handler
            .db
            .get_committed_authority_bundle()
            .unwrap()
            .unwrap()
            .snapshot
            .control_authority_revision;
        context
            .handler
            .set_zone_preference(SetZonePreferenceInvoke {
                zone_id: zone.clone(),
                preference: lianyin_share::structs::player_state::ZonePreference::Transport(
                    ZoneTransportPreference::Pcm,
                ),
                control_authority_revision: revision,
            })
            .await
            .unwrap();
        let music = remote_music("selection-held-unavailable-source");
        let id = music.meta.id.clone();
        context.handler.db.batch_insert_music(vec![music]).unwrap();
        let queue = context.queue("held-source-queue", std::slice::from_ref(&id));
        context
            .handler
            .queue_working_order_runtime
            .add_workspace_queue(zone.clone(), queue.id.clone(), true)
            .await;
        context.handler.persist_zone_workspace_state(&zone).await.unwrap();
        let entry = context.handler.db.get_list_entry_ids(&queue.id).unwrap()[0].clone();
        let (entered, release, completed) = crate::music_player::hold_source_result(id.clone());
        let handler = context.handler.clone();
        let request = LianYinInvoke {
            selection: None,
            guard: crate::test_harness::current_playback_guard(&context.handler.db),
            music_id: id.clone(),
            source_context: PlaySourceContext::Playlist {
                source: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: crate::test_harness::current_playback_guard(&context.handler.db).target,
                    queue_id: queue.id.clone(),
                },
                expected_version: None,
                entry_id: Some(entry.clone()),
            },
            source_descriptor: None,
            remote_context: None,
        };
        let mut play = tokio::spawn(async move { handler.play_music(request).await });
        let mut release = Some(release);
        let mut completed = Some(completed);
        let mut play_joined = false;
        let result = AssertUnwindSafe(async {
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .unwrap()
                .unwrap();
            if delete {
                let deleted = tokio::time::timeout(
                    Duration::from_secs(3),
                    context.handler.remove_playlist_track(RemovePlaylistTrackInvoke {
                        zone_target: crate::test_harness::zone_target(zone.clone()),
                        remote: None,
                        playlist_id: queue.id.clone(),
                        entry_id: entry,
                    }),
                )
                .await
                .expect("deletion must not wait for the source result")
                .unwrap();
                assert!(deleted.receipt.result.is_ok(), "{deleted:?}");
                assert!(deleted.issues.is_empty(), "{deleted:?}");
                let state = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone.clone())
                    .await
                    .unwrap();
                assert_eq!(state.playback_state, Some(PlaybackState::Stopped));
                assert!(!state.playback_control.unwrap().waiting_for_playback);
                release.take().unwrap().send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(3), completed.take().unwrap())
                    .await
                    .unwrap()
                    .unwrap();
                let outcome = tokio::time::timeout(Duration::from_secs(3), &mut play).await.unwrap();
                play_joined = true;
                let error = outcome.unwrap().unwrap_err();
                assert!(
                    error
                        .chain()
                        .any(|cause| cause.is::<lianyin_share::structs::invoke::PlaybackActionCancelled>()),
                    "{error:?}"
                );
                let state = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone.clone())
                    .await
                    .unwrap();
                assert_eq!(state.playback_state, Some(PlaybackState::Stopped));
                assert!(!state.playback_control.unwrap().waiting_for_playback);
                assert!(context.handler.db.get_list_entry_ids(&queue.id).unwrap().is_empty());
            } else {
                context.seed_active_authority(&other).await;
                release.take().unwrap().send(()).unwrap();
                let outcome = tokio::time::timeout(Duration::from_secs(3), &mut play).await.unwrap();
                play_joined = true;
                let error = outcome.unwrap().unwrap_err();
                assert!(
                    !error
                        .chain()
                        .any(|cause| cause.is::<lianyin_share::structs::invoke::PlaybackActionCancelled>()),
                    "switching the UI zone must preserve the original request: {error:?}"
                );
                let state = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(zone.clone())
                    .await
                    .unwrap();
                assert_eq!(state.music_id, Some(id));
                assert!(!state.playback_control.unwrap().waiting_for_playback);
                let untouched = context
                    .handler
                    .music_player_controller
                    .get_player_state_snapshot(other.clone())
                    .await
                    .unwrap();
                assert_eq!(untouched.music_id, None);
            }
        })
        .catch_unwind()
        .await;
        if let Some(release) = release {
            let _ = release.send(());
        }
        if let Some(completed) = completed {
            let _ = tokio::time::timeout(Duration::from_secs(3), completed).await;
        }
        if !play_joined {
            play.abort();
            let _ = play.await;
        }
        context.cleanup().await;
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
