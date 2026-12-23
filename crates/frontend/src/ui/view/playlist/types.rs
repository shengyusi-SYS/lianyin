use super::*;
use lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot;

/// Authority identity bound to (or requested by) a playlist page.
///
/// Publication revisions and summaries describe the same authority snapshot's
/// publication, but do not change which Zone owns the playlist page.
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistAuthorityIdentity {
    pub(crate) local_endpoint_id: Option<lianyin_share::EndpointId>,
    pub(crate) control_authority_revision: u64,
    pub(crate) authority: ZoneControlAuthorityState,
}

impl PlaylistAuthorityIdentity {
    pub(crate) fn from_snapshot(snapshot: &ZoneControlAuthoritySnapshot) -> Self {
        Self {
            local_endpoint_id: snapshot.local_endpoint_id,
            control_authority_revision: snapshot.control_authority_revision,
            authority: snapshot.authority.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaylistWritePhase {
    #[default]
    Ready,
    Mutating,
    Refreshing,
    Blocked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaylistWriteGate {
    generation: u64,
    phase: PlaylistWritePhase,
    pending_warning_key: Option<&'static str>,
}

impl PlaylistWriteGate {
    pub(crate) fn for_new_owner(self) -> Self {
        Self {
            generation: self.generation.saturating_add(1),
            phase: PlaylistWritePhase::Ready,
            pending_warning_key: None,
        }
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.phase == PlaylistWritePhase::Ready
    }

    pub(crate) fn is_in_flight(&self) -> bool {
        matches!(
            self.phase,
            PlaylistWritePhase::Mutating | PlaylistWritePhase::Refreshing
        )
    }

    /// A read begun before or during a mutation cannot overwrite its target.
    pub(crate) fn accepts_read_started_at(self, started: Self) -> bool {
        self.generation == started.generation
            && self.phase != PlaylistWritePhase::Mutating
            && started.phase != PlaylistWritePhase::Mutating
    }

    pub(crate) fn defer_superseded_refresh(&mut self, started: Self) -> Option<Option<&'static str>> {
        (started.phase == PlaylistWritePhase::Refreshing)
            .then(|| self.defer_refresh(started.generation))
            .flatten()
    }

    pub(crate) fn begin_mutation(&mut self) -> Option<u64> {
        if !self.is_ready() {
            return None;
        }
        self.generation = self.generation.checked_add(1)?;
        self.phase = PlaylistWritePhase::Mutating;
        self.pending_warning_key = None;
        Some(self.generation)
    }

    pub(crate) fn begin_refresh(
        &mut self,
        mutation_generation: u64,
        operation_warning_key: Option<&'static str>,
    ) -> Option<u64> {
        if self.generation != mutation_generation || self.phase != PlaylistWritePhase::Mutating {
            return None;
        }
        self.phase = PlaylistWritePhase::Refreshing;
        self.pending_warning_key = operation_warning_key;
        Some(mutation_generation)
    }

    pub(crate) fn accepts_refresh(&self, generation: u64) -> bool {
        self.generation == generation && self.phase == PlaylistWritePhase::Refreshing
    }

    pub(crate) fn finish_refresh(&mut self, generation: u64) -> Option<Option<&'static str>> {
        if !self.accepts_refresh(generation) {
            return None;
        }
        self.phase = PlaylistWritePhase::Ready;
        Some(self.pending_warning_key.take())
    }

    pub(crate) fn defer_refresh(&mut self, generation: u64) -> Option<Option<&'static str>> {
        let warning = self.finish_refresh(generation)?;
        self.phase = PlaylistWritePhase::Blocked;
        Some(warning)
    }

    pub(super) fn block_stale_snapshot(&mut self) {
        if self.is_ready() {
            self.phase = PlaylistWritePhase::Blocked;
        }
    }

    pub(crate) fn after_successful_reload(mut self) -> Self {
        if self.phase == PlaylistWritePhase::Blocked {
            self.phase = PlaylistWritePhase::Ready;
        }
        self
    }

    pub(crate) fn settle_canonical_rebuild(
        mut self,
        root_request_generation: Option<u64>,
        active_root_request_generation: Option<u64>,
    ) -> (Self, Option<&'static str>) {
        let Some(root_request_generation) = root_request_generation else {
            return (self, None);
        };
        if active_root_request_generation != Some(root_request_generation)
            || self.phase != PlaylistWritePhase::Refreshing
        {
            return (self, None);
        }
        self.phase = PlaylistWritePhase::Ready;
        let warning_key = self.pending_warning_key.take();
        (self, warning_key)
    }

    pub(crate) fn block_refresh(&mut self, generation: u64) -> bool {
        if !self.accepts_refresh(generation) {
            return false;
        }
        self.phase = PlaylistWritePhase::Blocked;
        self.pending_warning_key = None;
        true
    }

    pub(crate) fn owns_mutation(&self, generation: u64) -> bool {
        self.generation == generation && self.phase == PlaylistWritePhase::Mutating
    }

    pub(crate) fn block_mutation(&mut self, generation: u64) -> bool {
        if !self.owns_mutation(generation) {
            return false;
        }
        self.phase = PlaylistWritePhase::Blocked;
        self.pending_warning_key = None;
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlaylistDragRouteScope {
    RootWorkspaceQueue,
    DetailRouteQueue,
}

#[derive(Clone, Debug)]
pub(crate) struct PlaylistDragSession {
    pub(super) remote: Option<lianyin_share::structs::invoke::RemoteZonePlaybackAuthority>,
    pub(super) zone_target: ZoneTarget,
    pub(super) playlist_id: MusicListId,
    pub(super) moved_entry_id: MusicListEntryId,
    pub(super) source_index: usize,
    pub(super) container_id: Entity,
    pub(super) route_scope: PlaylistDragRouteScope,
    pub(super) authority_guard: PlaylistMoveAuthorityGuard,
    pub(super) hover_target: Option<PlaylistMoveTarget>,
    pub(super) hover_index: Option<usize>,
    pub(super) track_count: usize,
}

/// Input ownership for one uncommitted pointer move. Native menu moves only need
/// the business payload and do not construct a pointer gesture.
#[derive(Clone, Debug)]
pub(crate) struct PlaylistPointerDragSession {
    pub(super) pointer: PointerId,
    pub(super) button: PointerButton,
    pub(super) source: Entity,
    pub(super) target: NormalizedRenderTarget,
    pub(super) move_state: PlaylistDragSession,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistDropInFlight {
    pub(super) zone_target: ZoneTarget,
    pub(super) playlist_id: MusicListId,
    pub(super) container_id: Entity,
    pub(super) route_scope: PlaylistDragRouteScope,
    pub(super) authority_guard: PlaylistMoveAuthorityGuard,
    pub(super) generation: u64,
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistDragIndicator {
    pub(super) playlist_id: MusicListId,
    pub(super) container_id: Entity,
}

#[derive(Resource, Default)]
pub struct PlaylistDragState {
    pub(super) session: Option<PlaylistPointerDragSession>,
    pub(super) drop_in_flight: Option<PlaylistDropInFlight>,
}

impl PlaylistDragState {
    pub(crate) fn is_busy(&self) -> bool {
        self.session.is_some() || self.drop_in_flight.is_some()
    }
}

/// 播放列表容器组件，用于双击播放
#[derive(Component)]
pub struct UiPlaylistContainer {
    pub playlist_id: MusicListId,
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistPageRequest {
    pub(crate) generation: u64,
    pub(crate) write_at_start: Option<(MusicListId, PlaylistWriteGate)>,
    pub(crate) workspace_snapshot_at_start: Option<(uuid::Uuid, u64)>,
    pub(crate) metadata_observation_at_start: Option<(ZoneTarget, u64)>,
}

impl PlaylistPageRequest {
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            generation,
            write_at_start: None,
            workspace_snapshot_at_start: None,
            metadata_observation_at_start: None,
        }
    }
}

#[derive(Resource, Default)]
pub(crate) struct PlaylistPageRequestSequence(pub(crate) u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistApplyGuard {
    pub(crate) target: Option<ZoneTarget>,
    pub(crate) local_endpoint_id: Option<lianyin_share::EndpointId>,
    pub(crate) selection: surface::QueueSurfaceSelection,
    pub(crate) host_page: Option<Entity>,
    pub(crate) zone_id: Option<String>,
    pub(crate) previous_zone_id: Option<String>,
    pub(crate) queue_id: Option<MusicListId>,
    pub(crate) page_container_id: Option<Entity>,
    pub(crate) request_generation: Option<u64>,
    pub(crate) requires_no_current_zone: bool,
}

impl PlaylistApplyGuard {
    pub(crate) fn root(
        zone_id: Option<String>,
        previous_zone_id: Option<String>,
        page_container_id: Entity,
        request_generation: u64,
    ) -> Self {
        Self {
            target: None,
            local_endpoint_id: None,
            selection: surface::QueueSurfaceSelection::FollowZoneBrowse,
            host_page: Some(page_container_id),
            zone_id,
            previous_zone_id,
            queue_id: None,
            page_container_id: Some(page_container_id),
            request_generation: Some(request_generation),
            requires_no_current_zone: false,
        }
    }

    pub(crate) fn root_for_queue(
        zone_id: Option<String>,
        page_container_id: Entity,
        request_generation: u64,
        queue_id: MusicListId,
    ) -> Self {
        Self {
            queue_id: Some(queue_id),
            ..Self::root(zone_id, None, page_container_id, request_generation)
        }
    }

    pub(crate) fn detail(playlist_id: MusicListId, zone_id: Option<String>) -> Self {
        Self {
            target: None,
            local_endpoint_id: None,
            selection: surface::QueueSurfaceSelection::PinnedQueue(playlist_id),
            host_page: None,
            zone_id,
            previous_zone_id: None,
            queue_id: None,
            page_container_id: None,
            request_generation: None,
            requires_no_current_zone: false,
        }
    }

    pub(crate) fn detail_fail_closed(playlist_id: MusicListId) -> Self {
        Self {
            target: None,
            local_endpoint_id: None,
            selection: surface::QueueSurfaceSelection::PinnedQueue(playlist_id),
            host_page: None,
            zone_id: None,
            previous_zone_id: None,
            queue_id: None,
            page_container_id: None,
            request_generation: None,
            requires_no_current_zone: true,
        }
    }
}
