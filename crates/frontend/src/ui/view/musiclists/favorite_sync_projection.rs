use lianyin_share::structs::sharing::{ContentSyncState, TrackResolutionSummary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FavoriteContentSyncProjection {
    Status {
        message_key: &'static str,
    },
    Partial {
        message_key: &'static str,
        resolved_count: usize,
        total_count: usize,
    },
}

pub(crate) fn track_resolution_is_complete(summary: &TrackResolutionSummary) -> bool {
    summary.resolved_count == summary.total_count && summary.unavailable_count == 0
}

pub(crate) fn favorite_content_sync_projection(
    content_sync_state: &ContentSyncState,
    last_track_resolution: Option<&TrackResolutionSummary>,
) -> FavoriteContentSyncProjection {
    if let Some(summary) = last_track_resolution.filter(|summary| !track_resolution_is_complete(summary)) {
        return FavoriteContentSyncProjection::Partial {
            message_key: "musiclist-sync-state-partial",
            resolved_count: summary.resolved_count,
            total_count: summary.total_count,
        };
    }

    let message_key = match content_sync_state {
        ContentSyncState::Synced => "musiclist-sync-state-synced",
        ContentSyncState::Dirty => "musiclist-sync-state-dirty",
        ContentSyncState::SyncFailed => "musiclist-sync-state-failed",
    };
    FavoriteContentSyncProjection::Status { message_key }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::sharing::{
        AvailabilityState, ContentSyncState, FavoriteAccessState, FavoritedSyncMetaDto, TrackResolutionSummary,
    };

    use super::{FavoriteContentSyncProjection, favorite_content_sync_projection};

    fn resolution(total_count: usize, resolved_count: usize, unavailable_count: usize) -> TrackResolutionSummary {
        TrackResolutionSummary {
            total_count,
            resolved_count,
            unavailable_count,
        }
    }

    #[test]
    fn content_sync_projection_uses_content_truth_not_source_availability() {
        let offline_but_synced = FavoritedSyncMetaDto {
            availability_state: AvailabilityState::SourceOffline,
            content_sync_state: ContentSyncState::Synced,
            ..FavoritedSyncMetaDto::default()
        };
        let revoked_and_failed = FavoritedSyncMetaDto {
            access_state: FavoriteAccessState::AccessRevoked,
            content_sync_state: ContentSyncState::SyncFailed,
            ..FavoritedSyncMetaDto::default()
        };
        let synced_but_partial = FavoritedSyncMetaDto {
            content_sync_state: ContentSyncState::Synced,
            last_track_resolution: Some(resolution(4, 2, 1)),
            ..FavoritedSyncMetaDto::default()
        };

        assert_eq!(
            favorite_content_sync_projection(
                &offline_but_synced.content_sync_state,
                offline_but_synced.last_track_resolution.as_ref(),
            ),
            FavoriteContentSyncProjection::Status {
                message_key: "musiclist-sync-state-synced",
            }
        );
        assert_eq!(
            favorite_content_sync_projection(
                &revoked_and_failed.content_sync_state,
                revoked_and_failed.last_track_resolution.as_ref(),
            ),
            FavoriteContentSyncProjection::Status {
                message_key: "musiclist-sync-state-failed",
            }
        );
        assert_eq!(
            favorite_content_sync_projection(
                &synced_but_partial.content_sync_state,
                synced_but_partial.last_track_resolution.as_ref(),
            ),
            FavoriteContentSyncProjection::Partial {
                message_key: "musiclist-sync-state-partial",
                resolved_count: 2,
                total_count: 4,
            }
        );
    }

    #[test]
    fn partial_track_resolution_overrides_synced_label_with_counts() {
        assert_eq!(
            favorite_content_sync_projection(&ContentSyncState::Synced, Some(&resolution(8, 5, 0))),
            FavoriteContentSyncProjection::Partial {
                message_key: "musiclist-sync-state-partial",
                resolved_count: 5,
                total_count: 8,
            }
        );
    }
}
