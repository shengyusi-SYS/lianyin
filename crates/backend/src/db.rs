mod acquired;
pub(crate) mod json_store;
pub(crate) mod read_leases;
mod resource_cleanup;
pub mod sqlite_store;
use lianyin_share::structs::music::{CatalogTrackRef, TrackSelection};
pub use sqlite_store::CatalogRange;
pub(crate) mod queue_source;
mod zone_clients;
mod zone_queue;
mod zone_workspace;
pub(crate) use acquired::{AcquiredFileFacts, CopyPurpose, FileOrigin, RootRetention};
pub(crate) use sqlite_store::external_source::ExternalResource;
pub(crate) use sqlite_store::{
    AcquiredMusicResourceInput, ResourceHashTask, ResourceMetadataTask, ResourcePublicationCompensation,
};
pub(crate) use zone_queue::{QueueContentSnapshot, QueueEditSubmission, ZoneQueueSourceMusic};
pub(crate) use zone_workspace::WorkspaceEditSubmission;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use tracing::info;

use json_store::{CommercialAuthorizationUpdate, FactoryResetIntent, FactoryResetMarker, JsonStore};
use lianyin_share::structs::{
    self,
    catalog_metadata::{
        CatalogMetadata, CatalogMetadataDifference, CatalogUpdateCounts, CatalogUpdateDecision, CatalogUpdateTarget,
        CatalogUpdateView, MetadataGroup,
    },
    commercial_authorization::{
        AccountStatusV2, COMMERCIAL_AUTHORIZATION_STATE_VERSION, CommercialAuthorizationProjectionV2,
        CommercialAuthorizationReplaceOutcome, CommercialAuthorizationState, CommercialCredentialStatusUpdate,
        CommercialCredentialStatusUpdateOutcome, CommercialDeviceBinding, CommercialPlatformSession,
        CommercialPlatformSessionUpdateOutcome, CredentialStatus, EffectiveRightsV2, SpaceDeviceStatusV2,
        StickyCredentialTerminal, StoredCommercialCredential,
    },
    identity::{
        GrantEpochError, LocalIdentity, PeerProfile, RelationshipConvergenceOperation, RuntimeCleanupIntent,
        RuntimeCleanupStatus,
    },
    invoke::{
        CompleteSourceDescriptor, FactoryResetMode, GetMusicLikeStateReturn, GetMusiclistEntriesReturn,
        GetPlaylistTrackIndexReturn, GetPlaylistTracksReturn, MusicFileDetail, MusicFileDetailTarget, ParentFilter,
        SetMusicLikedReturn,
    },
    library::{Library, LibraryId},
    music::{self, Music, MusicId, MusicListEntryId, MusicMeta},
    music_list::{ListKind, MusicList, MusicListId, SourceType},
    musiclist_display::MusicListDisplayMeta,
    network_policy::NetworkPolicy,
    permission::Permissions,
    player_state::{
        AudioQuality, CleanupGeneration, DeviceConfigPersist, DeviceId, LocalShareIntent, PlayerConfig,
        QueuePlaybackState, RemoteZoneDeviceRelation, VolumeMode, ZoneConfig, ZoneId,
    },
    playlist_order::{PlaylistMoveTarget, QueueWorkingOrderMeta, WorkingBaseKind, WorkingOrderOrigin},
    query::{AlbumSortField, ArtistSortField, MusicCursor, PaginatedAlbums, PaginatedArtists, PaginatedMusics},
    request::SharedMusicSummary,
    resource::{
        CatalogEntryOrigin, FileContentKey, ResourceContentConfirmation, ResourceFileVersion, ResourceInstanceId,
        ResourceObservation, ResourceReadCandidate, ResourceSourceBasis,
    },
    settings::{BackendSettings, FrontendSettings},
    sharing::{ContentSource, RemoteSource, SharingSettings},
};
use lianyin_share::structs::{
    invoke::PlaylistTrackEntry,
    zone_control::{ZoneEntryMetadata, ZoneQueueReadVersion, ZoneQueueRef, ZoneTarget},
};
use sqlite_store::{
    FavoritedMusiclistSnapshotInput, GuardedFavoriteSnapshotPersist, MusicLyricsRow, MusiclistRevisionRecord,
    SqliteStore,
};

use crate::music_player::types::{
    AuthorityCommitResult, CommittedAuthorityBundle, CommittedZoneSyncSnapshot, ZoneAuthorityCommitResult,
    ZoneOwnerCommitResult,
};
use crate::playlist_file::PlaylistImportCandidate;

use crate::favorite_sync::revision_store::MusiclistRevisionStatus;
use lianyin_share::structs::music_list::{SortField, SortOrder};

const ALBUM_ARTIST_EXACT_FILTER_KEY: &str = "album_artist_exact";

pub(crate) fn album_queue_source_filter(
    album_name: &str,
    album_artist: Option<&str>,
    sort: serde_json::Value,
) -> serde_json::Value {
    let mut filter = serde_json::json!({
        "album": album_name,
        "album_artist": album_artist.unwrap_or_default(),
        "sort": sort,
    });
    if album_artist.is_some_and(str::is_empty) {
        filter[ALBUM_ARTIST_EXACT_FILTER_KEY] = serde_json::Value::Bool(true);
    }
    filter
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeCleanupClaimSnapshot {
    pub status: RuntimeCleanupStatus,
    pub attempts: u32,
    pub next_attempt_after_ms: i64,
}

#[derive(Debug)]
pub(crate) struct SetMusicLikedDbResult {
    pub(crate) outcome: SetMusicLikedReturn,
    pub(crate) publication_meta: Option<MusicListDisplayMeta>,
}

#[derive(Debug)]
pub(crate) struct MusiclistUserEditCommit {
    pub(crate) public_fields_changed: bool,
    pub(crate) musiclist: MusicList,
}

#[derive(Debug)]
pub(crate) struct MusiclistEntryMutationCommit {
    pub(crate) changed: bool,
    pub(crate) publication_meta: Option<MusicListDisplayMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RemoveLibraryStoreOutcome {
    NotFound,
    RootBusy,
    Removed(RemoveLibraryCommit),
}

/// Bounded move evidence. Raw filesystem inspection has no storage handle.
#[derive(PartialEq, Eq)]
struct LocalResourceMoveCandidate {
    instance: structs::resource::ResourceInstanceId,
    music_id: MusicId,
    path: String,
    basis: String,
    library: Option<String>,
    revision: i64,
    size: i64,
    modified_ns: Option<i64>,
    availability: String,
}

pub(crate) struct LocalResourceMoveSnapshot {
    root: String,
    candidates: String,
    rows: Vec<LocalResourceMoveCandidate>,
}

pub(crate) struct ObservedLocalResourceMove {
    snapshot: LocalResourceMoveSnapshot,
    missing: HashSet<structs::resource::ResourceInstanceId>,
    current: bool,
}

pub(crate) struct LocalResourceMoveProbe {
    observed: ObservedLocalResourceMove,
    old_paths: Vec<usize>,
}

#[derive(Clone, Copy)]
pub(crate) enum MissingScanDepth {
    Direct,
    Nested,
    Recursive,
}

pub(crate) struct ObservedAudioFile {
    pub music_id: MusicId,
    pub observation: ResourceObservation,
    pub content_key: Option<FileContentKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MusicScanIndexEntry {
    pub(crate) size: u64,
    pub(crate) music_id: String,
    pub(crate) last_modified: u64,
    pub(crate) library_id: Option<String>,
    pub(crate) observation: ResourceObservation,
}

/// One page snapshots database observations and guards unregistered paths before stat.
#[derive(Default)]
pub(crate) struct MusicScanPage {
    pub(crate) existing: HashMap<String, MusicScanIndexEntry>,
    pub(crate) new_paths: HashMap<String, ScanPathGuard>,
}

type ScanPathGuardIndex = HashMap<String, Weak<ScanPathGuardState>>;

/// A short-lived claim on one path; only SQLite-barrier checks authorize writes.
#[derive(Clone, Debug)]
pub(crate) struct ScanPathGuard {
    state: Arc<ScanPathGuardState>,
}

#[derive(Debug)]
struct ScanPathGuardState {
    path: String,
    valid: AtomicBool,
    index: Weak<Mutex<ScanPathGuardIndex>>,
}

impl ScanPathGuard {
    // Called only while the store's SQLite connection barrier is held.
    fn permits(&self, path: &str) -> bool {
        self.state.path == path && self.state.valid.load(Ordering::Acquire)
    }
}

impl Drop for ScanPathGuardState {
    fn drop(&mut self) {
        if let Some(index) = self.index.upgrade() {
            let mut index = index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if index
                .get(&self.path)
                .is_some_and(|guard| std::ptr::eq(guard.as_ptr(), self))
            {
                index.remove(&self.path);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct RemoveLibraryCommit {
    pub(crate) deleted_library_ids: Vec<String>,
    pub(crate) subscriber_notifications: Vec<RemovedLibraryPublication>,
    pub(crate) upstream_subscriptions: Vec<RemovedLibrarySubscription>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemovedLibrarySubscription {
    pub(crate) endpoint_id: String,
    pub(crate) library_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemovedLibraryPublication {
    pub(crate) library_id: String,
    pub(crate) subscriber_endpoint_ids: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LibrarySubscribeError {
    #[error("library_not_subscribable")]
    NotSubscribable,
    #[error("library_subscribe_storage_failed: {0}")]
    Storage(String),
}

#[derive(Clone, Debug)]
pub struct PeerPermissionCommit {
    pub peer: PeerProfile,
    pub effective_permissions_changed: bool,
    pub cleanup_intents: Vec<RuntimeCleanupIntent>,
}

#[derive(Clone, Debug)]
pub struct NetworkPolicyPermissionCommit {
    pub previous_policy: NetworkPolicy,
    pub peers: Vec<PeerProfile>,
    pub peer_epoch_commits: Vec<PeerPermissionCommit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceAdmissionAuthoritySnapshot {
    pub(crate) effective_outbound_permissions: Permissions,
    pub(crate) effective_remote_permissions: Option<Permissions>,
    pub(crate) grant_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalRemoteMemberDeleteOutcome {
    Deleted,
    AlreadyAbsent,
    Conflict,
}

pub struct PeerPermissionMutationTarget<'a> {
    endpoint_id: &'a str,
    peer: Option<&'a mut PeerProfile>,
    upsert: Option<PeerProfile>,
    network_policy: &'a NetworkPolicy,
}

impl<'a> PeerPermissionMutationTarget<'a> {
    fn new(endpoint_id: &'a str, peer: Option<&'a mut PeerProfile>, network_policy: &'a NetworkPolicy) -> Self {
        Self {
            endpoint_id,
            peer,
            upsert: None,
            network_policy,
        }
    }

    pub fn network_policy(&self) -> &NetworkPolicy {
        self.network_policy
    }

    pub fn peer(&self) -> Option<&PeerProfile> {
        self.peer.as_deref().or(self.upsert.as_ref())
    }

    pub fn peer_mut(&mut self) -> Option<&mut PeerProfile> {
        match self.peer.as_deref_mut() {
            Some(peer) => Some(peer),
            None => self.upsert.as_mut(),
        }
    }

    pub fn upsert(&mut self, peer: PeerProfile) -> Result<()> {
        if self.peer.is_some() {
            anyhow::bail!("peer already exists: {}", self.endpoint_id);
        }
        if peer.public_key.to_string() != self.endpoint_id {
            anyhow::bail!("upsert peer does not match target: {}", self.endpoint_id);
        }
        self.upsert = Some(peer);
        Ok(())
    }

    fn into_upsert(self) -> Option<PeerProfile> {
        self.upsert
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelationshipEpochError {
    #[error("relationship epoch exhausted")]
    Exhausted,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PeerPermissionMutationError {
    #[error("peer not found: {0}")]
    NotFound(String),
    #[error(transparent)]
    GrantEpoch(#[from] GrantEpochError),
    #[error(transparent)]
    RelationshipEpoch(#[from] RelationshipEpochError),
    #[error("peer permission mutation failed: {0}")]
    Mutation(String),
    #[error("peer permission storage failed: {0}")]
    Storage(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRestoreBootstrap {
    pub remotely_admissible_device_ids: Vec<DeviceId>,
    pub fence_required_device_ids: Vec<DeviceId>,
    pub revoking_devices: Vec<(DeviceId, CleanupGeneration)>,
    pub quarantined_device_ids: Vec<DeviceId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerDeviceRestoreMutation {
    ObserveRevision {
        observed_share_revision: u64,
    },
    SetAutoRestore {
        expected_share_revision: u64,
        allow_auto_restore: bool,
    },
    FinalizeAutoRestoreFence {
        expected_share_revision: u64,
    },
    ForcePrivate {
        expected_share_revision: u64,
    },
    ClearRuntimeCleanup {
        cleanup_generation: CleanupGeneration,
    },
}

#[derive(Clone, Debug)]
pub struct OwnerDeviceRestoreCommit {
    pub config: DeviceConfigPersist,
    pub bootstrap: OwnerRestoreBootstrap,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeviceRestoreStoreError {
    #[error("owner device restore config not found")]
    NotFound,
    #[error("owner device restore revision conflict: expected {expected}, current {current}")]
    RevisionConflict { expected: u64, current: u64 },
    #[error("owner device restore config is quarantined")]
    Quarantined,
    #[error("owner device restore transition is not currently allowed")]
    TransitionBlocked,
    #[error("owner device cleanup generation conflict")]
    CleanupGenerationConflict,
    #[error("owner device restore storage failed: {0}")]
    Storage(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum LocalDeviceConfigMutation {
    SetRequireZoneMembership(bool),
    SetAllowProviderJoinZone(bool),
    SetDelayMs(f32),
    SetVolumeMode(VolumeMode),
    SetEnabled(bool),
    SetNickname(Option<String>),
    SetSelectedQuality(Option<AudioQuality>),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LocalDeviceShareMutationError {
    #[error("local device cannot be shared while runtime cleanup is pending")]
    CleanupPending,
    #[error("quarantined local device cannot be shared")]
    Quarantined,
    #[error("local device share persistence failed: {0}")]
    Storage(String),
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceConfigFileError {
    #[error("failed to parse device config file {path}")]
    MalformedJson {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("device config file {path} must contain a JSON array")]
    NonArray { path: PathBuf },
}

impl RuntimeCleanupClaimSnapshot {
    pub(crate) fn from_intent(intent: &RuntimeCleanupIntent) -> Self {
        Self {
            status: intent.status,
            attempts: intent.attempts,
            next_attempt_after_ms: intent.next_attempt_after_ms,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueMoveWriteAuthority {
    DefaultBaseline,
    SortedBaseline,
    WorkingOrderOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MusiclistDeletePolicy {
    Allowed,
    DefaultProtected,
    FavoritedRequiresUnfavorite,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeletedLocalMusiclist {
    pub musiclist: MusicList,
    pub subscriber_endpoint_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoveQueueEntryOutcome {
    QueueDeleted,
    QueueUpdated { remaining_count: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MusiclistSubscribeError {
    #[error("musiclist_not_subscribable")]
    NotSubscribable,
    #[error("musiclist_subscribe_storage_failed: {0}")]
    Storage(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MusiclistPublicationMutationError {
    #[error("musiclist_not_public")]
    NotPublic,
}

pub(crate) fn musiclist_delete_policy(musiclist: &MusicList, default_musiclist_id: &str) -> MusiclistDeletePolicy {
    if musiclist.id == default_musiclist_id {
        return MusiclistDeletePolicy::DefaultProtected;
    }
    if musiclist.source_mode.as_deref() == Some("Favorited")
        || musiclist
            .source_data
            .as_ref()
            .is_some_and(|source| source.mode == lianyin_share::structs::sharing::SharedContentMode::Favorited)
    {
        return MusiclistDeletePolicy::FavoritedRequiresUnfavorite;
    }
    if musiclist.kind == ListKind::Collection
        && musiclist.is_visible
        && musiclist.source_type == SourceType::Explicit
        && musiclist.source_mode.is_none()
        && musiclist.source_data.is_none()
    {
        MusiclistDeletePolicy::Allowed
    } else {
        MusiclistDeletePolicy::Unsupported
    }
}

pub static APP_DB: Mutex<Option<AppDb>> = Mutex::new(None);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootScrapeStatsSnapshot {
    pub root_library_id: String,
    pub total_count: u64,
    pub direct_count: u64,
    pub completed_count: u64,
    pub failed_count: u64,
    pub unfinished_count: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CommittedControlPlaneBaseline {
    pub zone_configs: Vec<ZoneConfig>,
    pub authority_bundle: Option<CommittedAuthorityBundle>,
    pub zone_sync_snapshots: HashMap<structs::player_state::ZoneId, CommittedZoneSyncSnapshot>,
}

#[derive(Debug, Clone)]
pub(crate) struct RequestedResolvedMusicScopeEntry {
    pub requested_music_id: MusicId,
    pub requested_music: Music,
    pub resolved_music: Music,
}

#[derive(Debug, Clone)]
pub(crate) struct PublicExactMusicScopeEntry {
    pub requested_music_id: MusicId,
    #[cfg(test)]
    pub requested_music: Music,
    pub resolved_music: Music,
    pub catalog_metadata: CatalogMetadata,
    pub known_empty_groups: Vec<MetadataGroup>,
    pub is_direct_public_shared_musiclist_member: bool,
    pub is_inside_public_shared_library_scope: bool,
}

/// One validated remote music slot ready for localization.
///
/// The caller owns completeness/partial-result policy. AppDb only persists the
/// already-bound requested/resolved pair atomically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMusicLocalizationInput {
    pub requested_music_id: MusicId,
    pub resolved_music_id: MusicId,
    pub meta: MusicMeta,
}

pub(crate) struct IncomingCatalogTrack {
    pub slot: usize,
    pub position: Option<i64>,
    pub meta: MusicMeta,
}

/// Ordered local identities committed for a remote localization batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteMusicLocalizationResult {
    /// Identity-bearing stale slots retain their mapping and require a source reread.
    pub stale_requested_ids: Vec<MusicId>,
    pub local_music_ids: Vec<MusicId>,
    /// Original members admitted by each input slot in this transaction only.
    pub(crate) admitted: Vec<(usize, i64)>,
    /// Committed local summaries affected by metadata or exact identity changes.
    pub updated_metas: Vec<MusicMeta>,
    pub identity_redirects: Vec<lianyin_share::structs::resource::MusicIdentityRedirect>,
}

#[derive(Debug, thiserror::Error)]
#[error("catalog source relationship changed")]
pub(crate) struct CatalogSourceChanged;

pub(crate) struct ScanPageCommit {
    pub observed: bool,
    pub changed_libraries: BTreeSet<String>,
}

#[derive(Clone, Default)]
pub(crate) struct CatalogLibraryInventory {
    pub music_ids: HashSet<MusicId>,
    // Session-local row IDs of subscription links, never persisted or published.
    pub position_links: HashSet<i64>,
}

pub(crate) struct CatalogPageCommit {
    pub position_links: Vec<i64>,
    pub library_members_changed: bool,
    pub localization: RemoteMusicLocalizationResult,
    pub differences: Vec<CatalogMetadataDifference>,
}

#[derive(Default)]
pub(crate) struct CatalogReviewCommit {
    pub redirects: Vec<lianyin_share::structs::resource::MusicIdentityRedirect>,
    pub differences: Vec<CatalogMetadataDifference>,
    pub updated_metas: Vec<MusicMeta>,
    pub counts: CatalogUpdateCounts,
    pub stale: bool,
}

#[derive(Clone)]
pub struct AppDb {
    json: JsonStore,
    sqlite: SqliteStore,
    complete_copy_sender: crate::resource_publication::PublicationSender,
    pub(crate) playback_files: crate::music_player::file_range::PlaybackFiles,
    metadata_publication_revision: Arc<AtomicU64>,
    metadata_publication_epoch: uuid::Uuid,
}

/// Read-only playback scope. No host grouping is serialized.
pub(crate) struct PlaybackPosition {
    pub member: i64,
    pub originals: Vec<PlaybackFile>,
}

pub(crate) struct PlaybackFile {
    pub music_id: MusicId,
    pub basis: structs::resource::ResourceSourceBasis,
    pub can_match: bool,
    pub key: Option<structs::resource::FileContentKey>,
    pub derivation: structs::resource::FileDerivation,
}

fn merge_music_resource_candidates(
    mut candidates: Vec<ResourceReadCandidate>,
    external: Vec<ResourceReadCandidate>,
) -> Vec<ResourceReadCandidate> {
    let before_peer = candidates
        .iter()
        .position(|candidate| {
            matches!(
                candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::PeerMusic { .. }
            )
        })
        .unwrap_or(candidates.len());
    candidates.splice(before_peer..before_peer, external);
    candidates
}

fn parse_canonical_revision(value: &str) -> Result<u64> {
    let revision = value
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("commercial authorization revision is not an integer"))?;
    if revision.to_string() != value {
        anyhow::bail!("commercial authorization revision is not canonical");
    }
    Ok(revision)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CommercialProjectionReconciliationError {
    #[error("commercial authorization projection is invalid")]
    InvalidProjection,
    #[error("commercial authorization local state is invalid")]
    LocalState,
}

pub(crate) fn reconcile_commercial_credential_with_projection(
    state: &mut CommercialAuthorizationState,
    projection: &CommercialAuthorizationProjectionV2,
) -> std::result::Result<(), CommercialProjectionReconciliationError> {
    if state
        .binding
        .as_ref()
        .is_some_and(|binding| binding.account_ref != projection.account.account_ref)
    {
        return Err(CommercialProjectionReconciliationError::LocalState);
    }
    let Some(credential) = state.credential.as_mut() else {
        return Ok(());
    };
    let mut matching_view = None;
    for view in projection.credentials.iter().filter(|view| {
        view.credential_id == credential.credential_id
            && view.space_device_id == credential.space_device_id
            && view.authority_ref == credential.authority_ref
    }) {
        let generation = parse_canonical_revision(&view.association_generation)
            .map_err(|_| CommercialProjectionReconciliationError::InvalidProjection)?;
        if generation == credential.association.generation {
            matching_view = Some(view);
            break;
        }
    }
    let Some(view) = matching_view else {
        if state.sticky_credential_terminal.is_some() {
            return Err(CommercialProjectionReconciliationError::LocalState);
        }
        state.binding = None;
        state.credential = None;
        return Ok(());
    };
    if view.status == CredentialStatus::Issuing {
        return Err(CommercialProjectionReconciliationError::InvalidProjection);
    }
    let incoming_revision = parse_canonical_revision(&view.authority_rev)
        .map_err(|_| CommercialProjectionReconciliationError::InvalidProjection)?;
    let current_revision = parse_canonical_revision(&credential.status_authority_revision)
        .map_err(|_| CommercialProjectionReconciliationError::LocalState)?;
    if incoming_revision < current_revision {
        return Ok(());
    }
    if incoming_revision == current_revision {
        if view.status != credential.status {
            return Err(CommercialProjectionReconciliationError::InvalidProjection);
        }
        return Ok(());
    }
    if credential.status.is_terminal() && !view.status.is_terminal() {
        return Err(CommercialProjectionReconciliationError::LocalState);
    }
    credential.status = view.status;
    credential.status_authority_revision = view.authority_rev.clone();
    if view.status.is_terminal() {
        state.sticky_credential_terminal = Some(StickyCredentialTerminal {
            jti: credential.jti.clone(),
            authority_ref: credential.authority_ref.clone(),
            authority_revision: credential.status_authority_revision.clone(),
            device_pk: credential.device_pk,
            association: credential.association,
            status: credential.status,
        });
    }
    Ok(())
}

fn commercial_projection_revision(state: &CommercialAuthorizationState) -> Result<u64> {
    let projection = state
        .projection
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("commercial authorization projection is missing"))?;
    parse_canonical_revision(&projection.authorization_projection_revision)
}

fn validate_commercial_authorization_state(
    state: &CommercialAuthorizationState,
    current_device_pk: [u8; 32],
) -> Result<()> {
    if state.version != COMMERCIAL_AUTHORIZATION_STATE_VERSION {
        anyhow::bail!("commercial authorization state version is unsupported");
    }
    if let Some(session) = state.platform_session.as_ref() {
        if session.account_ref.is_empty()
            || parse_canonical_revision(&session.session_generation)? == 0
            || session.access_token.is_empty()
        {
            anyhow::bail!("commercial platform session is invalid");
        }
    }
    if state.projection.is_some() && state.platform_session.is_none() {
        anyhow::bail!("commercial account projection requires its platform session");
    }
    if let Some(session) = state.platform_session.as_ref() {
        if state
            .binding
            .as_ref()
            .is_some_and(|binding| binding.account_ref != session.account_ref)
            || (state.projection.is_none() && state.binding.is_none())
        {
            anyhow::bail!("commercial session without a projection requires its same-account device binding");
        }
    }
    if let Some(projection) = state.projection.as_ref() {
        parse_canonical_revision(&projection.authorization_projection_revision)?;
        let session = state
            .platform_session
            .as_ref()
            .expect("session/projection lifecycle checked above");
        if projection.account.account_ref.is_empty()
            || projection.account.account_ref != session.account_ref
            || projection.account.session_generation != session.session_generation
        {
            anyhow::bail!("commercial account projection does not match its platform session");
        }
        if state
            .binding
            .as_ref()
            .is_some_and(|binding| binding.account_ref != projection.account.account_ref)
        {
            anyhow::bail!("commercial authorization binding does not match its account projection");
        }
    }
    if (state.binding.is_some() != state.credential.is_some())
        || (state.credential.is_none() && state.sticky_credential_terminal.is_some())
    {
        anyhow::bail!("commercial device binding, credential, and terminal fence are inconsistent");
    }
    if let Some(binding) = state.binding.as_ref() {
        if binding.account_ref.is_empty()
            || binding.device_pk != current_device_pk
            || binding.association.generation == 0
        {
            anyhow::bail!("commercial authorization binding does not match the current account and device");
        }
    }
    if let Some(credential) = state.credential.as_ref() {
        let binding = state
            .binding
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("commercial credential is missing its device binding"))?;
        validate_stored_credential(credential, binding.device_pk)?;
        if credential.device_pk != binding.device_pk || credential.association != binding.association {
            anyhow::bail!("commercial credential does not match its device association");
        }
        if state.projection.is_some() {
            validate_credential_against_projection(state, credential)?;
        }
    }
    if let Some(terminal) = state.sticky_credential_terminal.as_ref() {
        validate_sticky_terminal(terminal, current_device_pk)?;
    }
    if let Some(credential) = state.credential.as_ref() {
        if credential.status.is_terminal() {
            let terminal = state
                .sticky_credential_terminal
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("terminal credential is missing its sticky fence"))?;
            if !terminal_matches_credential(terminal, credential)
                || terminal.status != credential.status
                || terminal.authority_revision != credential.status_authority_revision
            {
                anyhow::bail!("terminal credential does not match its sticky fence");
            }
        } else if state
            .sticky_credential_terminal
            .as_ref()
            .is_some_and(|terminal| terminal_matches_credential(terminal, credential))
        {
            anyhow::bail!("sticky terminal credential cannot be active");
        }
    }
    Ok(())
}

fn validate_stored_credential(credential: &StoredCommercialCredential, current_device_pk: [u8; 32]) -> Result<()> {
    if credential.compact_jws.is_empty()
        || credential.credential_id.is_empty()
        || credential.jti.is_empty()
        || credential.space_device_id.is_empty()
        || credential.authority_ref.is_empty()
        || credential.device_pk != current_device_pk
        || credential.association.generation == 0
        || credential.status == CredentialStatus::Issuing
    {
        anyhow::bail!("commercial credential is invalid");
    }
    parse_canonical_revision(&credential.authority_revision)?;
    parse_canonical_revision(&credential.status_authority_revision)?;
    Ok(())
}

fn validate_credential_against_projection(
    state: &CommercialAuthorizationState,
    credential: &StoredCommercialCredential,
) -> Result<()> {
    let projection = state
        .projection
        .as_ref()
        .expect("caller checked commercial authorization projection");
    if projection.account.status != AccountStatusV2::Active {
        anyhow::bail!("commercial credential requires an active account projection");
    }
    let view = projection
        .credentials
        .iter()
        .find(|view| view.credential_id == credential.credential_id)
        .ok_or_else(|| anyhow::anyhow!("commercial credential is missing from its projection"))?;
    let view_generation = parse_canonical_revision(&view.association_generation)?;
    let view_authority_revision = parse_canonical_revision(&view.authority_rev)?;
    let claim_authority_revision = parse_canonical_revision(&credential.authority_revision)?;
    let status_authority_revision = parse_canonical_revision(&credential.status_authority_revision)?;
    if view.space_device_id != credential.space_device_id
        || view.authority_ref != credential.authority_ref
        || view_generation != credential.association.generation
        || claim_authority_revision > view_authority_revision
        || view_authority_revision > status_authority_revision
    {
        anyhow::bail!("commercial credential projection binding is inconsistent");
    }
    if view_authority_revision == status_authority_revision && view.status != credential.status {
        anyhow::bail!("commercial credential status disagrees with its current projection");
    }
    if view_authority_revision < status_authority_revision {
        let trusted_terminal = credential.status.is_terminal()
            && state
                .sticky_credential_terminal
                .as_ref()
                .is_some_and(|terminal| terminal_matches_credential(terminal, credential));
        let trusted_active = credential.status == CredentialStatus::Active && view.status == CredentialStatus::Active;
        if !trusted_terminal && !trusted_active {
            anyhow::bail!("commercial credential has an untrusted status overlay");
        }
    }

    let device = projection
        .devices
        .iter()
        .find(|device| device.space_device_id == credential.space_device_id)
        .ok_or_else(|| anyhow::anyhow!("commercial credential device is missing from its projection"))?;
    if parse_canonical_revision(&device.association_generation)? != credential.association.generation {
        anyhow::bail!("commercial credential device generation is inconsistent");
    }
    if credential.status == CredentialStatus::Active {
        if device.status != SpaceDeviceStatusV2::Active
            || !effective_rights_match_credential(&projection.effective_rights, credential)
        {
            anyhow::bail!("active commercial credential is not supported by its projection");
        }
    }
    Ok(())
}

fn effective_rights_match_credential(
    effective_rights: &EffectiveRightsV2,
    credential: &StoredCommercialCredential,
) -> bool {
    match effective_rights {
        EffectiveRightsV2::Founder { rights_id, .. } | EffectiveRightsV2::Trial { rights_id, .. } => {
            rights_id == &credential.rights_id
        }
        EffectiveRightsV2::None { .. } => false,
    }
}

fn validate_sticky_terminal(terminal: &StickyCredentialTerminal, current_device_pk: [u8; 32]) -> Result<()> {
    if terminal.jti.is_empty()
        || terminal.authority_ref.is_empty()
        || terminal.device_pk != current_device_pk
        || terminal.association.generation == 0
        || !terminal.status.is_terminal()
    {
        anyhow::bail!("commercial sticky credential terminal is invalid");
    }
    parse_canonical_revision(&terminal.authority_revision)?;
    Ok(())
}

fn terminal_matches_credential(terminal: &StickyCredentialTerminal, credential: &StoredCommercialCredential) -> bool {
    terminal.jti == credential.jti
        && terminal.authority_ref == credential.authority_ref
        && terminal.device_pk == credential.device_pk
        && terminal.association == credential.association
}

fn commercial_state_device_pk(state: &CommercialAuthorizationState) -> Option<[u8; 32]> {
    state
        .binding
        .as_ref()
        .map(|binding| binding.device_pk)
        .or_else(|| state.credential.as_ref().map(|credential| credential.device_pk))
        .or_else(|| {
            state
                .sticky_credential_terminal
                .as_ref()
                .map(|terminal| terminal.device_pk)
        })
}

impl AppDb {
    /// Namespace for this AppDb publication clock; cloning preserves the epoch.
    pub(crate) fn metadata_publication_epoch(&self) -> uuid::Uuid {
        self.metadata_publication_epoch
    }

    /// Process-local publication version shared by clones, independent of Queue order.
    pub(crate) fn metadata_publication_revision(&self) -> u64 {
        self.metadata_publication_revision.load(Ordering::Acquire)
    }

    pub(crate) fn advance_metadata_publication_revision(&self) -> u64 {
        self.metadata_publication_revision.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// 获取全局 AppDb 实例的克隆。
    ///
    /// # Panics
    ///
    /// 在生产环境中，若 [`StorageOwner`] 尚未构造并设置 `APP_DB`，
    /// 则 panic —— 此为编程错误。
    ///
    /// 在测试中，若未设置则自动使用默认数据目录初始化（兼容旧测试）。
    pub fn get() -> Self {
        #[cfg(test)]
        let mut guard = APP_DB.lock().expect("APP_DB Mutex poisoned");
        #[cfg(not(test))]
        let guard = APP_DB.lock().expect("APP_DB Mutex poisoned");
        if let Some(db) = guard.as_ref() {
            return db.clone();
        }

        // Test-only fallback: auto-initialize like the old LazyLock did.
        // Production code must go through StorageOwner.
        #[cfg(test)]
        {
            // Keep the global lock while initializing the fallback store so
            // parallel tests in this process cannot race migrations. Nextest
            // runs individual tests in separate processes, so isolate the
            // fallback DB path per process as well.
            let data_dir = std::env::temp_dir()
                .join("lianyin-test-app-db")
                .join(format!("fallback-{}", std::process::id()));
            std::fs::create_dir_all(&data_dir).expect("Failed to create fallback test data dir");
            let config_dir = data_dir.join("config");
            let db_path = data_dir.join("lianyin.db");

            let json = JsonStore::new(config_dir).expect("Failed to init JSON config store");
            let identity = json.get_auth_identity().expect("Failed to get auth identity");
            json.init_self_peer(&identity).expect("Failed to init self peer");

            let sqlite = SqliteStore::new(&db_path, identity.public_key)
                .unwrap_or_else(|err| panic!("Failed to init SQLite store at {}: {err:#}", db_path.display()));

            let app_db = Self {
                json,
                sqlite,
                complete_copy_sender: Default::default(),
                playback_files: Default::default(),
                metadata_publication_revision: Arc::new(AtomicU64::new(0)),
                metadata_publication_epoch: uuid::Uuid::new_v4(),
            };
            app_db
                .initialize_external_library_trees()
                .expect("Failed to upgrade external library trees");
            app_db
                .initialize_zone_workspaces()
                .expect("Failed to import Queue workspaces");
            init_favorites(&app_db).expect("Failed to init Favorites");

            *guard = Some(app_db.clone());

            info!("AppDb auto-initialized (JSON + SQLite) in test mode");
            return app_db;
        }

        #[cfg(not(test))]
        panic!("AppDb not initialized: StorageOwner must be constructed before accessing AppDb::get()");
    }

    /// 从已有 JsonStore 和 SqliteStore 构造 AppDb（不设置全局 APP_DB）。
    pub(crate) fn from_parts(json: JsonStore, sqlite: SqliteStore) -> Self {
        Self {
            json,
            sqlite,
            complete_copy_sender: Default::default(),
            playback_files: Default::default(),
            metadata_publication_revision: Arc::new(AtomicU64::new(0)),
            metadata_publication_epoch: uuid::Uuid::new_v4(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(data_dir: &Path) -> Result<Self> {
        let config_dir = data_dir.join("config");
        let db_path = data_dir.join("lianyin.db");

        let json = JsonStore::new(config_dir)?;
        let identity = json.get_auth_identity()?;
        json.init_self_peer(&identity)?;

        let sqlite = SqliteStore::new(&db_path, identity.public_key)?;

        let db = Self {
            json,
            sqlite,
            complete_copy_sender: Default::default(),
            playback_files: Default::default(),
            metadata_publication_revision: Arc::new(AtomicU64::new(0)),
            metadata_publication_epoch: uuid::Uuid::new_v4(),
        };
        db.initialize_external_library_trees()?;
        db.initialize_zone_workspaces()?;
        init_favorites(&db)?;
        db.complete_copy_sender().refresh_policy(&db);
        Ok(db)
    }

    // ========== General ==========

    pub fn table_count(&self, table: &str) -> Result<usize> {
        self.sqlite.table_count(table)
    }

    pub fn clear_table(&self, table: &str) -> Result<usize> {
        anyhow::ensure!(
            table != "music",
            "ordinary music cleanup requires retention qualification"
        );
        self.sqlite.clear_table(table)
    }

    /// Flush durable storage during shutdown.
    ///
    /// JSON writes are already file-synced before atomic rename; this method
    /// performs the remaining SQLite WAL checkpoint. It must be called only
    /// after actors and background tasks that write through this [`AppDb`]
    /// have stopped.
    pub fn flush_storage(&self) -> Result<()> {
        self.sqlite.flush_wal()
    }

    #[cfg(test)]
    pub(crate) fn drop_sqlite_table_for_test(&self, table: &str) -> Result<()> {
        self.sqlite.drop_table_for_test(table)
    }

    #[cfg(test)]
    pub(crate) fn install_legacy_music_routes_for_test(&self) -> Result<()> {
        self.sqlite.install_legacy_music_routes_for_test()
    }

    #[cfg(test)]
    pub(crate) fn set_lyrics_insert_failure_for_test(&self, enabled: bool) -> Result<()> {
        self.sqlite.set_lyrics_insert_failure_for_test(enabled)
    }

    #[cfg(test)]
    pub(crate) fn abort_second_remote_metadata_update_for_test(&self) -> Result<()> {
        self.sqlite.abort_second_remote_metadata_update_for_test()
    }

    // ========== Identity & Peers (JSON) ==========

    pub fn get_auth_identity(&self) -> Result<LocalIdentity> {
        self.json.get_auth_identity()
    }

    pub(crate) fn reload_profile_identity(&mut self) -> Result<LocalIdentity> {
        let identity = self.get_auth_identity()?;
        self.sqlite.set_profile_identity(identity.public_key);
        Ok(identity)
    }

    pub(crate) fn init_self_peer(&self, identity: &LocalIdentity) -> Result<()> {
        self.json.init_self_peer(identity)
    }

    pub fn update_auth_identity(&self, identity: &LocalIdentity) -> Result<()> {
        self.json.update_auth_identity(identity)
    }

    pub fn update_auth_identity_with<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut LocalIdentity) -> Result<(bool, R)>,
    {
        self.json.update_auth_identity_with(f)
    }

    pub fn load_commercial_authorization(
        &self,
        current_device_pk: [u8; 32],
    ) -> Result<Option<CommercialAuthorizationState>> {
        let Some(state) = self.json.load_commercial_authorization()? else {
            return Ok(None);
        };
        if validate_commercial_authorization_state(&state, current_device_pk).is_err() {
            return Ok(None);
        }
        Ok(Some(state))
    }

    pub fn install_commercial_login(
        &self,
        current_device_pk: [u8; 32],
        session: CommercialPlatformSession,
        projection: CommercialAuthorizationProjectionV2,
    ) -> Result<()> {
        let incoming = CommercialAuthorizationState {
            platform_session: Some(session.clone()),
            projection: Some(projection.clone()),
            ..CommercialAuthorizationState::default()
        };
        validate_commercial_authorization_state(&incoming, current_device_pk)?;
        let incoming_projection_revision = commercial_projection_revision(&incoming)?;
        self.json.update_commercial_authorization(|current| {
            if let Some(current) = current.as_ref() {
                validate_commercial_authorization_state(current, current_device_pk)?;
            }
            let account_changed = current
                .as_ref()
                .and_then(|state| state.platform_session.as_ref())
                .is_some_and(|persisted| persisted.account_ref != session.account_ref)
                || current
                    .as_ref()
                    .and_then(|state| state.binding.as_ref())
                    .is_some_and(|persisted| persisted.account_ref != session.account_ref);
            let mut candidate = if account_changed {
                CommercialAuthorizationState::default()
            } else {
                current.clone().unwrap_or_default()
            };
            if let Some(current_session) = current
                .as_ref()
                .and_then(|state| state.platform_session.as_ref())
                .filter(|current_session| {
                    candidate
                        .platform_session
                        .as_ref()
                        .is_some_and(|incoming| current_session.account_ref == incoming.account_ref)
                })
            {
                if parse_canonical_revision(&session.session_generation)?
                    < parse_canonical_revision(&current_session.session_generation)?
                {
                    anyhow::bail!("stale commercial login session generation");
                }
            }
            if !account_changed {
                if let Some(current) = current.as_ref().filter(|state| state.projection.is_some()) {
                    let current_projection_revision = commercial_projection_revision(current)?;
                    if incoming_projection_revision < current_projection_revision {
                        anyhow::bail!("stale commercial login projection revision");
                    }
                    if incoming_projection_revision == current_projection_revision {
                        let session_generation = session.session_generation.clone();
                        candidate.platform_session = Some(session);
                        candidate
                            .projection
                            .as_mut()
                            .expect("current projection checked above")
                            .account
                            .session_generation = session_generation;
                        validate_commercial_authorization_state(&candidate, current_device_pk)?;
                        return Ok((CommercialAuthorizationUpdate::Replace(candidate), ()));
                    }
                }
            }
            reconcile_commercial_credential_with_projection(&mut candidate, &projection)?;
            candidate.platform_session = Some(session);
            candidate.projection = Some(projection);
            validate_commercial_authorization_state(&candidate, current_device_pk)?;
            Ok((CommercialAuthorizationUpdate::Replace(candidate), ()))
        })
    }

    /// Installs a login response that has already passed OIDC and service
    /// bootstrap verification, recovering only a corrupt commercial JSON
    /// state. Valid state conflicts and non-parse I/O failures remain closed.
    pub fn install_commercial_login_from_trusted_bootstrap(
        &self,
        current_device_pk: [u8; 32],
        session: CommercialPlatformSession,
        projection: CommercialAuthorizationProjectionV2,
    ) -> Result<()> {
        let install_error = match self.install_commercial_login(current_device_pk, session.clone(), projection.clone())
        {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let candidate = CommercialAuthorizationState {
            platform_session: Some(session),
            projection: Some(projection),
            ..CommercialAuthorizationState::default()
        };
        match self.recover_commercial_authorization_from_bootstrap(current_device_pk, candidate) {
            Ok(()) => Ok(()),
            Err(_) => Err(install_error),
        }
    }

    /// Atomically install a verified delivery against the recipient state it was
    /// accepted for. The manager verifies the signature before entering AppDb.
    pub(crate) fn install_assisted_commercial_credential(
        &self,
        current_device_pk: [u8; 32],
        expected: Option<&CommercialAuthorizationState>,
        binding: CommercialDeviceBinding,
        credential: StoredCommercialCredential,
        effective_now: u64,
    ) -> Result<()> {
        if credential.status != CredentialStatus::Active {
            anyhow::bail!("assisted activation requires an active credential delivery");
        }
        self.json.update_commercial_authorization(|current| {
            if current.as_ref() != expected {
                anyhow::bail!("assisted activation recipient state changed");
            }
            if let Some(state) = current.as_ref() {
                validate_commercial_authorization_state(state, current_device_pk)?;
                if state
                    .sticky_credential_terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal_matches_credential(terminal, &credential))
                {
                    anyhow::bail!("commercial credential terminal status cannot be revived");
                }
            }
            let platform_session = current
                .and_then(|state| state.platform_session)
                .filter(|session| session.expires_at > effective_now && session.account_ref == binding.account_ref);
            let candidate = CommercialAuthorizationState {
                platform_session,
                binding: Some(binding),
                credential: Some(credential),
                ..CommercialAuthorizationState::default()
            };
            validate_commercial_authorization_state(&candidate, current_device_pk)?;
            Ok((CommercialAuthorizationUpdate::Replace(candidate), ()))
        })
    }

    pub fn logout_commercial_platform_session(&self, current_device_pk: [u8; 32]) -> Result<()> {
        self.json.update_commercial_authorization(|current| {
            let Some(mut current) = current else {
                return Ok((CommercialAuthorizationUpdate::Keep, ()));
            };
            current.platform_session = None;
            current.projection = None;
            if current.credential.is_none() {
                return Ok((CommercialAuthorizationUpdate::Delete, ()));
            }
            validate_commercial_authorization_state(&current, current_device_pk)?;
            Ok((CommercialAuthorizationUpdate::Replace(current), ()))
        })
    }

    pub fn replace_commercial_authorization(
        &self,
        current_device_pk: [u8; 32],
        candidate: CommercialAuthorizationState,
    ) -> Result<CommercialAuthorizationReplaceOutcome> {
        validate_commercial_authorization_state(&candidate, current_device_pk)?;
        self.json.update_commercial_authorization(|current| {
            let Some(current) = current else {
                return Ok((
                    CommercialAuthorizationUpdate::Replace(candidate),
                    CommercialAuthorizationReplaceOutcome::Replaced,
                ));
            };
            let candidate_revision = commercial_projection_revision(&candidate)?;
            let candidate_account_ref = &candidate
                .platform_session
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("commercial replacement requires its platform session"))?
                .account_ref;
            if commercial_state_device_pk(&current).is_some_and(|persisted| persisted != current_device_pk) {
                anyhow::bail!("commercial authorization device scope changed without an explicit reset");
            }
            if current
                .platform_session
                .as_ref()
                .is_some_and(|session| session.account_ref.as_str() != candidate_account_ref.as_str())
            {
                anyhow::bail!("commercial authorization account scope changed without an explicit reset");
            }
            validate_commercial_authorization_state(&current, current_device_pk)?;
            let current_revision = commercial_projection_revision(&current)?;
            if candidate_revision < current_revision {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialAuthorizationReplaceOutcome::DroppedStaleRevision,
                ));
            }
            if candidate_revision == current_revision {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialAuthorizationReplaceOutcome::IgnoredSameRevision,
                ));
            }
            if let Some(terminal) = current.sticky_credential_terminal.as_ref() {
                if let Some(credential) = candidate
                    .credential
                    .as_ref()
                    .filter(|credential| terminal_matches_credential(terminal, credential))
                {
                    let terminal_is_unchanged = candidate.sticky_credential_terminal.as_ref() == Some(terminal);
                    let terminal_advances = credential.status.is_terminal()
                        && parse_canonical_revision(&credential.status_authority_revision)?
                            > parse_canonical_revision(&terminal.authority_revision)?;
                    if !terminal_is_unchanged && !terminal_advances {
                        anyhow::bail!("commercial credential terminal status cannot be revived");
                    }
                }
                if candidate.credential.is_none() && candidate.sticky_credential_terminal.as_ref() != Some(terminal) {
                    anyhow::bail!("commercial sticky credential terminal cannot be dropped without a replacement");
                }
            }
            Ok((
                CommercialAuthorizationUpdate::Replace(candidate),
                CommercialAuthorizationReplaceOutcome::Replaced,
            ))
        })
    }

    pub fn replace_commercial_projection_for_session(
        &self,
        current_device_pk: [u8; 32],
        requested_session: &CommercialPlatformSession,
        projection: CommercialAuthorizationProjectionV2,
    ) -> Result<CommercialAuthorizationReplaceOutcome> {
        let incoming_revision = parse_canonical_revision(&projection.authorization_projection_revision)?;
        self.json.update_commercial_authorization(|current| {
            let mut current =
                current.ok_or_else(|| anyhow::anyhow!("commercial projection replacement requires current state"))?;
            validate_commercial_authorization_state(&current, current_device_pk)?;
            let persisted_session = current
                .platform_session
                .as_ref()
                .expect("validated commercial platform session");
            if persisted_session.account_ref != requested_session.account_ref
                || persisted_session.session_generation != requested_session.session_generation
            {
                anyhow::bail!("commercial projection replacement session is stale");
            }
            let current_revision = current
                .projection
                .as_ref()
                .map(|projection| parse_canonical_revision(&projection.authorization_projection_revision))
                .transpose()?;
            if current_revision.is_some_and(|revision| incoming_revision < revision) {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialAuthorizationReplaceOutcome::DroppedStaleRevision,
                ));
            }
            if current_revision == Some(incoming_revision) {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialAuthorizationReplaceOutcome::IgnoredSameRevision,
                ));
            }
            reconcile_commercial_credential_with_projection(&mut current, &projection)?;
            current.projection = Some(projection);
            validate_commercial_authorization_state(&current, current_device_pk)?;
            Ok((
                CommercialAuthorizationUpdate::Replace(current),
                CommercialAuthorizationReplaceOutcome::Replaced,
            ))
        })
    }

    pub fn reset_commercial_authorization_scope(
        &self,
        current_device_pk: [u8; 32],
        candidate: CommercialAuthorizationState,
    ) -> Result<()> {
        validate_commercial_authorization_state(&candidate, current_device_pk)?;
        let candidate_account_ref = candidate
            .platform_session
            .as_ref()
            .expect("validated commercial platform session")
            .account_ref
            .clone();
        self.json.update_commercial_authorization(|current| {
            let current = current
                .ok_or_else(|| anyhow::anyhow!("commercial authorization scope reset requires current state"))?;
            let account_changed = current
                .platform_session
                .as_ref()
                .is_some_and(|session| session.account_ref != candidate_account_ref);
            let device_changed =
                commercial_state_device_pk(&current).is_some_and(|persisted| persisted != current_device_pk);
            if !account_changed && !device_changed {
                anyhow::bail!("commercial authorization scope reset requires an account or device-key change");
            }
            Ok((CommercialAuthorizationUpdate::Replace(candidate), ()))
        })
    }

    pub fn recover_commercial_authorization_from_bootstrap(
        &self,
        current_device_pk: [u8; 32],
        candidate: CommercialAuthorizationState,
    ) -> Result<()> {
        validate_commercial_authorization_state(&candidate, current_device_pk)?;
        let candidate_account_ref = candidate
            .platform_session
            .as_ref()
            .expect("validated commercial platform session")
            .account_ref
            .clone();
        self.json.recover_commercial_authorization(&candidate, |current| {
            let account_changed = current
                .platform_session
                .as_ref()
                .is_some_and(|session| session.account_ref != candidate_account_ref)
                || current
                    .binding
                    .as_ref()
                    .is_some_and(|binding| binding.account_ref != candidate_account_ref);
            let device_changed =
                commercial_state_device_pk(current).is_some_and(|persisted| persisted != current_device_pk);
            account_changed
                || device_changed
                || validate_commercial_authorization_state(current, current_device_pk).is_ok()
        })
    }

    pub fn update_commercial_platform_session(
        &self,
        current_device_pk: [u8; 32],
        candidate: CommercialPlatformSession,
    ) -> Result<CommercialPlatformSessionUpdateOutcome> {
        if candidate.account_ref.is_empty()
            || parse_canonical_revision(&candidate.session_generation)? == 0
            || candidate.access_token.is_empty()
        {
            anyhow::bail!("commercial platform session is invalid");
        }
        self.json.update_commercial_authorization(|current| {
            let mut current =
                current.ok_or_else(|| anyhow::anyhow!("commercial platform session update requires current state"))?;
            validate_commercial_authorization_state(&current, current_device_pk)?;
            let persisted = current
                .platform_session
                .as_ref()
                .expect("validated commercial platform session");
            if persisted.account_ref != candidate.account_ref {
                anyhow::bail!("commercial platform session update cannot change account scope");
            }
            let persisted_generation = parse_canonical_revision(&persisted.session_generation)?;
            let candidate_generation = parse_canonical_revision(&candidate.session_generation)?;
            if candidate_generation < persisted_generation {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialPlatformSessionUpdateOutcome::DroppedStaleGeneration,
                ));
            }
            if candidate_generation == persisted_generation {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialPlatformSessionUpdateOutcome::IgnoredSameGeneration,
                ));
            }
            if let Some(projection) = current.projection.as_mut() {
                projection.account.session_generation = candidate.session_generation.clone();
            }
            current.platform_session = Some(candidate);
            validate_commercial_authorization_state(&current, current_device_pk)?;
            Ok((
                CommercialAuthorizationUpdate::Replace(current),
                CommercialPlatformSessionUpdateOutcome::Applied,
            ))
        })
    }

    pub fn apply_commercial_credential_status(
        &self,
        current_device_pk: [u8; 32],
        update: CommercialCredentialStatusUpdate,
    ) -> Result<CommercialCredentialStatusUpdateOutcome> {
        if update.jti.is_empty()
            || update.authority_ref.is_empty()
            || update.association.generation == 0
            || update.status == CredentialStatus::Issuing
        {
            anyhow::bail!("commercial credential status update is invalid");
        }
        let incoming_revision = parse_canonical_revision(&update.authority_revision)?;
        self.json.update_commercial_authorization(|current| {
            let mut current =
                current.ok_or_else(|| anyhow::anyhow!("commercial credential status update requires current state"))?;
            validate_commercial_authorization_state(&current, current_device_pk)?;
            let credential = current
                .credential
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("commercial credential status update requires a current credential"))?;
            if credential.jti != update.jti
                || credential.authority_ref != update.authority_ref
                || credential.association != update.association
            {
                anyhow::bail!("commercial credential status update does not match the current credential");
            }
            let persisted_revision = parse_canonical_revision(&credential.status_authority_revision)?;
            if incoming_revision < persisted_revision {
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialCredentialStatusUpdateOutcome::DroppedStaleAuthorityRevision,
                ));
            }
            if incoming_revision == persisted_revision {
                if credential.status != update.status {
                    anyhow::bail!("commercial credential status conflicts at the same authority revision");
                }
                return Ok((
                    CommercialAuthorizationUpdate::Keep,
                    CommercialCredentialStatusUpdateOutcome::IgnoredSameAuthorityRevision,
                ));
            }
            if credential.status.is_terminal() && !update.status.is_terminal() {
                anyhow::bail!("commercial credential terminal status cannot return to a non-terminal state");
            }
            credential.status_authority_revision = update.authority_revision.clone();
            credential.status = update.status;
            current.sticky_credential_terminal = update.status.is_terminal().then(|| StickyCredentialTerminal {
                jti: credential.jti.clone(),
                authority_ref: credential.authority_ref.clone(),
                authority_revision: update.authority_revision,
                device_pk: credential.device_pk,
                association: credential.association,
                status: update.status,
            });
            validate_commercial_authorization_state(&current, current_device_pk)?;
            Ok((
                CommercialAuthorizationUpdate::Replace(current),
                CommercialCredentialStatusUpdateOutcome::Applied,
            ))
        })
    }

    pub fn clear_commercial_authorization(&self) -> Result<()> {
        self.json.clear_commercial_authorization()
    }

    // ========== Setup State (JSON) ==========

    pub fn get_setup_state(&self) -> Result<structs::setup_state::SetupState> {
        self.json.get_setup_state()
    }

    /// Atomically complete setup and record the bundled license after BootstrapLocal
    /// validates explicit acceptance. Already-completed setups are left untouched.
    pub fn complete_setup_with_license(&self) -> Result<()> {
        self.json.complete_setup_with_license()
    }

    pub fn save_setup_state(&self, state: &structs::setup_state::SetupState) -> Result<()> {
        self.json.save_setup_state(state)
    }

    // ========== Setup Permission State (JSON) ==========

    pub fn get_setup_permission_state(&self) -> Result<structs::bootstrap::SetupPermissionStore> {
        self.json.get_setup_permission_state()
    }

    pub fn save_setup_permission_state(&self, store: &structs::bootstrap::SetupPermissionStore) -> Result<()> {
        self.json.save_setup_permission_state(store)
    }

    pub fn get_peers(&self) -> Result<Vec<structs::identity::PeerProfile>> {
        self.json.get_peers()
    }

    pub fn clean_direct_addresses(
        &self,
        now: u64,
        online: &[iroh::EndpointId],
    ) -> Result<Vec<structs::identity::PeerProfile>> {
        self.json.clean_direct_addresses(now, online)
    }

    pub(crate) fn get_device_admission_authority(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<DeviceAdmissionAuthoritySnapshot>> {
        self.json.get_device_admission_authority(endpoint_id)
    }

    pub fn save_peers(&self, peers: &[structs::identity::PeerProfile]) -> Result<()> {
        self.json.save_peers(peers)
    }

    /// 原子读-改-写 peers，闭包在写锁保护下执行
    pub fn update_peers<F>(&self, f: F) -> Result<Vec<structs::identity::PeerProfile>>
    where
        F: FnOnce(&mut Vec<structs::identity::PeerProfile>) -> Result<()>,
    {
        self.json.update_peers(f)
    }

    pub fn mutate_peer_effective_outbound_permissions<F>(
        &self,
        endpoint_id: &str,
        mutation: F,
    ) -> std::result::Result<PeerPermissionCommit, PeerPermissionMutationError>
    where
        F: FnOnce(&mut PeerPermissionMutationTarget<'_>) -> Result<Vec<RuntimeCleanupIntent>>,
    {
        self.json
            .mutate_peer_effective_outbound_permissions(endpoint_id, mutation)
    }

    pub fn save_network_policy_with_peer_epoch_advances(
        &self,
        new_policy: &NetworkPolicy,
    ) -> std::result::Result<NetworkPolicyPermissionCommit, PeerPermissionMutationError> {
        self.json.save_network_policy_with_peer_epoch_advances(new_policy)
    }

    pub fn enqueue_relationship_operation(
        &self,
        endpoint_id: &str,
        operation: RelationshipConvergenceOperation,
    ) -> Result<()> {
        self.json.enqueue_relationship_operation(endpoint_id, operation)
    }

    pub fn list_relationship_operations(&self) -> Result<Vec<RelationshipConvergenceOperation>> {
        self.json.list_relationship_operations()
    }

    pub fn update_relationship_operation<F>(
        &self,
        operation_id: uuid::Uuid,
        f: F,
    ) -> Result<Option<RelationshipConvergenceOperation>>
    where
        F: FnOnce(&mut RelationshipConvergenceOperation) -> Result<()>,
    {
        self.json.update_relationship_operation(operation_id, f)
    }

    pub fn update_peer_and_enqueue_relationship_operation<F>(
        &self,
        endpoint_id: &str,
        f: F,
    ) -> Result<Option<RelationshipConvergenceOperation>>
    where
        F: FnOnce(&mut structs::identity::PeerProfile) -> Result<Option<RelationshipConvergenceOperation>>,
    {
        self.json.update_peer_and_enqueue_relationship_operation(endpoint_id, f)
    }

    pub fn enqueue_runtime_cleanup_intent(&self, endpoint_id: &str, intent: RuntimeCleanupIntent) -> Result<()> {
        self.json.enqueue_runtime_cleanup_intent(endpoint_id, intent)
    }

    pub fn list_runtime_cleanup_intents(&self) -> Result<Vec<RuntimeCleanupIntent>> {
        self.json.list_runtime_cleanup_intents()
    }

    pub fn list_non_terminal_runtime_cleanup_intents(&self) -> Result<Vec<RuntimeCleanupIntent>> {
        self.json.list_non_terminal_runtime_cleanup_intents()
    }

    pub fn update_runtime_cleanup_intent<F>(&self, cleanup_id: uuid::Uuid, f: F) -> Result<Option<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut RuntimeCleanupIntent) -> Result<()>,
    {
        self.json.update_runtime_cleanup_intent(cleanup_id, f)
    }

    pub fn recover_inflight_runtime_cleanup_intents(&self, now_ms: i64) -> Result<Vec<RuntimeCleanupIntent>> {
        self.json.recover_inflight_runtime_cleanup_intents(now_ms)
    }

    pub fn update_peer_and_enqueue_runtime_cleanup_intent<F>(
        &self,
        endpoint_id: &str,
        f: F,
    ) -> Result<Option<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut structs::identity::PeerProfile) -> Result<Option<RuntimeCleanupIntent>>,
    {
        self.json.update_peer_and_enqueue_runtime_cleanup_intent(endpoint_id, f)
    }

    pub fn update_peers_and_enqueue_runtime_cleanup_intents<F>(&self, f: F) -> Result<Vec<RuntimeCleanupIntent>>
    where
        F: FnOnce(&mut Vec<structs::identity::PeerProfile>) -> Result<Vec<RuntimeCleanupIntent>>,
    {
        self.json.update_peers_and_enqueue_runtime_cleanup_intents(f)
    }

    pub fn try_claim_runtime_cleanup_intent(
        &self,
        cleanup_id: uuid::Uuid,
        endpoint_id: &str,
        snapshot: RuntimeCleanupClaimSnapshot,
        now_ms: i64,
    ) -> Result<Option<RuntimeCleanupIntent>> {
        self.json
            .try_claim_runtime_cleanup_intent(cleanup_id, endpoint_id, snapshot, now_ms)
    }

    // ========== Player Config (JSON) ==========

    pub(crate) fn get_zone_browse_queue(&self, target: &ZoneTarget) -> Result<Option<String>> {
        self.json.get_zone_browse_queue(target, |queue_id| {
            self.sqlite.zone_workspace_contains_queue(&target.zone_id, queue_id)
        })
    }

    pub(crate) fn set_zone_browse_queue(&self, queue: &ZoneQueueRef) -> Result<()> {
        self.json.set_zone_browse_queue(queue, || {
            self.sqlite
                .zone_workspace_contains_queue(&queue.target.zone_id, &queue.queue_id)
        })
    }

    pub fn get_player_config(&self) -> Result<PlayerConfig> {
        self.json.get_player_config()
    }

    pub fn update_player_config(&self, config: PlayerConfig) -> Result<()> {
        self.json.update_player_config(&config)
    }

    // ========== Zone Config (JSON settings + SQLite workspace) ==========

    pub fn get_zone_config(&self, zone_id: structs::player_state::ZoneId) -> Result<Option<ZoneConfig>> {
        self.json
            .get_zone_config(&zone_id)?
            .map(|zone| self.hydrate_zone_workspace(zone))
            .transpose()
    }

    pub fn get_all_zone_configs(&self) -> Result<Vec<ZoneConfig>> {
        self.get_saved_zone_settings()?
            .into_iter()
            .map(|zone| self.hydrate_zone_workspace(zone))
            .collect()
    }

    pub(crate) fn get_saved_zone_settings(&self) -> Result<Vec<ZoneConfig>> {
        self.json.get_all_zone_configs()
    }

    /// Read display snapshots without hydrating unrelated Zone workspaces.
    pub(crate) fn get_zone_output_names(&self) -> Result<HashMap<ZoneId, HashMap<String, String>>> {
        Ok(self
            .get_saved_zone_settings()?
            .into_iter()
            .map(|zone| (zone.id, zone.output_device_names))
            .collect())
    }

    pub fn save_zone_config(&self, config: ZoneConfig) -> Result<()> {
        // A new Zone may carry its initial legacy workspace. Once a SQLite
        // marker exists, saving an old config cannot replace the shared list.
        let mut initial_workspace = config.workspace_state.clone().unwrap_or_default();
        initial_workspace.zone_id = config.id.clone();
        self.json.save_zone_config(config)?;
        self.sqlite.import_legacy_zone_workspaces(&[initial_workspace])?;
        Ok(())
    }

    pub(crate) fn update_zone_audio_settings(
        &self,
        zone_id: &ZoneId,
        mixing: lianyin_share::structs::audio_input::ZoneMixingSettings,
    ) -> Result<()> {
        self.json.update_zone_audio_settings(zone_id, mixing)
    }

    pub(crate) fn set_zone_output_level(&self, zone_id: &ZoneId, output: &str, percent: u8) -> Result<()> {
        self.json.set_zone_output_level(zone_id, output, percent)
    }

    pub(crate) fn set_zone_preference(
        &self,
        zone_id: &ZoneId,
        expected_revision: u64,
        preference: &structs::player_state::ZonePreference,
    ) -> Result<bool> {
        self.json.set_zone_preference(zone_id, expected_revision, preference)
    }

    pub fn save_zone_runtime_config(&self, config: ZoneConfig) -> Result<()> {
        self.json.save_zone_runtime_config(config)
    }

    pub(crate) fn refresh_zone_output_names(
        &self,
        provider: Option<lianyin_share::EndpointId>,
        names: &[(String, String)],
    ) -> Result<Vec<ZoneId>> {
        self.json.refresh_zone_output_names(provider, names)
    }

    pub(crate) fn commit_remote_zone_relation_if_current(
        &self,
        zone_id: &ZoneId,
        expected: Option<&RemoteZoneDeviceRelation>,
        relation: RemoteZoneDeviceRelation,
        join_request_id: Option<uuid::Uuid>,
    ) -> Result<bool> {
        self.json
            .commit_remote_zone_relation_if_current(zone_id, expected, relation, join_request_id)
    }

    pub(crate) fn remove_remote_zone_member_if_current(
        &self,
        zone_id: &ZoneId,
        stable_device_id: &DeviceId,
        expected: Option<&RemoteZoneDeviceRelation>,
    ) -> Result<TerminalRemoteMemberDeleteOutcome> {
        self.json
            .remove_remote_zone_member_if_current(zone_id, stable_device_id, expected)
    }

    #[cfg(test)]
    pub fn commit_remote_zone_relation(&self, zone_id: ZoneId, relation: RemoteZoneDeviceRelation) -> Result<()> {
        self.json.commit_remote_zone_relation(&zone_id, relation)
    }

    #[cfg(test)]
    pub fn remove_remote_zone_relation(&self, zone_id: ZoneId, stable_device_id: DeviceId) -> Result<bool> {
        self.json.remove_remote_zone_relation(&zone_id, &stable_device_id)
    }

    pub fn remove_terminal_remote_zone_member(
        &self,
        zone_id: ZoneId,
        expected_relation: &RemoteZoneDeviceRelation,
    ) -> Result<TerminalRemoteMemberDeleteOutcome> {
        self.json
            .remove_terminal_remote_zone_member(&zone_id, expected_relation)
    }

    pub fn delete_zone_config(&self, zone_id: structs::player_state::ZoneId) -> Result<()> {
        self.json.delete_zone_config(&zone_id)?;
        self.remove_zone_workspace(&zone_id)
    }

    pub(crate) fn migrate_zone_selection_target(&self, local_endpoint_id: lianyin_share::EndpointId) -> Result<bool> {
        self.json.migrate_zone_selection_target(local_endpoint_id)
    }

    pub(crate) fn select_zone_target(
        &self,
        local_endpoint_id: lianyin_share::EndpointId,
        target: lianyin_share::structs::zone_control::ZoneTarget,
    ) -> Result<AuthorityCommitResult> {
        self.json.select_zone_target(local_endpoint_id, target)
    }

    pub(crate) fn with_current_playback_selection<T>(
        &self,
        expected: &structs::invoke::PlaybackAuthorityGuard,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.json.with_current_playback_selection(expected, admit)
    }

    pub(crate) fn with_zone_playback_membership<T>(
        &self,
        target: &structs::zone_control::ZoneTarget,
        membership_id: uuid::Uuid,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.json.with_zone_playback_membership(target, membership_id, admit)
    }

    pub(crate) fn clear_frozen_zone_selection(
        &self,
        expected: &structs::player_state::ZoneControlAuthoritySnapshot,
    ) -> Result<Option<AuthorityCommitResult>> {
        self.json.clear_frozen_zone_selection(expected)
    }

    pub fn get_committed_authority_bundle(&self) -> Result<Option<CommittedAuthorityBundle>> {
        self.json.get_committed_authority_bundle()
    }

    pub fn save_committed_authority_bundle(&self, bundle: &CommittedAuthorityBundle) -> Result<()> {
        self.json.save_committed_authority_bundle(bundle)
    }

    pub fn commit_zone_authority_summary(
        &self,
        summary: structs::player_state::ZoneAuthoritySummary,
    ) -> Result<ZoneAuthorityCommitResult> {
        self.json.commit_zone_authority_summary(summary)
    }

    pub(crate) fn commit_zone_owner_snapshot(
        &self,
        committed_sync: &CommittedZoneSyncSnapshot,
        summary: structs::player_state::ZoneAuthoritySummary,
    ) -> Result<ZoneOwnerCommitResult> {
        self.json.commit_zone_owner_snapshot(committed_sync, summary)
    }

    #[cfg(test)]
    pub fn commit_control_authority_state(
        &self,
        local_endpoint_id: lianyin_share::EndpointId,
        authority: structs::player_state::ZoneControlAuthorityState,
    ) -> Result<AuthorityCommitResult> {
        self.json.commit_control_authority_state(local_endpoint_id, authority)
    }

    pub fn get_committed_zone_sync_snapshot(
        &self,
        zone_id: structs::player_state::ZoneId,
    ) -> Result<Option<CommittedZoneSyncSnapshot>> {
        self.json.get_committed_zone_sync_snapshot(&zone_id)
    }

    pub fn get_all_committed_zone_sync_snapshots(
        &self,
    ) -> Result<HashMap<structs::player_state::ZoneId, CommittedZoneSyncSnapshot>> {
        self.json.get_all_committed_zone_sync_snapshots()
    }

    pub(crate) fn get_committed_control_plane_baseline(&self) -> Result<CommittedControlPlaneBaseline> {
        let mut baseline = self.json.get_committed_control_plane_baseline()?;
        baseline.zone_configs = baseline
            .zone_configs
            .into_iter()
            .map(|zone| self.hydrate_zone_workspace(zone))
            .collect::<Result<_>>()?;
        Ok(baseline)
    }

    pub(crate) fn update_committed_control_plane<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(
            &mut Vec<ZoneConfig>,
            &mut Option<CommittedAuthorityBundle>,
            &mut HashMap<structs::player_state::ZoneId, CommittedZoneSyncSnapshot>,
        ) -> Result<R>,
    {
        self.json.update_committed_control_plane(f)
    }

    pub fn save_committed_zone_sync_snapshot(&self, snapshot: &CommittedZoneSyncSnapshot) -> Result<()> {
        self.json.save_committed_zone_sync_snapshot(snapshot)
    }

    pub fn delete_committed_zone_sync_snapshot(&self, zone_id: structs::player_state::ZoneId) -> Result<()> {
        self.json.delete_committed_zone_sync_snapshot(&zone_id)
    }

    // ========== Device Config (JSON) ==========

    pub fn get_device_config(&self, device_id: DeviceId) -> Result<Option<DeviceConfigPersist>> {
        self.json.get_device_config(&device_id)
    }

    pub fn get_all_device_configs(&self) -> Result<Vec<DeviceConfigPersist>> {
        self.json.get_all_device_configs()
    }

    #[cfg(test)]
    pub(crate) fn save_device_config(&self, config: DeviceConfigPersist) -> Result<()> {
        self.json.save_device_config(config)
    }

    pub fn mutate_local_device_config(
        &self,
        device_id: DeviceId,
        mutation: LocalDeviceConfigMutation,
    ) -> Result<DeviceConfigPersist> {
        self.json.mutate_local_device_config(&device_id, mutation)
    }

    pub fn mutate_local_device_share_intent(
        &self,
        device_id: DeviceId,
        share_intent: LocalShareIntent,
    ) -> std::result::Result<DeviceConfigPersist, LocalDeviceShareMutationError> {
        self.json.mutate_local_device_share_intent(&device_id, share_intent)
    }

    pub fn delete_device_config(&self, device_id: DeviceId) -> Result<()> {
        self.json.delete_device_config(&device_id)
    }

    pub fn load_owner_restore_bootstrap(&self) -> Result<OwnerRestoreBootstrap> {
        self.json.load_owner_restore_bootstrap()
    }

    pub fn mutate_owner_device_restore(
        &self,
        device_id: DeviceId,
        mutation: OwnerDeviceRestoreMutation,
    ) -> std::result::Result<OwnerDeviceRestoreCommit, DeviceRestoreStoreError> {
        self.json.mutate_owner_device_restore(&device_id, mutation)
    }

    // ========== Settings (JSON) ==========

    pub fn get_frontend_settings(&self) -> Result<FrontendSettings> {
        self.json.get_frontend_settings()
    }

    pub fn set_frontend_settings(&self, settings: &FrontendSettings) -> Result<()> {
        self.json.set_frontend_settings(settings)
    }

    pub fn update_frontend_settings<F>(&self, f: F) -> Result<FrontendSettings>
    where
        F: FnOnce(&mut FrontendSettings) -> Result<()>,
    {
        self.json.update_frontend_settings(f)
    }

    pub fn get_backend_settings(&self) -> Result<BackendSettings> {
        self.json.get_backend_settings()
    }

    pub fn set_backend_settings(&self, settings: &BackendSettings) -> Result<()> {
        self.json.set_backend_settings(settings)
    }

    pub fn update_backend_settings<F>(&self, f: F) -> Result<BackendSettings>
    where
        F: FnOnce(&mut BackendSettings) -> Result<()>,
    {
        self.json.update_backend_settings(f)
    }

    pub fn set_enhanced_scan_enabled(&self, enabled: bool) -> Result<BackendSettings> {
        self.json.set_enhanced_scan_enabled(enabled)
    }

    pub fn next_owner_epoch(&self) -> Result<u64> {
        self.json.next_owner_epoch()
    }

    pub fn get_network_policy(&self) -> Result<NetworkPolicy> {
        self.json.get_network_policy()
    }

    pub fn save_network_policy(&self, policy: &NetworkPolicy) -> Result<()> {
        self.json.save_network_policy(policy)
    }

    pub fn get_sharing_settings(&self) -> Result<SharingSettings> {
        self.json.get_sharing_settings()
    }

    pub fn save_sharing_settings(&self, settings: &SharingSettings) -> Result<()> {
        self.json.save_sharing_settings(settings)
    }

    // ========== Library (SQLite) ==========

    pub fn get_list_library(&self, id: Option<Vec<LibraryId>>, parent_filter: &ParentFilter) -> Result<Vec<Library>> {
        let mut libraries = self.sqlite.get_list_library(id, parent_filter)?;
        self.attach_local_library_settings(&mut libraries)?;
        Ok(libraries)
    }

    /// User-facing tree reads exclude missing WebDAV nodes and their descendants.
    /// Internal recovery and settings retain `get_list_library` for stable identities.
    pub fn get_current_list_library(
        &self,
        id: Option<Vec<LibraryId>>,
        parent_filter: &ParentFilter,
    ) -> Result<Vec<Library>> {
        let mut libraries = self.sqlite.get_current_list_library(id, parent_filter)?;
        self.attach_local_library_settings(&mut libraries)?;
        Ok(libraries)
    }

    pub(crate) fn get_current_library_page(
        &self,
        query: &lianyin_share::structs::invoke::GetLibraryPageInvoke,
    ) -> Result<lianyin_share::structs::invoke::GetLibraryPageReturn> {
        let mut page = self.sqlite.get_library_page(query, true)?;
        self.attach_local_library_settings(&mut page.items)?;
        Ok(page)
    }

    pub(crate) fn get_root_library_page(
        &self,
        cursor: Option<lianyin_share::structs::invoke::LibraryCursor>,
        limit: u32,
    ) -> Result<lianyin_share::structs::invoke::GetLibraryPageReturn> {
        let mut page = self.sqlite.get_library_page(
            &lianyin_share::structs::invoke::GetLibraryPageInvoke {
                ids: None,
                parent_filter: ParentFilter::Root,
                cursor,
                limit,
            },
            false,
        )?;
        self.attach_local_library_settings(&mut page.items)?;
        Ok(page)
    }

    /// Navigation snapshot for public projection; excludes local source credentials/settings.
    pub(crate) fn current_library_navigation(&self) -> Result<Vec<Library>> {
        self.sqlite.get_current_list_library(None, &ParentFilter::Any)
    }

    /// Check a content request without loading navigation or counting songs.
    pub(crate) fn is_current_library_shared(&self, id: &str) -> Result<bool> {
        self.sqlite.is_current_library_shared(id)
    }

    fn attach_local_library_settings(&self, libraries: &mut [Library]) -> Result<()> {
        let roots = self.sqlite.attach_library_settings(libraries)?;
        for library in libraries.iter_mut() {
            let root = roots.get(&library.meta.id).map(String::as_str);
            library.private.scan_policy.retention = self.complete_copy_sender().library_retention(root);
        }
        if libraries.iter().any(|lib| lib.private.external.is_some()) {
            let sources = self.json.external_sources()?;
            for library in libraries {
                if let Some(summary) = library.private.external.as_mut() {
                    summary.source_id = roots
                        .get(&library.meta.id)
                        .and_then(|root| sources.libraries.get(root))
                        .map(|binding| binding.source_id.clone());
                }
            }
        }
        Ok(())
    }

    pub fn find_default_library(&self) -> Result<Option<Library>> {
        self.sqlite.find_default_library()
    }

    pub(crate) fn set_library_scan_policy(
        &self,
        patch: &lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke,
    ) -> Result<lianyin_share::structs::library::LibraryScanPolicy> {
        self.complete_copy_sender()
            .commit_root(&patch.library_id, || self.sqlite.set_library_scan_policy(patch))
    }

    pub(crate) fn retention_roots(&self) -> Result<std::collections::HashMap<String, RootRetention>> {
        self.sqlite.retention_roots()
    }

    pub fn create_library(&self, library: &Library) -> Result<()> {
        self.sqlite.create_library(library)?;
        if library.parent_id.is_none() {
            self.complete_copy_sender().refresh_policy(self);
        }
        Ok(())
    }

    pub(crate) fn find_subscribed_library(&self, endpoint_id: &str, origin_id: &str) -> Result<Option<Library>> {
        self.sqlite.find_subscribed_library(endpoint_id, origin_id)
    }

    /// Admit a subscription once, even if two callers have already fetched it.
    pub(crate) fn create_or_get_subscribed_library(&self, library: &Library) -> Result<(Library, bool)> {
        self.sqlite.create_or_get_subscribed_library(library)
    }

    pub fn update_library<F>(&self, library_id: LibraryId, cb: F) -> Result<Library>
    where
        F: Fn(Library) -> Result<Library>,
    {
        let (updated, refresh_retention) = self.sqlite.update_library(library_id, cb)?;
        if refresh_retention {
            self.complete_copy_sender().refresh_policy(self);
        }
        Ok(updated)
    }

    pub(crate) fn set_observed_library_cover(&self, library_id: &str, cover_hash: &str) -> Result<bool> {
        self.sqlite.set_observed_library_cover(library_id, cover_hash)
    }

    pub fn find_library_by_path(&self, path: &Path) -> Result<Option<Library>> {
        self.sqlite.find_library_by_path(path)
    }

    #[cfg(test)]
    pub(crate) fn delete_library(&self, library_id: LibraryId) -> Result<RemoveLibraryCommit> {
        let commit = self.sqlite.delete_library(library_id)?;
        self.complete_copy_sender().refresh_policy(self);
        Ok(commit)
    }

    #[cfg(test)]
    pub(crate) fn delete_library_tree(&self, library_id: &str) -> Result<RemoveLibraryCommit> {
        let commit = self.sqlite.delete_library_tree(library_id)?;
        self.complete_copy_sender().refresh_policy(self);
        Ok(commit)
    }

    pub(crate) fn subscribe_shared_library_tx(
        &self,
        library_id: &str,
        subscriber_endpoint_id: &str,
    ) -> std::result::Result<(), LibrarySubscribeError> {
        self.sqlite
            .subscribe_shared_library_tx(library_id, subscriber_endpoint_id)
    }

    pub(crate) fn remove_library_subtree_tx(&self, library_id: &str) -> Result<RemoveLibraryStoreOutcome> {
        let result = self.sqlite.remove_library_subtree_tx(library_id)?;
        if matches!(result, RemoveLibraryStoreOutcome::Removed(_)) {
            self.complete_copy_sender().refresh_policy(self);
        }
        Ok(result)
    }

    pub(crate) fn sidecar_lyrics_paths_under(&self, prefix: &str) -> Result<HashSet<String>> {
        self.sqlite.sidecar_lyrics_paths_under(prefix)
    }

    pub(crate) fn requeue_music_metadata_for_scan(&self, music_id: &MusicId, library_id: Option<&str>) -> Result<()> {
        self.sqlite.requeue_music_metadata_for_scan(music_id, library_id)
    }

    pub fn get_library_music_ids(&self, library_id: &str) -> Result<Vec<MusicId>> {
        self.sqlite.get_library_music_ids(library_id)
    }

    pub fn get_library_music_ids_recursive(&self, library_id: &str) -> Result<Vec<MusicId>> {
        self.sqlite.get_library_music_ids_recursive(library_id)
    }

    pub fn get_root_scrape_stats(&self, root_library_id: &str) -> Result<RootScrapeStatsSnapshot> {
        self.sqlite.get_root_scrape_stats(root_library_id)
    }

    pub fn root_has_unfinished_scrape(&self, root_library_id: &str) -> Result<bool> {
        self.sqlite.root_has_unfinished_scrape(root_library_id)
    }

    pub fn list_busy_root_library_ids(&self) -> Result<Vec<LibraryId>> {
        self.sqlite.list_busy_root_library_ids()
    }

    pub fn has_scannable_root_library(&self) -> Result<bool> {
        self.sqlite.has_scannable_root_library()
    }

    pub(crate) fn get_root_library_ids_for_music(&self, music_id: &str) -> Result<Vec<LibraryId>> {
        self.sqlite.get_root_library_ids_for_music(music_id)
    }

    pub fn get_root_library_id_for_music(&self, music_id: &str) -> Result<Option<LibraryId>> {
        self.sqlite.get_root_library_id_for_music(music_id)
    }

    #[cfg(test)]
    pub fn try_mark_root_scan_started(&self, root_library_id: &str) -> Result<bool> {
        self.sqlite.try_mark_root_scan_started(root_library_id)
    }

    pub(crate) fn try_mark_root_observation_started(&self, root: &str, allow_pending: bool) -> Result<bool> {
        self.sqlite.try_mark_root_observation_started(root, allow_pending)
    }

    pub(crate) fn finish_root_observation(&self, root: &str) -> Result<Option<Library>> {
        self.sqlite.finish_root_observation(root)
    }
}

pub(crate) struct MusiclistExportSnapshot {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Export snapshots retain identity and ordering for consistency checks"
        )
    )]
    pub musiclist_id: MusicListId,
    pub musiclist_name: String,
    pub entries: Vec<MusiclistExportEntry>,
}

pub(crate) struct MusiclistExportEntry {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Export snapshots retain identity and ordering for consistency checks"
        )
    )]
    pub entry_id: MusicListEntryId,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Export snapshots retain identity and ordering for consistency checks"
        )
    )]
    pub sort_order: i64,
    pub local_path: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug)]
pub(crate) struct QueueCopyCommit {
    pub playlist: MusicList,
    pub entry_id_map: HashMap<MusicListEntryId, MusicListEntryId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistImportCandidateSnapshot {
    pub(crate) candidates: Vec<PlaylistImportCandidate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaylistImportDraftCommitOutcome {
    Created,
    CandidateSnapshotChanged,
}

impl AppDb {
    // ========== Music List (SQLite) ==========

    pub fn get_collections(&self) -> Result<Vec<MusicList>> {
        self.sqlite.get_music_lists_by_kind_visible(&ListKind::Collection)
    }

    pub fn get_queues(&self) -> Result<Vec<MusicList>> {
        self.sqlite.get_music_lists_by_kind_visible(&ListKind::Queue)
    }

    pub fn get_music_list(&self, id: &str) -> Result<Option<MusicList>> {
        self.sqlite.get_music_list_visible(id)
    }

    pub(crate) fn get_musiclist_export_snapshot(&self, id: &MusicListId) -> Result<Option<MusiclistExportSnapshot>> {
        self.sqlite.get_musiclist_export_snapshot(id)
    }

    pub(crate) fn get_music_list_for_playback(&self, id: &str) -> Result<Option<MusicList>> {
        self.sqlite.get_music_list_for_playback(id)
    }

    pub fn get_music_list_display_meta(&self, id: &str) -> Result<Option<MusicListDisplayMeta>> {
        self.sqlite.get_music_list_display_meta(id)
    }

    pub(crate) fn get_music_list_display_meta_for_detail(&self, id: &str) -> Result<Option<MusicListDisplayMeta>> {
        self.sqlite.get_music_list_display_meta_for_detail(id)
    }

    pub fn get_favorited_collections(&self) -> Result<Vec<MusicList>> {
        self.sqlite.get_favorited_music_lists()
    }

    pub fn get_favorited_musiclists_for_sync(&self) -> Result<Vec<MusicList>> {
        self.sqlite.get_favorited_music_lists()
    }

    pub(crate) fn get_shared_collection_display_metas(&self) -> Result<Vec<MusicListDisplayMeta>> {
        self.sqlite.get_shared_collection_display_metas()
    }

    pub(crate) fn read_shared_musiclist(
        &self,
        id: &str,
        expected_revision: Option<&str>,
    ) -> Result<sqlite_store::SharedMusiclistRead> {
        self.sqlite.read_shared_musiclist(id, expected_revision)
    }

    pub fn get_local_collection_display_metas(&self) -> Result<Vec<MusicListDisplayMeta>> {
        self.sqlite.get_local_music_list_display_metas()
    }

    pub fn get_favorited_collection_display_metas(&self) -> Result<Vec<MusicListDisplayMeta>> {
        self.sqlite.get_favorited_music_list_display_meta()
    }

    pub fn create_music_list(&self, list: &MusicList) -> Result<()> {
        self.sqlite.create_music_list(list)
    }

    pub(crate) fn ensure_default_favorites_musiclist_insert_only(&self, candidate: &MusicList) -> Result<()> {
        if candidate.id != default_favorites_musiclist_id(self)? || !is_valid_default_favorites_musiclist(candidate) {
            anyhow::bail!("Invalid default Favorites music list candidate");
        }
        let stored = self.sqlite.ensure_music_list_insert_only(candidate)?;
        if !is_valid_default_favorites_musiclist(&stored) {
            anyhow::bail!("Favorites music list ID conflicts with an incompatible record");
        }
        Ok(())
    }

    pub(crate) fn create_music_list_tx(&self, list: &MusicList, music_ids: &[MusicId]) -> Result<()> {
        self.sqlite.create_music_list_tx(list, music_ids)
    }

    pub(crate) fn copy_queue_tx(
        &self,
        source_queue_id: &str,
        target: &MusicList,
        working_entry_ids: &[MusicListEntryId],
    ) -> Result<QueueCopyCommit> {
        self.sqlite.copy_queue_tx(source_queue_id, target, working_entry_ids)
    }

    pub(crate) fn get_playlist_import_candidate_snapshot(&self) -> Result<PlaylistImportCandidateSnapshot> {
        self.sqlite.get_playlist_import_candidate_snapshot()
    }

    pub(crate) fn create_import_draft_if_candidates_unchanged(
        &self,
        list: &MusicList,
        music_ids: &[MusicId],
        expected: &PlaylistImportCandidateSnapshot,
    ) -> Result<PlaylistImportDraftCommitOutcome> {
        self.sqlite
            .create_import_draft_if_candidates_unchanged(list, music_ids, expected)
    }

    pub(crate) fn store_snapshot(
        &self,
        list: &MusicList,
        tracks: &[(MusicId, Option<lianyin_share::structs::resource::CatalogEntryOrigin>)],
    ) -> Result<()> {
        self.sqlite.store_snapshot(list, tracks)
    }

    #[cfg(test)]
    pub(crate) fn upsert_remote_musiclist_snapshot_tx(&self, list: &MusicList, music_ids: &[MusicId]) -> Result<()> {
        self.sqlite.upsert_remote_musiclist_snapshot_tx(list, music_ids)
    }

    pub fn update_music_list(&self, list: &MusicList) -> Result<()> {
        self.sqlite.update_music_list(list)
    }

    pub fn update_shared_musiclist_and_refresh_revision(&self, list: &MusicList) -> Result<()> {
        self.sqlite.update_shared_musiclist_and_refresh_revision(list)
    }

    pub fn update_musiclist_shared_and_refresh_revision(&self, musiclist_id: &str, shared: bool) -> Result<()> {
        self.sqlite
            .update_musiclist_shared_and_refresh_revision(musiclist_id, shared)
    }

    pub(crate) fn update_music_list_user_edit(
        &self,
        id: &str,
        edit: impl FnOnce(&MusicList) -> Result<MusicList>,
    ) -> Result<MusiclistUserEditCommit> {
        self.sqlite.update_music_list_user_edit(id, edit)
    }

    pub fn delete_music_list(&self, id: &str) -> Result<()> {
        self.sqlite.delete_music_list(id)
    }

    pub(crate) fn delete_local_musiclist_tx(
        &self,
        musiclist_id: &str,
        default_musiclist_id: &str,
    ) -> Result<DeletedLocalMusiclist> {
        self.sqlite
            .delete_local_musiclist_tx(musiclist_id, default_musiclist_id)
    }

    #[cfg(test)]
    pub(crate) fn delete_visible_queue_tx(&self, queue_id: &str) -> Result<()> {
        self.sqlite.delete_visible_queue_tx(queue_id)
    }

    #[cfg(test)]
    pub(crate) fn remove_visible_queue_entry_tx(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<RemoveQueueEntryOutcome> {
        self.sqlite.remove_visible_queue_entry_tx(queue_id, entry_id)
    }

    pub(crate) fn delete_favorited_musiclist_tx(
        &self,
        musiclist_id: &str,
        expected_source: &ContentSource,
    ) -> Result<()> {
        self.sqlite.delete_favorited_musiclist_tx(musiclist_id, expected_source)
    }

    pub(crate) fn subscribe_shared_musiclist_tx(
        &self,
        musiclist_id: &str,
        subscriber_endpoint_id: &str,
    ) -> std::result::Result<(), MusiclistSubscribeError> {
        self.sqlite
            .subscribe_shared_musiclist_tx(musiclist_id, subscriber_endpoint_id)
    }

    pub(crate) fn cleanup_hidden_musiclist_drafts(&self) -> Result<usize> {
        self.sqlite.delete_all_hidden_import_drafts()
    }

    pub(crate) fn confirm_import_draft(&self, id: &str, override_name: Option<&str>) -> Result<MusicList> {
        self.sqlite.promote_hidden_import_draft(id, override_name)
    }

    pub(crate) fn cancel_import_draft(&self, id: &str) -> Result<()> {
        self.sqlite.delete_hidden_import_draft(id)
    }

    pub fn get_list_music_ids(&self, list_id: &str) -> Result<Vec<MusicId>> {
        self.sqlite.get_list_music_ids(list_id)
    }

    pub fn get_list_first_music_id(&self, list_id: &str) -> Result<Option<MusicId>> {
        self.sqlite.get_list_first_music_id(list_id)
    }

    pub(crate) fn get_list_entries(&self, list_id: &str) -> Result<Vec<(MusicListEntryId, MusicId)>> {
        self.sqlite.get_list_entries(list_id)
    }

    pub fn get_list_entry_ids(&self, list_id: &str) -> Result<Vec<MusicListEntryId>> {
        self.sqlite.get_list_entry_ids(list_id)
    }

    pub fn list_music_replace_all(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        self.sqlite.list_music_replace_all(list_id, music_ids)
    }

    pub fn list_music_replace_all_snapshot_only(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        self.sqlite.list_music_replace_all_snapshot_only(list_id, music_ids)
    }

    pub fn replace_favorited_musiclist_snapshot_tx(&self, input: &FavoritedMusiclistSnapshotInput) -> Result<()> {
        self.sqlite.replace_favorited_musiclist_snapshot_tx(input)
    }

    pub(crate) fn replace_favorited_musiclist_snapshot_guarded_tx(
        &self,
        persist: &GuardedFavoriteSnapshotPersist,
    ) -> Result<ContentSource> {
        self.sqlite.replace_favorited_musiclist_snapshot_guarded_tx(persist)
    }

    pub(crate) fn update_favorited_musiclist_source_guarded(
        &self,
        list: &MusicList,
        attempt_baseline_source: &ContentSource,
    ) -> Result<ContentSource> {
        self.sqlite
            .update_favorited_musiclist_source_guarded(list, attempt_baseline_source)
    }

    pub(crate) fn apply_favorited_musiclist_notification_guarded(
        &self,
        list_id: &str,
        sender_id: &str,
        content_id: &str,
        mark_source_deleted: bool,
        updated_at: DateTime<Utc>,
    ) -> Result<Option<ContentSource>> {
        self.sqlite.apply_favorited_musiclist_notification_guarded(
            list_id,
            sender_id,
            content_id,
            mark_source_deleted,
            updated_at,
        )
    }

    pub fn upsert_musiclist_revision(&self, record: &MusiclistRevisionRecord) -> Result<()> {
        self.sqlite.upsert_musiclist_revision(record)
    }

    pub fn get_musiclist_revision(&self, musiclist_id: &str) -> Result<Option<MusiclistRevisionRecord>> {
        self.sqlite.get_musiclist_revision(musiclist_id)
    }

    pub fn delete_musiclist_revision(&self, musiclist_id: &str) -> Result<()> {
        self.sqlite.delete_musiclist_revision(musiclist_id)
    }

    pub(crate) fn refresh_musiclist_revision(&self, list_id: &str) -> Result<MusiclistRevisionStatus> {
        self.sqlite.refresh_musiclist_revision(list_id)
    }

    pub fn list_music_append(&self, list_id: &str, music_ids: &[MusicId]) -> Result<()> {
        self.sqlite.list_music_append(list_id, music_ids)
    }

    pub fn list_music_remove(&self, entry_ids: &[MusicListEntryId]) -> Result<()> {
        self.sqlite.list_music_remove(entry_ids)
    }

    #[cfg(test)]
    pub(crate) fn get_music_like_state(&self, music_id: &MusicId) -> Result<GetMusicLikeStateReturn> {
        self.selected_like_state(music_id, None)
    }

    pub(crate) fn selected_like_state(
        &self,
        music_id: &MusicId,
        selection: Option<&TrackSelection>,
    ) -> Result<GetMusicLikeStateReturn> {
        let default_musiclist_id = default_favorites_musiclist_id(self)?;
        self.sqlite
            .selected_like_state(&default_musiclist_id, music_id, selection)
    }

    #[cfg(test)]
    pub(crate) fn set_music_liked(&self, music_id: &MusicId, is_liked: bool) -> Result<SetMusicLikedReturn> {
        Ok(self.set_music_liked_with_publication(music_id, is_liked)?.outcome)
    }

    #[cfg(test)]
    pub(crate) fn set_music_liked_with_publication(&self, id: &MusicId, liked: bool) -> Result<SetMusicLikedDbResult> {
        self.set_selected_liked(id, liked, None)
    }

    pub(crate) fn set_selected_liked(
        &self,
        music_id: &MusicId,
        is_liked: bool,
        selection: Option<&TrackSelection>,
    ) -> Result<SetMusicLikedDbResult> {
        let default_musiclist_id = default_favorites_musiclist_id(self)?;
        self.sqlite
            .set_selected_liked(&default_musiclist_id, music_id, is_liked, selection)
    }

    pub(crate) fn is_default_favorites_musiclist_id(&self, musiclist_id: &str) -> Result<bool> {
        Ok(default_favorites_musiclist_id(self)? == musiclist_id)
    }

    pub fn remove_list_entry_from_playlist(&self, list_id: &str, entry_id: &MusicListEntryId) -> Result<bool> {
        self.sqlite.remove_list_entry_from_playlist(list_id, entry_id)
    }

    pub(crate) fn query_musiclist_entries(
        &self,
        musiclist_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<GetMusiclistEntriesReturn> {
        let list = self
            .get_music_list_for_playback(musiclist_id)?
            .ok_or_else(|| anyhow::anyhow!("MusicList not found: {musiclist_id}"))?;
        if list.kind != ListKind::Collection
            || !matches!(
                list.source_type,
                SourceType::Explicit | SourceType::RemoteMusiclistSnapshot
            )
        {
            anyhow::bail!("musiclist_entries_not_readable");
        }
        let page = self.sqlite.query_playlist_tracks(musiclist_id, offset, limit)?;
        Ok(GetMusiclistEntriesReturn {
            items: page.items,
            total: page.total,
            has_more: page.has_more,
        })
    }

    #[cfg(test)]
    pub(crate) fn append_musiclist_entry(&self, list: &str, music: &MusicId) -> Result<MusiclistEntryMutationCommit> {
        self.append_musiclist_selection(list, music, None)
    }

    pub(crate) fn append_musiclist_selection(
        &self,
        musiclist_id: &str,
        music_id: &MusicId,
        selection: Option<&TrackSelection>,
    ) -> Result<MusiclistEntryMutationCommit> {
        let default_musiclist_id = default_favorites_musiclist_id(self)?;
        self.sqlite
            .append_musiclist_entry_tx(musiclist_id, music_id, &default_musiclist_id, selection)
    }

    pub(crate) fn remove_musiclist_entry(
        &self,
        musiclist_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<MusiclistEntryMutationCommit> {
        let default_musiclist_id = default_favorites_musiclist_id(self)?;
        self.sqlite
            .remove_musiclist_entry_tx(musiclist_id, entry_id, &default_musiclist_id)
    }

    pub(crate) fn move_musiclist_entry(
        &self,
        musiclist_id: &str,
        entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
    ) -> Result<MusiclistEntryMutationCommit> {
        let default_musiclist_id = default_favorites_musiclist_id(self)?;
        self.sqlite
            .move_musiclist_entry_tx(musiclist_id, entry_id, target, &default_musiclist_id)
    }

    pub fn list_music_rebalance(&self, list_id: &str) -> Result<()> {
        self.sqlite.list_music_rebalance(list_id)
    }

    pub fn query_playlist_tracks(&self, playlist_id: &str, offset: u32, limit: u32) -> Result<GetPlaylistTracksReturn> {
        self.sqlite.query_playlist_tracks(playlist_id, offset, limit)
    }

    pub fn get_all_playlist_tracks(
        &self,
        playlist_id: &str,
    ) -> Result<Vec<lianyin_share::structs::invoke::PlaylistTrackEntry>> {
        self.sqlite.get_all_playlist_tracks(playlist_id)
    }

    pub fn get_playlist_track_index(
        &self,
        playlist_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<GetPlaylistTrackIndexReturn> {
        self.sqlite.get_playlist_track_index(playlist_id, entry_id)
    }

    pub fn ensure_queue_working_order_initialized(&self, queue_id: &str) -> Result<()> {
        self.sqlite.ensure_queue_working_order_initialized(queue_id)
    }

    pub fn get_queue_working_order_meta(&self, queue_id: &str) -> Result<Option<QueueWorkingOrderMeta>> {
        self.sqlite.get_queue_working_order_meta(queue_id)
    }

    pub(crate) fn query_zone_queue_window(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
        expected: Option<&ZoneQueueReadVersion>,
    ) -> Result<sqlite_store::QueueTracksSnapshot> {
        self.sqlite.query_zone_queue_window(queue_id, offset, limit, expected)
    }

    pub(crate) fn query_zone_queue_page(
        &self,
        args: &lianyin_share::structs::invoke::GetZoneQueueWindowInvoke,
    ) -> Result<sqlite_store::QueueTracksSnapshot> {
        self.sqlite.query_zone_queue_page(args)
    }

    pub(crate) fn read_zone_entry_metadata(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
    ) -> Result<Vec<ZoneEntryMetadata>> {
        self.sqlite.read_zone_entry_metadata(queue_id, entry_ids)
    }

    pub(crate) fn resolve_zone_queue_entry(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<PlaylistTrackEntry> {
        self.sqlite.resolve_zone_queue_entry(queue_id, entry_id)
    }

    pub(crate) fn query_queue_tracks_snapshot(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<sqlite_store::QueueTracksSnapshot> {
        self.sqlite.query_queue_tracks_snapshot(queue_id, offset, limit)
    }

    pub fn query_queue_working_order_tracks(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<lianyin_share::structs::invoke::PlaylistTrackEntry>, u64)> {
        self.sqlite.query_queue_working_order_tracks(queue_id, offset, limit)
    }

    pub fn get_queue_working_order_track_index(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<Option<u64>> {
        self.sqlite.get_queue_working_order_track_index(queue_id, entry_id)
    }

    pub fn create_queue_working_order_shadow_epoch(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
        baseline_revision: u64,
    ) -> Result<u64> {
        self.sqlite
            .create_shadow_epoch_from_entries(queue_id, entry_ids, origin, baseline_revision)
    }

    pub fn replace_queue_working_order_with_entries(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
    ) -> Result<u64> {
        self.sqlite
            .replace_queue_working_order_with_entries(queue_id, entry_ids, origin)
    }

    pub fn replace_queue_working_order_with_entries_and_base_kind(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
        current_base_kind: Option<WorkingBaseKind>,
    ) -> Result<u64> {
        self.sqlite.replace_queue_working_order_with_entries_and_base_kind(
            queue_id,
            entry_ids,
            origin,
            current_base_kind,
        )
    }

    pub fn reset_queue_working_order_to_baseline(&self, queue_id: &str) -> Result<()> {
        self.sqlite.reset_queue_working_order_to_baseline(queue_id)
    }

    #[cfg(test)]
    pub(crate) fn move_queue_entry_with_authority(
        &self,
        queue_id: &str,
        moved_entry_id: &MusicListEntryId,
        target: &PlaylistMoveTarget,
        authority: QueueMoveWriteAuthority,
    ) -> Result<()> {
        self.sqlite
            .move_queue_entry_with_authority(queue_id, moved_entry_id, target, authority)
    }

    #[cfg(test)]
    pub(crate) fn read_queue_sorted_baseline_entry_ids(&self, queue_id: &str) -> Result<Vec<MusicListEntryId>> {
        self.sqlite.read_queue_sorted_baseline_entry_ids(queue_id)
    }

    pub fn get_queue_playback_state(&self, queue_id: &str) -> Result<Option<QueuePlaybackState>> {
        self.sqlite.get_queue_playback_state(queue_id)
    }

    pub fn upsert_queue_playback_state(&self, state: &QueuePlaybackState) -> Result<()> {
        self.sqlite.upsert_queue_playback_state(state)
    }

    pub fn delete_queue_playback_state(&self, queue_id: &str) -> Result<()> {
        self.sqlite.delete_queue_playback_state(queue_id)
    }

    pub fn promote_queue_working_order_shadow_epoch(
        &self,
        queue_id: &str,
        epoch: u64,
        expected_baseline_revision: u64,
        expected_base_ready_epoch: u64,
        origin: WorkingOrderOrigin,
    ) -> Result<bool> {
        self.sqlite.promote_shadow_epoch(
            queue_id,
            epoch,
            expected_baseline_revision,
            expected_base_ready_epoch,
            origin,
        )
    }

    // ========== Music (SQLite) ==========

    /// 按文件记录 ID 读取，不解析 canonical。
    pub fn get_music_file_detail(&self, music_id: &MusicId) -> Result<Option<Music>> {
        self.sqlite.get_music_file_detail(music_id)
    }

    pub(crate) fn correct_catalog_position(
        &self,
        edit: lianyin_share::structs::invoke::CorrectCatalogPositionInvoke,
    ) -> Result<lianyin_share::structs::invoke::CorrectCatalogPositionReturn> {
        self.sqlite.correct_catalog_position(edit)
    }

    #[cfg(test)]
    pub(crate) fn get_music_resource_detail(&self, target: &MusicFileDetailTarget) -> Result<Option<MusicFileDetail>> {
        self.sqlite.get_music_resource_detail(target)
    }

    pub(crate) fn get_music_resource_detail_for(
        &self,
        target: &MusicFileDetailTarget,
        original: Option<&MusicId>,
    ) -> Result<Option<MusicFileDetail>> {
        let mut result = self.sqlite.get_music_resource_detail_for(target, original)?;
        if let Some(detail) = result.as_mut()
            && let Some(file) = detail
                .resources
                .iter_mut()
                .find(|f| Some(f.observation.instance_id) == detail.selected_resource)
            && file.retention == lianyin_share::structs::resource::ResourceRetention::Cache
        {
            let (root, source_library) = self.sqlite.cache_origin(file.observation)?;
            file.cache_origin = Some(lianyin_share::structs::invoke::CachedAudioOrigin {
                source_library,
                retention: self
                    .complete_copy_sender()
                    .library_retention(root.as_deref())
                    .effective(),
            });
        }
        Ok(result)
    }

    pub(crate) fn playback_music(
        &self,
        requested: &MusicId,
        cursor: Option<&structs::query::PlayCursor>,
        member: Option<i64>,
        actual: Option<&MusicId>,
    ) -> Result<Option<Music>> {
        let entry = match cursor {
            Some(structs::query::PlayCursor::ExplicitEntry { entry_id }) => Some(entry_id),
            _ => None,
        };
        self.sqlite.playback_music(requested, entry, member, actual)
    }

    pub fn get_list_music(&self, ids: Vec<MusicId>) -> Result<Vec<Music>> {
        self.sqlite.get_list_music(ids)
    }

    pub(crate) fn get_music_metadata_updates(&self, ids: &[MusicId]) -> Result<Vec<MusicMeta>> {
        self.sqlite.get_music_metadata_updates(ids)
    }

    pub(crate) fn public_exact_music_qualification(
        &self,
        ids: &[MusicId],
    ) -> Result<std::collections::HashMap<MusicId, bool>> {
        self.sqlite.public_exact_music_qualification(ids)
    }

    pub(crate) fn is_public_exact_music(&self, id: &MusicId) -> Result<bool> {
        self.sqlite.is_public_exact_music(id)
    }

    pub(crate) fn get_public_exact_music_scopes(
        &self,
        requested_music_ids: &[MusicId],
    ) -> Result<Vec<PublicExactMusicScopeEntry>> {
        self.sqlite.get_public_exact_music_scopes(requested_music_ids)
    }

    pub(crate) fn get_catalog_update_source(&self, target: &CatalogUpdateTarget) -> Result<Option<ContentSource>> {
        self.sqlite.get_catalog_update_source(target)
    }

    pub(crate) fn set_catalog_subscription_auto_update(
        &self,
        target: &CatalogUpdateTarget,
        enabled: bool,
    ) -> Result<()> {
        self.sqlite.set_catalog_subscription_auto_update(target, enabled)
    }

    pub(crate) fn mark_catalog_update_attempt(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
    ) -> Result<()> {
        self.sqlite.mark_catalog_update_attempt(target, source)
    }

    pub(crate) fn observe_catalog_source_reachable(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
    ) -> Result<()> {
        self.sqlite.observe_catalog_source_reachable(target, source)
    }

    pub(crate) fn confirm_catalog_subscription(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
    ) -> Result<()> {
        self.sqlite.confirm_catalog_subscription(target, source)
    }

    pub(crate) fn settle_catalog_update(&self, source: &ContentSource, view: &CatalogUpdateView) -> Result<()> {
        self.sqlite.settle_catalog_update(source, view)
    }

    pub(crate) fn position_updates(&self) -> Arc<tokio::sync::Notify> {
        self.sqlite.position_updates.clone()
    }

    pub(crate) fn take_position_updates(&self) -> Result<Vec<MusicId>> {
        self.sqlite.take_position_updates()
    }

    pub(crate) fn backfill_positions(&self, limit: usize) -> Result<bool> {
        self.sqlite.backfill_positions(limit)
    }

    pub(crate) fn settle_catalog_update_with_inventory(
        &self,
        source: &ContentSource,
        view: &CatalogUpdateView,
        inventory: Option<&CatalogLibraryInventory>,
    ) -> Result<bool> {
        self.sqlite
            .settle_catalog_update_with_inventory(source, view, inventory)
    }

    pub(crate) fn prepare_exact_catalog_update_page(
        &self,
        source_endpoint_id: &str,
        summaries: &[SharedMusicSummary],
    ) -> Result<CatalogPageCommit> {
        self.sqlite
            .prepare_exact_catalog_update_page(source_endpoint_id, summaries)
    }

    pub(crate) fn decide_exact_catalog_update_page(
        &self,
        source_endpoint_id: &str,
        previews: &[CatalogMetadataDifference],
        decision: &CatalogUpdateDecision,
    ) -> Result<CatalogReviewCommit> {
        self.sqlite
            .decide_exact_catalog_update_page(source_endpoint_id, previews, decision)
    }

    pub(crate) fn catalog_retry_origins(
        &self,
        library: &str,
        endpoint: &str,
        ids: &[MusicId],
    ) -> Result<BTreeMap<MusicId, Vec<CatalogEntryOrigin>>> {
        self.sqlite.catalog_retry_origins(library, endpoint, ids)
    }

    pub(crate) fn prepare_catalog_update_page(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
        summaries: &[SharedMusicSummary],
    ) -> Result<CatalogPageCommit> {
        self.sqlite.prepare_catalog_update_page(target, source, summaries)
    }

    pub(crate) fn decide_catalog_update_page(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
        previews: &[CatalogMetadataDifference],
        decision: &CatalogUpdateDecision,
    ) -> Result<CatalogReviewCommit> {
        self.sqlite
            .decide_catalog_update_page(target, source, previews, decision)
    }

    pub fn get_all_music_ids(&self) -> Result<Vec<MusicId>> {
        self.sqlite.get_all_music_ids()
    }

    pub fn update_music(&self, music: Music) -> Result<Music> {
        self.sqlite.update_music(music)
    }

    pub fn batch_insert_music(&self, musics: Vec<Music>) -> Result<()> {
        self.sqlite.batch_insert_music(musics)
    }

    /// DROP 3 个 music_fts trigger（批量写入前调用，避免逐行 FTS 写入）
    pub fn drop_fts_triggers(&self) -> Result<()> {
        self.sqlite.drop_fts_triggers()
    }

    /// 重装 3 个 music_fts trigger（批量写入结束或错误恢复时调用）
    pub fn reinstall_fts_triggers(&self) -> Result<()> {
        self.sqlite.reinstall_fts_triggers()
    }

    /// 全量重建 music_fts 索引（批量写入完成后调用）
    pub fn rebuild_fts_index(&self) -> Result<()> {
        self.sqlite.rebuild_fts_index()
    }

    #[cfg(test)]
    pub(crate) fn resolve_music_identity(&self, music_id: &MusicId) -> Result<Option<MusicId>> {
        self.sqlite.resolve_music_identity(music_id)
    }

    pub(crate) fn resolve_music_resources(&self, music_id: &MusicId) -> Result<Vec<ResourceReadCandidate>> {
        Ok(merge_music_resource_candidates(
            self.sqlite.resolve_music_resources(music_id)?,
            self.sqlite.external_candidates(music_id)?,
        ))
    }

    #[cfg(test)]
    pub(crate) fn claim_next_resource_metadata(&self) -> Result<Option<ResourceMetadataTask>> {
        self.sqlite.claim_next_resource_metadata()
    }

    pub(crate) fn claim_resource_metadata_outside_sources(
        &self,
        reading: &str,
        sources: &str,
    ) -> Result<Option<ResourceMetadataTask>> {
        self.sqlite.claim_resource_metadata_outside_sources(reading, sources)
    }

    #[cfg(test)]
    pub(crate) fn claim_next_resource_hash(&self) -> Result<Option<ResourceHashTask>> {
        self.sqlite.claim_next_resource_hash()
    }

    pub(crate) fn claim_resource_hash_outside_sources(
        &self,
        reading: &str,
        sources: &str,
    ) -> Result<Option<ResourceHashTask>> {
        self.sqlite.claim_resource_hash_outside_sources(reading, sources)
    }

    pub(crate) fn fill_resource_playback_duration(
        &self,
        observation: lianyin_share::structs::resource::ResourceObservation,
        duration_ms: u32,
    ) -> Result<Option<MusicId>> {
        self.sqlite.fill_resource_playback_duration(observation, duration_ms)
    }

    pub(crate) fn request_completed_resource_hash(
        &self,
        observation: lianyin_share::structs::resource::ResourceObservation,
    ) -> Result<bool> {
        self.sqlite.request_completed_resource_hash(observation)
    }

    pub(crate) fn resource_metadata_is_basic(
        &self,
        instance: lianyin_share::structs::resource::ResourceInstanceId,
    ) -> Result<bool> {
        self.sqlite.resource_metadata_is_basic(instance)
    }

    pub(crate) fn prepare_resource_hash(
        &self,
        task: &ResourceHashTask,
        version: ResourceFileVersion,
    ) -> Result<Option<ResourceHashTask>> {
        self.sqlite.prepare_resource_hash(task, version)
    }

    pub(crate) fn fail_resource_hash(&self, task: &ResourceHashTask) -> Result<bool> {
        self.sqlite.fail_resource_hash(task)
    }

    pub(crate) fn requeue_resource_hash(&self, task: &ResourceHashTask) -> Result<bool> {
        self.sqlite.requeue_resource_hash(task)
    }

    pub(crate) fn reset_in_progress_resource_hashes(&self) -> Result<usize> {
        self.sqlite.reset_in_progress_resource_hashes()
    }

    pub(crate) fn claim_resource_metadata_for_refresh(
        &self,
        observation: ResourceObservation,
    ) -> Result<Option<ResourceMetadataTask>> {
        self.sqlite.claim_resource_metadata_for_refresh(observation)
    }

    pub(crate) fn prepare_resource_metadata(
        &self,
        task: &ResourceMetadataTask,
        version: ResourceFileVersion,
    ) -> Result<Option<ResourceMetadataTask>> {
        self.sqlite.prepare_resource_metadata(task, version)
    }

    #[cfg(test)]
    pub(crate) fn commit_resource_metadata(
        &self,
        task: &ResourceMetadataTask,
        music: &Music,
    ) -> Result<Option<ResourceMetadataTask>> {
        self.sqlite.commit_resource_metadata(task, music)
    }

    pub(crate) fn commit_resource_metadata_with_covers(
        &self,
        task: &ResourceMetadataTask,
        music: &Music,
        cover: &lianyin_media::metadata::AuxiliaryResult<Vec<u8>>,
    ) -> Result<Option<ResourceMetadataTask>> {
        use lianyin_media::metadata::AuxiliaryResult;
        let files = lianyin_share::cover::cover_files()?;
        let covers_extracted = match cover {
            AuxiliaryResult::Ready(bytes) => match files.publish(&music.meta.cover_hash, bytes) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(%error, "cover publication failed; preserving existing artwork");
                    false
                }
            },
            AuxiliaryResult::Empty => true,
            AuxiliaryResult::NotRequested | AuxiliaryResult::Failed(_) => false,
        };
        self.sqlite
            .commit_resource_metadata_with_covers(task, music, covers_extracted)
    }

    pub(crate) fn commit_resource_lyrics(
        &self,
        task: &ResourceMetadataTask,
        row: Option<MusicLyricsRow>,
    ) -> Result<Option<bool>> {
        self.sqlite.commit_resource_lyrics(task, row)
    }

    pub(crate) fn finish_resource_metadata(&self, task: &ResourceMetadataTask, succeeded: bool) -> Result<bool> {
        self.sqlite.finish_resource_metadata(task, succeeded)
    }

    pub(crate) fn requeue_resource_metadata(&self, task: &ResourceMetadataTask) -> Result<bool> {
        self.sqlite.requeue_resource_metadata(task)
    }

    #[cfg(test)]
    pub(crate) fn observe_local_resources(
        &self,
        musics: &[(Music, ResourceFileVersion)],
    ) -> Result<Vec<ResourceObservation>> {
        self.sqlite.observe_local_resources(musics)
    }

    pub(crate) fn observe_opened_files(
        &self,
        files: Vec<(PathBuf, ResourceFileVersion)>,
    ) -> Result<(Vec<ObservedAudioFile>, bool)> {
        self.sqlite.observe_opened_files(files)
    }

    pub(crate) fn observe_scan_page(
        &self,
        musics: &[(
            Music,
            ResourceFileVersion,
            Option<ResourceObservation>,
            Option<ScanPathGuard>,
        )],
    ) -> Result<ScanPageCommit> {
        anyhow::ensure!(
            musics
                .iter()
                .all(|(_, _, expected, guard)| expected.is_some() || guard.is_some()),
            "scan admission requires a path guard for every unregistered observation"
        );
        self.sqlite
            .observe_local_resources_guarded_iter(
                musics
                    .iter()
                    .map(|(music, version, expected, guard)| (music, *version, *expected, guard.as_ref())),
            )
            .map(|(observations, changed_libraries)| ScanPageCommit {
                observed: !observations.is_empty(),
                changed_libraries,
            })
    }

    pub(crate) fn observe_scan_resource(
        &self,
        music: &Music,
        version: ResourceFileVersion,
        guard: &ScanPathGuard,
    ) -> Result<ScanPageCommit> {
        self.sqlite
            .observe_local_resources_guarded_iter([(music, version, None, Some(guard))])
            .map(|(observations, changed_libraries)| ScanPageCommit {
                observed: !observations.is_empty(),
                changed_libraries,
            })
    }

    pub(crate) fn confirm_resource_content(
        &self,
        observation: ResourceObservation,
        key: &FileContentKey,
    ) -> Result<ResourceContentConfirmation> {
        self.sqlite.confirm_resource_content(observation, key)
    }

    pub(crate) fn mark_scan_resource_missing(
        &self,
        observation: ResourceObservation,
    ) -> Result<(Option<MusicId>, BTreeSet<String>)> {
        self.sqlite.mark_scan_resource_missing(observation)
    }

    pub(crate) fn mark_local_resource_missing(&self, observation: ResourceObservation) -> Result<Option<MusicId>> {
        self.sqlite.mark_local_resource_missing(observation)
    }

    pub fn update_music_scrape_status(&self, music_id: &str, status: &music::ScrapeStatus) -> Result<()> {
        self.sqlite.update_music_scrape_status(music_id, status)
    }

    pub fn get_pending_scrape_music(&self, limit: usize) -> Result<Vec<(String, String)>> {
        self.sqlite.get_pending_scrape_music(limit)
    }

    pub(crate) fn missing_scan_candidates(
        &self,
        root: &Path,
        depth: MissingScanDepth,
        needs_check: impl Fn(&Path) -> bool,
    ) -> Result<Vec<(String, ResourceObservation)>> {
        self.sqlite.missing_scan_candidates(root, depth, needs_check)
    }

    #[cfg(test)]
    pub fn delete_music_by_ids(&self, ids: &[String]) -> Result<()> {
        self.sqlite.delete_music_by_ids(ids)
    }

    #[cfg(test)]
    pub(crate) fn get_music_lyrics_row(&self, requested_music_id: &MusicId) -> Result<Option<MusicLyricsRow>> {
        self.sqlite.get_music_lyrics_row(requested_music_id)
    }

    pub(crate) fn resolve_music_lyrics_row(
        &self,
        requested_music_id: &MusicId,
    ) -> Result<Option<(MusicId, Option<MusicLyricsRow>)>> {
        self.sqlite.resolve_music_lyrics_row(requested_music_id)
    }

    #[cfg(test)]
    pub(crate) fn upsert_music_lyrics(&self, row: &MusicLyricsRow) -> Result<()> {
        self.sqlite.upsert_music_lyrics(row)
    }

    #[cfg(test)]
    pub(crate) fn replace_resolved_music_lyrics(
        &self,
        requested_music_id: &MusicId,
        row: Option<MusicLyricsRow>,
    ) -> Result<Option<MusicId>> {
        self.sqlite.replace_resolved_music_lyrics(requested_music_id, row)
    }

    pub fn dedup_from_meta(&self, items: &[music::MusicMeta], endpoint_id: &str) -> Result<()> {
        self.sqlite.dedup_from_meta(items, endpoint_id)
    }

    pub(crate) fn project_catalog_response(
        &self,
        items: Vec<MusicMeta>,
        admitted: &[(usize, i64)],
    ) -> Result<Vec<IncomingCatalogTrack>> {
        self.sqlite.project_catalog_response(items, admitted)
    }

    pub fn localize_remote_music_batch(
        &self,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
    ) -> Result<RemoteMusicLocalizationResult> {
        self.sqlite.localize_remote_music_batch(endpoint_id, inputs)
    }

    pub fn revoke_endpoint_from_music(&self, endpoint_id: &str) -> Result<usize> {
        self.sqlite.revoke_endpoint_from_music(endpoint_id)
    }

    pub fn find_endpoints_for_covers(&self, cover_hashes: &[String]) -> Result<HashMap<String, RemoteSource>> {
        self.sqlite.find_endpoints_for_covers(cover_hashes)
    }

    pub fn find_local_music_ids_by_cover_hashes(&self, cover_hashes: &[String]) -> Result<Vec<String>> {
        self.sqlite.find_local_music_ids_by_cover_hashes(cover_hashes)
    }

    pub fn reset_scrape_status_to_pending(&self, music_ids: &[String]) -> Result<Vec<String>> {
        self.sqlite.reset_scrape_status_to_pending(music_ids)
    }

    pub fn reset_failed_scrape_status_in_root(&self, root_library_id: &str) -> Result<Vec<String>> {
        self.sqlite.reset_failed_scrape_status_in_root(root_library_id)
    }

    // ========== Music Query (SQLite) ==========

    pub(crate) fn catalog_page(
        &self,
        query: &lianyin_share::structs::query::GetLibraryMusicsQuery,
        filter: &str,
    ) -> Result<PaginatedMusics> {
        self.sqlite.catalog_page(query, filter)
    }

    pub fn query_library_musics(
        &self,
        library_id: &str,
        cursor: Option<&MusicCursor>,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        range: impl Into<CatalogRange>,
        include_total: bool,
    ) -> Result<PaginatedMusics> {
        self.sqlite
            .query_library_musics(library_id, cursor, limit, sort_by, sort_order, range, include_total)
    }

    pub fn query_public_shared_library_musics(
        &self,
        library_id: &str,
        cursor: Option<&MusicCursor>,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        has_file: bool,
        include_total: bool,
    ) -> Result<PaginatedMusics> {
        self.sqlite.query_public_shared_library_musics(
            library_id,
            cursor,
            limit,
            sort_by,
            sort_order,
            has_file,
            include_total,
        )
    }

    pub fn public_catalog_album_detail(
        &self,
        query: &lianyin_share::structs::query::GetAlbumTracksQuery,
    ) -> Result<lianyin_share::structs::query::AlbumDetailPayload> {
        self.sqlite.public_catalog_album_detail(query)
    }
    pub fn public_catalog_artist_detail(
        &self,
        query: &lianyin_share::structs::query::GetArtistTracksQuery,
    ) -> Result<lianyin_share::structs::query::ArtistDetailPayload> {
        self.sqlite.public_catalog_artist_detail(query)
    }
    pub fn catalog_album_detail(
        &self,
        query: &lianyin_share::structs::query::GetAlbumTracksQuery,
    ) -> Result<lianyin_share::structs::query::AlbumDetailPayload> {
        self.sqlite.catalog_album_detail(query)
    }
    pub fn catalog_artist_detail(
        &self,
        query: &lianyin_share::structs::query::GetArtistTracksQuery,
    ) -> Result<lianyin_share::structs::query::ArtistDetailPayload> {
        self.sqlite.catalog_artist_detail(query)
    }

    pub fn query_album_tracks(&self, album: &str, album_artist: &str) -> Result<Vec<MusicMeta>> {
        self.sqlite.query_album_tracks(album, album_artist)
    }

    pub fn query_artist_tracks(&self, artist: &str) -> Result<Vec<MusicMeta>> {
        self.sqlite.query_artist_tracks(artist)
    }

    pub fn query_ordered_music_ids_for_library_scope(
        &self,
        library_id: &str,
        include_children: bool,
        sort_by: &SortField,
        sort_order: &SortOrder,
        range: impl Into<CatalogRange>,
    ) -> Result<Vec<MusicId>> {
        self.sqlite
            .query_ordered_music_ids_for_library_scope(library_id, include_children, sort_by, sort_order, range)
    }

    pub fn query_ordered_music_ids_for_album(
        &self,
        album_name: &str,
        album_artist: Option<&str>,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<MusicId>> {
        self.sqlite
            .query_ordered_music_ids_for_album(album_name, album_artist, sort_by, sort_order)
    }

    pub fn query_ordered_music_ids_for_artist(
        &self,
        artist_name: &str,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<MusicId>> {
        self.sqlite
            .query_ordered_music_ids_for_artist(artist_name, sort_by, sort_order)
    }

    pub fn query_ordered_music_ids_for_explicit_ids(
        &self,
        music_ids: &[MusicId],
        sort_by: &SortField,
        sort_order: &SortOrder,
        has_file: bool,
    ) -> Result<Vec<MusicId>> {
        self.sqlite
            .query_ordered_music_ids_for_explicit_ids(music_ids, sort_by, sort_order, has_file)
    }

    pub fn resolve_complete_source_music_ids(&self, descriptor: &CompleteSourceDescriptor) -> Result<Vec<MusicId>> {
        self.sqlite.resolve_complete_source_music_ids(descriptor)
    }

    pub(crate) fn selection_current(&self, music: &MusicId, selection: &TrackSelection) -> Result<bool> {
        self.sqlite.selection_current(music, selection)
    }
    pub(crate) fn resolve_complete_source_tracks(
        &self,
        descriptor: &CompleteSourceDescriptor,
    ) -> Result<Vec<CatalogTrackRef>> {
        self.sqlite.resolve_complete_source_tracks(descriptor)
    }
    pub(crate) fn order_catalog_tracks(
        &self,
        tracks: &[CatalogTrackRef],
        field: &SortField,
        order: &SortOrder,
    ) -> Result<Vec<CatalogTrackRef>> {
        self.sqlite.order_catalog_tracks(tracks, field, order, false)
    }

    // ========== Scrape (SQLite) ==========

    pub fn request_scrape_priority(&self, music_ids: &[MusicId]) -> Result<Vec<String>> {
        self.sqlite.request_scrape_priority(music_ids)
    }

    pub fn reset_in_progress_scrape(&self) -> Result<usize> {
        self.sqlite.reset_in_progress_scrape()
    }

    pub fn is_scrape_queue_empty(&self) -> Result<bool> {
        self.sqlite.is_scrape_queue_empty()
    }

    pub fn recompute_scrape_ready_all(&self) -> Result<usize> {
        self.sqlite.recompute_scrape_ready_all()
    }

    pub fn reset_stale_scanning_libraries(&self) -> Result<usize> {
        self.sqlite.reset_stale_scanning_libraries()
    }

    // ========== Sync / Subscribers (SQLite) ==========

    pub fn count_total_subscribers(&self) -> Result<u32> {
        self.sqlite.count_total_subscribers()
    }

    pub fn get_pending_operations(&self, endpoint_id: &str) -> Result<Vec<(i64, String, String, i32)>> {
        self.sqlite.get_pending_operations(endpoint_id)
    }

    pub fn remove_pending_operation(&self, id: i64) -> Result<()> {
        self.sqlite.remove_pending_operation(id)
    }

    pub fn increment_pending_retry_count(&self, id: i64) -> Result<()> {
        self.sqlite.increment_pending_retry_count(id)
    }

    pub fn add_pending_operation(&self, endpoint_id: &str, operation: &str, payload: &str) -> Result<()> {
        self.sqlite.add_pending_operation(endpoint_id, operation, payload)
    }

    pub fn add_subscriber(&self, content_type: &str, content_id: &str, subscriber_endpoint_id: &str) -> Result<()> {
        self.sqlite
            .add_subscriber(content_type, content_id, subscriber_endpoint_id)
    }

    pub(crate) fn library_change_subscribers(
        &self,
        changed: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        self.sqlite.library_change_subscribers(changed)
    }

    pub fn get_subscribers(&self, content_type: &str, content_id: &str) -> Result<Vec<String>> {
        self.sqlite.get_subscribers(content_type, content_id)
    }

    pub fn remove_subscriber(&self, content_type: &str, content_id: &str, subscriber_endpoint_id: &str) -> Result<()> {
        self.sqlite
            .remove_subscriber(content_type, content_id, subscriber_endpoint_id)
    }

    pub fn remove_all_subscribers_for_content(&self, content_type: &str, content_id: &str) -> Result<()> {
        self.sqlite.remove_all_subscribers_for_content(content_type, content_id)
    }

    pub fn remove_all_subscriptions_for_endpoint(&self, subscriber_endpoint_id: &str) -> Result<()> {
        self.sqlite
            .remove_all_subscriptions_for_endpoint(subscriber_endpoint_id)
    }

    // ========== Query (SQLite) ==========

    pub fn query_albums(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        range: impl Into<CatalogRange>,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        self.sqlite
            .query_albums(library_id, offset, limit, range, sort_by, sort_order)
    }

    pub fn query_public_shared_library_albums(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        has_file: bool,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        self.sqlite
            .query_public_shared_library_albums(library_id, offset, limit, has_file, sort_by, sort_order)
    }

    pub fn query_artists(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        range: impl Into<CatalogRange>,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        self.sqlite
            .query_artists(library_id, offset, limit, range, sort_by, sort_order)
    }

    pub fn query_public_shared_library_artists(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        has_file: bool,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        self.sqlite
            .query_public_shared_library_artists(library_id, offset, limit, has_file, sort_by, sort_order)
    }

    pub fn query_list_tracks(
        &self,
        list_id: &str,
        offset: u32,
        limit: u32,
        sort_by: Option<&SortField>,
        sort_order: Option<&SortOrder>,
    ) -> Result<PaginatedMusics> {
        self.sqlite
            .query_list_tracks(list_id, offset, limit, sort_by, sort_order)
    }

    pub fn search_musics(&self, keyword: &str, offset: u32, limit: u32) -> Result<PaginatedMusics> {
        self.sqlite.search_musics(keyword, offset, limit)
    }

    pub fn search_musics_scoped(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        library_id: Option<&str>,
    ) -> Result<PaginatedMusics> {
        self.sqlite.search_musics_scoped(keyword, offset, limit, library_id)
    }

    pub fn search_public_shared_musics(&self, keyword: &str, offset: u32, limit: u32) -> Result<PaginatedMusics> {
        self.sqlite.search_public_shared_musics(keyword, offset, limit)
    }

    pub fn search_musics_exact(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedMusics> {
        self.sqlite
            .search_musics_exact(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn search_musics_exact_scoped(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        library_id: Option<&str>,
    ) -> Result<PaginatedMusics> {
        self.sqlite
            .search_musics_exact_scoped(keyword, offset, limit, sort_by, sort_order, library_id)
    }

    pub fn search_public_shared_musics_exact(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedMusics> {
        self.sqlite
            .search_public_shared_musics_exact(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn search_albums(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        self.sqlite.search_albums(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn search_public_shared_albums(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        self.sqlite
            .search_public_shared_albums(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn search_artists(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        self.sqlite.search_artists(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn search_public_shared_artists(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        self.sqlite
            .search_public_shared_artists(keyword, offset, limit, sort_by, sort_order)
    }

    pub fn reorder_list_musics(&self, list_id: &str, sort_field: &SortField, sort_order: &SortOrder) -> Result<()> {
        self.sqlite.reorder_list_musics(list_id, sort_field, sort_order)
    }

    // ========== Music List Helpers (SQLite) ==========

    pub fn find_queue_by_source(
        &self,
        source_type: &SourceType,
        source_filter: &serde_json::Value,
    ) -> Result<Option<MusicList>> {
        self.sqlite.find_queue_by_source(source_type, source_filter)
    }

    pub fn find_queues_by_source(
        &self,
        source_type: &SourceType,
        source_filter: &serde_json::Value,
    ) -> Result<Vec<MusicList>> {
        self.sqlite.find_queues_by_source(source_type, source_filter)
    }

    // ========== Music Misc (SQLite) ==========

    pub fn get_local_ids_by_remote_ids(
        &self,
        endpoint_id: &str,
        remote_ids: &[&str],
    ) -> Result<HashMap<String, MusicId>> {
        self.sqlite.get_local_ids_by_remote_ids(endpoint_id, remote_ids)
    }

    pub(crate) fn complete_copy_sender(&self) -> &crate::resource_publication::PublicationSender {
        &self.complete_copy_sender
    }

    pub(crate) fn resource_publication_confirmation(&self, music_id: &MusicId) -> Result<ResourceContentConfirmation> {
        self.sqlite.resource_publication_confirmation(music_id)
    }

    #[cfg(test)]
    pub(crate) fn register_acquired_music_resource(
        &self,
        input: &AcquiredMusicResourceInput,
    ) -> Result<lianyin_share::structs::resource::ResourceContentConfirmation> {
        self.sqlite.register_acquired_music_resource(input)
    }

    pub(crate) fn music_resource_content_key(
        &self,
        music_id: &MusicId,
    ) -> Result<Option<structs::resource::FileContentKey>> {
        self.sqlite.music_resource_content_key(music_id)
    }

    pub(crate) fn playback_position(
        &self,
        id: &MusicId,
        entry: Option<&structs::music::MusicListEntryId>,
    ) -> Result<Option<PlaybackPosition>> {
        self.sqlite.playback_position(id, entry)
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn admit_track_candidate(
        &self,
        member: i64,
        endpoint: &str,
        hit: &structs::request::ResourceTrackCandidate,
        active: impl FnOnce() -> bool,
    ) -> Result<MusicId> {
        self.sqlite.admit_track_candidate(member, endpoint, hit, active)
    }

    #[cfg(not(feature = "local-preview"))]
    pub(crate) fn public_track_candidates(
        &self,
        original: &structs::resource::ResourceSourceBasis,
    ) -> Result<Vec<structs::request::ResourceTrackCandidate>> {
        self.sqlite.public_track_candidates(original)
    }

    pub(crate) fn public_music_for_content_key(
        &self,
        key: &structs::resource::FileContentKey,
    ) -> Result<Option<MusicId>> {
        self.sqlite.public_music_for_content_key(key)
    }

    pub(crate) fn local_resources_for_content_key(
        &self,
        key: &lianyin_share::structs::resource::FileContentKey,
    ) -> Result<Vec<lianyin_share::structs::resource::ResourceReadCandidate>> {
        self.sqlite.local_resources_for_content_key(key)
    }

    #[cfg(test)]
    pub(crate) fn adopt_readable_resource(
        &self,
        music_id: &MusicId,
        observation: ResourceObservation,
        key: &lianyin_share::structs::resource::FileContentKey,
    ) -> Result<lianyin_share::structs::resource::ResourceContentConfirmation> {
        self.adopt_readable_resource_with_facts(
            music_id,
            observation,
            key,
            CopyPurpose::Acquisition {
                destination: lianyin_share::structs::resource::ResourceRetention::Cache,
                facts: &AcquiredFileFacts::default(),
                promoting: None,
            },
        )
    }

    pub(crate) fn compensate_failed_resource_publication(
        &self,
        input: &AcquiredMusicResourceInput,
        part_path: &Path,
    ) -> Result<ResourcePublicationCompensation> {
        self.sqlite.compensate_failed_resource_publication(input, part_path)
    }

    pub(crate) fn get_music_scan_page(&self, paths: &[String]) -> Result<MusicScanPage> {
        self.sqlite.get_music_scan_page(paths)
    }

    pub(crate) fn find_audio_for_sidecar(&self, sidecar: &Path) -> Result<Vec<(MusicId, Option<String>)>> {
        self.sqlite.find_audio_for_sidecar(sidecar)
    }

    #[cfg(test)]
    pub(crate) fn find_music_scan_entry_by_local_path(&self, local_path: &Path) -> Result<Option<MusicScanIndexEntry>> {
        self.sqlite.find_music_scan_entry_by_local_path(local_path)
    }

    // ========== Bulk Clear (JSON) ==========

    pub fn clear_all_device_configs(&self) -> Result<usize> {
        self.json.clear_all_device_configs()
    }

    pub fn clear_all_zone_configs(&self) -> Result<usize> {
        self.json.clear_all_zone_configs()
    }

    // ========== Permissions ==========

    /// Tighten permissions on existing JSON files and config directory.
    ///
    /// Returns an isolated commercial-state failure kind when only the
    /// optional commercial file could not be converged.
    pub fn converge_existing_permissions(&self) -> Result<Option<std::io::ErrorKind>> {
        self.json.converge_existing_permissions()
    }

    // ========== Factory Reset ==========

    /// Create the `reset_in_progress` marker before initiating factory reset.
    pub fn begin_factory_reset_marker(&self) -> Result<()> {
        self.json.begin_factory_reset_marker()
    }

    /// Persist the first reset choice.
    /// Recording failure must be reported before requesting runtime shutdown.
    pub(crate) fn request_factory_reset(&self, mode: FactoryResetMode) -> Result<()> {
        self.json.request_factory_reset(FactoryResetIntent::Settings { mode })
    }

    /// Bootstrap alone also resets its editable display name before consuming intent.
    pub(crate) fn request_bootstrap_factory_reset(&self, keep_covers: bool) -> Result<()> {
        self.json.request_factory_reset(FactoryResetIntent::CoverChoice {
            keep_covers,
            clear_bootstrap_display_name: true,
        })
    }

    /// Complete the persisted reset after writers stop, or during profile open.
    /// Any failed cleanup leaves the original intent available for startup retry.
    pub(crate) fn complete_factory_reset(&self) -> Result<bool> {
        let Some(marker) = self.json.factory_reset_marker()? else {
            return Ok(false);
        };

        self.sqlite
            .factory_reset()
            .context("Failed to reset SQLite profile data")?;

        let (mode, directories): (_, &[&str]) = match marker {
            FactoryResetMarker::Requested(FactoryResetIntent::Settings {
                mode: FactoryResetMode::Basic,
            }) => (Some(FactoryResetMode::Basic), &["audio-cache"]),
            FactoryResetMarker::Requested(FactoryResetIntent::Settings {
                mode: FactoryResetMode::Full,
            }) => (Some(FactoryResetMode::Full), &["audio-cache", "covers", "library"]),
            FactoryResetMarker::Requested(FactoryResetIntent::CoverChoice { keep_covers: false, .. }) => {
                (None, &["covers"])
            }
            _ => (None, &[]),
        };

        // These are application-owned siblings of config. Library registrations
        // may point outside this profile and are never used as deletion targets.
        for directory in directories {
            let path = self.json.factory_reset_profile_dir()?.join(directory);
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).with_context(|| format!("Failed to reset {}", path.display())),
            }
        }
        self.json.factory_reset(mode)?;

        if let FactoryResetMarker::Requested(FactoryResetIntent::CoverChoice {
            clear_bootstrap_display_name,
            ..
        }) = marker
        {
            self.save_setup_state(&structs::setup_state::SetupState::default())?;
            if clear_bootstrap_display_name {
                self.update_auth_identity_with(|identity| {
                    identity.set_bootstrap_display_name(String::new());
                    Ok((true, ()))
                })?;
            }
        }
        self.json.clear_factory_reset_marker()?;
        info!("Factory reset cleanup complete");
        Ok(true)
    }

    /// Recover a pending reset at the profile-open boundary, before activation.
    pub fn recover_factory_reset_if_needed(&self) -> Result<bool> {
        self.complete_factory_reset()
            .context("Failed to recover interrupted factory reset")
    }
}

pub(crate) fn default_favorites_musiclist_id(db: &AppDb) -> Result<MusicListId> {
    let identity = db.json.get_auth_identity()?;
    Ok(format!("{}:Favorites", identity.public_key))
}

fn is_valid_default_favorites_musiclist(musiclist: &MusicList) -> bool {
    musiclist.kind == ListKind::Collection
        && musiclist.is_visible
        && musiclist.source_type == SourceType::Explicit
        && musiclist.source_mode.is_none()
        && musiclist.source_data.is_none()
}

pub(crate) fn init_favorites(db: &AppDb) -> Result<()> {
    use lianyin_share::structs::music_list::{MusicList, SortField, SortOrder};
    let identity = db.json.get_auth_identity()?;
    let favorites_id = default_favorites_musiclist_id(db)?;

    let favorites = MusicList {
        id: favorites_id,
        kind: ListKind::Collection,
        name: "喜欢的音乐".to_string(),
        description: String::new(),
        note: String::new(),
        cover: String::new(),
        creator: identity.public_key.to_string(),
        source_type: SourceType::Explicit,
        source_filter: None,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        baseline_revision: 0,
        shared: false,
        source_mode: None,
        source_data: None,
        music_count: 0,
        is_visible: true,
    };
    db.ensure_default_favorites_musiclist_insert_only(&favorites)?;
    info!("Initialized Favorites music list");
    Ok(())
}

#[cfg(test)]
mod remote_music_localization_tests {
    use lianyin_share::structs::music::{MusicId, MusicMeta};

    use super::{AppDb, RemoteMusicLocalizationInput};

    #[test]
    fn remote_music_localization_appdb_returns_committed_ordered_mapping() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let requested = MusicId::new();
        let resolved = MusicId::new();
        let input = RemoteMusicLocalizationInput {
            requested_music_id: requested,
            resolved_music_id: resolved.clone(),
            meta: MusicMeta {
                id: resolved,
                hash: "appdb-remote-localization".to_string(),
                title: "AppDb Remote".to_string(),
                origin_type: "Remote".to_string(),
                ..Default::default()
            },
        };

        let result = db
            .localize_remote_music_batch("endpoint-appdb", &[input.clone(), input])
            .unwrap();

        assert_eq!(result.local_music_ids.len(), 2);
        assert_eq!(result.local_music_ids[0], result.local_music_ids[1]);
        assert_eq!(
            db.get_list_music(vec![result.local_music_ids[0].clone()])
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn remote_music_localization_appdb_empty_batch_is_a_noop() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();

        let result = db.localize_remote_music_batch("endpoint-appdb", &[]).unwrap();

        assert!(result.local_music_ids.is_empty());
    }
}

#[cfg(test)]
mod enhanced_scan_settings_tests {
    use std::sync::{Arc, mpsc};

    use super::AppDb;

    #[test]
    fn cli_release_update_policy_survives_stale_storage_save_and_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let mut stale = db.get_backend_settings().unwrap();
        stale.listen_port = 4321;
        db.update_backend_settings(|settings| {
            let mut value = serde_json::to_value(&*settings)?;
            value["catalog_update_policy"] = serde_json::json!("keep_local");
            *settings = serde_json::from_value(value)?;
            settings.congestion_control = lianyin_share::structs::settings::CongestionControl::Bbr3;
            Ok(())
        })
        .unwrap();
        db.set_backend_settings(&stale).unwrap();
        drop(db);
        let reopened = AppDb::new_for_test(directory.path()).unwrap();
        let persisted = reopened.get_backend_settings().unwrap();
        assert_eq!(
            serde_json::to_value(&persisted).unwrap()["catalog_update_policy"],
            "keep_local"
        );
        assert_eq!(
            persisted.congestion_control,
            lianyin_share::structs::settings::CongestionControl::Bbr3
        );
        assert_eq!(persisted.listen_port, 4321);
    }

    #[test]
    fn enhanced_scan_appdb_update_preserves_unrelated_settings() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let mut initial = db.get_backend_settings().unwrap();
        initial.crossfade = true;
        initial.listen_port = 4321;
        db.set_backend_settings(&initial).unwrap();

        let committed = db
            .update_backend_settings(|settings| {
                settings.enhanced_scan_enabled = true;
                Ok(())
            })
            .unwrap();

        assert!(committed.enhanced_scan_enabled);
        assert!(committed.crossfade);
        assert_eq!(committed.listen_port, 4321);

        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        let persisted = reopened.get_backend_settings().unwrap();
        assert!(persisted.enhanced_scan_enabled);
        assert!(persisted.crossfade);
        assert_eq!(persisted.listen_port, 4321);
    }

    #[test]
    fn backend_settings_concurrent_narrow_updates_preserve_each_other() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = Arc::new(AppDb::new_for_test(temp_dir.path()).unwrap());
        let (snapshot_ready_tx, snapshot_ready_rx) = mpsc::channel();
        let (commit_stale_tx, commit_stale_rx) = mpsc::channel();

        let stale_writer_db = Arc::clone(&db);
        let stale_writer = std::thread::spawn(move || {
            let mut stale = stale_writer_db.get_backend_settings().unwrap();
            stale.auto_approve_hw_occupy = false;
            snapshot_ready_tx.send(()).unwrap();
            commit_stale_rx.recv().unwrap();
            stale_writer_db.set_backend_settings(&stale).unwrap();
        });

        snapshot_ready_rx.recv().unwrap();
        db.set_enhanced_scan_enabled(true).unwrap();
        commit_stale_tx.send(()).unwrap();
        stale_writer.join().unwrap();

        let persisted = db.get_backend_settings().unwrap();
        assert!(persisted.enhanced_scan_enabled);
        assert!(!persisted.auto_approve_hw_occupy);
    }
}

#[cfg(test)]
mod device_config_mutation_tests {
    use lianyin_share::structs::player_state::{
        CleanupGeneration, DeviceConfigPersist, DeviceRestoreState, LocalShareIntent,
    };

    use super::{AppDb, LocalDeviceConfigMutation, LocalDeviceShareMutationError, OwnerDeviceRestoreMutation};

    #[test]
    fn appdb_cosmetic_update_after_force_private_preserves_restore_fence() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-cosmetic".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.share_revision = 5;
        db.save_device_config(initial).unwrap();

        let _stale_snapshot = db.get_device_config(device_id.clone()).unwrap().unwrap();
        let committed = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: 5,
                },
            )
            .unwrap()
            .config;

        db.mutate_local_device_config(
            device_id.clone(),
            LocalDeviceConfigMutation::SetNickname(Some("updated nickname".to_string())),
        )
        .unwrap();

        let persisted = db.get_device_config(device_id).unwrap().unwrap();
        assert_eq!(persisted.nickname.as_deref(), Some("updated nickname"));
        assert_eq!(persisted.share_intent, LocalShareIntent::Private);
        assert_eq!(persisted.share_revision, committed.share_revision);
        assert!(persisted.resume_epoch_token.matches(&committed.resume_epoch_token));
        assert_eq!(persisted.runtime_cleanup_pending, committed.runtime_cleanup_pending);
    }

    #[test]
    fn appdb_legacy_share_mutation_cannot_restore_shared_while_cleanup_is_pending() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-pending".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.share_revision = 5;
        db.save_device_config(initial).unwrap();

        let _stale_snapshot = db.get_device_config(device_id.clone()).unwrap().unwrap();
        let committed = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: 5,
                },
            )
            .unwrap()
            .config;

        let error = db
            .mutate_local_device_share_intent(device_id.clone(), LocalShareIntent::Shared)
            .unwrap_err();
        assert_eq!(error, LocalDeviceShareMutationError::CleanupPending);

        let persisted = db.get_device_config(device_id).unwrap().unwrap();
        assert_eq!(persisted.share_intent, LocalShareIntent::Private);
        assert_eq!(persisted.share_revision, committed.share_revision);
        assert!(persisted.resume_epoch_token.matches(&committed.resume_epoch_token));
        assert_eq!(persisted.runtime_cleanup_pending, committed.runtime_cleanup_pending);
    }

    #[test]
    fn appdb_legacy_share_mutation_cannot_restore_shared_after_quarantine() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-quarantined".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.share_revision = 5;
        db.save_device_config(initial).unwrap();

        let _stale_snapshot = db.get_device_config(device_id.clone()).unwrap().unwrap();
        db.mutate_owner_device_restore(
            device_id.clone(),
            OwnerDeviceRestoreMutation::ObserveRevision {
                observed_share_revision: 6,
            },
        )
        .unwrap();

        let error = db
            .mutate_local_device_share_intent(device_id.clone(), LocalShareIntent::Shared)
            .unwrap_err();
        assert_eq!(error, LocalDeviceShareMutationError::Quarantined);

        let persisted = db.get_device_config(device_id).unwrap().unwrap();
        assert_eq!(persisted.share_intent, LocalShareIntent::Private);
        assert!(matches!(
            persisted.restore_state,
            DeviceRestoreState::Quarantined { .. }
        ));
    }

    #[test]
    fn appdb_private_share_mutation_preserves_existing_restore_fence() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-private".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.share_revision = 5;
        db.save_device_config(initial).unwrap();
        let committed = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: 5,
                },
            )
            .unwrap()
            .config;

        let persisted = db
            .mutate_local_device_share_intent(device_id, LocalShareIntent::Private)
            .unwrap();

        assert_eq!(persisted.share_revision, committed.share_revision);
        assert!(persisted.resume_epoch_token.matches(&committed.resume_epoch_token));
        assert_eq!(persisted.runtime_cleanup_pending, committed.runtime_cleanup_pending);
    }

    #[test]
    fn appdb_auto_disable_boundary_rotates_once_and_can_be_cancelled_before_boundary() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-auto-boundary".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.allow_auto_restore = true;
        initial.share_revision = 7;
        let initial_token = initial.resume_epoch_token.clone();
        db.save_device_config(initial).unwrap();

        let disabled = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::SetAutoRestore {
                    expected_share_revision: 7,
                    allow_auto_restore: false,
                },
            )
            .unwrap()
            .config;
        assert!(!disabled.allow_auto_restore);
        assert!(disabled.auto_restore_disable_pending);
        assert_eq!(disabled.share_revision, 7);
        assert!(disabled.resume_epoch_token.matches(&initial_token));

        let cancelled = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::SetAutoRestore {
                    expected_share_revision: 7,
                    allow_auto_restore: true,
                },
            )
            .unwrap()
            .config;
        assert!(cancelled.allow_auto_restore);
        assert!(!cancelled.auto_restore_disable_pending);
        assert_eq!(cancelled.share_revision, 7);
        assert!(cancelled.resume_epoch_token.matches(&initial_token));

        db.mutate_owner_device_restore(
            device_id.clone(),
            OwnerDeviceRestoreMutation::SetAutoRestore {
                expected_share_revision: 7,
                allow_auto_restore: false,
            },
        )
        .unwrap();
        let fenced = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::FinalizeAutoRestoreFence {
                    expected_share_revision: 7,
                },
            )
            .unwrap()
            .config;
        assert_eq!(fenced.share_revision, 8);
        assert!(!fenced.auto_restore_disable_pending);
        assert!(!fenced.resume_epoch_token.matches(&initial_token));

        let duplicate = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::FinalizeAutoRestoreFence {
                    expected_share_revision: 7,
                },
            )
            .unwrap_err();
        assert!(matches!(
            duplicate,
            super::DeviceRestoreStoreError::RevisionConflict { current: 8, .. }
        ));
        assert_eq!(db.get_device_config(device_id).unwrap().unwrap().share_revision, 8);
    }

    #[test]
    fn appdb_auto_restore_bootstraps_missing_local_device_config() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "new-local-device".to_string();
        let default_revision = DeviceConfigPersist::default_for_device(device_id.clone()).share_revision;

        let committed = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::SetAutoRestore {
                    expected_share_revision: default_revision,
                    allow_auto_restore: true,
                },
            )
            .expect("new local device should bootstrap its persisted owner config")
            .config;

        assert_eq!(committed.id, device_id);
        assert!(committed.allow_auto_restore);
        assert!(!committed.auto_restore_disable_pending);
        assert_eq!(committed.share_revision, default_revision);
    }

    #[test]
    fn appdb_cleanup_generation_clear_is_exact_and_idempotent_for_current_state() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let device_id = "device-cleanup-cas".to_string();
        let mut initial = DeviceConfigPersist::default_for_device(device_id.clone());
        initial.share_intent = LocalShareIntent::Shared;
        initial.share_revision = 4;
        db.save_device_config(initial).unwrap();
        let forced = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ForcePrivate {
                    expected_share_revision: 4,
                },
            )
            .unwrap()
            .config;
        let generation = forced.runtime_cleanup_pending.unwrap();

        let stale = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ClearRuntimeCleanup {
                    cleanup_generation: CleanupGeneration::initial(),
                },
            )
            .unwrap_err();
        assert_eq!(stale, super::DeviceRestoreStoreError::CleanupGenerationConflict);
        assert_eq!(
            db.get_device_config(device_id.clone())
                .unwrap()
                .unwrap()
                .runtime_cleanup_pending,
            Some(generation)
        );

        let cleared = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ClearRuntimeCleanup {
                    cleanup_generation: generation,
                },
            )
            .unwrap()
            .config;
        assert_eq!(cleared.runtime_cleanup_pending, None);

        let late = db
            .mutate_owner_device_restore(
                device_id.clone(),
                OwnerDeviceRestoreMutation::ClearRuntimeCleanup {
                    cleanup_generation: generation,
                },
            )
            .unwrap_err();
        assert_eq!(late, super::DeviceRestoreStoreError::CleanupGenerationConflict);
        assert_eq!(
            db.get_device_config(device_id)
                .unwrap()
                .unwrap()
                .runtime_cleanup_pending,
            None
        );
    }
}

#[cfg(test)]
mod album_queue_source_identity_tests {
    use lianyin_share::structs::{
        music::{Music, MusicId},
        music_list::{ListKind, MusicList, SourceType},
    };
    use serde_json::json;

    use super::{AppDb, album_queue_source_filter};

    fn resolve_album_queue_source_music_ids(
        db: &AppDb,
        filter: Option<&serde_json::Value>,
    ) -> anyhow::Result<Vec<lianyin_share::structs::music::MusicId>> {
        let list = MusicList {
            kind: ListKind::Queue,
            source_type: SourceType::Album,
            source_filter: filter.cloned(),
            ..Default::default()
        };
        db.resolve_list_ids(&list, |_, _| Ok(()))
    }

    fn album_track(
        root: &std::path::Path,
        title: &str,
        album_artist: &str,
        disc_number: u32,
        track_number: u32,
    ) -> Music {
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        music.meta.hash = format!("album-queue-source-{title}");
        music.meta.title = title.to_string();
        music.meta.album = "Shared Name".to_string();
        music.meta.album_artist = album_artist.to_string();
        music.meta.disc_number = disc_number;
        music.meta.track_number = track_number;
        let path = root.join(format!("{title}.flac"));
        std::fs::write(&path, b"album-query-fixture").unwrap();
        music.private.local_path = lianyin_share::normalize_path(&path);
        music
    }

    #[test]
    fn album_queue_exact_empty_identity_survives_persistence_and_rematerialization() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let empty_disc_two = album_track(temp_dir.path(), "Empty Disc 2", "", 2, 1);
        let empty_disc_one = album_track(temp_dir.path(), "Empty Disc 1", "", 1, 2);
        let named_artist = album_track(temp_dir.path(), "Named Artist", "Artist B", 1, 1);
        let named_artist_id = named_artist.meta.id.clone();
        let expected_exact_ids = vec![empty_disc_one.meta.id.clone(), empty_disc_two.meta.id.clone()];
        db.batch_insert_music(vec![empty_disc_two, empty_disc_one, named_artist])
            .unwrap();

        let sort = json!({ "field": "album", "order": "asc" });
        let exact_filter = album_queue_source_filter("Shared Name", Some(""), sort.clone());
        let wildcard_filter = album_queue_source_filter("Shared Name", None, sort);
        assert_ne!(exact_filter, wildcard_filter);

        let exact_queue = MusicList {
            id: "album-exact-empty".to_string(),
            kind: ListKind::Queue,
            source_type: SourceType::Album,
            source_filter: Some(exact_filter.clone()),
            ..Default::default()
        };
        let wildcard_queue = MusicList {
            id: "album-wildcard".to_string(),
            kind: ListKind::Queue,
            source_type: SourceType::Album,
            source_filter: Some(wildcard_filter.clone()),
            ..Default::default()
        };
        db.create_music_list(&exact_queue).unwrap();
        db.create_music_list(&wildcard_queue).unwrap();

        assert_eq!(
            db.find_queue_by_source(&SourceType::Album, &exact_filter)
                .unwrap()
                .unwrap()
                .id,
            exact_queue.id
        );
        assert_eq!(
            db.find_queue_by_source(&SourceType::Album, &wildcard_filter)
                .unwrap()
                .unwrap()
                .id,
            wildcard_queue.id
        );

        let persisted_filter: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&exact_filter).unwrap()).unwrap();
        let rematerialized_ids = resolve_album_queue_source_music_ids(&db, Some(&persisted_filter)).unwrap();
        assert_eq!(rematerialized_ids, expected_exact_ids);

        let ambiguous = resolve_album_queue_source_music_ids(&db, Some(&wildcard_filter)).unwrap_err();
        assert!(
            ambiguous.to_string().contains("ambiguous"),
            "same-name releases require an exact identity"
        );

        let legacy_named_artist_filter = json!({
            "album": "Shared Name",
            "album_artist": "Artist B",
            "sort": { "field": "album", "order": "asc" },
        });
        assert_eq!(
            album_queue_source_filter(
                "Shared Name",
                Some("Artist B"),
                json!({ "field": "album", "order": "asc" }),
            ),
            legacy_named_artist_filter
        );
        assert_eq!(
            resolve_album_queue_source_music_ids(&db, Some(&legacy_named_artist_filter)).unwrap(),
            vec![named_artist_id]
        );
    }
}

#[cfg(test)]
mod init_favorites_tests {
    use lianyin_share::structs::music_list::{ListKind, MusicList, SourceType};

    use super::{AppDb, default_favorites_musiclist_id, init_favorites};

    fn local_collection(id: &str, name: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Collection,
            name: name.to_string(),
            creator: "test-creator".to_string(),
            source_type: SourceType::Explicit,
            is_visible: true,
            ..MusicList::default()
        }
    }

    #[test]
    fn init_favorites_creates_default_when_another_collection_already_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let favorites_id = default_favorites_musiclist_id(&db).unwrap();
        db.delete_music_list(&favorites_id).unwrap();
        db.create_music_list(&local_collection("ordinary-collection", "Ordinary"))
            .unwrap();

        init_favorites(&db).unwrap();

        let favorites = db
            .sqlite
            .get_music_list_including_hidden(&favorites_id)
            .unwrap()
            .expect("the deterministic default favorites list should be recreated");
        assert_eq!(favorites.kind, ListKind::Collection);
        assert_eq!(favorites.source_type, SourceType::Explicit);
        assert!(favorites.is_visible);
        assert!(favorites.source_mode.is_none());
        assert!(favorites.source_data.is_none());
    }

    #[test]
    fn init_favorites_is_idempotent_and_preserves_existing_default_contents() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let identity = db.get_auth_identity().unwrap();
        let favorites_id = default_favorites_musiclist_id(&db).unwrap();
        assert_eq!(favorites_id, format!("{}:Favorites", identity.public_key));
        let mut customized = db
            .sqlite
            .get_music_list_including_hidden(&favorites_id)
            .unwrap()
            .unwrap();
        customized.name = "My favorites".to_string();
        customized.description = "keep this description".to_string();
        customized.note = "keep this private note".to_string();
        customized.cover = "keep-this-cover".to_string();
        customized.shared = true;
        db.update_music_list(&customized).unwrap();

        init_favorites(&db).unwrap();
        init_favorites(&db).unwrap();

        let matching = db
            .sqlite
            .get_music_lists_by_kind_including_hidden(&ListKind::Collection)
            .unwrap()
            .into_iter()
            .filter(|musiclist| musiclist.id == favorites_id)
            .collect::<Vec<_>>();
        assert_eq!(matching, vec![customized]);
    }

    #[test]
    fn init_favorites_rejects_conflicting_record_at_deterministic_id_without_overwrite() {
        let cases = [
            ("queue", ListKind::Queue, SourceType::Explicit, true, None),
            (
                "favorited",
                ListKind::Collection,
                SourceType::Explicit,
                true,
                Some("Favorited"),
            ),
            ("hidden", ListKind::Collection, SourceType::Explicit, false, None),
            ("non-explicit", ListKind::Collection, SourceType::Album, true, None),
        ];

        for (case_name, kind, source_type, is_visible, source_mode) in cases {
            let temp_dir = tempfile::tempdir().unwrap();
            let db = AppDb::new_for_test(temp_dir.path()).unwrap();
            let favorites_id = default_favorites_musiclist_id(&db).unwrap();
            db.delete_music_list(&favorites_id).unwrap();

            let mut conflicting = local_collection(&favorites_id, &format!("conflict-{case_name}"));
            conflicting.kind = kind;
            conflicting.source_type = source_type;
            conflicting.is_visible = is_visible;
            conflicting.source_mode = source_mode.map(str::to_string);
            conflicting.description = format!("evidence-{case_name}");
            db.create_music_list(&conflicting).unwrap();

            let error = init_favorites(&db).expect_err("a deterministic-id conflict must fail closed");
            assert!(
                error.to_string().contains("Favorites"),
                "{case_name}: error should identify the default-list contract without exposing record contents: {error:#}"
            );
            assert_eq!(
                db.sqlite.get_music_list_including_hidden(&favorites_id).unwrap(),
                Some(conflicting),
                "{case_name}: initialization must not overwrite the conflicting record"
            );
        }
    }

    #[test]
    fn init_favorites_insert_only_ensure_rejects_conflict_without_overwriting_row() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let favorites_id = default_favorites_musiclist_id(&db).unwrap();
        db.delete_music_list(&favorites_id).unwrap();

        let mut conflicting = local_collection(&favorites_id, "conflicting user record");
        conflicting.kind = ListKind::Queue;
        conflicting.description = "must survive insert-only ensure".to_string();
        db.create_music_list(&conflicting).unwrap();

        let candidate = local_collection(&favorites_id, "喜欢的音乐");
        db.ensure_default_favorites_musiclist_insert_only(&candidate)
            .expect_err("insert-only ensure must reject an occupied deterministic ID");

        assert_eq!(
            db.sqlite.get_music_list_including_hidden(&favorites_id).unwrap(),
            Some(conflicting)
        );
    }
}

#[cfg(test)]
mod peer_permission_mutation_interface_tests {
    use iroh::SecretKey;
    use lianyin_share::structs::{
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        network_policy::NetworkPolicy,
        permission::Permissions,
    };

    use super::{AppDb, PeerPermissionMutationError};

    fn peer() -> PeerProfile {
        PeerProfile {
            public_key: SecretKey::generate().public(),
            display_name: "peer".to_string(),
            alias: String::new(),
            device_type: DeviceType::Desktop,
            outbound_trust: OutboundTrust::Unknown,
            permissions: Permissions::empty(),
            custom_permissions: None,
            device_role: None,
            user_relation: None,
            inbound_trust: InboundTrust::Unknown,
            remote_permissions: None,
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            trust_epoch: 0,
            grant_epoch: 0,
            remote_permission_epoch: None,
            relationship_epoch: 0,
            inbound_tombstones: Vec::new(),
            relationship_operations: Vec::new(),
            runtime_cleanup_intents: Vec::new(),
        }
    }

    #[test]
    fn appdb_exposes_effective_outbound_permission_mutation() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();

        let _ = db.mutate_peer_effective_outbound_permissions("missing-peer", |_| Ok(Vec::new()));
    }

    #[test]
    fn shared_audio_source_revocation_only_ends_the_affected_reads() -> anyhow::Result<()> {
        use lianyin_share::structs::audio_input::{AudioSource, AudioSourceLocation};
        let directory = tempfile::tempdir()?;
        let db = AppDb::new_for_test(directory.path())?;
        let mut readers = [peer(), peer()];
        for reader in &mut readers {
            reader.outbound_trust = OutboundTrust::Authorized;
            reader.permissions = Permissions::AUDIO_SOURCE_READ;
        }
        db.save_peers(&readers)?;
        let [a, b] = readers.map(|reader| reader.public_key);
        let source = db.save_audio_source(AudioSource {
            id: uuid::Uuid::now_v7(),
            name: "Radio".into(),
            location: AudioSourceLocation::Url {
                url: "https://radio.example/audio".into(),
            },
            default_zone_id: Some("kitchen".into()),
            published: false,
        })?;
        assert!(db.peer_audio_sources(a)?.is_empty());
        db.set_audio_source_published(source.id, true)?;
        assert_eq!(db.peer_audio_sources(a)?[0].id, source.id);
        let (_, first_a) = db.begin_audio_source_read(a, source.id)?;
        let (_, first_b) = db.begin_audio_source_read(b, source.id)?;
        let set_grant = |permissions| {
            db.mutate_peer_effective_outbound_permissions(&a.to_string(), |target| {
                target.peer_mut().unwrap().permissions = permissions;
                Ok(Vec::new())
            })
        };
        set_grant(Permissions::empty())?;
        assert!(first_a.is_cancelled());
        assert!(!first_b.is_cancelled());
        assert!(db.begin_audio_source_read(a, source.id).is_err());
        set_grant(Permissions::AUDIO_SOURCE_READ)?;
        let (_, new_a) = db.begin_audio_source_read(a, source.id)?;
        drop(first_a);
        assert!(!new_a.is_cancelled());

        db.set_audio_source_published(source.id, false)?;
        assert!(first_b.is_cancelled() && new_a.is_cancelled());
        assert_eq!(db.list_audio_sources()?, [source]);
        Ok(())
    }

    #[test]
    fn saved_capture_keeps_its_settings_and_follows_catalog_availability() -> anyhow::Result<()> {
        use lianyin_share::structs::audio_input::{AudioSource, AudioSourceLocation, LOCAL_CAPTURE_SOURCE_ID};
        let directory = tempfile::tempdir()?;
        let db = AppDb::new_for_test(directory.path())?;
        let mut reader = peer();
        reader.outbound_trust = OutboundTrust::Authorized;
        reader.permissions = Permissions::AUDIO_SOURCE_READ;
        let remote = reader.public_key;
        db.save_peers(&[reader])?;
        let mut capture = db.save_audio_source(AudioSource {
            id: LOCAL_CAPTURE_SOURCE_ID,
            name: "System audio".into(),
            location: AudioSourceLocation::LocalCapture { enabled: true },
            default_zone_id: Some("studio".into()),
            published: true,
        })?;
        capture.location = AudioSourceLocation::LocalCapture { enabled: false };
        capture = db.save_audio_source(capture)?;
        assert!(capture.published && db.peer_audio_sources(remote)?.is_empty());
        capture.location = AudioSourceLocation::LocalCapture { enabled: true };
        db.save_audio_source(capture.clone())?;
        assert_eq!(db.list_audio_sources()?, [capture]);
        let published = db.peer_audio_sources(remote)?;
        if cfg!(feature = "desktop-audio-routing") {
            assert_eq!(published.len(), 1);
            assert_eq!(published[0].id, LOCAL_CAPTURE_SOURCE_ID);
        } else {
            assert!(published.is_empty());
            assert!(matches!(
                db.begin_audio_source_read(remote, LOCAL_CAPTURE_SOURCE_ID),
                Err(super::json_store::audio_sources::AudioSourceAccessError::NotPublished)
            ));
        }
        Ok(())
    }

    #[test]
    fn peer_permission_mutation_latest_policy_is_available_inside_write_lock() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let initial = peer();
        let endpoint_id = initial.public_key.to_string();
        db.save_peers(&[initial]).unwrap();
        db.save_network_policy(&NetworkPolicy::public_library()).unwrap();

        db.mutate_peer_effective_outbound_permissions(&endpoint_id, |target| {
            assert_eq!(
                target.network_policy().normalized_unknown_default_permissions(),
                NetworkPolicy::public_library().normalized_unknown_default_permissions()
            );
            Ok(Vec::new())
        })
        .unwrap();
    }

    #[test]
    fn effective_outbound_permission_mutations_checked_advance_grant_epoch() {
        let cases = [
            ("trust", Permissions::LIB_READ_META, None),
            ("custom", Permissions::LIB_READ_META, Some(Permissions::LIB_READ_META)),
        ];
        for (case, base_permissions, custom_permissions) in cases {
            let temp_dir = tempfile::tempdir().unwrap();
            let db = AppDb::new_for_test(temp_dir.path()).unwrap();
            let initial = peer();
            let endpoint_id = initial.public_key.to_string();
            db.save_peers(&[initial]).unwrap();

            db.mutate_peer_effective_outbound_permissions(&endpoint_id, |target| {
                let peer = target.peer_mut().unwrap();
                peer.outbound_trust = OutboundTrust::Authorized;
                peer.permissions = base_permissions;
                peer.custom_permissions = custom_permissions;
                Ok(Vec::new())
            })
            .unwrap();

            drop(db);
            let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
            let persisted = reopened
                .get_peers()
                .unwrap()
                .into_iter()
                .find(|peer| peer.public_key.to_string() == endpoint_id)
                .unwrap();
            assert_eq!(persisted.grant_epoch, 1, "{case}");
        }
    }

    #[test]
    fn remote_only_permission_projection_does_not_advance_local_grant_epoch() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let initial = peer();
        let endpoint_id = initial.public_key.to_string();
        db.save_peers(&[initial]).unwrap();

        db.mutate_peer_effective_outbound_permissions(&endpoint_id, |target| {
            let peer = target.peer_mut().unwrap();
            peer.inbound_trust = InboundTrust::Authorized;
            peer.remote_permissions = Some(Permissions::LIB_READ_META);
            Ok(Vec::new())
        })
        .unwrap();

        drop(db);
        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        let persisted = reopened
            .get_peers()
            .unwrap()
            .into_iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .unwrap();
        assert_eq!(persisted.grant_epoch, 0);
        assert_eq!(persisted.remote_permissions, Some(Permissions::LIB_READ_META));
    }

    #[test]
    fn grant_epoch_exhaustion_rejects_permission_mutation_without_partial_save() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let mut initial = peer();
        initial.grant_epoch = u64::MAX;
        let endpoint_id = initial.public_key.to_string();
        db.save_peers(&[initial.clone()]).unwrap();

        let error = db
            .mutate_peer_effective_outbound_permissions(&endpoint_id, |target| {
                let peer = target.peer_mut().unwrap();
                peer.outbound_trust = OutboundTrust::Authorized;
                peer.permissions = Permissions::LIB_READ_META;
                Ok(Vec::new())
            })
            .unwrap_err();
        assert_eq!(
            error,
            PeerPermissionMutationError::GrantEpoch(lianyin_share::structs::identity::GrantEpochError::Exhausted)
        );

        drop(db);
        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        let persisted = reopened
            .get_peers()
            .unwrap()
            .into_iter()
            .find(|peer| peer.public_key.to_string() == endpoint_id)
            .unwrap();
        assert_eq!(persisted, initial);
    }

    #[test]
    fn permission_mutation_rejects_mismatched_upsert_without_save() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let existing = peer();
        let mismatched = peer();
        let endpoint_id = SecretKey::generate().public().to_string();
        db.save_peers(std::slice::from_ref(&existing)).unwrap();

        let result = db.mutate_peer_effective_outbound_permissions(&endpoint_id, |target| {
            target.upsert(mismatched.clone())?;
            Ok(Vec::new())
        });

        assert!(result.is_err(), "a typed upsert must reject a different endpoint");
        drop(db);
        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        assert_eq!(reopened.get_peers().unwrap(), vec![existing]);
    }

    #[test]
    fn network_policy_commit_advances_only_changed_peers_and_saves_policy() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let mut changed = peer();
        changed.grant_epoch = 4;
        let mut unchanged = peer();
        unchanged.outbound_trust = OutboundTrust::Authorized;
        unchanged.permissions = Permissions::LIB_READ_META;
        unchanged.grant_epoch = 9;
        db.save_peers(&[changed.clone(), unchanged.clone()]).unwrap();
        let new_policy = NetworkPolicy::public_library();

        db.save_network_policy_with_peer_epoch_advances(&new_policy).unwrap();

        drop(db);
        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        let peers = reopened.get_peers().unwrap();
        assert_eq!(
            peers
                .iter()
                .find(|peer| peer.public_key == changed.public_key)
                .unwrap()
                .grant_epoch,
            5
        );
        assert_eq!(
            peers
                .iter()
                .find(|peer| peer.public_key == unchanged.public_key)
                .unwrap()
                .grant_epoch,
            9
        );
        assert_eq!(
            reopened
                .get_network_policy()
                .unwrap()
                .normalized_unknown_default_permissions(),
            new_policy.normalized_unknown_default_permissions()
        );
    }

    #[test]
    fn network_policy_overflow_rejects_entire_peer_batch_and_policy_save() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(temp_dir.path()).unwrap();
        let mut first = peer();
        first.grant_epoch = 3;
        let mut exhausted = peer();
        exhausted.grant_epoch = u64::MAX;
        let initial = vec![first, exhausted];
        db.save_peers(&initial).unwrap();
        let old_policy = db.get_network_policy().unwrap();

        let error = db
            .save_network_policy_with_peer_epoch_advances(&NetworkPolicy::public_library())
            .unwrap_err();
        assert_eq!(
            error,
            PeerPermissionMutationError::GrantEpoch(lianyin_share::structs::identity::GrantEpochError::Exhausted)
        );

        drop(db);
        let reopened = AppDb::new_for_test(temp_dir.path()).unwrap();
        assert_eq!(reopened.get_peers().unwrap(), initial);
        assert_eq!(
            reopened
                .get_network_policy()
                .unwrap()
                .normalized_unknown_default_permissions(),
            old_policy.normalized_unknown_default_permissions()
        );
    }
}

impl AppDb {
    /// Complete the offline tree upgrade before exposing startup queries.
    pub(crate) fn initialize_external_library_trees(&self) -> Result<()> {
        let sources = self.json.external_sources()?;
        for root in sources.libraries.keys() {
            if self.sqlite.external_root_revision(root)?.is_none() {
                continue;
            }
            if let Some(config) = sources.resolve(root)? {
                if config.connection.kind == lianyin_share::structs::external_source::ExternalSourceKind::WebDav {
                    self.sqlite.initialize_external_library_tree(root, &config.connection)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn observe_external_directory(
        &self,
        root: &str,
        revision: u64,
        href: &str,
        page: &crate::external_source::webdav::DavDirectory,
        cancelled: &tokio_util::sync::CancellationToken,
    ) -> Result<Vec<String>> {
        let config = self.external_source_config(root)?.ok_or(CatalogSourceChanged)?;
        self.sqlite.initialize_external_library_tree(root, &config.connection)?;
        self.sqlite
            .observe_external_directory(root, revision, &config.connection, href, page, cancelled)
    }

    pub(crate) fn external_source_config(
        &self,
        root: &str,
    ) -> Result<Option<crate::external_source::ExternalSourceConfig>> {
        if self.sqlite.external_root_revision(root)?.is_none() {
            return Ok(None);
        }
        self.json.external_sources()?.resolve(root)
    }

    pub(crate) fn external_source_id_for_root(&self, root: &str) -> Result<Option<String>> {
        Ok(self
            .json
            .external_sources()?
            .libraries
            .remove(root)
            .map(|binding| binding.source_id))
    }
    pub(crate) fn external_root_revision(&self, root: &str) -> Result<Option<u64>> {
        self.sqlite.external_root_revision(root)
    }
    pub(crate) fn external_resource(
        &self,
        id: lianyin_share::structs::resource::ResourceInstanceId,
    ) -> Result<Option<sqlite_store::external_source::ExternalResource>> {
        self.sqlite.external_resource(id)
    }
    pub(crate) fn external_resource_for_refresh(
        &self,
        id: lianyin_share::structs::resource::ResourceInstanceId,
    ) -> Result<Option<sqlite_store::external_source::ExternalResource>> {
        self.sqlite.external_resource_for_refresh(id)
    }
    pub(crate) fn admit_external_entries(
        &self,
        root: &str,
        revision: u64,
        entries: &[crate::external_source::ExternalEntry],
    ) -> Result<sqlite_store::external_source::ExternalAdmission> {
        if let Some(config) = self.external_source_config(root)? {
            if config.connection.kind == lianyin_share::structs::external_source::ExternalSourceKind::WebDav {
                self.sqlite.initialize_external_library_tree(root, &config.connection)?;
            }
        }
        self.sqlite.admit_external_entries(root, revision, entries)
    }
    pub(crate) fn saved_external_sources(
        &self,
    ) -> Result<Vec<lianyin_share::structs::external_source::ExternalSourceSummary>> {
        let sources = self.json.external_sources()?;
        let mut result = sources
            .connections
            .iter()
            .map(|(id, profile)| {
                let mut summary = profile.summary(id);
                // Legacy connections used the root ID and had no separate name.
                // Keep the existing library label in the source picker.
                if profile.name.is_empty() {
                    if let Some(library) = self
                        .get_list_library(Some(vec![id.clone()]), &ParentFilter::Any)?
                        .first()
                    {
                        summary.name = library.meta.name.clone();
                    }
                }
                Ok(summary)
            })
            .collect::<Result<Vec<_>>>()?;
        result.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        Ok(result)
    }

    pub(crate) fn external_browse_context(
        &self,
        id: &str,
    ) -> Result<(
        crate::external_source::ExternalSourceProfile,
        std::collections::BTreeSet<String>,
    )> {
        use lianyin_share::structs::external_source::{ExternalLibraryScope, ExternalSourceError};
        let mut sources = self.json.external_sources()?;
        let profile = sources.connections.remove(id).ok_or(ExternalSourceError::Unavailable)?;
        let mut bound = std::collections::BTreeSet::new();
        for (root, binding) in sources.libraries {
            if binding.source_id == id && self.external_root_revision(&root)?.is_some() {
                bound.insert(match binding.scope {
                    ExternalLibraryScope::WebDav { path } => path,
                    ExternalLibraryScope::Navidrome { music_folder_id } => music_folder_id.unwrap_or_default(),
                });
            }
        }
        Ok((profile, bound))
    }

    pub(crate) fn external_connection(&self, id: &str) -> Result<crate::external_source::ExternalSourceProfile> {
        self.json
            .external_sources()?
            .connections
            .remove(id)
            .ok_or_else(|| lianyin_share::structs::external_source::ExternalSourceError::Unavailable.into())
    }

    pub(crate) fn save_external_connection(
        &self,
        id: &str,
        profile: crate::external_source::ExternalSourceProfile,
    ) -> Result<()> {
        self.json.update_external_sources(|sources| {
            sources.connections.insert(id.to_owned(), profile);
            Ok(())
        })
    }

    pub(crate) fn remove_external_connection(&self, id: &str) -> Result<()> {
        self.json
            .remove_external_connection(id, |root| Ok(self.sqlite.external_root_revision(root)?.is_some()))
    }

    pub(crate) fn bind_external_library(
        &self,
        library: &Library,
        binding: crate::external_source::ExternalLibraryBinding,
    ) -> Result<String> {
        self.json.create_external_binding(
            &library.meta.id,
            binding,
            |root| Ok(self.sqlite.external_root_revision(root)?.is_some()),
            |kind, auto_update| self.sqlite.create_external_library(library, kind, auto_update),
        )
    }

    #[cfg(test)]
    pub(crate) fn create_external_library(
        &self,
        library: &Library,
        config: crate::external_source::ExternalSourceConfig,
    ) -> Result<()> {
        let scope = match config.connection.kind {
            lianyin_share::structs::external_source::ExternalSourceKind::WebDav => {
                lianyin_share::structs::external_source::ExternalLibraryScope::WebDav {
                    path: crate::external_source::base_url(&config.connection)?.path().to_owned(),
                }
            }
            lianyin_share::structs::external_source::ExternalSourceKind::Navidrome => {
                lianyin_share::structs::external_source::ExternalLibraryScope::Navidrome {
                    music_folder_id: config.connection.music_folder_id.clone(),
                }
            }
        };
        self.save_external_connection(
            &library.meta.id,
            crate::external_source::ExternalSourceProfile {
                name: library.meta.name.clone(),
                connection: config.connection,
            },
        )?;
        self.bind_external_library(
            library,
            crate::external_source::ExternalLibraryBinding {
                source_id: library.meta.id.clone(),
                scope,
                auto_update: config.auto_update,
            },
        )?;
        Ok(())
    }
    pub(crate) fn update_external_source_password(&self, source_id: &str, password: String) -> Result<()> {
        self.json.update_external_sources(|sources| {
            sources
                .connections
                .get_mut(source_id)
                .context("external connection unavailable")?
                .connection
                .password = password;
            Ok(())
        })
    }

    pub(crate) fn update_external_password(&self, root: &str, password: String) -> Result<()> {
        anyhow::ensure!(
            self.sqlite.external_root_revision(root)?.is_some(),
            "external root is unavailable"
        );
        self.json.update_external_sources(|sources| {
            let source_id = sources
                .libraries
                .get(root)
                .ok_or_else(|| anyhow::anyhow!("external configuration is unavailable"))?;
            let source_id = source_id.source_id.clone();
            sources
                .connections
                .get_mut(&source_id)
                .context("external connection unavailable")?
                .connection
                .password = password;
            Ok(())
        })
    }
    pub(crate) fn remove_external_configuration(&self, root: &str) -> Result<()> {
        self.json.update_external_sources(|sources| {
            sources.libraries.remove(root);
            Ok(())
        })
    }
}

impl AppDb {
    pub(crate) fn set_external_auto_update(&self, root: &str, enabled: bool) -> Result<()> {
        self.json.update_external_sources(|sources| {
            sources
                .libraries
                .get_mut(root)
                .ok_or_else(|| anyhow::anyhow!("external source unavailable"))?
                .auto_update = enabled;
            Ok(())
        })?;
        self.sqlite.set_external_auto_update(root, enabled)
    }
    pub(crate) fn external_metadata_page(
        &self,
        root: &str,
        revision: u64,
        entries: &[(
            sqlite_store::external_source::ExternalResource,
            lianyin_share::structs::catalog_metadata::CatalogMetadata,
        )],
        file: bool,
    ) -> Result<CatalogReviewCommit> {
        self.sqlite.external_metadata_page(root, revision, entries, file)
    }
    pub(crate) fn decide_external_metadata(
        &self,
        root: &str,
        revision: u64,
        previews: &[lianyin_share::structs::catalog_metadata::CatalogMetadataDifference],
        decision: &lianyin_share::structs::catalog_metadata::CatalogUpdateDecision,
    ) -> Result<CatalogReviewCommit> {
        self.sqlite.decide_external_metadata(root, revision, previews, decision)
    }
}

impl AppDb {
    pub(crate) fn external_move_source_bases(
        &self,
        root: &str,
    ) -> Result<Vec<(ExternalResource, ResourceSourceBasis)>> {
        self.sqlite.external_move_source_bases(root)
    }

    pub(crate) fn restore_external_resource_move(
        &self,
        root: &str,
        revision: u64,
        previous: &ExternalResource,
        entry: &crate::external_source::ExternalEntry,
    ) -> Result<Option<(ExternalResource, BTreeSet<String>)>> {
        self.sqlite
            .restore_external_resource_move(root, revision, previous, entry)
    }

    pub(crate) fn pin_external_version(
        &self,
        requested: &MusicId,
        constraint: &lianyin_share::structs::resource::ResourceReadConstraint,
        id: lianyin_share::structs::resource::ResourceInstanceId,
        revision: u64,
        version: &crate::external_source::ExternalVersion,
    ) -> Result<()> {
        self.sqlite
            .pin_external_version(requested, constraint, id, revision, version)
    }
    pub(crate) fn missing_external_library(&self, id: ResourceInstanceId, revision: u64) -> Result<Option<String>> {
        self.sqlite.missing_external_library(id, revision)
    }

    pub(crate) fn reconcile_external_inventory(
        &self,
        root: &str,
        revision: u64,
        seen: &std::collections::HashSet<String>,
    ) -> Result<BTreeSet<String>> {
        self.sqlite.reconcile_external_inventory(root, revision, seen)
    }
    pub(crate) fn mark_external_missing(
        &self,
        id: lianyin_share::structs::resource::ResourceInstanceId,
        revision: u64,
        version: &crate::external_source::ExternalVersion,
    ) -> Result<BTreeSet<String>> {
        self.sqlite.mark_external_missing(id, revision, version)
    }
    pub(crate) fn confirm_external_content(
        &self,
        target: &crate::external_source::http::ExternalReadTarget,
        key: &lianyin_share::structs::resource::FileContentKey,
    ) -> Result<lianyin_share::structs::resource::ResourceContentConfirmation> {
        self.sqlite.confirm_external_content(target, key)
    }
}

impl AppDb {
    pub(crate) fn external_instance_for_native(
        &self,
        root: &str,
        native: &str,
    ) -> Result<Option<lianyin_share::structs::resource::ResourceInstanceId>> {
        self.sqlite.external_instance_for_native(root, native)
    }
}

impl AppDb {
    pub(crate) fn local_move_source_bases(
        &self,
        root: &str,
    ) -> Result<Vec<(structs::resource::ResourceInstanceId, ResourceSourceBasis)>> {
        self.sqlite.local_move_source_bases(root)
    }
    pub(crate) fn prepare_local_resource_move(
        &self,
        root: &str,
        candidates: &[structs::resource::ResourceInstanceId],
    ) -> Result<LocalResourceMoveSnapshot> {
        self.sqlite.prepare_local_resource_move(root, candidates)
    }

    pub(crate) fn restore_observed_local_resource_move(
        &self,
        observed: ObservedLocalResourceMove,
        expected: structs::resource::ResourceInstanceId,
        music: &Music,
        version: ResourceFileVersion,
        guard: &ScanPathGuard,
    ) -> Result<Option<(MusicId, String, BTreeSet<String>)>> {
        self.sqlite
            .restore_observed_local_resource_move(observed, expected, music, version, guard)
    }

    #[cfg(test)]
    pub(crate) fn attach_resource_facts(&self, metas: &mut [MusicMeta]) -> Result<()> {
        self.sqlite.attach_resource_facts(metas)
    }
}

impl AppDb {
    pub(crate) fn external_resource_qualifies(
        &self,
        requested: &MusicId,
        instance: lianyin_share::structs::resource::ResourceInstanceId,
        constraint: &lianyin_share::structs::resource::ResourceReadConstraint,
    ) -> Result<bool> {
        self.sqlite.external_resource_qualifies(requested, instance, constraint)
    }
}

impl AppDb {
    pub(crate) fn library_cover_references(
        &self,
        library_id: &str,
        descendants: bool,
    ) -> Result<Vec<(MusicId, String)>> {
        self.sqlite.library_cover_references(library_id, descendants)
    }

    pub(crate) fn music_ids_for_auxiliary_covers(&self, hashes: &[String]) -> Result<Vec<MusicId>> {
        self.sqlite.music_ids_for_auxiliary_covers(hashes)
    }
    pub(crate) fn clear_unreferenced_covers(&self) -> Result<u64> {
        let files = lianyin_share::cover::cover_files()?;
        let protected = self
            .sqlite
            .protected_cover_hashes(self.get_backend_settings()?.retain_referenced_covers)?;
        Ok(files.clear_unreferenced(&protected)?)
    }
    pub(crate) fn commit_auxiliary(
        &self,
        candidate: &ResourceReadCandidate,
        cover: Option<(&str, &[u8])>,
        lyrics: Option<&sqlite_store::MusicLyricsRow>,
        adopt: bool,
    ) -> Result<Option<MusicMeta>> {
        if let Some((hash, bytes)) = cover {
            lianyin_share::cover::cover_files()?.publish(hash, bytes)?;
        }
        self.sqlite
            .commit_auxiliary(candidate, cover.filter(|_| adopt).map(|(hash, _)| hash), lyrics)
    }

    pub(crate) fn save_remote_song_cover(
        &self,
        endpoint_id: &str,
        remote_music_id: &MusicId,
        hash: &str,
        bytes: &[u8],
    ) -> Result<Option<MusicMeta>> {
        let files = lianyin_share::cover::cover_files()?;
        files.publish(hash, bytes)?;
        match self.sqlite.fill_remote_cover(endpoint_id, remote_music_id, hash) {
            Ok(meta) => Ok(meta),
            Err(error) => {
                tracing::debug!(%error, "remote cover available without local adoption");
                Ok(None)
            }
        }
    }
}

impl AppDb {
    pub fn auxiliary_catalog_candidates(
        &self,
        object: &lianyin_share::structs::query::CatalogObjectRef,
    ) -> Result<Vec<MusicId>> {
        self.sqlite.auxiliary_catalog_candidates(object)
    }
}

impl AppDb {
    pub fn list_audio_sources(&self) -> Result<Vec<lianyin_share::structs::audio_input::AudioSource>> {
        self.json.audio_sources()
    }

    /// Atomically insert or replace one saved configuration under the JSON write lock.
    pub fn save_audio_source(
        &self,
        source: lianyin_share::structs::audio_input::AudioSource,
    ) -> Result<lianyin_share::structs::audio_input::AudioSource> {
        self.json.save_audio_source(source)
    }

    pub(crate) fn set_audio_source_published(&self, id: uuid::Uuid, published: bool) -> Result<()> {
        self.json.set_audio_source_published(id, published)
    }

    pub(crate) fn peer_audio_sources(
        &self,
        peer: iroh::EndpointId,
    ) -> Result<Vec<structs::audio_input::PublishedAudioSource>, json_store::audio_sources::AudioSourceAccessError>
    {
        self.json.peer_audio_sources(peer)
    }

    pub(crate) fn has_audio_source_read(&self, peer: iroh::EndpointId) -> bool {
        self.json.has_audio_source_read(peer)
    }

    pub(crate) fn begin_audio_source_read(
        &self,
        peer: iroh::EndpointId,
        id: uuid::Uuid,
    ) -> Result<
        (
            structs::audio_input::AudioSource,
            json_store::audio_sources::AudioSourceRead,
        ),
        json_store::audio_sources::AudioSourceAccessError,
    > {
        self.json.begin_audio_source_read(peer, id)
    }

    /// Removes only configuration; files and accepted playback requests keep their owners.
    pub fn delete_audio_source(&self, id: uuid::Uuid) -> Result<()> {
        self.json.delete_audio_source(id)
    }
}
