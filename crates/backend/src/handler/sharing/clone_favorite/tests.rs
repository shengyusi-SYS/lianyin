use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::Utc;
use lianyin_share::structs::emit::{Emt, FavoriteContentUpdateKind};
use lianyin_share::structs::sharing::{
    ContentSource, ContentSyncState, SharedContentMode, SubscriptionState, SyncErrorKind, TrackResolutionSummary,
};
use lianyin_share::structs::{
    identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
    invoke::{
        CatalogInitialUpdate, CloneFromFavoriteInvoke, CloneRemoteLibraryInvoke, CloneRemoteMusiclistInvoke,
        FavoriteRemoteLibraryInvoke, FavoriteRemoteMusiclistInvoke, ParentFilter, UnfavoriteMusiclistInvoke,
    },
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    permission::Permissions,
};
use tokio::sync::mpsc::unbounded_channel;
use uuid::Uuid;

use super::{
    build_favorited_musiclist_created_msg, build_independent_local_musiclist, build_local_shared_musiclist,
    map_remote_musics_by_requested_ids, map_single_remote_music_response,
};
use crate::{
    db::AppDb,
    device_access::DeviceAccessCoordinator,
    emit_sender::{EmitSender, EmitSenderArc},
    handler::{
        Handler, NetworkRuntimeCell, QueueWorkingOrderRuntime, RemoteLibraryReadRuntime,
        cover_download::CoverDownloadManager, new_lyrics_auth_epoch_runtime, relay::RemoteStreamRelayStore,
        scrape::ScrapeScheduler,
    },
    music_player::MusicPlayerController,
    pending_requests::PendingRequestStore,
};
use lianyin_share::structs::{
    music::{Music, MusicId, ScrapeStatus},
    music_list::MusicList,
    musiclist_display::MusicListDisplayMeta,
    public_musiclist::public_musiclist_display_meta_payload,
    request::{RemoteMusicSnapshot, SharedMusicSummary, SharedMusiclistSnapshotResponse},
    sharing::{MusicOrigin, RemoteSource},
};

fn fake_emit_channel() -> (EmitSenderArc, tokio::sync::mpsc::UnboundedReceiver<Emt>) {
    let (emt_tx, emt_rx) = unbounded_channel();
    (Arc::new(EmitSender { emt_tx }), emt_rx)
}

async fn isolated_app_db(name: &str) -> (AppDb, tempfile::TempDir) {
    let temp_dir = tempfile::Builder::new()
        .prefix(&format!("lianyin-clone-favorite-handler-test-{name}-"))
        .tempdir()
        .expect("tempdir");
    let db = AppDb::new_for_test(temp_dir.path()).expect("test db");
    (db, temp_dir)
}

fn favorite_snapshot_fixture(
    remote_list_id: &str,
    revision_id: &str,
    remote_music_ids: &[&str],
) -> SharedMusiclistSnapshotResponse {
    let musiclist = MusicList {
        id: remote_list_id.to_string(),
        name: "Remote".to_string(),
        creator: "remote-user".to_string(),
        music_count: remote_music_ids.len() as i64,
        ..MusicList::default()
    };
    SharedMusiclistSnapshotResponse {
        musiclist: public_musiclist_display_meta_payload(&MusicListDisplayMeta {
            music_list: musiclist,
            resolved_cover_hash: String::new(),
        }),
        tracks: remote_music_ids
            .iter()
            .map(|remote_music_id| RemoteMusicSnapshot {
                origin: None,
                remote_music_id: (*remote_music_id).to_string(),
            })
            .collect(),
        resolved_cover_hash: None,
        revision_id: revision_id.to_string(),
    }
}

struct CloneFavoriteHandlerTestContext {
    handler: Handler,
    _temp_dir: tempfile::TempDir,
    _emit_sender: EmitSenderArc,
    emit_rx: tokio::sync::mpsc::UnboundedReceiver<Emt>,
}

impl CloneFavoriteHandlerTestContext {
    async fn new(name: &str) -> Self {
        let temp_dir = tempfile::Builder::new()
            .prefix(&format!("lianyin-clone-favorite-handler-test-{name}-"))
            .tempdir()
            .expect("tempdir");
        let db = AppDb::new_for_test(temp_dir.path()).expect("test db");
        let (emt_tx, emit_rx) = unbounded_channel();
        let emit_sender = Arc::new(EmitSender { emt_tx });
        let music_player_controller = MusicPlayerController::new().await.expect("music player");
        music_player_controller
            .set_emit_sender(emit_sender.clone())
            .await
            .expect("set emit sender");
        let handler = Handler::new(
            db.clone(),
            None,
            NetworkRuntimeCell::disabled(),
            "clone-favorite-handler-test".to_string(),
            0,
            emit_sender.clone(),
            music_player_controller,
            QueueWorkingOrderRuntime::new(),
            Arc::new(DeviceAccessCoordinator::new()),
            RemoteStreamRelayStore::new(),
            PendingRequestStore::new(),
            ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
            Arc::new(CoverDownloadManager::new(emit_sender.clone())),
            RemoteLibraryReadRuntime::default(),
            new_lyrics_auth_epoch_runtime(),
        );
        Self {
            handler,
            _temp_dir: temp_dir,
            _emit_sender: emit_sender,
            emit_rx,
        }
    }

    fn save_peer(&self, peer: PeerProfile) {
        self.handler
            .db
            .update_peers(|peers| {
                peers.push(peer.clone());
                Ok(())
            })
            .expect("save peer");
    }

    async fn cleanup(self) {
        let _ = self.handler.music_player_controller.shutdown().await;
    }
}

fn stream_only_peer(endpoint_id: &str) -> PeerProfile {
    PeerProfile {
        public_key: endpoint_id.parse().expect("valid endpoint id"),
        display_name: "Stream Only".to_string(),
        alias: String::new(),
        device_type: DeviceType::Desktop,
        outbound_trust: OutboundTrust::Unknown,
        permissions: Permissions::empty(),
        custom_permissions: None,
        device_role: None,
        user_relation: None,
        inbound_trust: InboundTrust::Authorized,
        remote_permissions: Some(Permissions::LIB_STREAM_AUDIO),
        last_seen_ts: 0,
        direct_addresses: Vec::new(),
        trust_epoch: 0,
        grant_epoch: 0,
        remote_permission_epoch: Some(1),
        relationship_epoch: 0,
        inbound_tombstones: Vec::new(),
        relationship_operations: Vec::new(),
        runtime_cleanup_intents: Vec::new(),
    }
}

fn remote_permissions_peer(endpoint_id: &str, permissions: Permissions) -> PeerProfile {
    PeerProfile {
        remote_permissions: Some(permissions),
        ..stream_only_peer(endpoint_id)
    }
}

fn remote_music_summary(requested_id: MusicId, resolved_id: MusicId) -> SharedMusicSummary {
    let mut music = Music::default();
    music.meta.id = resolved_id.clone();
    SharedMusicSummary {
        catalog_metadata: None,
        known_empty_groups: Vec::new(),
        requested_music_id: requested_id,
        resolved_music_id: resolved_id,
        meta: music.meta,
    }
}

struct RecordingRemoteMusicSummaryFetcher {
    response: Vec<SharedMusicSummary>,
    calls: Mutex<Vec<Vec<MusicId>>>,
}

#[async_trait::async_trait]
impl super::RemoteMusicSummaryFetcher for RecordingRemoteMusicSummaryFetcher {
    async fn get_musics_by_ids(
        &self,
        _endpoint_id: &str,
        music_ids: Vec<MusicId>,
    ) -> anyhow::Result<Vec<SharedMusicSummary>> {
        self.calls.lock().unwrap().push(music_ids);
        Ok(self.response.clone())
    }
}

fn partial_localization_preparation(
    requested_ids: Vec<MusicId>,
    available: SharedMusicSummary,
) -> super::RemoteMusicLocalizationPreparation {
    super::RemoteMusicLocalizationPreparation {
        requested_music_ids: requested_ids.clone(),
        local_slots: vec![None; requested_ids.len()],
        inputs: vec![crate::db::RemoteMusicLocalizationInput {
            requested_music_id: available.requested_music_id,
            resolved_music_id: available.resolved_music_id,
            meta: available.meta,
        }],
        sync_error: Some(SyncErrorKind::TransportFailed { retryable: true }),
    }
}

fn remote_library_fixture(id: &str, name: &str, parent_id: Option<&str>) -> Library {
    Library {
        meta: LibraryMeta {
            id: id.to_string(),
            path: String::new(),
            name: name.to_string(),
            cover_hash: format!("cover-{id}"),
        },
        stats: LibraryStats {
            music_count: 99,
            children_count: 7,
            total_size: 4096,
        },
        parent_id: parent_id.map(str::to_string),
        private: LibraryPrivate {
            scan_policy: Default::default(),
            external: None,
            enabled: true,
            is_scanning: false,
            scrape_ready: true,
            last_scanned: Some(123),
            shared: true,
            source: None,
            is_default: false,
        },
    }
}

#[tokio::test]
async fn clone_remote_library_persists_child_library_metadata_from_by_id_response() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-library-child-by-id").await;
    let remote_child = remote_library_fixture("remote-child", "Remote Child", Some("remote-root"));

    let local_id = ctx
        .handler
        .clone_remote_library_from_meta(
            CloneRemoteLibraryInvoke {
                endpoint_id: "endpoint-a".to_string(),
                library_id: "remote-child".to_string(),
            },
            "Remote Host".to_string(),
            remote_child,
        )
        .await
        .expect("child library clone should persist from by-id metadata");
    assert!(
        matches!(local_id.initial_update, CatalogInitialUpdate::StartFailed),
        "unavailable initial update must not discard the created library"
    );
    let local_id = local_id.library_id;

    let stored = ctx
        .handler
        .db
        .get_list_library(Some(vec![local_id]), &ParentFilter::Any)
        .expect("read cloned library")
        .into_iter()
        .next()
        .expect("cloned library exists");

    assert_eq!(stored.meta.name, "Remote Child");
    assert_eq!(stored.meta.cover_hash, "cover-remote-child");
    assert_eq!(stored.stats, LibraryStats::default());
    assert_eq!(stored.parent_id, None);
    assert!(!stored.private.enabled);
    assert!(!stored.private.is_scanning);
    assert!(stored.private.scrape_ready);
    assert_eq!(stored.private.last_scanned, None);
    let source = stored.private.source.expect("source metadata");
    assert_eq!(source.origin_endpoint_id, "endpoint-a");
    assert_eq!(source.origin_id, "remote-child");
    assert_eq!(source.origin_display_name, "Remote Host");
    assert_eq!(source.mode, SharedContentMode::Cloned);
    ctx.cleanup().await;
}

#[tokio::test]
async fn favorite_remote_library_persists_child_library_metadata_from_by_id_response() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("favorite-library-child-by-id").await;
    let remote_child = remote_library_fixture("remote-child", "Remote Child", Some("remote-root"));
    let now = Utc::now();

    let local_id = ctx
        .handler
        .favorite_remote_library_from_meta(
            FavoriteRemoteLibraryInvoke {
                endpoint_id: "endpoint-a".to_string(),
                library_id: "remote-child".to_string(),
            },
            "Remote Host".to_string(),
            remote_child,
            Err(anyhow::anyhow!("subscribe failed")),
            now,
        )
        .await
        .expect("child library favorite should persist from by-id metadata");
    let local_id = local_id.library_id;

    let stored = ctx
        .handler
        .db
        .get_list_library(Some(vec![local_id.clone()]), &ParentFilter::Any)
        .expect("read favorited library")
        .into_iter()
        .next()
        .expect("favorited library exists");

    assert_eq!(stored.meta.name, "Remote Child");
    assert_eq!(stored.meta.cover_hash, "cover-remote-child");
    assert_eq!(stored.stats, LibraryStats::default());
    assert_eq!(stored.parent_id, None);
    let source = stored.private.source.expect("source metadata");
    assert_eq!(source.origin_endpoint_id, "endpoint-a");
    assert_eq!(source.origin_id, "remote-child");
    assert_eq!(source.origin_display_name, "Remote Host");
    assert_eq!(source.mode, SharedContentMode::Favorited);
    assert_eq!(source.subscription_state, SubscriptionState::PendingSubscribe);
    assert_eq!(source.last_sync_error, Some(SyncErrorKind::SubscribeFailed));
    assert_eq!(source.last_sync_attempt_at, Some(now));
    assert_eq!(source.last_successful_sync_at, None);
    assert!(
        std::iter::from_fn(|| ctx.emit_rx.try_recv().ok()).any(|message| {
            matches!(message, Emt::CatalogScopeChanged(change) if change.library_id.as_ref() == Some(&local_id))
        }),
        "a saved subscription must be visible even when the first update cannot start"
    );
    let repeated = ctx
        .handler
        .favorite_remote_library(FavoriteRemoteLibraryInvoke {
            endpoint_id: "endpoint-a".into(),
            library_id: "remote-child".into(),
        })
        .await
        .expect("an existing local subscription remains accessible without a remote request");
    assert_eq!(repeated.library_id, local_id);
    assert!(matches!(repeated.initial_update, CatalogInitialUpdate::Existing));
    ctx.cleanup().await;
}

#[tokio::test]
async fn favorite_musiclist_snapshot_prefailure_returns_error_without_local_shell() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("favorite-snapshot-prefailure").await;
    let result = ctx
        .handler
        .favorite_remote_musiclist_with_snapshot_fetcher_for_test(
            "endpoint-a".to_string(),
            "remote-list".to_string(),
            "Remote Host".to_string(),
            || async { Err(anyhow::anyhow!("injected snapshot prefailure")) },
        )
        .await;

    assert!(result.is_err());
    assert!(
        ctx.handler
            .db
            .get_favorited_collections()
            .expect("read favorites")
            .is_empty(),
        "snapshot prefailure must not create a local favorite shell"
    );
    assert!(
        ctx.emit_rx.try_recv().is_err(),
        "snapshot prefailure must not send Created or success emit"
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn initial_favorite_preserves_remote_public_description_and_starts_with_empty_note() {
    let (emit_tx, mut emit_rx) = fake_emit_channel();
    let (db, _temp_dir) = isolated_app_db("favorite-description").await;
    let now = Utc::now();
    let mut snapshot = favorite_snapshot_fixture("remote-list", "rev-a", &[]);
    snapshot.musiclist.music_list.description = "remote public description".to_string();

    let local_id = super::favorite_remote_musiclist_after_snapshot_for_test(
        &db,
        emit_tx,
        Ok(snapshot),
        Ok(()),
        super::DedupOutcome::complete(Vec::new()),
        now,
    )
    .await
    .expect("persist favorite from snapshot");

    let persisted = db
        .get_music_list(&local_id)
        .expect("read persisted favorite")
        .expect("favorite exists");
    assert_eq!(persisted.description, "remote public description");
    assert!(persisted.note.is_empty());

    let emitted = match emit_rx.try_recv().expect("favorite created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    let emitted_musiclist = emitted.favorite.expect("favorite payload").music_list;
    assert_eq!(emitted_musiclist.description, "remote public description");
    assert!(emitted_musiclist.note.is_empty());
}

#[tokio::test]
async fn favorite_musiclist_created_emit_helper_uses_persisted_source_and_skips_emit_on_error() {
    let (emit_sender, mut emit_rx) = fake_emit_channel();
    let mut initial_source = ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-initial".to_string(),
        origin_id: "remote-initial".to_string(),
        origin_display_name: "Initial Host".to_string(),
        mode: SharedContentMode::Favorited,
        last_track_resolution: Some(TrackResolutionSummary {
            total_count: 1,
            resolved_count: 1,
            unavailable_count: 0,
        }),
        ..Default::default()
    };
    initial_source.content_sync_state = ContentSyncState::Synced;
    let remote_musiclist = MusicList {
        id: "remote-initial".to_string(),
        name: "Remote".to_string(),
        ..Default::default()
    };
    let local_musiclist = build_local_shared_musiclist(
        "favorite-created-helper".to_string(),
        &remote_musiclist,
        Some(initial_source),
    );
    let mut persisted_source = ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-persisted".to_string(),
        origin_id: "remote-persisted".to_string(),
        origin_display_name: "Persisted Host".to_string(),
        mode: SharedContentMode::Favorited,
        last_track_resolution: Some(TrackResolutionSummary {
            total_count: 2,
            resolved_count: 1,
            unavailable_count: 1,
        }),
        ..Default::default()
    };
    persisted_source.content_sync_state = ContentSyncState::SyncFailed;

    let result = crate::favorite_sync::persist::persist_then_emit_favorited_content_update_for_test(
        |_| Ok(persisted_source.clone()),
        &emit_sender,
        (),
        |source| build_favorited_musiclist_created_msg(&local_musiclist, "resolved-cover".to_string(), source),
    )
    .await
    .expect("helper returns writer source");

    assert_eq!(result, persisted_source);
    let emitted = match emit_rx.try_recv().expect("created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    assert_eq!(emitted.update_kind, FavoriteContentUpdateKind::Created);
    assert_eq!(emitted.origin_endpoint_id, "endpoint-persisted");
    assert_eq!(emitted.origin_id, "remote-persisted");
    assert_eq!(
        emitted.sync_meta.unwrap().content_sync_state,
        ContentSyncState::SyncFailed
    );
    assert_eq!(emitted.track_resolution, persisted_source.last_track_resolution);
    assert_eq!(
        emitted.favorite.unwrap().music_list.source_data.as_ref(),
        Some(&persisted_source)
    );

    let (failing_emit_sender, mut failing_emit_rx) = fake_emit_channel();
    let result = crate::favorite_sync::persist::persist_then_emit_favorited_content_update_for_test(
        |_| anyhow::bail!("scripted created writer failure"),
        &failing_emit_sender,
        (),
        |source| build_favorited_musiclist_created_msg(&local_musiclist, "resolved-cover".to_string(), source),
    )
    .await;

    assert!(result.is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), failing_emit_rx.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn favorite_musiclist_subscribe_failure_keeps_pending_and_does_not_write_success_time() {
    let (emit_tx, mut emit_rx) = fake_emit_channel();
    let (db, _temp_dir) = isolated_app_db("favorite-subscribe-failure").await;
    let now = Utc::now();
    let snapshot = favorite_snapshot_fixture("remote-list", "rev-a", &["track-a"]);
    let local_music_id = MusicId::new();
    let track_resolution = TrackResolutionSummary {
        total_count: 1,
        resolved_count: 1,
        unavailable_count: 0,
    };

    let source = super::build_initial_favorited_musiclist_source_for_test(
        &snapshot,
        Err(SyncErrorKind::SubscribeFailed),
        track_resolution.clone(),
        now,
    );

    assert_eq!(source.subscription_state, SubscriptionState::PendingSubscribe);
    assert_eq!(source.content_sync_state, ContentSyncState::Dirty);
    assert_eq!(source.last_sync_error, Some(SyncErrorKind::SubscribeFailed));
    assert_eq!(source.last_sync_attempt_at, Some(now));
    assert_eq!(source.last_successful_sync_at, None);
    assert_eq!(source.last_seen_revision_id.as_deref(), Some("rev-a"));
    assert_eq!(source.last_track_resolution, Some(track_resolution.clone()));
    assert!(source.next_auto_sync_after.is_some_and(|retry| retry > now));

    let local_id = super::favorite_remote_musiclist_after_snapshot_for_test(
        &db,
        emit_tx,
        Ok(snapshot),
        Err(SyncErrorKind::SubscribeFailed),
        super::DedupOutcome::complete(vec![local_music_id.clone()]),
        now,
    )
    .await
    .expect("persist favorite after successful snapshot");

    let persisted = db
        .get_music_list(&local_id)
        .expect("read persisted favorite")
        .expect("favorite exists");
    let persisted_source = persisted.source_data.expect("source data");
    assert_eq!(persisted_source.subscription_state, SubscriptionState::PendingSubscribe);
    assert_eq!(persisted_source.content_sync_state, ContentSyncState::Dirty);
    assert_eq!(persisted_source.last_sync_error, Some(SyncErrorKind::SubscribeFailed));
    assert_eq!(persisted_source.last_successful_sync_at, None);
    assert_eq!(persisted_source.last_seen_revision_id.as_deref(), Some("rev-a"));

    let emitted = match emit_rx.try_recv().expect("favorite created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    let sync_meta = emitted.sync_meta.expect("sync meta");
    assert_eq!(sync_meta.subscription_state, persisted_source.subscription_state);
    assert_eq!(sync_meta.content_sync_state, persisted_source.content_sync_state);
    assert_eq!(sync_meta.last_sync_error, persisted_source.last_sync_error);
    assert_eq!(sync_meta.last_successful_sync_at, None);
    assert_eq!(sync_meta.last_seen_revision_id.as_deref(), Some("rev-a"));
}

#[tokio::test]
async fn favorite_musiclist_partial_track_is_sync_failed_and_preserves_partial_snapshot() {
    let (emit_tx, mut emit_rx) = fake_emit_channel();
    let (db, _temp_dir) = isolated_app_db("favorite-partial-track").await;
    let now = Utc::now();
    let snapshot = favorite_snapshot_fixture("remote-list", "rev-a", &["track-a", "track-b"]);
    let local_music_id = MusicId::new();
    let track_resolution = TrackResolutionSummary {
        total_count: 2,
        resolved_count: 1,
        unavailable_count: 1,
    };

    let source =
        super::build_initial_favorited_musiclist_source_for_test(&snapshot, Ok(()), track_resolution.clone(), now);

    assert_eq!(source.subscription_state, SubscriptionState::Subscribed);
    assert_eq!(source.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(
        source.last_sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: true })
    );
    assert_eq!(source.last_successful_sync_at, None);
    assert_eq!(source.last_seen_revision_id.as_deref(), Some("rev-a"));
    assert_eq!(source.last_track_resolution, Some(track_resolution.clone()));
    assert!(source.next_auto_sync_after.is_some_and(|retry| retry > now));

    let local_id = super::favorite_remote_musiclist_after_snapshot_for_test(
        &db,
        emit_tx,
        Ok(snapshot),
        Ok(()),
        super::DedupOutcome::complete(vec![local_music_id.clone()]),
        now,
    )
    .await
    .expect("persist partial favorite after successful snapshot");

    let persisted = db
        .get_music_list(&local_id)
        .expect("read persisted favorite")
        .expect("favorite exists");
    let persisted_source = persisted.source_data.expect("source data");
    assert_eq!(
        db.get_list_music_ids(&local_id).expect("list music ids"),
        vec![local_music_id]
    );
    assert_eq!(persisted_source.subscription_state, SubscriptionState::Subscribed);
    assert_eq!(persisted_source.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(
        persisted_source.last_sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: true })
    );
    assert_eq!(persisted_source.last_successful_sync_at, None);
    assert_eq!(persisted_source.last_seen_revision_id.as_deref(), Some("rev-a"));
    assert_eq!(persisted_source.last_track_resolution, Some(track_resolution.clone()));

    let emitted = match emit_rx.try_recv().expect("favorite created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    assert_eq!(emitted.local_musiclist_id.as_deref(), Some(local_id.as_str()));
    assert_eq!(emitted.track_resolution, Some(track_resolution));
}

#[tokio::test]
async fn favorite_musiclist_partial_localizes_available_subset_once_then_persists_failed_snapshot() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("favorite-partial-batch-subset").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("requested-a");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("requested-b");
    let resolved_a: MusicId = Uuid::now_v7().to_string().parse().expect("resolved-a");
    let mut summary = remote_music_summary(requested_a.clone(), resolved_a.clone());
    summary.meta.hash = "favorite-partial-hash".to_string();
    summary.meta.title = "Available remote track".to_string();
    let preparation = partial_localization_preparation(vec![requested_a.clone(), requested_b], summary);
    let outcome = ctx
        .handler
        .commit_remote_music_localization_preparation("endpoint-a", preparation)
        .await
        .expect("available subset should commit as one AppDb batch");
    let localized_id = outcome.local_music_ids[0].clone();
    assert_eq!(outcome.local_music_ids.len(), 1);
    assert_eq!(
        outcome.sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: true })
    );

    let snapshot = favorite_snapshot_fixture("remote-list", "rev-partial", &[requested_a.as_str(), "missing"]);
    let favorite_id = super::favorite_remote_musiclist_after_snapshot_for_test(
        &ctx.handler.db,
        ctx._emit_sender.clone(),
        Ok(snapshot),
        Ok(()),
        outcome,
        Utc::now(),
    )
    .await
    .expect("partial favorite should persist available membership");

    assert_eq!(
        ctx.handler
            .db
            .get_list_music_ids(&favorite_id)
            .expect("favorite membership"),
        vec![localized_id.clone()]
    );
    let alias_map = ctx
        .handler
        .db
        .get_local_ids_by_remote_ids("endpoint-a", &[requested_a.as_str(), resolved_a.as_str()])
        .expect("requested and resolved aliases");
    assert_eq!(alias_map.get(requested_a.as_str()), Some(&localized_id));
    assert_eq!(alias_map.get(resolved_a.as_str()), Some(&localized_id));
    let source = ctx
        .handler
        .db
        .get_music_list(&favorite_id)
        .expect("read favorite")
        .and_then(|musiclist| musiclist.source_data)
        .expect("favorite source");
    assert_eq!(source.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(
        source.last_sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: true })
    );
    assert_eq!(
        source.last_track_resolution,
        Some(TrackResolutionSummary {
            total_count: 2,
            resolved_count: 1,
            unavailable_count: 1,
        })
    );
    let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) =
        ctx.emit_rx.try_recv().expect("localized subset event")
    else {
        panic!("unexpected event")
    };
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].id, localized_id);
    let emitted = match ctx.emit_rx.try_recv().expect("favorite created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    assert_eq!(emitted.local_musiclist_id.as_deref(), Some(favorite_id.as_str()));
    ctx.cleanup().await;
}

#[tokio::test]
async fn favorite_musiclist_real_path_preserves_known_local_track_when_missing_track_dedup_fails() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("favorite-real-partial-known-track").await;
    let remote_known: MusicId = Uuid::now_v7().to_string().parse().expect("valid remote-known id");
    let remote_missing = Uuid::now_v7().to_string();
    let local_known = MusicId::new();
    let mut known_music = Music::default();
    known_music.meta.id = local_known.clone();
    known_music.private.scrape_status = ScrapeStatus::Completed;
    known_music.private.origin = MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: "endpoint-a".to_string(),
            remote_id: remote_known.clone(),
        }],
    };
    ctx.handler
        .db
        .update_music(known_music)
        .expect("persist known local remote music");
    let snapshot = favorite_snapshot_fixture("remote-list", "rev-a", &[remote_known.as_str(), &remote_missing]);
    let expected_resolution = TrackResolutionSummary {
        total_count: 2,
        resolved_count: 1,
        unavailable_count: 1,
    };

    let local_id = ctx
        .handler
        .favorite_remote_musiclist_with_snapshot_fetcher_for_test(
            "endpoint-a".to_string(),
            "remote-list".to_string(),
            "Remote Host".to_string(),
            || async { Ok(snapshot) },
        )
        .await
        .expect("partial favorite should persist known local track");
    assert!(
        matches!(local_id.initial_update, CatalogInitialUpdate::StartFailed),
        "saved partial favorite must explicitly report that initial admission could not start"
    );
    let local_id = local_id.musiclist_id;

    assert_eq!(
        ctx.handler
            .db
            .get_list_music_ids(&local_id)
            .expect("favorite list music ids"),
        vec![local_known]
    );
    let persisted = ctx
        .handler
        .db
        .get_music_list(&local_id)
        .expect("read persisted favorite")
        .expect("favorite exists");
    let persisted_source = persisted.source_data.expect("source data");
    assert_eq!(persisted_source.subscription_state, SubscriptionState::PendingSubscribe);
    assert_eq!(persisted_source.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(persisted_source.last_sync_error, Some(SyncErrorKind::SubscribeFailed));
    assert_eq!(persisted_source.last_successful_sync_at, None);
    assert_eq!(
        persisted_source.last_track_resolution,
        Some(expected_resolution.clone())
    );

    let emitted = match ctx.emit_rx.try_recv().expect("favorite created emit") {
        Emt::FavoritedContentUpdated(msg) => msg,
        other => panic!("unexpected emit: {}", other.variant_name()),
    };
    assert_eq!(emitted.local_musiclist_id.as_deref(), Some(local_id.as_str()));
    assert_eq!(emitted.track_resolution, Some(expected_resolution.clone()));
    let sync_meta = emitted.sync_meta.expect("sync meta");
    assert_eq!(sync_meta.subscription_state, persisted_source.subscription_state);
    assert_eq!(sync_meta.content_sync_state, persisted_source.content_sync_state);
    assert_eq!(sync_meta.last_sync_error, persisted_source.last_sync_error);
    assert_eq!(sync_meta.last_successful_sync_at, None);
    assert_eq!(sync_meta.last_track_resolution, Some(expected_resolution));
    ctx.cleanup().await;
}

#[test]
fn subscribe_failed_takes_last_sync_error_precedence_over_track_transport_failed() {
    let subscribe_error = Some(SyncErrorKind::SubscribeFailed);
    let track_error = Some(SyncErrorKind::TransportFailed { retryable: true });

    let selected = super::select_initial_favorite_error_for_test(subscribe_error, track_error);

    assert_eq!(selected, Some(SyncErrorKind::SubscribeFailed));
}

#[test]
fn favorite_and_independent_clone_only_persist_explicit_remote_cover() {
    let remote = MusicList {
        id: "remote-list".to_string(),
        name: "Remote".to_string(),
        description: "remote public description".to_string(),
        note: "remote private note must not clone".to_string(),
        cover: String::new(),
        creator: "remote-user".to_string(),
        music_count: 7,
        ..MusicList::default()
    };

    let favorited = build_local_shared_musiclist(
        "local-fav".to_string(),
        &remote,
        Some(ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list".to_string(),
            origin_display_name: "Remote Host".to_string(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: Some("REMOTE-RESOLVED".to_string()),
            last_synced: Some(Utc::now()),
            updated_at: Utc::now(),
            ..Default::default()
        }),
    );
    let cloned = build_independent_local_musiclist("local-clone".to_string(), &remote);

    assert!(favorited.cover.is_empty());
    assert_eq!(favorited.description, "remote public description");
    assert!(favorited.note.is_empty());
    assert_eq!(favorited.source_mode.as_deref(), Some("Favorited"));
    assert_eq!(favorited.music_count, 7);
    assert_eq!(
        favorited
            .source_data
            .as_ref()
            .and_then(|source| source.resolved_cover_hash_snapshot.clone())
            .as_deref(),
        Some("REMOTE-RESOLVED")
    );

    assert!(cloned.cover.is_empty());
    assert_eq!(cloned.description, "remote public description");
    assert!(cloned.note.is_empty());
    assert_eq!(cloned.kind, lianyin_share::structs::music_list::ListKind::Collection);
    assert_eq!(
        cloned.source_type,
        lianyin_share::structs::music_list::SourceType::Explicit
    );
    assert!(cloned.is_visible);
    assert!(!cloned.shared);
    assert_eq!(cloned.source_mode, None);
    assert_eq!(cloned.source_data, None);
    assert!(cloned.can_be_shared());
    assert_eq!(cloned.music_count, 7);
}

#[test]
fn remote_music_mapping_uses_requested_ids_instead_of_returned_music_ids() {
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested = vec![requested_a.clone(), requested_b.clone()];
    let musics = vec![
        remote_music_summary(requested_a.clone(), canonical_a.clone()),
        remote_music_summary(requested_b.clone(), canonical_b.clone()),
    ];

    let mapped = map_remote_musics_by_requested_ids(&requested, &musics).expect("mapping should succeed");

    assert_eq!(mapped.get(&requested_a).expect("first requested").meta.id, canonical_a);
    assert_eq!(mapped.get(&requested_b).expect("second requested").meta.id, canonical_b);
}

#[test]
fn remote_music_mapping_fails_closed_on_partial_results() {
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested = vec![requested_a, requested_b];
    let musics = vec![remote_music_summary(requested[0].clone(), canonical_a)];

    let err = map_remote_musics_by_requested_ids(&requested, &musics).expect_err("partial results must fail closed");

    assert!(err.to_string().contains("summary response is incomplete"));
}

#[test]
fn single_remote_music_response_uses_same_requested_id_validation() {
    let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let other_requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");

    let missing = map_single_remote_music_response(&requested, &[]).expect("empty response is a missing item");
    assert_eq!(missing, None);

    let wrong = vec![remote_music_summary(other_requested.clone(), canonical.clone())];
    let err = map_single_remote_music_response(&requested, &wrong).expect_err("wrong requested id must fail closed");
    assert!(err.to_string().contains("unrequested music id"));

    let extra = vec![
        remote_music_summary(requested.clone(), canonical.clone()),
        remote_music_summary(other_requested, canonical),
    ];
    let err = map_single_remote_music_response(&requested, &extra).expect_err("extra item must fail closed");
    assert!(err.to_string().contains("unrequested music id"));
}

#[test]
fn remote_music_mapping_does_not_depend_on_response_order() {
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let canonical_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let requested = vec![requested_a.clone(), requested_b.clone()];

    let musics = vec![
        remote_music_summary(requested_b.clone(), canonical_b.clone()),
        remote_music_summary(requested_a.clone(), canonical_a.clone()),
    ];

    let mapped = map_remote_musics_by_requested_ids(&requested, &musics).expect("mapping should succeed");

    assert_eq!(
        mapped.get(&requested_a).expect("first requested").meta.id,
        canonical_a,
        "requested ids must map by explicit identity, not response order"
    );
    assert_eq!(
        mapped.get(&requested_b).expect("second requested").meta.id,
        canonical_b,
        "requested ids must map by explicit identity, not response order"
    );
}

#[test]
fn favorite_dedup_slot_merge_preserves_known_hits_and_duplicate_missing_hits() {
    let remote_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid remote-a id");
    let remote_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid remote-b id");
    let remote_c: MusicId = Uuid::now_v7().to_string().parse().expect("valid remote-c id");
    let local_a = MusicId::new();
    let local_b = MusicId::new();
    let local_c = MusicId::new();
    let remote_music_ids = vec![remote_a, remote_b.clone(), remote_b.clone(), remote_c];
    let local_slots = vec![Some(local_a.clone()), None, None, Some(local_c.clone())];
    let mut resolved_missing = HashMap::new();
    resolved_missing.insert(remote_b, local_b.clone());

    let merged = super::merge_favorite_music_id_slots(&remote_music_ids, local_slots, &resolved_missing);

    assert_eq!(merged, vec![local_a, local_b.clone(), local_b, local_c]);
}

#[test]
fn remote_musiclist_snapshot_materialize_local_id_is_domain_separated_and_stable() {
    let local_id = super::remote_musiclist_snapshot_local_id("endpoint-a", "musiclist-a");

    assert_eq!(
        local_id,
        "18d2e147f411c3181a6bf3a435708a6edd2455cad3e1dd663edc10ebe0fd133d"
    );
    assert_eq!(
        local_id,
        super::remote_musiclist_snapshot_local_id("endpoint-a", "musiclist-a")
    );
    assert_ne!(
        local_id,
        super::remote_musiclist_snapshot_local_id("endpoint-amusic", "list-a")
    );
    assert_ne!(
        local_id,
        super::remote_musiclist_snapshot_local_id("endpoint-b", "musiclist-a")
    );
}

#[test]
fn complete_musiclist_localization_preserves_duplicate_slot_order() {
    let local_a = MusicId::new();
    let local_b = MusicId::new();
    let complete = super::require_complete_musiclist_localization(
        3,
        super::DedupOutcome::complete(vec![local_a.clone(), local_b.clone(), local_b.clone()]),
    )
    .expect("complete localization");
    assert_eq!(complete, vec![local_a, local_b.clone(), local_b]);
}

#[test]
fn complete_musiclist_localization_rejects_sync_error_or_missing_slot() {
    let sync_error = super::require_complete_musiclist_localization(
        1,
        super::DedupOutcome {
            local_music_ids: vec![MusicId::new()],
            sync_error: Some(SyncErrorKind::TransportFailed { retryable: true }),
        },
    );
    assert!(
        sync_error.is_err(),
        "sync errors must reject localization even when every slot resolved"
    );

    let missing_slot = super::require_complete_musiclist_localization(
        2,
        super::DedupOutcome {
            local_music_ids: vec![MusicId::new()],
            sync_error: None,
        },
    );
    assert!(
        missing_slot.is_err(),
        "missing slots must reject localization without a sync error"
    );
}

#[tokio::test]
async fn clone_persist_rejects_partial_without_creating_musiclist() {
    let (db, _temp_dir) = isolated_app_db("clone-persist-rejects-partial").await;
    let local_ml = MusicList {
        id: "clone-partial".to_string(),
        name: "Clone partial".to_string(),
        kind: lianyin_share::structs::music_list::ListKind::Collection,
        source_type: lianyin_share::structs::music_list::SourceType::Explicit,
        is_visible: true,
        ..MusicList::default()
    };

    let result = super::persist_complete_musiclist(
        &db,
        &local_ml,
        &favorite_snapshot_fixture("remote", "rev", &vec!["track"; 2]).tracks,
        super::DedupOutcome {
            local_music_ids: vec![MusicId::new()],
            sync_error: Some(SyncErrorKind::TransportFailed { retryable: true }),
        },
    );

    assert!(result.is_err());
    assert!(db.get_music_list(&local_ml.id).expect("read clone target").is_none());
    assert!(
        db.get_list_music_ids(&local_ml.id)
            .expect("read clone membership")
            .is_empty()
    );
}

#[tokio::test]
async fn clone_remote_musiclist_partial_is_rejected_before_music_alias_or_membership_persistence() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-partial-pre-localization-gate").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("requested-a");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("requested-b");
    let resolved_a: MusicId = Uuid::now_v7().to_string().parse().expect("resolved-a");
    let mut summary = remote_music_summary(requested_a.clone(), resolved_a.clone());
    summary.meta.hash = "clone-partial-hash".to_string();
    let preparation = partial_localization_preparation(vec![requested_a.clone(), requested_b], summary);
    let before_music_ids = ctx.handler.db.get_all_music_ids().expect("music rows before clone");
    let before_visible = ctx
        .handler
        .db
        .get_local_collection_display_metas()
        .expect("visible collections before clone");

    let error = ctx
        .handler
        .commit_complete_musiclist_preparation("endpoint-a", 2, preparation)
        .await
        .expect_err("partial clone must fail before AppDb localization");

    assert!(error.to_string().contains("localization incomplete"));
    assert_eq!(
        ctx.handler.db.get_all_music_ids().expect("music rows after clone"),
        before_music_ids
    );
    assert!(
        ctx.handler
            .db
            .get_local_ids_by_remote_ids("endpoint-a", &[requested_a.as_str(), resolved_a.as_str()])
            .expect("aliases after clone")
            .is_empty()
    );
    assert_eq!(
        ctx.handler
            .db
            .get_local_collection_display_metas()
            .expect("visible collections after clone"),
        before_visible
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_remote_musiclist_membership_failure_keeps_localized_cache_without_visible_shell() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-membership-failure-keeps-cache").await;
    let requested: MusicId = Uuid::now_v7().to_string().parse().expect("requested");
    let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("resolved");
    let mut summary = remote_music_summary(requested.clone(), resolved.clone());
    summary.meta.hash = "clone-membership-failure-hash".to_string();
    let preparation = super::RemoteMusicLocalizationPreparation {
        requested_music_ids: vec![requested.clone()],
        local_slots: vec![None],
        inputs: vec![crate::db::RemoteMusicLocalizationInput {
            requested_music_id: requested.clone(),
            resolved_music_id: resolved.clone(),
            meta: summary.meta,
        }],
        sync_error: None,
    };
    let outcome = ctx
        .handler
        .commit_complete_musiclist_preparation("endpoint-a", 1, preparation)
        .await
        .expect("music cache should localize before membership commit");
    let localized_id = outcome.local_music_ids[0].clone();
    ctx.handler
        .db
        .drop_sqlite_table_for_test("list_music")
        .expect("remove junction to force membership transaction failure");
    let local_ml = build_independent_local_musiclist(
        "clone-membership-failure".to_string(),
        &MusicList {
            name: "Clone membership failure".to_string(),
            music_count: 1,
            ..MusicList::default()
        },
    );

    let error = super::persist_complete_musiclist(
        &ctx.handler.db,
        &local_ml,
        &favorite_snapshot_fixture("remote", "rev", &vec!["track"; 1]).tracks,
        outcome,
    )
    .expect_err("membership failure must not be reported as clone success");

    assert!(error.to_string().contains("list_music"));
    assert!(
        ctx.handler
            .db
            .get_music_list(&local_ml.id)
            .expect("read clone shell")
            .is_none(),
        "musiclist shell must roll back with its membership"
    );
    let aliases = ctx
        .handler
        .db
        .get_local_ids_by_remote_ids("endpoint-a", &[requested.as_str(), resolved.as_str()])
        .expect("localized aliases remain readable");
    assert_eq!(aliases.get(requested.as_str()), Some(&localized_id));
    assert_eq!(aliases.get(resolved.as_str()), Some(&localized_id));
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_persist_writes_complete_duplicate_membership_in_one_transaction() {
    let (db, _temp_dir) = isolated_app_db("clone-persist-complete-duplicates").await;
    let local_a = MusicId::new();
    let local_b = MusicId::new();
    let local_music_ids = vec![local_a.clone(), local_b, local_a];
    let local_ml = build_independent_local_musiclist(
        "clone-complete".to_string(),
        &MusicList {
            name: "Clone complete".to_string(),
            music_count: 3,
            ..MusicList::default()
        },
    );

    super::persist_complete_musiclist(
        &db,
        &local_ml,
        &favorite_snapshot_fixture("remote", "rev", &vec!["track"; local_music_ids.len()]).tracks,
        super::DedupOutcome::complete(local_music_ids.clone()),
    )
    .expect("complete clone should persist atomically");

    assert_eq!(
        db.get_list_music_ids(&local_ml.id).expect("clone membership"),
        local_music_ids
    );
    let persisted = db
        .get_music_list(&local_ml.id)
        .expect("read clone")
        .expect("clone shell");
    assert_eq!(persisted.music_count, 3);
    assert!(persisted.can_be_shared());
    assert!(
        db.get_local_collection_display_metas()
            .expect("local musiclist projection")
            .iter()
            .any(|meta| meta.music_list.id == local_ml.id)
    );
}

#[tokio::test]
async fn clone_from_favorite_creates_independent_local_musiclist_without_mutating_source() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-from-favorite-independent").await;
    let original_source = ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list".to_string(),
        origin_display_name: "Remote Host".to_string(),
        mode: SharedContentMode::Favorited,
        updated_at: Utc::now(),
        ..Default::default()
    };
    let original = build_local_shared_musiclist(
        "favorite-source".to_string(),
        &MusicList {
            name: "Favorite source".to_string(),
            music_count: 3,
            ..MusicList::default()
        },
        Some(original_source.clone()),
    );
    let music_a = MusicId::new();
    let music_b = MusicId::new();
    let membership = vec![music_a.clone(), music_b, music_a];
    ctx.handler
        .db
        .create_music_list_tx(&original, &membership)
        .expect("persist favorite source");

    let cloned_id = ctx
        .handler
        .clone_from_favorite(CloneFromFavoriteInvoke {
            musiclist_id: original.id.clone(),
        })
        .await
        .expect("clone favorite");

    let cloned = ctx
        .handler
        .db
        .get_music_list(&cloned_id)
        .expect("read clone")
        .expect("clone exists");
    assert_eq!(cloned.kind, lianyin_share::structs::music_list::ListKind::Collection);
    assert_eq!(
        cloned.source_type,
        lianyin_share::structs::music_list::SourceType::Explicit
    );
    assert!(cloned.is_visible);
    assert!(!cloned.shared);
    assert_eq!(cloned.source_mode, None);
    assert_eq!(cloned.source_data, None);
    assert!(cloned.can_be_shared());
    assert_eq!(
        ctx.handler.db.get_list_music_ids(&cloned_id).expect("clone membership"),
        membership
    );
    assert!(
        ctx.handler
            .db
            .get_local_collection_display_metas()
            .expect("local musiclist projection")
            .iter()
            .any(|meta| meta.music_list.id == cloned_id)
    );

    let persisted_original = ctx
        .handler
        .db
        .get_music_list(&original.id)
        .expect("read original")
        .expect("original exists");
    assert_eq!(persisted_original.source_mode.as_deref(), Some("Favorited"));
    assert_eq!(persisted_original.source_data, Some(original_source));
    assert_eq!(
        ctx.handler
            .db
            .get_list_music_ids(&persisted_original.id)
            .expect("original membership"),
        membership
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn remote_musiclist_snapshot_materialize_app_db_entrypoint_keeps_record_hidden() {
    let (db, _temp_dir) = isolated_app_db("remote-musiclist-snapshot-app-db").await;
    let music_ids = vec![MusicId::new(), MusicId::new()];
    let snapshot = MusicList {
        id: super::remote_musiclist_snapshot_local_id("endpoint-a", "remote-list-a"),
        kind: lianyin_share::structs::music_list::ListKind::Collection,
        name: "Remote list".to_string(),
        creator: "remote creator".to_string(),
        source_type: lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot,
        source_filter: Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "musiclist_id": "remote-list-a",
            "origin_display_name": "Device A",
            "revision_id": "sha256:rev",
        })),
        sort_by: lianyin_share::structs::music_list::SortField::SortOrder,
        is_visible: false,
        music_count: music_ids.len() as i64,
        ..MusicList::default()
    };

    db.upsert_remote_musiclist_snapshot_tx(&snapshot, &music_ids)
        .expect("AppDb should expose the atomic snapshot write");

    assert!(db.get_music_list(&snapshot.id).unwrap().is_none());
    assert_eq!(db.get_list_music_ids(&snapshot.id).unwrap(), music_ids);
}

#[tokio::test]
async fn remote_musiclist_snapshot_partial_does_not_overwrite_complete_duplicate_membership() {
    let (db, _temp_dir) = isolated_app_db("remote-snapshot-partial-preserves-complete").await;
    let local_id = super::remote_musiclist_snapshot_local_id("endpoint-a", "remote-list-a");
    let local_a = MusicId::new();
    let local_b = MusicId::new();
    let complete_ids = vec![local_a.clone(), local_b, local_a];
    let complete_snapshot = MusicList {
        id: local_id.clone(),
        kind: lianyin_share::structs::music_list::ListKind::Collection,
        name: "Complete snapshot".to_string(),
        creator: "remote creator".to_string(),
        source_type: lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot,
        source_filter: Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "musiclist_id": "remote-list-a",
            "origin_display_name": "Device A",
            "revision_id": "sha256:complete",
        })),
        sort_by: lianyin_share::structs::music_list::SortField::SortOrder,
        is_visible: false,
        ..MusicList::default()
    };
    db.upsert_remote_musiclist_snapshot_tx(&complete_snapshot, &complete_ids)
        .expect("persist complete snapshot fixture");

    let mut partial_snapshot = complete_snapshot.clone();
    partial_snapshot.name = "Partial replacement".to_string();
    partial_snapshot.source_filter.as_mut().expect("source filter")["revision_id"] =
        serde_json::json!("sha256:partial");
    let result = super::persist_complete_musiclist(
        &db,
        &partial_snapshot,
        &favorite_snapshot_fixture("remote", "rev", &vec!["track"; 3]).tracks,
        super::DedupOutcome {
            local_music_ids: vec![MusicId::new(), MusicId::new()],
            sync_error: Some(SyncErrorKind::TransportFailed { retryable: true }),
        },
    );

    assert!(result.is_err());
    let persisted = db
        .get_music_list_for_playback(&local_id)
        .expect("read hidden snapshot")
        .expect("complete snapshot remains");
    assert_eq!(persisted.name, "Complete snapshot");
    assert_eq!(
        db.get_list_music_ids(&local_id).expect("snapshot membership"),
        complete_ids
    );
}

#[tokio::test]
async fn remote_musiclist_snapshot_partial_is_rejected_before_music_alias_or_snapshot_persistence() {
    let ctx = CloneFavoriteHandlerTestContext::new("remote-snapshot-partial-pre-localization-gate").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("requested-a");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("requested-b");
    let resolved_a: MusicId = Uuid::now_v7().to_string().parse().expect("resolved-a");
    let mut summary = remote_music_summary(requested_a.clone(), resolved_a.clone());
    summary.meta.hash = "snapshot-partial-hash".to_string();
    let preparation = partial_localization_preparation(vec![requested_a.clone(), requested_b], summary);
    let snapshot_id = super::remote_musiclist_snapshot_local_id("endpoint-a", "remote-list-a");
    let existing_membership = vec![MusicId::new()];
    let existing_snapshot = MusicList {
        id: snapshot_id.clone(),
        kind: lianyin_share::structs::music_list::ListKind::Collection,
        name: "Existing snapshot".to_string(),
        source_type: lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot,
        source_filter: Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "musiclist_id": "remote-list-a",
            "origin_display_name": "Device A",
            "revision_id": "sha256:existing",
        })),
        sort_by: lianyin_share::structs::music_list::SortField::SortOrder,
        is_visible: false,
        ..MusicList::default()
    };
    ctx.handler
        .db
        .upsert_remote_musiclist_snapshot_tx(&existing_snapshot, &existing_membership)
        .expect("persist existing hidden snapshot");
    let before_music_ids = ctx
        .handler
        .db
        .get_all_music_ids()
        .expect("music rows before materialize");

    let error = ctx
        .handler
        .commit_complete_musiclist_preparation("endpoint-a", 2, preparation)
        .await
        .expect_err("partial materialization must fail before AppDb localization");

    assert!(error.to_string().contains("localization incomplete"));
    assert_eq!(
        ctx.handler
            .db
            .get_all_music_ids()
            .expect("music rows after materialize"),
        before_music_ids
    );
    assert!(
        ctx.handler
            .db
            .get_local_ids_by_remote_ids("endpoint-a", &[requested_a.as_str(), resolved_a.as_str()])
            .expect("aliases after materialize")
            .is_empty()
    );
    let persisted = ctx
        .handler
        .db
        .get_music_list_for_playback(&snapshot_id)
        .expect("read hidden snapshot")
        .expect("existing snapshot remains");
    assert_eq!(persisted.name, "Existing snapshot");
    assert_eq!(
        ctx.handler
            .db
            .get_list_music_ids(&snapshot_id)
            .expect("snapshot membership"),
        existing_membership
    );
    ctx.cleanup().await;
}

#[test]
fn remote_musiclist_snapshot_materialize_uses_resolved_cover_when_explicit_cover_is_empty() {
    let mut snapshot = favorite_snapshot_fixture("remote-list-a", "sha256:rev", &[]);
    snapshot.musiclist.music_list.cover.clear();
    snapshot.resolved_cover_hash = Some("resolved-cover".to_string());

    let materialized = super::build_remote_musiclist_snapshot_record(
        "local-list-a".to_string(),
        "endpoint-a",
        "remote-list-a",
        "Device A".to_string(),
        snapshot,
        0,
    );

    assert_eq!(materialized.cover, "resolved-cover");
    assert_eq!(materialized.creator, "remote-user");
    assert!(!materialized.is_visible);
}

#[tokio::test]
async fn remote_musiclist_snapshot_materialize_peer_read_failure_is_propagated_before_persist() {
    let (db, temp_dir) = isolated_app_db("remote-snapshot-peer-read-failure").await;
    let before_count = db.table_count("music_list").expect("music_list count");
    fs::write(temp_dir.path().join("config").join("peers.json"), "{invalid-json").expect("corrupt peers fixture");

    let error = super::remote_musiclist_snapshot_display_name(&db, "endpoint-short")
        .expect_err("peer read failure must not fall back to endpoint id");

    assert!(error.to_string().contains("peers.json"));
    assert_eq!(db.table_count("music_list").unwrap(), before_count);
}

#[tokio::test]
async fn dedup_remote_music_map_reuses_empty_hash_resolved_aliases_within_batch() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-empty-hash-resolved-alias").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-a id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-b id");
    let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved id");
    let mut summary_a = remote_music_summary(requested_a.clone(), resolved.clone());
    let mut summary_b = remote_music_summary(requested_b.clone(), resolved.clone());
    summary_a.meta.hash.clear();
    summary_b.meta.hash.clear();
    let mut remote_music_map = HashMap::new();
    remote_music_map.insert(requested_a.clone(), summary_a);
    remote_music_map.insert(requested_b.clone(), summary_b);

    let outcome = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[requested_a.clone(), requested_b.clone()],
            &remote_music_map,
            None,
        )
        .await
        .expect("empty-hash aliases should dedup within the batch");

    assert_eq!(outcome.local_music_ids.len(), 2);
    assert_eq!(outcome.local_music_ids[0], outcome.local_music_ids[1]);
    assert_eq!(outcome.sync_error, None);
    assert_eq!(
        ctx.handler.db.get_all_music_ids().expect("all music ids"),
        vec![outcome.local_music_ids[0].clone()],
        "resolved aliases must not create duplicate placeholders"
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn dedup_remote_music_map_reuses_empty_hash_resolved_aliases_across_batches() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-empty-hash-resolved-alias-cross-batch").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-a id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-b id");
    let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved id");
    let mut summary_a = remote_music_summary(requested_a.clone(), resolved.clone());
    summary_a.meta.hash.clear();
    let mut first_remote_music_map = HashMap::new();
    first_remote_music_map.insert(requested_a.clone(), summary_a);

    let first_outcome = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            std::slice::from_ref(&requested_a),
            &first_remote_music_map,
            None,
        )
        .await
        .expect("first empty-hash alias should create one placeholder");
    let first_local_id = first_outcome
        .local_music_ids
        .first()
        .expect("first batch local id")
        .clone();

    let mut summary_b = remote_music_summary(requested_b.clone(), resolved.clone());
    summary_b.meta.hash.clear();
    let mut second_remote_music_map = HashMap::new();
    second_remote_music_map.insert(requested_b.clone(), summary_b);

    let second_outcome = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            std::slice::from_ref(&requested_b),
            &second_remote_music_map,
            None,
        )
        .await
        .expect("second empty-hash alias should reuse historical placeholder");

    assert_eq!(second_outcome.local_music_ids, vec![first_local_id.clone()]);
    let reused = ctx
        .handler
        .db
        .get_list_music(vec![first_local_id.clone()])
        .expect("read reused local alias")
        .into_iter()
        .next()
        .expect("reused local alias remains persisted");
    let MusicOrigin::Remote { endpoints } = reused.private.origin else {
        panic!("reused alias should remain remote-origin");
    };
    let requested_position = endpoints
        .iter()
        .position(|source| source.endpoint_id == "endpoint-a" && source.remote_id == requested_b)
        .expect("requested source");
    let resolved_position = endpoints
        .iter()
        .position(|source| source.endpoint_id == "endpoint-a" && source.remote_id == resolved)
        .expect("resolved source");
    assert!(
        requested_position < resolved_position,
        "the direct endpoint requested source must remain before its resolved alias"
    );
    assert_eq!(
        ctx.handler.db.get_all_music_ids().expect("all music ids"),
        vec![first_local_id],
        "historical resolved aliases must not create duplicate placeholders"
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn dedup_remote_music_map_persists_new_empty_hash_alias_for_local_fast_path() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-empty-hash-alias-fast-path").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-a id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-b id");
    let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved id");

    let mut summary_a = remote_music_summary(requested_a.clone(), resolved.clone());
    summary_a.meta.hash.clear();
    let mut first_remote_music_map = HashMap::new();
    first_remote_music_map.insert(requested_a.clone(), summary_a);

    let first_outcome = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            std::slice::from_ref(&requested_a),
            &first_remote_music_map,
            None,
        )
        .await
        .expect("first empty-hash alias should create one placeholder");
    let local_id = first_outcome
        .local_music_ids
        .first()
        .expect("first batch local id")
        .clone();

    let mut summary_b = remote_music_summary(requested_b.clone(), resolved.clone());
    summary_b.meta.hash.clear();
    let mut second_remote_music_map = HashMap::new();
    second_remote_music_map.insert(requested_b.clone(), summary_b);

    let second_outcome = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            std::slice::from_ref(&requested_b),
            &second_remote_music_map,
            None,
        )
        .await
        .expect("second empty-hash alias should reuse historical placeholder");
    assert_eq!(second_outcome.local_music_ids, vec![local_id.clone()]);

    let persisted = ctx
        .handler
        .db
        .get_list_music(vec![local_id.clone()])
        .expect("read persisted local placeholder")
        .into_iter()
        .next()
        .expect("persisted local placeholder");
    let MusicOrigin::Remote { endpoints } = persisted.private.origin else {
        panic!("dedup placeholder should remain a remote-origin music row");
    };
    assert!(
        endpoints
            .iter()
            .any(|source| { source.endpoint_id == "endpoint-a" && source.remote_id == requested_a })
    );
    assert!(
        endpoints
            .iter()
            .any(|source| { source.endpoint_id == "endpoint-a" && source.remote_id == requested_b })
    );
    assert!(
        endpoints
            .iter()
            .any(|source| { source.endpoint_id == "endpoint-a" && source.remote_id == resolved })
    );

    let local_map = ctx
        .handler
        .db
        .get_local_ids_by_remote_ids("endpoint-a", &[requested_b.as_str()])
        .expect("requested-b local index");
    assert_eq!(local_map.get(requested_b.as_str()), Some(&local_id));

    let preparation = ctx
        .handler
        .prepare_music_ids_preserving_local_hits("endpoint-a", std::slice::from_ref(&requested_b))
        .await
        .expect("requested-b should resolve without network");
    let fast_path = ctx
        .handler
        .commit_remote_music_localization_preparation("endpoint-a", preparation)
        .await
        .expect("known local alias should not require a localization write");
    assert_eq!(fast_path.local_music_ids, vec![local_id]);
    assert_eq!(fast_path.sync_error, None);
    ctx.cleanup().await;
}

#[tokio::test]
async fn prepare_remote_music_map_entries_keeps_partial_inputs_without_writing_music_or_aliases() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-partial-batch-result").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-a id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-b id");
    let requested_c: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-c id");
    let resolved_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved-a id");
    let resolved_c: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved-c id");
    let mut summary_a = remote_music_summary(requested_a.clone(), resolved_a);
    let mut summary_c = remote_music_summary(requested_c.clone(), resolved_c);
    summary_a.meta.hash.clear();
    summary_c.meta.hash.clear();
    let mut remote_music_map = HashMap::new();
    remote_music_map.insert(requested_a.clone(), summary_a);
    remote_music_map.insert(requested_c.clone(), summary_c);

    let before_music_ids = ctx.handler.db.get_all_music_ids().expect("music ids before binding");
    let (inputs, sync_error) = ctx.handler.prepare_remote_music_map_entries(
        &[requested_a.clone(), requested_b, requested_c.clone()],
        &remote_music_map,
        None,
    );

    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].requested_music_id, requested_a);
    assert_eq!(inputs[1].requested_music_id, requested_c);
    assert_eq!(sync_error, Some(SyncErrorKind::TransportFailed { retryable: true }));
    assert_eq!(
        ctx.handler.db.get_all_music_ids().expect("music ids after binding"),
        before_music_ids,
        "binding partial summaries must not write music rows before the caller chooses full or partial semantics"
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn dedup_music_ids_returns_retryable_partial_when_network_unavailable() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-network-unavailable").await;
    let remote_id: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");

    let outcome = ctx
        .handler
        .dedup_music_ids("endpoint-a", &[remote_id])
        .await
        .expect("network failure should remain a retryable dedup outcome");

    assert!(outcome.local_music_ids.is_empty());
    assert_eq!(
        outcome.sync_error,
        Some(lianyin_share::structs::sharing::SyncErrorKind::TransportFailed { retryable: true })
    );
    ctx.cleanup().await;
}

#[tokio::test]
async fn local_remote_id_index_error_aborts_dedup_fast_path() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-local-index-error").await;
    let remote_id: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    ctx.handler
        .db
        .drop_sqlite_table_for_test("music_remote_alias")
        .expect("drop the authoritative remote identity index");

    let error = ctx
        .handler
        .prepare_music_ids_preserving_local_hits("endpoint-a", std::slice::from_ref(&remote_id))
        .await
        .expect_err("local index errors must fail closed");

    assert!(error.to_string().contains("music_remote_alias"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn local_db_error_aborts_dedup_remote_music_persistence() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-local-db-error").await;
    let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
    let mut summary = remote_music_summary(requested.clone(), resolved);
    summary.meta.hash = "remote-hash-db-error".to_string();
    let mut remote_music_map = HashMap::new();
    remote_music_map.insert(requested.clone(), summary);
    ctx.handler
        .db
        .drop_sqlite_table_for_test("music")
        .expect("drop music table");

    let error = ctx
        .handler
        .dedup_remote_music_map("endpoint-a", std::slice::from_ref(&requested), &remote_music_map, None)
        .await
        .expect_err("local DB errors must fail closed instead of becoming partial sync");

    assert!(error.to_string().contains("music"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_remote_library_requires_meta_permission_before_remote_shared_library_request() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-remote-library-meta-precheck").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(stream_only_peer(&endpoint_id));

    let error = ctx
        .handler
        .clone_remote_library(CloneRemoteLibraryInvoke {
            endpoint_id,
            library_id: "remote-library".to_string(),
        })
        .await
        .expect_err("stream-only peer should be rejected before remote shared library request");

    assert!(error.to_string().contains("permission denied"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_remote_musiclist_rejects_stream_only_permission_before_network_request() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-musiclist-stream-only").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(remote_permissions_peer(&endpoint_id, Permissions::LIB_STREAM_AUDIO));

    let error = ctx
        .handler
        .clone_remote_musiclist(CloneRemoteMusiclistInvoke {
            endpoint_id,
            musiclist_id: "remote-list".to_string(),
        })
        .await
        .expect_err("stream-only peer should be rejected before remote musiclist request");

    assert!(error.to_string().contains("permission denied"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_remote_musiclist_rejects_meta_only_permission_before_network_request() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-musiclist-meta-only").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(remote_permissions_peer(&endpoint_id, Permissions::LIB_READ_META));

    let error = ctx
        .handler
        .clone_remote_musiclist(CloneRemoteMusiclistInvoke {
            endpoint_id,
            musiclist_id: "remote-list".to_string(),
        })
        .await
        .expect_err("meta-only peer should be rejected before remote musiclist request");

    assert!(error.to_string().contains("permission denied"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn clone_remote_musiclist_allows_meta_detail_without_stream_to_reach_remote_read() {
    let ctx = CloneFavoriteHandlerTestContext::new("clone-musiclist-meta-detail-no-stream").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(remote_permissions_peer(
        &endpoint_id,
        Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
    ));

    let error = ctx
        .handler
        .clone_remote_musiclist(CloneRemoteMusiclistInvoke {
            endpoint_id,
            musiclist_id: "remote-list".to_string(),
        })
        .await
        .expect_err("isolated handler has no endpoint for the permitted metadata request");

    assert!(error.to_string().contains("Network services disabled"), "{error:#}");
    ctx.cleanup().await;
}

#[tokio::test]
async fn favorite_remote_musiclist_rejects_meta_only_permission_before_network_request() {
    let ctx = CloneFavoriteHandlerTestContext::new("favorite-musiclist-meta-only").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(remote_permissions_peer(&endpoint_id, Permissions::LIB_READ_META));

    let error = ctx
        .handler
        .favorite_remote_musiclist(FavoriteRemoteMusiclistInvoke {
            endpoint_id,
            musiclist_id: "remote-list".to_string(),
        })
        .await
        .expect_err("meta-only peer should be rejected before remote musiclist request");

    assert!(error.to_string().contains("permission denied"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn favorite_remote_musiclist_rejects_stream_only_permission_before_network_request() {
    let ctx = CloneFavoriteHandlerTestContext::new("favorite-musiclist-stream-only").await;
    let endpoint_id = iroh::SecretKey::generate().public().to_string();
    ctx.save_peer(remote_permissions_peer(&endpoint_id, Permissions::LIB_STREAM_AUDIO));

    let error = ctx
        .handler
        .favorite_remote_musiclist(FavoriteRemoteMusiclistInvoke {
            endpoint_id,
            musiclist_id: "remote-list".to_string(),
        })
        .await
        .expect_err("stream-only peer should be rejected before remote musiclist request");

    assert!(error.to_string().contains("permission denied"));
    ctx.cleanup().await;
}

#[tokio::test]
async fn unfavorite_musiclist_uses_favorited_authority_for_final_delete() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("unfavorite-final-authority").await;
    let mut musiclist = MusicList {
        id: "unfavorite-final-authority".to_string(),
        name: "Favorite".to_string(),
        source_mode: None,
        source_data: Some(ContentSource {
            auto_update: true,
            origin_endpoint_id: iroh::SecretKey::generate().public().to_string(),
            origin_id: "remote-list".to_string(),
            mode: SharedContentMode::Favorited,
            ..Default::default()
        }),
        ..Default::default()
    };
    musiclist.is_visible = true;
    ctx.handler.db.create_music_list(&musiclist).unwrap();

    ctx.handler
        .unfavorite_musiclist(UnfavoriteMusiclistInvoke {
            musiclist_id: musiclist.id.clone(),
        })
        .await
        .expect("source_data Favorited remains authoritative even when source_mode needs repair");
    assert!(ctx.handler.db.get_music_list(&musiclist.id).unwrap().is_none());
    assert!(matches!(ctx.emit_rx.try_recv(), Ok(Emt::FavoritedContentUpdated(_))));
    ctx.cleanup().await;
}

#[tokio::test]
async fn dedup_music_ids_bulk_fetches_unique_ids_once_and_restores_duplicate_slots() {
    let ctx = CloneFavoriteHandlerTestContext::new("dedup-duplicate-slots").await;
    let requested_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-a id");
    let requested_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid requested-b id");
    let resolved_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved-a id");
    let resolved_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid resolved-b id");
    let mut summary_a = remote_music_summary(requested_a.clone(), resolved_a);
    summary_a.meta.hash = "duplicate-slot-hash-a".to_string();
    let mut summary_b = remote_music_summary(requested_b.clone(), resolved_b);
    summary_b.meta.hash = "duplicate-slot-hash-b".to_string();
    let fetcher = RecordingRemoteMusicSummaryFetcher {
        response: vec![summary_a, summary_b],
        calls: Mutex::new(Vec::new()),
    };
    let requested_slots = vec![
        requested_a.clone(),
        requested_a.clone(),
        requested_b.clone(),
        requested_a.clone(),
    ];

    let outcome = ctx
        .handler
        .dedup_music_ids_with_fetcher("endpoint-a", &requested_slots, &fetcher)
        .await
        .expect("one complete bulk response should localize duplicate slots");

    assert_eq!(
        fetcher.calls.lock().unwrap().as_slice(),
        &[vec![requested_a.clone(), requested_b.clone()]],
        "a complete unique batch must not enter per-item fallback"
    );
    assert_eq!(outcome.sync_error, None);
    assert_eq!(outcome.local_music_ids.len(), requested_slots.len());
    assert_eq!(outcome.local_music_ids[0], outcome.local_music_ids[1]);
    assert_eq!(outcome.local_music_ids[0], outcome.local_music_ids[3]);
    assert_ne!(outcome.local_music_ids[0], outcome.local_music_ids[2]);
    ctx.cleanup().await;
}

// T2: real Handler/AppDb commit-to-Emit boundary, synthetic rows and no network.
#[tokio::test]
async fn favorite_metadata_refresh_emits_committed_local_ids() {
    let mut ctx = CloneFavoriteHandlerTestContext::new("metadata-refresh-emits").await;
    let requested = MusicId::new();
    let resolved = MusicId::new();
    let mut summary = remote_music_summary(requested.clone(), resolved);
    summary.meta.hash = "emit-refresh-old-hash".into();
    summary.meta.title.clear();
    let seed = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[requested.clone()],
            &HashMap::from([(requested.clone(), summary.clone())]),
            None,
        )
        .await
        .unwrap();
    let local_id = seed.local_music_ids[0].clone();
    let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) =
        ctx.emit_rx.try_recv().expect("newly adopted row event")
    else {
        panic!("unexpected event")
    };
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].id, local_id);
    let mut committed = vec![ctx.handler.db.get_music_file_detail(&local_id).unwrap().unwrap().meta];
    // The public event includes current resource facts as well as persisted tags.
    ctx.handler.db.attach_resource_facts(&mut committed).unwrap();
    assert_eq!(metas, committed);
    summary.meta.title = "Committed title".into();
    summary.meta.hash = "emit-refresh-new-hash".into();
    let summaries = HashMap::from([(requested.clone(), summary.clone())]);
    let updated = ctx
        .handler
        .dedup_remote_music_map("endpoint-a", &[requested.clone(), requested.clone()], &summaries, None)
        .await
        .unwrap();
    assert_eq!(updated.local_music_ids, vec![local_id.clone(), local_id.clone()]);
    let event = ctx.emit_rx.try_recv().expect("committed metadata event");
    let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) = event else {
        panic!("unexpected event");
    };
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].id, local_id);
    assert_eq!(metas[0].title, "Committed title");
    let mut committed = vec![ctx.handler.db.get_music_file_detail(&local_id).unwrap().unwrap().meta];
    // The public event includes current resource facts as well as persisted tags.
    ctx.handler.db.attach_resource_facts(&mut committed).unwrap();
    assert_eq!(metas, committed);
    ctx.handler
        .dedup_remote_music_map("endpoint-a", &[requested.clone()], &summaries, None)
        .await
        .unwrap();
    let alias = MusicId::new();
    summary.requested_music_id = alias.clone();
    ctx.handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[alias.clone()],
            &HashMap::from([(alias, summary.clone())]),
            None,
        )
        .await
        .unwrap();
    assert!(ctx.emit_rx.try_recv().is_err());

    let mut local = Music::default();
    local.meta.id = MusicId::new();
    local.meta.hash = "emit-local-authority".into();
    local.meta.title = "Local title".into();
    let local_authority_id = local.meta.id.clone();
    ctx.handler.db.batch_insert_music(vec![local]).unwrap();
    let mut local_hit = remote_music_summary(MusicId::new(), MusicId::new());
    local_hit.meta.hash = "emit-local-authority".into();
    let hit_id = local_hit.requested_music_id.clone();
    let hit = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[hit_id.clone()],
            &HashMap::from([(hit_id, local_hit)]),
            None,
        )
        .await
        .unwrap();
    // A legacy tag fingerprint does not establish identity with a local file.
    assert_ne!(hit.local_music_ids, vec![local_authority_id.clone()]);
    assert_eq!(
        ctx.handler
            .db
            .get_music_file_detail(&local_authority_id)
            .unwrap()
            .unwrap()
            .meta
            .title,
        "Local title"
    );
    let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) =
        ctx.emit_rx.try_recv().expect("distinct remote identity event")
    else {
        panic!("unexpected event")
    };
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].id, hit.local_music_ids[0]);
    assert_ne!(metas[0].id, local_authority_id);

    // db-owned trigger aborts the second metadata UPDATE, irrespective of batch iteration order.
    let second_id = MusicId::new();
    let mut second = remote_music_summary(second_id.clone(), second_id.clone());
    second.meta.hash = "emit-second-hash".into();
    ctx.handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[second_id.clone()],
            &HashMap::from([(second_id.clone(), second.clone())]),
            None,
        )
        .await
        .unwrap();
    let Emt::MusicMetadataUpdated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg { metas, .. }) =
        ctx.emit_rx.try_recv().expect("second new row event")
    else {
        panic!("unexpected event")
    };
    assert_eq!(metas.len(), 1);
    let second_alias = ctx
        .handler
        .db
        .get_local_ids_by_remote_ids("endpoint-a", &[second_id.as_str()])
        .unwrap();
    assert_eq!(Some(&metas[0].id), second_alias.get(second_id.as_str()));
    let before = ctx
        .handler
        .db
        .get_list_music(ctx.handler.db.get_all_music_ids().unwrap())
        .unwrap();
    ctx.handler.db.abort_second_remote_metadata_update_for_test().unwrap();
    summary.requested_music_id = requested.clone();
    // Fill previously unknown release data on both entries. A changed known
    // title is retained by independent adoption and would not exercise two writes.
    summary.meta.album = "Must roll back A".into();
    second.meta.album = "Must roll back B".into();
    let error = ctx
        .handler
        .dedup_remote_music_map(
            "endpoint-a",
            &[requested.clone(), second_id.clone()],
            &HashMap::from([(requested, summary), (second_id, second)]),
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("forced second metadata update failure"));
    let after = ctx
        .handler
        .db
        .get_list_music(before.iter().map(|music| music.meta.id.clone()).collect())
        .unwrap();
    assert_eq!(after, before);
    assert!(ctx.emit_rx.try_recv().is_err());
    ctx.cleanup().await;
}
