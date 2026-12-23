//! Local builds never construct an endpoint. Shared player and catalog paths
//! still accept an optional endpoint and use their existing offline branches.
//! Keep just their typed calls here, with no transport implementation.
use std::{
    collections::HashSet,
    convert::Infallible,
    sync::{Arc, Weak},
};

use crate::{
    endpoint_client::{CoverResponse, DeviceSessionReleaseError, DeviceSessionRequestError},
    music_player::types::{EndpointRecoveryGeneration, RemotePermissionAuthorityStamp, RemoteRelationResumeAttempt},
};
use anyhow::Result;
use iroh::EndpointId;
use iroh_h3_client::ConnectionSnapshot;
use lianyin_share::structs::{
    DiscoveredClientInfos,
    identity::LocalIdentityInfo,
    invoke::{EnsureInputCoverInvoke, EnsureZoneEntryCoverInvoke, GetZoneEntryLyricsInvoke, GetZoneQueueWindowInvoke},
    lyrics::MusicLyrics,
    music::{MusicId, MusicListEntryId},
    player_state::{RemoteZoneDeviceRelation, ZoneId},
    query::{AlbumDetailPayload, ArtistDetailPayload, GetAlbumTracksQuery, GetArtistTracksQuery},
    request::*,
    sharing::{SharedContentType, SharingNotification},
    zone_control::*,
};

#[path = "request_kind.rs"]
mod request_kind;
pub(crate) use request_kind::RequestKind;

// The private uninhabited field rules out constructing a runtime, including
// from inside the crate. Reaching these methods requires a live runtime.
pub struct EndpointServer {
    unavailable: Infallible,
    pub client_infos: DiscoveredClientInfos,
    pub endpoint: iroh::Endpoint,
    pub(crate) transport: iroh_h3_client::IrohH3Transport,
    pub(crate) network_cancel: tokio_util::sync::CancellationToken,
}

#[derive(Clone)]
pub(crate) struct EndpointRequestApi {
    runtime: Arc<EndpointServer>,
}

#[derive(Clone, Debug)]
pub enum CommittedPeerProductClient {}

#[derive(Clone, Debug)]
pub(crate) struct DeviceSessionReleaseCapability(Arc<Infallible>);

impl DeviceSessionReleaseCapability {
    pub(crate) fn new(api: EndpointRequestApi, _: EndpointId) -> Self {
        match api.runtime.unavailable {}
    }

    pub(crate) async fn release(&self, _: &str) -> Result<(), DeviceSessionReleaseError> {
        match *self.0 {}
    }
}

macro_rules! offline_calls {
    ($($method:ident($($arg:ty),*) $(-> $reply:ty)?;)*) => {
        $(pub(crate) async fn $method(&self $(, _: $arg)*) $(-> $reply)? {
            self.unavailable()
        })*
    }
}

impl EndpointServer {
    fn unavailable(&self) -> ! {
        match self.unavailable {}
    }
    pub(crate) fn request_api(self: &Arc<Self>) -> EndpointRequestApi {
        EndpointRequestApi { runtime: self.clone() }
    }
    pub(crate) fn zone_observation_handler_ready(&self) -> bool {
        match self.unavailable {}
    }
    pub(crate) fn set_handler(&self, _: Weak<crate::handler::Handler>) {
        match self.unavailable {}
    }
    pub(crate) fn notify_committed_snapshot_ready(&self) -> bool {
        match self.unavailable {}
    }
    #[cfg(test)]
    pub(crate) fn owner_epoch(&self) -> u64 {
        self.unavailable()
    }
    pub(crate) fn id(&self) -> EndpointId {
        match self.unavailable {}
    }
    pub(crate) fn publish_discovery_identity(&self, _: &LocalIdentityInfo) -> Result<()> {
        match self.unavailable {}
    }
    pub(crate) fn schedule_endpoint_recovery_wake_for_generation(&self, _: EndpointId, _: EndpointRecoveryGeneration) {
        match self.unavailable {}
    }
    pub(crate) fn schedule_endpoint_recovery_wake(&self, _: EndpointId) {
        match self.unavailable {}
    }
    pub(crate) fn schedule_endpoint_revalidation(&self, _: EndpointId) {
        match self.unavailable {}
    }
    pub(crate) fn schedule_catalog_transport_work(&self, _: EndpointId) {
        match self.unavailable {}
    }
    pub(crate) fn schedule_catalog_failure_check(&self, _: EndpointId) {
        match self.unavailable {}
    }
    pub(crate) fn is_peer_connected(&self, _: EndpointId) -> bool {
        match self.unavailable {}
    }
    pub(crate) fn connected_peers(&self) -> HashSet<EndpointId> {
        match self.unavailable {}
    }
    pub(crate) fn current_setup_failure(&self, _: &ConnectionSnapshot) -> bool {
        match self.unavailable {}
    }
    offline_calls! {
        queue_saved_network_input(uuid::Uuid, String) -> Option<anyhow::Result<Arc<crate::music_player::audio_input::live::LiveInput>>>;
        refresh_zone_catalog_metadata(ZoneTarget, EndpointId, Vec<MusicId>) -> Result<()>;
        prepare_zone_output_recovery(RemoteRelationResumeAttempt) -> Result<Option<(RemoteZoneDeviceRelation, ZoneDeviceJoinContext)>>;
        settle_zone_output_recovery(ZoneTarget, uuid::Uuid, bool) -> Result<()>;
        settle_attached_zone_output_recovery(ZoneId, String) -> Result<()>;
        broadcast_visible_devices_changed(DevicesChangedNotificationReason);
        try_broadcast_visible_devices_changed(DevicesChangedNotificationReason) -> Result<Vec<(EndpointId, anyhow::Error)>>;
        recover_endpoint_owner_epoch(EndpointId, EndpointRecoveryGeneration, RemotePermissionAuthorityStamp, u64) -> bool;
        refresh_remote_hardware_permission_projection(EndpointId, &crate::music_player::MusicPlayerController) -> Result<RemotePermissionAuthorityStamp>;
        current_remote_permission_authority_stamp(EndpointId) -> Option<RemotePermissionAuthorityStamp>;
        shutdown_catalog_transport_work();
        catalog_source_is_reachable(&str) -> bool;
    }
}

impl EndpointRequestApi {
    fn unavailable(&self) -> ! {
        match self.runtime.unavailable {}
    }
    offline_calls! {
        zone_music_metadata_events(EndpointId, Vec<MusicId>) -> Result<futures_util::stream::BoxStream<'static, Result<()>>>;
        zone_queues(ZoneTarget) -> Result<ZoneQueues>;
        zone_queue_window(GetZoneQueueWindowInvoke) -> Result<ZoneQueueWindow>;
        zone_queue_content(ZoneQueueContentRequest) -> Result<ZoneQueueContent>;
        zone_entry_lyrics(GetZoneEntryLyricsInvoke) -> Result<ZoneEntryLyrics>;
        input_cover(EnsureInputCoverInvoke) -> Result<Vec<u8>>;
        zone_entry_cover(EnsureZoneEntryCoverInvoke) -> Result<Vec<u8>>;
        zone_events(ZoneTarget, Option<String>, Vec<MusicListEntryId>, bool) -> Result<futures_util::stream::BoxStream<'static, Result<ZoneSharedUpdate>>>;
        zone_playback_snapshot(ZoneTarget) -> Result<ZoneSharedSnapshot>;
        zone_playback_snapshot_in_scope(ZoneTarget, Option<String>, Vec<MusicListEntryId>) -> Result<ZoneSharedSnapshot>;
        list_audio_sources(&str) -> Result<Vec<lianyin_share::structs::audio_input::PublishedAudioSource>>;
        ping_endpoint(EndpointId) -> Result<PingResponse>;
        get_musiclist_detail(&str, &str) -> Result<GetMusiclistDetailResponse>;
        batch_check_musiclist_revisions_background(&str, BatchCheckMusiclistRevisionRequest) -> Result<BatchCheckMusiclistRevisionResponse>;
        batch_check_musiclist_revisions_manual(&str, BatchCheckMusiclistRevisionRequest) -> Result<BatchCheckMusiclistRevisionResponse>;
        get_shared_musiclist_snapshot_background(&str, SharedMusiclistSnapshotRequest) -> Result<SharedMusiclistSnapshotResponse>;
        get_shared_musiclist_snapshot_manual(&str, SharedMusiclistSnapshotRequest) -> Result<SharedMusiclistSnapshotResponse>;
        get_library_musics(&str, GetLibraryMusicsRequest) -> Result<GetLibraryMusicsResponse>;
        get_catalog_library_page(&str, GetLibraryMusicsRequest, RequestKind) -> Result<GetLibraryMusicsResponse>;
        get_catalog_library_children(&str, String, RequestKind) -> Result<GetLibraryResponse>;
        search_musics(&str, SearchMusicsRequest) -> Result<SearchMusicsResponse>;
        catalog_album(&str, GetAlbumTracksQuery) -> Result<AlbumDetailPayload>;
        catalog_artist(&str, GetArtistTracksQuery) -> Result<ArtistDetailPayload>;
        search_albums(&str, SearchAlbumsRequest) -> Result<SearchAlbumsResponse>;
        search_artists(&str, SearchArtistsRequest) -> Result<SearchArtistsResponse>;
        get_musics_by_ids(&str, Vec<MusicId>) -> Result<Vec<SharedMusicSummary>>;
        get_catalog_metadata_by_ids(&str, Vec<MusicId>, RequestKind) -> Result<Vec<SharedMusicSummary>>;
        get_music_lyrics(&str, MusicId) -> Result<MusicLyrics>;
        subscribe_content(&str, SharedContentType, &str) -> Result<()>;
        unsubscribe_content(&str, SharedContentType, &str) -> Result<()>;
        get_cover(&str, String) -> Result<Vec<u8>>;
        get_auxiliary_cover(&str, MusicId, String) -> Result<Option<Vec<u8>>>;
        get_remote_song_cover(&str, MusicId, String) -> Result<CoverResponse>;
        notify_claim_request_resolution(EndpointId, ClaimRequestResolutionNotification) -> Result<()>;
        notify_identity_changed(&str, IdentityChangedNotification) -> Result<()>;
        notify_sharing_update(&str, SharingNotification) -> Result<()>;
        scrape_and_return(&str, Vec<MusicId>) -> Result<ScrapeAndReturnResponse>;
        request_device_session(&str, DeviceSessionRequest) -> Result<DeviceSessionResponse, DeviceSessionRequestError>;
        release_device_session(&str, &str) -> Result<(), DeviceSessionReleaseError>;
    }
}
