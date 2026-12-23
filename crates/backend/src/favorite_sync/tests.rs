use crate::{
    db::{
        AppDb,
        sqlite_store::{FavoritedMusiclistSnapshotInput, GuardedFavoriteSnapshotPersist},
    },
    emit_sender::EmitSender,
    favorite_sync::revision_store::{MusiclistRevisionStatus, MusiclistRevisionStore},
};
use chrono::Utc;
use lianyin_share::structs::{
    emit::{FavoriteContentUpdateKind, FavoritedContentUpdatedMsg},
    music::MusicId,
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    sharing::{
        AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState,
        FavoriteSyncCheckOutcome, SharedContentMode, SharedContentType, SubscriptionState, SyncErrorKind,
        TrackResolutionSummary,
    },
};
use std::sync::Arc;
use tokio::sync::mpsc::unbounded_channel;

fn test_db() -> (AppDb, tempfile::TempDir) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(temp_dir.path()).unwrap();
    (db, temp_dir)
}

fn music_id(seed: u128) -> MusicId {
    uuid::Uuid::from_u128(seed).to_string().try_into().unwrap()
}

fn source_collection(id: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: format!("list-{id}"),
        cover: String::new(),
        source_type: SourceType::Explicit,
        shared: true,
        ..Default::default()
    }
}

fn favorited_source_with_revision(revision_id: &str) -> ContentSource {
    ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list-a".to_string(),
        origin_display_name: "Endpoint A".to_string(),
        mode: SharedContentMode::Favorited,
        last_seen_revision_id: Some(revision_id.to_string()),
        ..Default::default()
    }
}

fn stale_failure_source() -> ContentSource {
    let mut source = favorited_source_with_revision("rev-a");
    source.availability_state = AvailabilityState::SourceOffline;
    source.source_state = FavoriteSourceState::SourceDeleted;
    source.access_state = FavoriteAccessState::AccessRevoked;
    source.content_sync_state = ContentSyncState::SyncFailed;
    source.last_sync_error = Some(SyncErrorKind::TransportFailed { retryable: true });
    source
}

fn favorited_snapshot_input(
    musiclist_id: &str,
    source: ContentSource,
    music_ids: Vec<MusicId>,
) -> FavoritedMusiclistSnapshotInput {
    let musiclist = MusicList {
        id: musiclist_id.to_string(),
        kind: ListKind::Collection,
        name: format!("snapshot-{musiclist_id}"),
        source_type: SourceType::Explicit,
        source_mode: Some("Favorited".to_string()),
        source_data: Some(source),
        shared: false,
        music_count: music_ids.len() as i64,
        ..Default::default()
    };

    FavoritedMusiclistSnapshotInput {
        musiclist,
        tracks: music_ids.into_iter().map(|id| (id, None)).collect(),
    }
}

fn complete_track_resolution(total_count: usize) -> TrackResolutionSummary {
    TrackResolutionSummary {
        total_count,
        resolved_count: total_count,
        unavailable_count: 0,
    }
}

#[test]
fn revision_check_available_preserves_existing_retry_marker_until_snapshot_finishes() {
    let now = Utc::now();
    let retry_marker = crate::favorite_sync::runner::future_retry_marker_for_test(now);
    let mut source = stale_failure_source();
    source.next_auto_sync_after = Some(retry_marker);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::Reachable(
            lianyin_share::structs::sharing::FavoriteRemoteContentStatus::Available {
                revision_id: "rev-b".to_string(),
            },
        ),
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::Reachable);
    assert_eq!(updated.source_state, FavoriteSourceState::Available);
    assert_eq!(updated.access_state, FavoriteAccessState::Allowed);
    assert_eq!(updated.last_sync_error, None);
    assert_eq!(updated.next_auto_sync_after, Some(retry_marker));
}

#[test]
fn retryable_failure_sets_attempt_error_and_retry_without_success() {
    let now = Utc::now();
    let mut source = favorited_source_with_revision("rev-a");
    source.last_successful_sync_at = Some(chrono::DateTime::UNIX_EPOCH);

    let updated = crate::favorite_sync::runner::apply_retryable_failure_for_test(
        source,
        SyncErrorKind::SourceOffline,
        now,
        crate::favorite_sync::runner::future_retry_marker_for_test(now),
    )
    .expect("retry marker later than attempt time is accepted");

    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(updated.last_sync_attempt_at, Some(now));
    assert_eq!(updated.last_successful_sync_at, Some(chrono::DateTime::UNIX_EPOCH));
    assert_eq!(updated.last_sync_error, Some(SyncErrorKind::SourceOffline));
    assert!(updated.next_auto_sync_after.is_some_and(|retry| retry > now));
}

#[test]
fn terminal_failure_clears_stale_retry_and_does_not_replace_seen_revision() {
    let now = Utc::now();
    let mut source = favorited_source_with_revision("rev-old");
    source.next_auto_sync_after = Some(crate::favorite_sync::runner::future_retry_marker_for_test(now));

    let updated = crate::favorite_sync::runner::apply_terminal_access_failure_for_test(
        source,
        FavoriteAccessState::PermissionDenied,
        SyncErrorKind::PermissionDenied,
        now,
    );

    assert_eq!(updated.access_state, FavoriteAccessState::PermissionDenied);
    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(updated.last_seen_revision_id.as_deref(), Some("rev-old"));
    assert_eq!(updated.last_sync_attempt_at, Some(now));
    assert_eq!(updated.last_successful_sync_at, None);
    assert_eq!(updated.next_auto_sync_after, None);
}

#[test]
fn musiclist_revision_store_refreshes_and_reuses_source_revision() {
    let (db, _temp_dir) = test_db();
    let list = source_collection("shared-list");
    let initial_ids = vec![music_id(1), music_id(2)];

    db.create_music_list_tx(&list, &initial_ids).unwrap();

    let first = db.refresh_revision(&list.id).unwrap();
    let second = db.current_revision(&list.id).unwrap();

    let MusiclistRevisionStatus::Available(first) = first else {
        panic!("expected available revision");
    };
    let MusiclistRevisionStatus::Available(second) = second else {
        panic!("expected available revision");
    };
    assert_eq!(first.revision_id, second.revision_id);

    let mut renamed = list.clone();
    renamed.name = "renamed".to_string();
    db.update_music_list(&renamed).unwrap();
    let refreshed = db.refresh_revision(&list.id).unwrap();
    let MusiclistRevisionStatus::Available(refreshed) = refreshed else {
        panic!("expected available revision");
    };
    assert_ne!(first.revision_id, refreshed.revision_id);
}

#[test]
fn musiclist_revision_changes_for_sort_but_not_private_note() {
    let (db, _temp_dir) = test_db();
    let mut list = source_collection("shared-description-note-list");
    list.description = "public description".to_string();
    list.note = "private note".to_string();
    list.sort_by = SortField::SortOrder;
    list.sort_order = SortOrder::Asc;
    db.create_music_list_tx(&list, &[music_id(1), music_id(2)]).unwrap();

    let MusiclistRevisionStatus::Available(initial) = db.refresh_revision(&list.id).unwrap() else {
        panic!("expected available revision");
    };

    let mut note_changed = list.clone();
    note_changed.note = "private note changed".to_string();
    db.update_music_list(&note_changed).unwrap();
    let MusiclistRevisionStatus::Available(after_note) = db.refresh_revision(&list.id).unwrap() else {
        panic!("expected available revision");
    };
    assert_eq!(initial.revision_id, after_note.revision_id);

    db.update_music_list_user_edit(&list.id, |current| {
        Ok(MusicList {
            sort_by: SortField::Title,
            ..current.clone()
        })
    })
    .unwrap();
    let atomic_sort_by = db.get_musiclist_revision(&list.id).unwrap().unwrap();
    let MusiclistRevisionStatus::Available(after_sort_by) = db.refresh_revision(&list.id).unwrap() else {
        panic!("expected available revision");
    };
    assert_ne!(initial.revision_id, after_sort_by.revision_id);
    assert_eq!(atomic_sort_by.revision_id, after_sort_by.revision_id);
    assert_eq!(atomic_sort_by.digest, after_sort_by.digest);

    db.update_music_list_user_edit(&list.id, |current| {
        Ok(MusicList {
            sort_order: SortOrder::Desc,
            ..current.clone()
        })
    })
    .unwrap();
    let atomic_sort_order = db.get_musiclist_revision(&list.id).unwrap().unwrap();
    let MusiclistRevisionStatus::Available(after_sort_order) = db.refresh_revision(&list.id).unwrap() else {
        panic!("expected available revision");
    };
    assert_ne!(after_sort_by.revision_id, after_sort_order.revision_id);
    assert_eq!(atomic_sort_order.revision_id, after_sort_order.revision_id);
    assert_eq!(atomic_sort_order.digest, after_sort_order.digest);
}

#[test]
fn derived_or_unshared_musiclists_do_not_create_source_revisions() {
    let (db, _temp_dir) = test_db();

    let mut unshared = source_collection("unshared-list");
    unshared.shared = false;
    db.create_music_list_tx(&unshared, &[music_id(1)]).unwrap();
    assert_eq!(
        db.refresh_revision(&unshared.id).unwrap(),
        MusiclistRevisionStatus::NotShareable
    );
    assert!(db.get_musiclist_revision(&unshared.id).unwrap().is_none());

    let mut derived = source_collection("favorited-list");
    derived.source_mode = Some("Favorited".to_string());
    derived.source_data = Some(ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list-a".to_string(),
        origin_display_name: "Endpoint A".to_string(),
        mode: SharedContentMode::Favorited,
        ..Default::default()
    });
    db.create_music_list_tx(&derived, &[music_id(2)]).unwrap();
    assert_eq!(
        db.refresh_revision(&derived.id).unwrap(),
        MusiclistRevisionStatus::NotShareable
    );
    assert!(db.get_musiclist_revision(&derived.id).unwrap().is_none());
}

#[test]
fn favorite_sync_check_outcome_permission_denied_resets_stale_source_state() {
    let now = Utc::now();
    let source = stale_failure_source();

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::PermissionDenied,
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::Reachable);
    assert_eq!(updated.source_state, FavoriteSourceState::Available);
    assert_eq!(updated.access_state, FavoriteAccessState::PermissionDenied);
    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(updated.last_sync_error, Some(SyncErrorKind::PermissionDenied));
    assert_eq!(updated.last_sync_attempt_at, Some(now));
}

#[test]
fn favorite_sync_check_outcome_access_revoked_resets_stale_source_state() {
    let now = Utc::now();
    let mut source = stale_failure_source();
    source.access_state = FavoriteAccessState::PermissionDenied;
    source.last_sync_error = Some(SyncErrorKind::PermissionDenied);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::AccessRevoked,
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::Reachable);
    assert_eq!(updated.source_state, FavoriteSourceState::Available);
    assert_eq!(updated.access_state, FavoriteAccessState::AccessRevoked);
    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(updated.last_sync_error, Some(SyncErrorKind::AccessRevoked));
    assert_eq!(updated.last_sync_attempt_at, Some(now));
}

#[test]
fn favorite_sync_check_outcome_deleted_resets_stale_access_state() {
    let now = Utc::now();
    let mut source = stale_failure_source();
    source.access_state = FavoriteAccessState::PermissionDenied;
    source.last_sync_error = Some(SyncErrorKind::PermissionDenied);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::Reachable(lianyin_share::structs::sharing::FavoriteRemoteContentStatus::Deleted),
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::Reachable);
    assert_eq!(updated.source_state, FavoriteSourceState::SourceDeleted);
    assert_eq!(updated.access_state, FavoriteAccessState::Allowed);
    assert_eq!(updated.content_sync_state, ContentSyncState::Dirty);
    assert_eq!(updated.last_sync_attempt_at, Some(now));
}

#[test]
fn transport_failed_preserves_previous_snapshot_and_sets_retryable_error() {
    let now = Utc::now();
    let retry_marker = now + chrono::Duration::days(1);
    let mut source = stale_failure_source();
    source.access_state = FavoriteAccessState::PermissionDenied;
    source.source_state = FavoriteSourceState::SourceDeleted;
    source.last_sync_error = Some(SyncErrorKind::PermissionDenied);
    source.next_auto_sync_after = Some(retry_marker);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::TransportFailed { retryable: true },
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::SourceOffline);
    assert_eq!(updated.source_state, FavoriteSourceState::SourceDeleted);
    assert_eq!(updated.access_state, FavoriteAccessState::PermissionDenied);
    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(
        updated.last_sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: true })
    );
    assert_eq!(updated.last_sync_attempt_at, Some(now));
    assert_ne!(updated.next_auto_sync_after, Some(retry_marker));
    assert!(updated.next_auto_sync_after.is_some_and(|retry| retry > now));
}

#[test]
fn source_offline_preserves_previous_snapshot_and_sets_retryable_error() {
    let now = Utc::now();
    let retry_marker = now + chrono::Duration::days(1);
    let mut source = stale_failure_source();
    source.access_state = FavoriteAccessState::PermissionDenied;
    source.source_state = FavoriteSourceState::SourceDeleted;
    source.last_sync_error = Some(SyncErrorKind::PermissionDenied);
    source.next_auto_sync_after = Some(retry_marker);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::SourceOffline,
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::SourceOffline);
    assert_eq!(updated.source_state, FavoriteSourceState::SourceDeleted);
    assert_eq!(updated.access_state, FavoriteAccessState::PermissionDenied);
    assert_eq!(updated.content_sync_state, ContentSyncState::SyncFailed);
    assert_eq!(updated.last_sync_error, Some(SyncErrorKind::SourceOffline));
    assert_eq!(updated.last_sync_attempt_at, Some(now));
    assert_ne!(updated.next_auto_sync_after, Some(retry_marker));
    assert!(updated.next_auto_sync_after.is_some_and(|retry| retry > now));
}

#[test]
fn non_retryable_transport_failure_clears_stale_retry_after() {
    let now = Utc::now();
    let retry_marker = now + chrono::Duration::days(1);
    let mut source = favorited_source_with_revision("rev-a");
    source.next_auto_sync_after = Some(retry_marker);

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::TransportFailed { retryable: false },
        now,
    );

    assert_eq!(updated.availability_state, AvailabilityState::SourceOffline);
    assert_eq!(
        updated.last_sync_error,
        Some(SyncErrorKind::TransportFailed { retryable: false })
    );
    assert_eq!(updated.next_auto_sync_after, None);
}

#[test]
fn revision_check_not_shared_or_deleted_preserves_local_shell() {
    let now = Utc::now();
    for (outcome, expected_source_state) in [
        (
            FavoriteSyncCheckOutcome::Reachable(
                lianyin_share::structs::sharing::FavoriteRemoteContentStatus::NotShared,
            ),
            FavoriteSourceState::NotShared,
        ),
        (
            FavoriteSyncCheckOutcome::Reachable(lianyin_share::structs::sharing::FavoriteRemoteContentStatus::Deleted),
            FavoriteSourceState::SourceDeleted,
        ),
    ] {
        let retry_marker = now + chrono::Duration::days(1);
        let mut source = favorited_source_with_revision("rev-old");
        source.last_successful_sync_at = Some(chrono::DateTime::UNIX_EPOCH);
        source.next_auto_sync_after = Some(retry_marker);

        let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(source, outcome, now);

        assert_eq!(updated.availability_state, AvailabilityState::Reachable);
        assert_eq!(updated.source_state, expected_source_state);
        assert_eq!(updated.access_state, FavoriteAccessState::Allowed);
        assert_eq!(updated.content_sync_state, ContentSyncState::Dirty);
        assert_eq!(updated.last_seen_revision_id.as_deref(), Some("rev-old"));
        assert_eq!(updated.last_successful_sync_at, Some(chrono::DateTime::UNIX_EPOCH));
        assert_eq!(updated.next_auto_sync_after, None);
    }
}

#[test]
fn permission_or_source_terminal_state_clears_stale_retry_after() {
    let now = Utc::now();
    let mut source = favorited_source_with_revision("rev-a");
    source.next_auto_sync_after = Some(crate::favorite_sync::runner::future_retry_marker_for_test(now));

    let updated = crate::favorite_sync::runner::apply_revision_check_outcome_for_test(
        source,
        FavoriteSyncCheckOutcome::Reachable(lianyin_share::structs::sharing::FavoriteRemoteContentStatus::NotShared),
        now,
    );

    assert_eq!(updated.next_auto_sync_after, None);
}

#[tokio::test]
async fn db_failure_returns_error_and_does_not_emit_success() {
    let (emit_tx, mut emit_rx) = unbounded_channel();
    let emit_sender = Arc::new(EmitSender { emt_tx: emit_tx });
    let persist = GuardedFavoriteSnapshotPersist {
        input: favorited_snapshot_input(
            "favorite-db-failure",
            favorited_source_with_revision("rev-a"),
            Vec::new(),
        ),
        attempt_baseline_source: favorited_source_with_revision("rev-a"),
    };

    let result = crate::favorite_sync::persist::persist_then_emit_favorited_content_update_for_test(
        |_persist| anyhow::bail!("scripted db failure"),
        &emit_sender,
        persist,
        |_persisted_source| FavoritedContentUpdatedMsg {
            update_kind: FavoriteContentUpdateKind::SnapshotUpdated,
            content_type: SharedContentType::Musiclist,
            local_musiclist_id: Some("favorite-db-failure".to_string()),
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list-a".to_string(),
            favorite: None,
            sync_meta: None,
            track_resolution: None,
        },
    )
    .await;

    assert!(result.is_err());
    assert!(emit_rx.try_recv().is_err());
}

#[test]
fn old_snapshot_success_does_not_clear_newer_dirty_mark() {
    let (db, _temp_dir) = test_db();
    let musiclist_id = "favorite-newer-dirty-guard";
    let attempt_started_at = Utc::now();
    let mut current = favorited_source_with_revision("rev-old");
    current.subscription_state = SubscriptionState::Subscribed;
    current.content_sync_state = ContentSyncState::Dirty;
    current.source_state = FavoriteSourceState::SourceDeleted;
    current.updated_at = attempt_started_at - chrono::Duration::seconds(1);
    current.last_successful_sync_at = Some(chrono::DateTime::UNIX_EPOCH);
    let mut baseline = current.clone();
    baseline.content_sync_state = ContentSyncState::Synced;
    baseline.source_state = FavoriteSourceState::Available;
    let current_musiclist = favorited_snapshot_input(musiclist_id, current.clone(), Vec::new()).musiclist;
    db.create_music_list(&current_musiclist).unwrap();

    let mut incoming_success = favorited_source_with_revision("rev-new");
    incoming_success.subscription_state = SubscriptionState::Subscribed;
    incoming_success.content_sync_state = ContentSyncState::Synced;
    incoming_success.source_state = FavoriteSourceState::Available;
    incoming_success.updated_at = attempt_started_at;
    incoming_success.last_successful_sync_at = Some(attempt_started_at);
    incoming_success.last_track_resolution = Some(complete_track_resolution(1));
    let replacement_ids = vec![music_id(42)];

    let persisted_source = db
        .replace_favorited_musiclist_snapshot_guarded_tx(&GuardedFavoriteSnapshotPersist {
            input: favorited_snapshot_input(musiclist_id, incoming_success, replacement_ids.clone()),
            attempt_baseline_source: baseline,
        })
        .unwrap();

    assert_eq!(persisted_source.content_sync_state, ContentSyncState::Dirty);
    assert_eq!(persisted_source.source_state, FavoriteSourceState::SourceDeleted);
    assert_eq!(persisted_source.last_successful_sync_at, None);
    assert_eq!(persisted_source.updated_at, current.updated_at);
    let stored = db.get_music_list(musiclist_id).unwrap().unwrap();
    assert_eq!(stored.source_data.as_ref(), Some(&persisted_source));
    assert_eq!(db.get_list_music_ids(musiclist_id).unwrap(), replacement_ids);
}
