use crate::{favorite_sync::persist::persist_then_emit_favorited_content_update, handler::Handler};
use anyhow::Result;
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdateTarget, CatalogUpdateView},
    emit::{FavoriteContentUpdateKind, FavoritedContentUpdatedMsg},
    music_list::MusicList,
    sharing::{
        AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteRemoteContentStatus,
        FavoriteSourceState, FavoriteSyncCheckOutcome, FavoritedSyncMetaDto, SharedContentType, SyncErrorKind,
    },
};
use tracing::warn;

pub(super) enum RevisionCheckDecision {
    Continue { revision_id: String },
    Finish,
}

fn update_source(db_musiclist: &mut MusicList, source: ContentSource) {
    db_musiclist.source_mode = Some("Favorited".to_string());
    db_musiclist.source_data = Some(source);
}

fn clear_success_dimensions(source: &mut ContentSource) {
    mark_reachable_available_allowed(source);
    source.last_sync_error = None;
    source.next_auto_sync_after = None;
}

fn mark_reachable_available_allowed(source: &mut ContentSource) {
    source.availability_state = AvailabilityState::Reachable;
    source.source_state = FavoriteSourceState::Available;
    source.access_state = FavoriteAccessState::Allowed;
}

#[derive(Clone, Copy)]
struct SyncAttemptContext {
    now: chrono::DateTime<chrono::Utc>,
    retry_after_marker: chrono::DateTime<chrono::Utc>,
}

impl SyncAttemptContext {
    fn new(now: chrono::DateTime<chrono::Utc>, retry_after_marker: chrono::DateTime<chrono::Utc>) -> Result<Self> {
        if retry_after_marker <= now {
            anyhow::bail!("favorite sync retry marker must be later than attempt time");
        }
        Ok(Self {
            now,
            retry_after_marker,
        })
    }
}

fn set_retry_after(
    source: &mut ContentSource,
    retry_after: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    if retry_after <= now {
        anyhow::bail!("favorite sync retry marker must be later than attempt time");
    }
    source.next_auto_sync_after = Some(retry_after);
    Ok(())
}

fn apply_retryable_failure(
    source: &mut ContentSource,
    error: SyncErrorKind,
    now: chrono::DateTime<chrono::Utc>,
    retry_after: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let context = SyncAttemptContext::new(now, retry_after)?;
    source.content_sync_state = ContentSyncState::SyncFailed;
    source.last_sync_error = Some(error);
    source.last_sync_attempt_at = Some(context.now);
    set_retry_after(source, context.retry_after_marker, context.now)
}

fn strictly_future_retry_marker(now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    // This is a persistence marker only: it proves "not immediately retryable"
    // without defining a production retry backoff policy.
    now + chrono::Duration::nanoseconds(1)
}

fn apply_terminal_failure(source: &mut ContentSource, error: SyncErrorKind, now: chrono::DateTime<chrono::Utc>) {
    source.content_sync_state = ContentSyncState::SyncFailed;
    source.last_sync_error = Some(error);
    source.last_sync_attempt_at = Some(now);
    source.next_auto_sync_after = None;
}

fn apply_terminal_access_failure(
    source: &mut ContentSource,
    access_state: FavoriteAccessState,
    error: SyncErrorKind,
    now: chrono::DateTime<chrono::Utc>,
) {
    source.availability_state = AvailabilityState::Reachable;
    source.source_state = FavoriteSourceState::Available;
    source.access_state = access_state;
    apply_terminal_failure(source, error, now);
}

pub(super) fn apply_revision_check_outcome(
    source: &mut ContentSource,
    outcome: FavoriteSyncCheckOutcome,
    now: chrono::DateTime<chrono::Utc>,
) -> RevisionCheckDecision {
    match outcome {
        FavoriteSyncCheckOutcome::Reachable(FavoriteRemoteContentStatus::Available { revision_id }) => {
            mark_reachable_available_allowed(source);
            source.last_sync_error = None;
            RevisionCheckDecision::Continue { revision_id }
        }
        FavoriteSyncCheckOutcome::Reachable(FavoriteRemoteContentStatus::NotShared) => {
            clear_success_dimensions(source);
            source.source_state = FavoriteSourceState::NotShared;
            source.content_sync_state = ContentSyncState::Dirty;
            source.last_sync_attempt_at = Some(now);
            RevisionCheckDecision::Finish
        }
        FavoriteSyncCheckOutcome::Reachable(FavoriteRemoteContentStatus::Deleted) => {
            clear_success_dimensions(source);
            source.source_state = FavoriteSourceState::SourceDeleted;
            source.content_sync_state = ContentSyncState::Dirty;
            source.last_sync_attempt_at = Some(now);
            RevisionCheckDecision::Finish
        }
        FavoriteSyncCheckOutcome::PermissionDenied => {
            apply_terminal_access_failure(
                source,
                FavoriteAccessState::PermissionDenied,
                SyncErrorKind::PermissionDenied,
                now,
            );
            RevisionCheckDecision::Finish
        }
        FavoriteSyncCheckOutcome::AccessRevoked => {
            apply_terminal_access_failure(
                source,
                FavoriteAccessState::AccessRevoked,
                SyncErrorKind::AccessRevoked,
                now,
            );
            RevisionCheckDecision::Finish
        }
        FavoriteSyncCheckOutcome::SourceOffline => {
            source.availability_state = AvailabilityState::SourceOffline;
            if let Err(error) = apply_retryable_failure(
                source,
                SyncErrorKind::SourceOffline,
                now,
                strictly_future_retry_marker(now),
            ) {
                warn!(error = %error, "failed to apply favorite sync source-offline retry marker");
                apply_terminal_failure(source, SyncErrorKind::SourceOffline, now);
            }
            RevisionCheckDecision::Finish
        }
        FavoriteSyncCheckOutcome::TransportFailed { retryable } => {
            source.availability_state = AvailabilityState::SourceOffline;
            let error_kind = SyncErrorKind::TransportFailed { retryable };
            if retryable {
                if let Err(error) = apply_retryable_failure(source, error_kind, now, strictly_future_retry_marker(now))
                {
                    warn!(error = %error, "failed to apply favorite sync transport retry marker");
                    apply_terminal_failure(source, SyncErrorKind::TransportFailed { retryable: false }, now);
                }
            } else {
                apply_terminal_failure(source, error_kind, now);
            }
            RevisionCheckDecision::Finish
        }
    }
}

#[cfg(test)]
pub(crate) fn apply_revision_check_outcome_for_test(
    mut source: ContentSource,
    outcome: FavoriteSyncCheckOutcome,
    now: chrono::DateTime<chrono::Utc>,
) -> ContentSource {
    let _ = apply_revision_check_outcome(&mut source, outcome, now);
    source
}

#[cfg(test)]
pub(crate) fn apply_retryable_failure_for_test(
    mut source: ContentSource,
    error: SyncErrorKind,
    now: chrono::DateTime<chrono::Utc>,
    retry_after: chrono::DateTime<chrono::Utc>,
) -> Result<ContentSource> {
    apply_retryable_failure(&mut source, error, now, retry_after)?;
    Ok(source)
}

#[cfg(test)]
pub(crate) fn apply_terminal_access_failure_for_test(
    mut source: ContentSource,
    access_state: FavoriteAccessState,
    error: SyncErrorKind,
    now: chrono::DateTime<chrono::Utc>,
) -> ContentSource {
    apply_terminal_access_failure(&mut source, access_state, error, now);
    source
}

#[cfg(test)]
pub(crate) fn future_retry_marker_for_test(now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    strictly_future_retry_marker(now)
}

impl Handler {
    pub(crate) async fn run_manual_favorite_sync(&self, musiclist_id: &str) -> Result<CatalogUpdateView> {
        self.start_catalog_update_internal(
            CatalogUpdateTarget::Musiclist(musiclist_id.to_string()),
            uuid::Uuid::now_v7().to_string(),
            false,
        )
    }

    pub(in crate::favorite_sync) async fn persist_and_emit_favorite_sync_meta_changed(
        &self,
        musiclist: &mut MusicList,
        source: ContentSource,
        attempt_baseline_source: &ContentSource,
    ) -> Result<ContentSource> {
        update_source(musiclist, source);
        let emitted_musiclist = musiclist.clone();
        let persisted_source = persist_then_emit_favorited_content_update(
            |(musiclist, attempt_baseline_source): (MusicList, ContentSource)| {
                self.db
                    .update_favorited_musiclist_source_guarded(&musiclist, &attempt_baseline_source)
            },
            &self.emit_sender,
            (emitted_musiclist.clone(), attempt_baseline_source.clone()),
            |persisted_source| {
                let mut emitted_musiclist = emitted_musiclist.clone();
                update_source(&mut emitted_musiclist, persisted_source.clone());
                Self::favorite_sync_meta_changed_msg(&emitted_musiclist, persisted_source)
            },
        )
        .await?;
        update_source(musiclist, persisted_source.clone());
        Ok(persisted_source)
    }

    fn favorite_sync_meta_changed_msg(musiclist: &MusicList, source: &ContentSource) -> FavoritedContentUpdatedMsg {
        FavoritedContentUpdatedMsg {
            update_kind: FavoriteContentUpdateKind::SyncMetaChanged,
            content_type: SharedContentType::Musiclist,
            local_musiclist_id: Some(musiclist.id.clone()),
            origin_endpoint_id: source.origin_endpoint_id.clone(),
            origin_id: source.origin_id.clone(),
            favorite: None,
            sync_meta: FavoritedSyncMetaDto::from_source(source),
            track_resolution: source.last_track_resolution.clone(),
        }
    }
}

#[cfg(not(feature = "local-preview"))]
include!("private/recovery.rs");
