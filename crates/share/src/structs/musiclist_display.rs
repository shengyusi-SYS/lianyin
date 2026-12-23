use serde::{Deserialize, Serialize};

use crate::structs::{music::CoverHash, music_list::MusicList};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicListDisplayMeta {
    pub music_list: MusicList,
    pub resolved_cover_hash: CoverHash,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structs::{
        emit::{
            FavoriteContentUpdateKind, FavoritedContentUpdatedMsg, MusiclistChangeKind, MusiclistChangedMsg,
            RemoteEndpointContent,
        },
        invoke::{
            FavoritedMusiclistInfo, GetMusiclistReturn, GetRemoteMusiclistDetailReturn, GetRemoteSharedMusiclistsReturn,
        },
        public_musiclist::public_musiclist_display_meta_payload,
        request::{GetSharedMusiclistsMetaResponse, RemoteMusicSnapshot, SharedMusiclistSnapshotResponse},
        sharing::{
            AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState,
            FavoritedSyncMetaDto, SharedContentMode, SharedContentType, SubscriptionState, TrackResolutionSummary,
        },
    };

    fn sample_musiclist() -> MusicList {
        MusicList {
            id: "musiclist-1".to_string(),
            name: "My Musiclist".to_string(),
            cover: "custom-cover".to_string(),
            ..MusicList::default()
        }
    }

    fn sample_display_meta() -> MusicListDisplayMeta {
        MusicListDisplayMeta {
            music_list: sample_musiclist(),
            resolved_cover_hash: "resolved-cover".to_string(),
        }
    }

    #[test]
    fn musiclist_display_meta_roundtrips_with_resolved_cover_hash() {
        let meta = sample_display_meta();

        let json = serde_json::to_string(&meta).unwrap();
        let decoded: MusicListDisplayMeta = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded, meta);
        assert_eq!(decoded.resolved_cover_hash, "resolved-cover");
    }

    #[test]
    fn get_musiclist_return_roundtrips_with_resolved_cover_hash() {
        let payload = GetMusiclistReturn {
            music_list: sample_musiclist(),
            music_ids: Vec::new(),
            resolved_cover_hash: "detail-cover".to_string(),
            can_delete: true,
            can_rename: false,
        };

        let json = serde_json::to_string(&payload).unwrap();
        let decoded: GetMusiclistReturn = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded.resolved_cover_hash, "detail-cover");
        assert!(decoded.can_delete);
        assert!(!decoded.can_rename);
        assert_eq!(decoded.music_list, payload.music_list);
    }

    #[test]
    fn remote_shared_musiclists_payload_roundtrips_with_display_meta_items() {
        let display_meta = sample_display_meta();
        let public_meta = public_musiclist_display_meta_payload(&display_meta);
        let response = GetSharedMusiclistsMetaResponse {
            musiclists: vec![public_meta.clone()],
        };
        let detail = GetRemoteMusiclistDetailReturn {
            music_list: display_meta.music_list.clone(),
            music_ids: Vec::new(),
            resolved_cover_hash: display_meta.resolved_cover_hash.clone(),
            revision_id: "rev-1".to_string(),
        };
        let invoke_payload: GetRemoteSharedMusiclistsReturn = vec![RemoteEndpointContent {
            endpoint_id: "endpoint-a".to_string(),
            display_name: "Endpoint A".to_string(),
            items: Ok(vec![display_meta.clone()]),
        }];

        let response_json = serde_json::to_string(&response).unwrap();
        let decoded_response: GetSharedMusiclistsMetaResponse = serde_json::from_str(&response_json).unwrap();
        let detail_json = serde_json::to_string(&detail).unwrap();
        let decoded_detail: GetRemoteMusiclistDetailReturn = serde_json::from_str(&detail_json).unwrap();
        let invoke_json = serde_json::to_string(&invoke_payload).unwrap();
        let decoded_invoke: GetRemoteSharedMusiclistsReturn = serde_json::from_str(&invoke_json).unwrap();

        assert_eq!(decoded_response.musiclists, vec![public_meta]);
        assert_eq!(decoded_detail.resolved_cover_hash, display_meta.resolved_cover_hash);
        assert_eq!(decoded_detail.revision_id, "rev-1");
        assert_eq!(decoded_invoke[0].items, Ok(vec![display_meta]));
    }

    fn sample_track_resolution() -> TrackResolutionSummary {
        TrackResolutionSummary {
            total_count: 3,
            resolved_count: 2,
            unavailable_count: 1,
        }
    }

    fn sample_sync_meta() -> FavoritedSyncMetaDto {
        FavoritedSyncMetaDto {
            subscription_state: SubscriptionState::Subscribed,
            content_sync_state: ContentSyncState::Synced,
            availability_state: AvailabilityState::Reachable,
            source_state: FavoriteSourceState::Available,
            access_state: FavoriteAccessState::Allowed,
            last_seen_revision_id: Some("rev-1".to_string()),
            last_sync_error: None,
            last_sync_attempt_at: None,
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: Some(sample_track_resolution()),
        }
    }

    fn sample_favorited_source() -> ContentSource {
        ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list-1".to_string(),
            origin_display_name: "Endpoint A".to_string(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: Some("resolved-cover".to_string()),
            last_synced: None,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            subscription_state: SubscriptionState::Subscribed,
            content_sync_state: ContentSyncState::Synced,
            availability_state: AvailabilityState::Reachable,
            source_state: FavoriteSourceState::Available,
            access_state: FavoriteAccessState::Allowed,
            last_seen_revision_id: Some("rev-1".to_string()),
            last_sync_error: None,
            last_sync_attempt_at: None,
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: Some(sample_track_resolution()),
        }
    }

    #[test]
    fn content_source_favorited_sync_meta_roundtrips_and_defaults_old_payloads() {
        let source = sample_favorited_source();

        let json = serde_json::to_string(&source).unwrap();
        let decoded: ContentSource = serde_json::from_str(&json).unwrap();

        assert_eq!(decoded.subscription_state, SubscriptionState::Subscribed);
        assert_eq!(decoded.content_sync_state, ContentSyncState::Synced);
        assert_eq!(decoded.last_seen_revision_id.as_deref(), Some("rev-1"));
        assert_eq!(decoded.last_track_resolution, Some(sample_track_resolution()));

        let legacy_json = r#"{
            "origin_endpoint_id":"endpoint-a",
            "origin_id":"remote-list-1",
            "origin_display_name":"Endpoint A",
            "mode":"Favorited",
            "resolved_cover_hash_snapshot":null,
            "last_synced":null,
            "updated_at":"1970-01-01T00:00:00Z"
        }"#;
        let legacy: ContentSource = serde_json::from_str(legacy_json).unwrap();

        assert_eq!(legacy.subscription_state, SubscriptionState::Subscribed);
        assert_eq!(legacy.content_sync_state, ContentSyncState::Synced);
        assert_eq!(legacy.availability_state, AvailabilityState::Reachable);
        assert_eq!(legacy.source_state, FavoriteSourceState::Available);
        assert_eq!(legacy.access_state, FavoriteAccessState::Allowed);
        assert_eq!(legacy.last_track_resolution, None);
    }

    #[test]
    fn favorite_sync_contract_payloads_roundtrip_with_revision_and_precise_emit() {
        let meta = sample_display_meta();
        let public_meta = public_musiclist_display_meta_payload(&meta);
        let sync_meta = sample_sync_meta();
        let snapshot = SharedMusiclistSnapshotResponse {
            musiclist: public_meta.clone(),
            tracks: vec![RemoteMusicSnapshot {
                origin: None,
                remote_music_id: "music-1".to_string(),
            }],
            resolved_cover_hash: Some(meta.resolved_cover_hash.clone()),
            revision_id: "rev-1".to_string(),
        };
        let favorite = FavoritedMusiclistInfo {
            meta: meta.clone(),
            source: sample_favorited_source(),
            sync_meta: sync_meta.clone(),
        };
        let emit = FavoritedContentUpdatedMsg {
            update_kind: FavoriteContentUpdateKind::SnapshotUpdated,
            content_type: SharedContentType::Musiclist,
            local_musiclist_id: Some("local-list-1".to_string()),
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list-1".to_string(),
            favorite: Some(meta.clone()),
            sync_meta: Some(sync_meta.clone()),
            track_resolution: Some(sample_track_resolution()),
        };
        let changed = MusiclistChangedMsg {
            kind: MusiclistChangeKind::Updated,
            musiclist_id: meta.music_list.id.clone(),
            musiclist: Some(meta),
        };

        let snapshot_json = serde_json::to_string(&snapshot).unwrap();
        let decoded_snapshot: SharedMusiclistSnapshotResponse = serde_json::from_str(&snapshot_json).unwrap();
        let favorite_json = serde_json::to_string(&favorite).unwrap();
        let decoded_favorite: FavoritedMusiclistInfo = serde_json::from_str(&favorite_json).unwrap();
        let emit_json = serde_json::to_string(&emit).unwrap();
        let decoded_emit: FavoritedContentUpdatedMsg = serde_json::from_str(&emit_json).unwrap();
        let changed_json = serde_json::to_string(&changed).unwrap();
        let decoded_changed: MusiclistChangedMsg = serde_json::from_str(&changed_json).unwrap();

        assert_eq!(decoded_snapshot.revision_id, "rev-1");
        assert_eq!(decoded_snapshot.tracks[0].remote_music_id, "music-1");
        assert_eq!(decoded_favorite.sync_meta, sync_meta);
        assert_eq!(decoded_emit.update_kind, FavoriteContentUpdateKind::SnapshotUpdated);
        assert_eq!(decoded_emit.origin_id, "remote-list-1");
        assert_eq!(decoded_changed.kind, MusiclistChangeKind::Updated);
    }

    #[test]
    fn sync_meta_helper_ignores_cloned_sources() {
        let mut cloned = sample_favorited_source();
        cloned.mode = SharedContentMode::Cloned;

        assert_eq!(FavoritedSyncMetaDto::from_source(&cloned), None);
        assert_eq!(
            FavoritedSyncMetaDto::from_source(&sample_favorited_source()),
            Some(sample_sync_meta())
        );
    }
}
