//! Full remote baselines remain separate from local partial state events.
use lianyin_share::structs::{
    invoke::{PlaybackAuthorityGuard, RemoteZonePlaybackAuthority},
    zone_control::{ZoneAccessError, ZoneCapabilities, ZoneSharedSnapshot, ZoneTarget},
};
use std::sync::Arc;

use super::{PlaybackFacts, PlayerStateHydrationState};
use lianyin_share::structs::player_state::{PlayerState, ZoneControlAuthorityState};

/// A view may have a newer direct read than the stream currently held here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SharedViewPublication {
    pub epoch: uuid::Uuid,
    pub revision: u64,
    pub observation_generation: u64,
}

impl SharedViewPublication {
    pub(crate) fn accepts_observation(self, next: Self) -> bool {
        if self.epoch == next.epoch {
            next.revision >= self.revision
        } else {
            next.observation_generation > self.observation_generation
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SharedViewReadStart {
    pub epoch: Option<uuid::Uuid>,
    generation: u64,
    closed: bool,
}

#[derive(Clone)]
pub(super) struct SharedZoneObservation {
    generation: u64,
    awaiting_baseline: bool,
    closed: bool,
    stopped: bool,
    available: bool,
    failure: Option<ZoneAccessError>,
    snapshot: Option<Arc<ZoneSharedSnapshot>>,
}

impl SharedZoneObservation {
    /// Snapshot identity is the accepted publication, including scope data whose
    /// changes cannot be inferred from the host's playback snapshot revision.
    fn same_publication(&self, previous: &Self) -> bool {
        self.generation == previous.generation
            && self.awaiting_baseline == previous.awaiting_baseline
            && self.closed == previous.closed
            && self.stopped == previous.stopped
            && self.available == previous.available
            && self.failure == previous.failure
            && match (&self.snapshot, &previous.snapshot) {
                (Some(current), Some(previous)) => Arc::ptr_eq(current, previous),
                (None, None) => true,
                _ => false,
            }
    }
}

impl PlaybackFacts {
    /// Targets whose accepted publication or observation lifecycle changed.
    /// Cloning unrelated facts preserves each observation's snapshot identity.
    pub(crate) fn changed_observation_targets(&self, previous: &Self) -> Vec<ZoneTarget> {
        self.shared_zones
            .iter()
            .filter(|(target, current)| {
                previous
                    .shared_zones
                    .get(*target)
                    .is_none_or(|old| !current.same_publication(old))
            })
            .map(|(target, _)| target.clone())
            .chain(
                previous
                    .shared_zones
                    .keys()
                    .filter(|target| !self.shared_zones.contains_key(*target))
                    .cloned(),
            )
            .collect()
    }

    pub(crate) fn view_read_start(&self, target: &ZoneTarget) -> SharedViewReadStart {
        SharedViewReadStart {
            epoch: self
                .observed_snapshot(target)
                .map(|snapshot| snapshot.host_runtime_epoch),
            generation: self.view_observation_generation(target),
            closed: self.shared_observation_closed(target),
        }
    }

    pub(crate) fn view_read_is_current(&self, target: &ZoneTarget, started: SharedViewReadStart) -> bool {
        if started.generation != self.view_observation_generation(target)
            && self.current_shared_observation_generation(target).is_none()
        {
            // Started is not a qualification baseline. An old read cannot
            // reopen content while the replacement observation is pending.
            return false;
        }
        !self.shared_observation_closed(target)
            || started.closed && started.generation == self.view_observation_generation(target)
    }
    pub(crate) fn view_observation_generation(&self, target: &ZoneTarget) -> u64 {
        self.shared_zones.get(target).map_or(0, |entry| entry.generation)
    }

    pub(crate) fn view_publication(&self, snapshot: &ZoneSharedSnapshot) -> SharedViewPublication {
        SharedViewPublication {
            epoch: snapshot.host_runtime_epoch,
            revision: snapshot.snapshot_revision,
            observation_generation: self.view_observation_generation(&snapshot.target),
        }
    }

    pub(crate) fn observed_snapshot_after(
        &self,
        target: &ZoneTarget,
        applied: Option<SharedViewPublication>,
    ) -> Option<&Arc<ZoneSharedSnapshot>> {
        self.current_shared_observation_generation(target)?;
        let snapshot = self.observed_snapshot_handle(target)?;
        applied
            .is_none_or(|previous| previous.accepts_observation(self.view_publication(snapshot)))
            .then_some(snapshot)
    }
    pub(crate) fn current_shared_observation_generation(&self, target: &ZoneTarget) -> Option<u64> {
        self.shared_zones
            .get(target)
            .filter(|entry| !entry.awaiting_baseline && entry.available && !entry.closed)
            .map(|entry| entry.generation)
    }

    // Read permissions and input identity from the same live membership. Only
    // dispatching an actual command needs an owned copy of the target.
    fn remote_playback_access(
        &self,
        target: &ZoneTarget,
        local: lianyin_share::EndpointId,
    ) -> Option<(RemoteZonePlaybackAuthority, ZoneCapabilities)> {
        let observation = self.shared_zones.get(target).filter(|entry| entry.available)?;
        let snapshot = observation.snapshot.as_deref()?;
        let member = snapshot.members.iter().find(|member| member.endpoint_id == local)?;
        Some((
            RemoteZonePlaybackAuthority {
                host_runtime_epoch: snapshot.host_runtime_epoch,
                membership_id: member.membership_id,
            },
            snapshot.caller_capabilities,
        ))
    }

    pub(crate) fn current_playback_capabilities(&self) -> Option<ZoneCapabilities> {
        let target = self.effective_current_target()?;
        let local = self.control_authority_snapshot.as_ref()?.local_endpoint_id?;
        if target.host_endpoint_id == local {
            self.zone_authority_summary(&target.zone_id)?
                .can_accept_controls
                .then_some(ZoneCapabilities::ALL)
        } else {
            Some(self.remote_playback_access(target, local)?.1)
        }
    }

    pub(crate) fn current_playback_guard(&self) -> Option<PlaybackAuthorityGuard> {
        let authority = self.control_authority_snapshot.as_ref()?;
        let target = self.effective_current_target()?;
        let local = authority.local_endpoint_id?;
        let remote = if target.host_endpoint_id == local {
            None
        } else {
            Some(self.remote_playback_access(target, local)?.0)
        };
        Some(PlaybackAuthorityGuard {
            target: target.clone(),
            control_authority_revision: authority.control_authority_revision,
            authority_phase: self.authority_lifecycle_phase(),
            remote,
        })
    }

    /// Remote and local default Zones often use the same ID.
    fn local_labels(&self, target: &ZoneTarget) -> Option<&super::LocalZoneLabels> {
        let local = self.control_authority_snapshot.as_ref()?.local_endpoint_id?;
        if local != target.host_endpoint_id {
            return None;
        }
        self.zone_roster.get(&target.zone_id)
    }

    pub(crate) fn zone_display_name(&self, target: &ZoneTarget) -> Option<&str> {
        self.local_labels(target)
            .map(|labels| labels.name.as_str())
            .or_else(|| self.observed_snapshot(target).map(|snapshot| snapshot.name.as_str()))
    }

    pub(crate) fn saved_output_name(&self, target: &ZoneTarget, device: &str) -> Option<&String> {
        self.local_labels(target)
            .and_then(|labels| labels.outputs.get(device))
            .or_else(|| self.observed_snapshot(target)?.output_device_names.get(device))
    }

    pub(crate) fn current_entry_intent(&self) -> Option<lianyin_share::structs::zone_control::ZoneEntryIntent> {
        use lianyin_share::structs::zone_control::ZoneEntryIntent;
        let target = self.effective_current_target()?;
        let state = self.effective_current_state()?;
        let input_id = self
            .shared_snapshot(target)
            .map(|snapshot| snapshot.input_id)
            .or(state.playback_input_id);
        ZoneEntryIntent::from_player_state(state, input_id)
    }

    pub(crate) fn current_action_allowed(&self, action: lianyin_share::structs::permission::Permissions) -> bool {
        self.current_playback_capabilities()
            .is_some_and(|caps| caps.allows(action))
    }

    pub(crate) fn apply_shared_observation(
        &mut self,
        observation: &lianyin_share::structs::emit::ZoneSharedObservationMsg,
    ) -> bool {
        use lianyin_share::structs::emit::ZoneSharedObservationUpdate;
        match &observation.update {
            ZoneSharedObservationUpdate::Started => {
                self.begin_shared_observation(&observation.target, observation.generation)
            }
            ZoneSharedObservationUpdate::ScopeChanged => {
                let available = self.shared_target_available(&observation.target);
                if !self.begin_shared_observation(&observation.target, observation.generation) {
                    return false;
                }
                if let Some(entry) = self.shared_zones.get_mut(&observation.target) {
                    entry.available = available;
                }
                true
            }
            ZoneSharedObservationUpdate::Stopped => {
                let Some(entry) = self.shared_zones.get_mut(&observation.target) else {
                    return false;
                };
                if entry.generation != observation.generation || entry.closed {
                    return false;
                }
                entry.closed = true;
                entry.stopped = true;
                entry.available = false;
                true
            }
            ZoneSharedObservationUpdate::Snapshot(snapshot) if snapshot.target == observation.target => {
                self.apply_shared_snapshot(observation.generation, snapshot)
            }
            ZoneSharedObservationUpdate::Snapshot(_) => false,
            ZoneSharedObservationUpdate::Unavailable(error) => {
                self.mark_shared_unavailable(&observation.target, observation.generation, *error)
            }
        }
    }

    /// The committed authority remains the only current-target owner.
    pub(crate) fn effective_current_target(&self) -> Option<&ZoneTarget> {
        let snapshot = self.control_authority_snapshot.as_ref()?;
        if matches!(snapshot.authority, ZoneControlAuthorityState::Frozen { .. })
            && snapshot.control_authority_revision == 0
        {
            return None;
        }
        snapshot.authority.target()
    }

    pub(crate) fn state_for_target(&self, target: &ZoneTarget) -> Option<&PlayerState> {
        let local = self.control_authority_snapshot.as_ref()?.local_endpoint_id?;
        if target.host_endpoint_id == local {
            self.states_by_zone.get(&target.zone_id)
        } else {
            self.shared_snapshot(target).map(|snapshot| &snapshot.player)
        }
    }

    pub(crate) fn hydration_for_target(&self, target: &ZoneTarget) -> PlayerStateHydrationState {
        let Some(local) = self
            .control_authority_snapshot
            .as_ref()
            .and_then(|s| s.local_endpoint_id)
        else {
            return PlayerStateHydrationState::Unknown;
        };
        if target.host_endpoint_id == local {
            self.zone_hydration_state(&target.zone_id)
        } else if self.shared_snapshot(target).is_some() {
            PlayerStateHydrationState::PlayerStateHydrated
        } else {
            PlayerStateHydrationState::Unknown
        }
    }

    /// Last known content may be displayed while unavailable. Sending actions
    /// additionally requires `shared_target_available` and the authority guard.
    pub(crate) fn shared_snapshot(&self, target: &ZoneTarget) -> Option<&ZoneSharedSnapshot> {
        // Playback/media consumers use this accessor to identify a remote
        // source. A local details watch must not change that routing contract.
        if self
            .control_authority_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.local_endpoint_id)
            == Some(target.host_endpoint_id)
        {
            return None;
        }
        self.observed_snapshot(target)
    }

    /// View-only facts for either a local or remote Zone. Local playback still
    /// consumes its existing PlayerState stream, not this details projection.
    pub(crate) fn observed_snapshot(&self, target: &ZoneTarget) -> Option<&ZoneSharedSnapshot> {
        self.observed_snapshot_handle(target).map(Arc::as_ref)
    }

    /// Share the retained publication with a view, including its last known
    /// content while stopped. Use observed_snapshot_after for active data.
    pub(crate) fn observed_snapshot_handle(&self, target: &ZoneTarget) -> Option<&Arc<ZoneSharedSnapshot>> {
        self.shared_zones.get(target)?.snapshot.as_ref()
    }

    /// A baseline for the current observation generation, suitable for merging
    /// with a newly read details response. Retained content remains available
    /// through `observed_snapshot` while a replacement baseline is pending.
    pub(crate) fn current_observed_snapshot(&self, target: &ZoneTarget) -> Option<&ZoneSharedSnapshot> {
        self.observed_snapshot_after(target, None).map(Arc::as_ref)
    }

    pub(crate) fn shared_target_available(&self, target: &ZoneTarget) -> bool {
        self.shared_zones.get(target).is_some_and(|entry| entry.available)
    }

    /// Only an explicit observation failure reports unavailable. No baseline
    /// yet and demand withdrawal are separate from a failed observation.
    pub(crate) fn shared_observation_error(&self, target: &ZoneTarget) -> Option<ZoneAccessError> {
        self.shared_zones.get(target).filter(|entry| !entry.stopped)?.failure
    }

    pub(crate) fn shared_observation_closed(&self, target: &ZoneTarget) -> bool {
        self.shared_zones
            .get(target)
            .is_some_and(|entry| entry.closed && !entry.stopped)
    }

    pub(crate) fn shared_observation_stopped(&self, target: &ZoneTarget) -> bool {
        self.shared_zones.get(target).is_some_and(|entry| entry.stopped)
    }

    /// The backend stream owner supplies a strictly newer runtime generation.
    /// Retain content while waiting, but do not reuse it as a command baseline.
    pub(crate) fn begin_shared_observation(&mut self, target: &ZoneTarget, generation: u64) -> bool {
        if let Some(entry) = self.shared_zones.get_mut(target) {
            if generation <= entry.generation {
                return false;
            }
            entry.generation = generation;
            entry.awaiting_baseline = true;
            entry.closed = false;
            entry.stopped = false;
            entry.available = false;
            entry.failure = None;
        } else {
            self.shared_zones.insert(
                target.clone(),
                SharedZoneObservation {
                    generation,
                    awaiting_baseline: true,
                    closed: false,
                    stopped: false,
                    available: false,
                    failure: None,
                    snapshot: None,
                },
            );
        }
        true
    }

    pub(crate) fn apply_shared_snapshot(&mut self, generation: u64, snapshot: &ZoneSharedSnapshot) -> bool {
        let Some(entry) = self.shared_zones.get_mut(&snapshot.target) else {
            return false;
        };
        if generation != entry.generation || entry.closed {
            return false;
        }
        if let Some(previous) = entry.snapshot.as_ref() {
            if previous.host_runtime_epoch == snapshot.host_runtime_epoch {
                if snapshot.snapshot_revision < previous.snapshot_revision {
                    return false;
                }
            } else if !entry.awaiting_baseline {
                return false;
            }
        }
        entry.snapshot = Some(Arc::new(snapshot.clone()));
        entry.awaiting_baseline = false;
        entry.available = true;
        entry.failure = None;
        true
    }

    /// Only observation failures belong here, never command rejection errors.
    /// The host observation producer closes these four access failures; ordinary
    /// action capability revocation instead arrives in a new complete snapshot.
    pub(crate) fn mark_shared_unavailable(
        &mut self,
        target: &ZoneTarget,
        generation: u64,
        error: ZoneAccessError,
    ) -> bool {
        let Some(entry) = self.shared_zones.get_mut(target) else {
            return false;
        };
        if generation != entry.generation || entry.closed {
            return false;
        }
        entry.available = false;
        entry.failure = Some(error);
        if matches!(
            error,
            ZoneAccessError::NotMember
                | ZoneAccessError::ZoneGone
                | ZoneAccessError::CapabilityDenied
                | ZoneAccessError::StaleRevision
        ) {
            entry.snapshot = None;
            entry.closed = true;
        }
        true
    }
}
