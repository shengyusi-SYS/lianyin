//! Derived selected and view interests. Each target owns one read task;
//! observations never own playback or personal Queue selection.
use super::*;
use crate::music_player::types::SharedPlaybackBaselineReadContext;
use futures_util::StreamExt;
use lianyin_share::structs::music::MusicListEntryId;
use lianyin_share::structs::{
    emit::{PlaybackBaselineProof, ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
    zone_control::{JoinedZoneStatus, ZoneAccessError, ZoneSharedSnapshot, ZoneTarget, ZoneViewInterests},
};
use ractor::RpcReplyPort;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
type BaselineReadFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<ZoneSharedSnapshot, ZoneAccessError>> + Send>>;
#[cfg(test)]
type BaselineReadHook =
    Box<dyn FnOnce(ZoneTarget, Option<String>, Vec<MusicListEntryId>) -> BaselineReadFuture + Send + Sync>;

#[derive(Default)]
pub(super) struct SharedObservations {
    generation: u64,
    pub(super) runs: HashMap<ZoneTarget, ObservationRun>,
    pub(super) views: ZoneViewInterests,
    #[cfg(test)]
    baseline_read: Option<BaselineReadHook>,
}

pub(super) struct ObservationRun {
    browse_queue_id: Option<String>,
    browse_entry_ids: Vec<MusicListEntryId>,
    membership_id: Option<Uuid>,
    pub(super) generation: u64,
    pub(super) input_cover: Option<std::sync::Arc<tempfile::TempPath>>,
    pub(super) last_snapshot: Option<ZoneSharedSnapshot>,
    pub(super) available: bool,
    baseline_received: bool,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Drop for ObservationRun {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl SharedObservations {
    pub(super) fn begin(
        &mut self,
        target: ZoneTarget,
        browse_queue_id: Option<String>,
        membership_id: Option<Uuid>,
        browse_entry_ids: Vec<MusicListEntryId>,
        preserve_availability: bool,
    ) -> Result<u64, ZoneAccessError> {
        let generation = self.generation.checked_add(1).ok_or(ZoneAccessError::HostUnavailable)?;
        let previous = self.runs.get(&target).filter(|run| run.membership_id == membership_id);
        let last_snapshot = previous.and_then(|run| run.last_snapshot.clone());
        let input_cover = previous.and_then(|run| run.input_cover.clone());
        self.runs.insert(
            target,
            ObservationRun {
                browse_queue_id,
                browse_entry_ids,
                membership_id,
                generation,
                last_snapshot,
                input_cover,
                available: preserve_availability,
                baseline_received: false,
                cancel: CancellationToken::new(),
                task: None,
            },
        );
        self.generation = generation;
        Ok(generation)
    }
}

fn observation_error(error: anyhow::Error) -> ZoneAccessError {
    error
        .downcast_ref::<ZoneAccessError>()
        .copied()
        .unwrap_or(ZoneAccessError::HostUnavailable)
}

fn selected_target() -> Result<Option<ZoneTarget>, ZoneAccessError> {
    Ok(crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .map_err(observation_error)?
        .and_then(|bundle| bundle.snapshot.authority.target().cloned()))
}

fn current_membership(target: &ZoneTarget) -> Result<Uuid, ZoneAccessError> {
    let db = crate::db::AppDb::get();
    let epoch = db
        .zone_peer_relationship_epoch(target.host_endpoint_id)
        .map_err(observation_error)?;
    db.get_player_config()
        .map_err(observation_error)?
        .joined_zones
        .into_iter()
        .find(|joined| {
            joined.target == *target && joined.relationship_epoch == epoch && joined.status == JoinedZoneStatus::Joined
        })
        .map(|joined| joined.membership_id)
        .ok_or(ZoneAccessError::NotMember)
}

fn terminal(error: ZoneAccessError) -> bool {
    matches!(
        error,
        ZoneAccessError::NotMember
            | ZoneAccessError::ZoneGone
            | ZoneAccessError::CapabilityDenied
            | ZoneAccessError::StaleRevision
            | ZoneAccessError::Unsupported
            | ZoneAccessError::InvalidRequest
    )
}

impl ZoneManagerState {
    fn validate_selected_baseline_context(
        &self,
        context: &SharedPlaybackBaselineReadContext,
    ) -> Result<(), ZoneAccessError> {
        let authority = crate::db::AppDb::get()
            .get_committed_authority_bundle()
            .map_err(observation_error)?
            .ok_or(ZoneAccessError::StaleRevision)?;
        if authority.snapshot.control_authority_revision != context.control_authority_revision
            || !matches!(&authority.snapshot.authority,
                ZoneControlAuthorityState::Active { target } if target == &context.target)
        {
            return Err(ZoneAccessError::StaleRevision);
        }
        if current_membership(&context.target)? != context.membership_id {
            return Err(ZoneAccessError::NotMember);
        }
        let run = self
            .shared_observations
            .runs
            .get(&context.target)
            .filter(|run| run.generation == context.generation && !run.cancel.is_cancelled())
            .ok_or(ZoneAccessError::StaleRevision)?;
        if run.membership_id != Some(context.membership_id)
            || run.browse_queue_id != context.browse_queue_id
            || run.browse_entry_ids != context.browse_entry_ids
        {
            return Err(ZoneAccessError::StaleRevision);
        }
        if context.host_runtime_epoch.is_some_and(|epoch| {
            run.last_snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.host_runtime_epoch != epoch)
        }) {
            return Err(ZoneAccessError::HostUnavailable);
        }
        Ok(())
    }

    /// Capture the original run while on its owner; the bounded network read
    /// never occupies a manager turn or changes the continuous observer.
    pub(super) fn begin_selected_shared_baseline(
        &mut self,
        myself: ActorRef<ZoneManagerMessage>,
        target: ZoneTarget,
        control_authority_revision: u64,
        reply: RpcReplyPort<Result<PlaybackBaselineProof, ZoneAccessError>>,
    ) {
        let captured = (|| {
            if target.host_endpoint_id == self.local_endpoint_id {
                return Err(ZoneAccessError::InvalidRequest);
            }
            let run = self
                .shared_observations
                .runs
                .get(&target)
                .ok_or(ZoneAccessError::HostUnavailable)?;
            let context = SharedPlaybackBaselineReadContext {
                target,
                control_authority_revision,
                generation: run.generation,
                membership_id: run.membership_id.ok_or(ZoneAccessError::NotMember)?,
                host_runtime_epoch: run.last_snapshot.as_ref().map(|snapshot| snapshot.host_runtime_epoch),
                browse_queue_id: run.browse_queue_id.clone(),
                browse_entry_ids: run.browse_entry_ids.clone(),
            };
            self.validate_selected_baseline_context(&context)?;
            Ok((context, run.cancel.clone()))
        })();
        let (context, cancel) = match captured {
            Ok(captured) => captured,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let endpoint = self.endpoint_server.clone();
        #[cfg(test)]
        let injected = self.shared_observations.baseline_read.take();
        tokio::spawn(async move {
            let read = async {
                #[cfg(test)]
                if let Some(read) = injected {
                    return read(
                        context.target.clone(),
                        context.browse_queue_id.clone(),
                        context.browse_entry_ids.clone(),
                    )
                    .await;
                }
                let endpoint = endpoint
                    .filter(|endpoint| endpoint.zone_observation_handler_ready())
                    .ok_or(ZoneAccessError::HostUnavailable)?;
                let api = endpoint.request_api();
                tokio::select! {
                    _ = endpoint.network_cancel.cancelled() => Err(ZoneAccessError::HostUnavailable),
                    result = api.zone_playback_snapshot_in_scope(
                        context.target.clone(), context.browse_queue_id.clone(), context.browse_entry_ids.clone(),
                    ) => result.map_err(observation_error),
                }
            };
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(ZoneAccessError::StaleRevision),
                result = read => result,
            };
            // Failure to deliver drops the original reply port; the Invoke
            // resolves as failed rather than retaining an orphaned wait.
            let _ = myself.cast(ZoneManagerMessage::CompleteSelectedSharedBaseline {
                context,
                result: result.map(Box::new),
                reply,
            });
        });
    }

    pub(super) async fn complete_selected_shared_baseline(
        &mut self,
        context: SharedPlaybackBaselineReadContext,
        result: Result<Box<ZoneSharedSnapshot>, ZoneAccessError>,
    ) -> Result<PlaybackBaselineProof, ZoneAccessError> {
        self.validate_selected_baseline_context(&context)?;
        let snapshot = *result?;
        if context
            .host_runtime_epoch
            .is_some_and(|epoch| epoch != snapshot.host_runtime_epoch)
        {
            // A new epoch belongs to the original observation recovery owner.
            return Err(ZoneAccessError::HostUnavailable);
        }
        self.adopt_shared_snapshot(context.target.clone(), context.generation, snapshot)
            .await?;
        self.validate_selected_baseline_context(&context)?;
        let run = self
            .shared_observations
            .runs
            .get(&context.target)
            .filter(|run| run.baseline_received && run.available)
            .ok_or(ZoneAccessError::HostUnavailable)?;
        let accepted = run.last_snapshot.as_ref().ok_or(ZoneAccessError::HostUnavailable)?;
        // The continuous stream may already have accepted a newer revision.
        // Same-version Pause/Stop reads still prove that accepted baseline.
        Ok(PlaybackBaselineProof::Shared {
            control_authority_revision: context.control_authority_revision,
            generation: context.generation,
            membership_id: context.membership_id,
            host_runtime_epoch: accepted.host_runtime_epoch,
            snapshot_revision: accepted.snapshot_revision,
        })
    }

    fn view_entry_ids(&self, target: &ZoneTarget) -> Vec<MusicListEntryId> {
        if self
            .shared_observations
            .views
            .queue
            .as_ref()
            .is_some_and(|queue| &queue.target == target)
        {
            self.shared_observations.views.queue_entries.clone()
        } else {
            Vec::new()
        }
    }

    async fn emit_shared_observation(&self, target: ZoneTarget, generation: u64, update: ZoneSharedObservationUpdate) {
        if let Some(sender) = &self.emit_sender {
            sender
                .zone_shared_observation_changed(ZoneSharedObservationMsg {
                    target,
                    generation,
                    update,
                })
                .await;
        }
    }

    fn observation_interests(&self) -> Result<HashMap<ZoneTarget, Option<String>>, ZoneAccessError> {
        let mut targets = HashMap::new();
        if let Some(target) = selected_target()?.filter(|target| target.host_endpoint_id != self.local_endpoint_id) {
            targets.insert(target, None);
        }
        for target in &self.shared_observations.views.targets {
            targets.insert(target.clone(), None);
        }
        if let Some(queue) = &self.shared_observations.views.queue {
            targets.insert(queue.target.clone(), Some(queue.queue_id.clone()));
        }
        Ok(targets)
    }

    pub(super) async fn reconcile_observations(&mut self, myself: ActorRef<ZoneManagerMessage>, reconnect: bool) {
        let Ok(interests) = self.observation_interests() else {
            return;
        };
        let removed: Vec<_> = self
            .shared_observations
            .runs
            .keys()
            .filter(|target| !interests.contains_key(*target))
            .cloned()
            .collect();
        for target in removed {
            if let Some(run) = self.shared_observations.runs.remove(&target) {
                let generation = run.generation;
                drop(run);
                self.emit_shared_observation(target, generation, ZoneSharedObservationUpdate::Stopped)
                    .await;
            }
        }
        for (target, browse_queue_id) in interests {
            let local = target.host_endpoint_id == self.local_endpoint_id;
            let membership = if local {
                Ok(None)
            } else {
                current_membership(&target).map(Some)
            };
            let unchanged = self.shared_observations.runs.get(&target).is_some_and(|run| {
                run.browse_queue_id == browse_queue_id
                    && run.browse_entry_ids == self.view_entry_ids(&target)
                    && membership.as_ref().is_ok_and(|id| *id == run.membership_id)
                    && !run.cancel.is_cancelled()
                    && (run.available || run.task.as_ref().is_some_and(|task| !task.is_finished()))
            });
            if unchanged && !(reconnect && !local) {
                continue;
            }
            self.start_observation(myself.clone(), target, browse_queue_id, reconnect)
                .await;
        }
    }

    pub(super) async fn resume_observation(
        &mut self,
        myself: ActorRef<ZoneManagerMessage>,
        target: ZoneTarget,
        generation: u64,
    ) {
        if !self
            .shared_observations
            .runs
            .get(&target)
            .is_some_and(|run| run.generation == generation)
        {
            return;
        }
        let Ok(interests) = self.observation_interests() else {
            return;
        };
        if let Some(browse_queue_id) = interests.get(&target) {
            self.start_observation(myself, target, browse_queue_id.clone(), true)
                .await;
        }
    }

    async fn start_observation(
        &mut self,
        myself: ActorRef<ZoneManagerMessage>,
        target: ZoneTarget,
        browse_queue_id: Option<String>,
        reconnect: bool,
    ) {
        let local = target.host_endpoint_id == self.local_endpoint_id;
        let membership = if local {
            Ok(None)
        } else {
            current_membership(&target).map(Some)
        };
        let browse_entry_ids = self.view_entry_ids(&target);
        let preserve_availability = !reconnect
            && self
                .shared_observations
                .runs
                .get(&target)
                .is_some_and(|run| run.available && membership.as_ref().is_ok_and(|id| *id == run.membership_id));
        let generation = match self.shared_observations.begin(
            target.clone(),
            browse_queue_id.clone(),
            membership.as_ref().ok().copied().flatten(),
            browse_entry_ids.clone(),
            preserve_availability,
        ) {
            Ok(generation) => generation,
            Err(_) => return,
        };
        self.emit_shared_observation(
            target.clone(),
            generation,
            if preserve_availability {
                ZoneSharedObservationUpdate::ScopeChanged
            } else {
                ZoneSharedObservationUpdate::Started
            },
        )
        .await;
        if let Err(error) = membership {
            self.observation_unavailable(target, generation, error).await;
            return;
        }
        let cancel = self
            .shared_observations
            .runs
            .get(&target)
            .expect("begin installed this target and no actor turn can remove it before task creation")
            .cancel
            .clone();
        let task_target = target.clone();
        let task = if local {
            let Some(zone) = self.zones.get(&target.zone_id).cloned() else {
                self.observation_unavailable(target, generation, ZoneAccessError::ZoneGone)
                    .await;
                return;
            };
            tokio::spawn(async move {
                tokio::select! {
                    _ = cancel.cancelled() => {},
                    _ = observe_local(zone, myself, target, generation, browse_queue_id, browse_entry_ids) => {},
                }
            })
        } else {
            let Some(endpoint) = self.endpoint_server.clone().filter(|endpoint| {
                endpoint.zone_observation_handler_ready() && !endpoint.network_cancel.is_cancelled()
            }) else {
                self.observation_unavailable(target, generation, ZoneAccessError::HostUnavailable)
                    .await;
                return;
            };
            tokio::spawn(async move {
                let work = observe_once(
                    endpoint.clone(),
                    myself.clone(),
                    target.clone(),
                    generation,
                    browse_queue_id,
                    browse_entry_ids,
                    reconnect,
                );
                tokio::select! {
                    _ = cancel.cancelled() => {},
                    _ = endpoint.network_cancel.cancelled() => {
                        let _ = myself.cast(ZoneManagerMessage::SharedObservationUnavailable {
                            target, generation, error: ZoneAccessError::HostUnavailable,
                        });
                    },
                    _ = work => {},
                }
            })
        };
        // The actor turn cannot interleave a replacement while installing this task.
        self.shared_observations
            .runs
            .get_mut(&task_target)
            .expect("this actor turn retains the target run until its task is installed")
            .task = Some(task);
    }

    pub(super) async fn adopt_shared_snapshot(
        &mut self,
        target: ZoneTarget,
        generation: u64,
        snapshot: ZoneSharedSnapshot,
    ) -> Result<(), ZoneAccessError> {
        if !self.observation_interests()?.contains_key(&target) {
            return Err(ZoneAccessError::StaleRevision);
        }
        let membership_id = if target.host_endpoint_id == self.local_endpoint_id {
            None
        } else {
            Some(current_membership(&target)?)
        };
        let Some(run) = self
            .shared_observations
            .runs
            .get(&target)
            .filter(|run| run.generation == generation && !run.cancel.is_cancelled())
        else {
            return Err(ZoneAccessError::StaleRevision);
        };
        if run.membership_id != membership_id {
            return Err(ZoneAccessError::NotMember);
        }
        if snapshot.target != target {
            return Err(ZoneAccessError::InvalidRequest);
        }
        if membership_id.is_some_and(|membership_id| {
            !snapshot
                .members
                .iter()
                .any(|member| member.endpoint_id == self.local_endpoint_id && member.membership_id == membership_id)
        }) {
            return Err(ZoneAccessError::NotMember);
        }
        let first = !run.baseline_received;
        if let Some(previous) = &run.last_snapshot {
            if !first && previous.host_runtime_epoch != snapshot.host_runtime_epoch {
                return Err(ZoneAccessError::HostUnavailable);
            }
            if previous.host_runtime_epoch == snapshot.host_runtime_epoch {
                if first && snapshot.snapshot_revision < previous.snapshot_revision {
                    // A stale reconnect baseline cannot replace retained owner/UI
                    // state. Retry observation without revoking membership.
                    return Err(ZoneAccessError::HostUnavailable);
                }
                if !first && snapshot.snapshot_revision <= previous.snapshot_revision {
                    return Ok(());
                }
            }
        }
        // Reactivate only after the current generation's validated first baseline.
        // Failure leaves the projection unavailable and does not accept the epoch.
        if first && selected_target()?.as_ref() == Some(&target) && target.host_endpoint_id != self.local_endpoint_id {
            let commit = crate::db::AppDb::get()
                .select_zone_target(self.local_endpoint_id, target.clone())
                .map_err(observation_error)?;
            if let Some(sender) = &self.emit_sender {
                sender.control_authority_changed(commit.publication).await;
            }
        }
        #[cfg(not(feature = "local-preview"))]
        if first {
            if let (Some(endpoint), Some(membership_id)) = (&self.endpoint_server, membership_id) {
                endpoint
                    .zone_inputs
                    .retain_runtime(&target, snapshot.host_runtime_epoch, membership_id);
            }
        }
        if let Some(membership_id) = membership_id {
            if first
                || run
                    .last_snapshot
                    .as_ref()
                    .is_none_or(|previous| previous.name != snapshot.name)
            {
                crate::db::AppDb::get()
                    .refresh_joined_zone_name(&target, membership_id, &snapshot.name)
                    .map_err(observation_error)?;
            }
        }
        let run = self
            .shared_observations
            .runs
            .get_mut(&target)
            .expect("adoption retains target observation");
        run.baseline_received = true;
        run.available = true;
        if run.last_snapshot.as_ref().and_then(|s| s.player.cover_hash.as_ref()) != snapshot.player.cover_hash.as_ref()
        {
            run.input_cover = None;
        }
        run.last_snapshot = Some(snapshot.clone());
        self.emit_shared_observation(
            target,
            generation,
            ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot)),
        )
        .await;
        Ok(())
    }

    pub(super) async fn observation_unavailable(
        &mut self,
        target: ZoneTarget,
        generation: u64,
        error: ZoneAccessError,
    ) {
        if !self
            .observation_interests()
            .is_ok_and(|interests| interests.contains_key(&target))
        {
            return;
        }
        let Some(run) = self
            .shared_observations
            .runs
            .get_mut(&target)
            .filter(|run| run.generation == generation)
        else {
            return;
        };
        run.available = false;
        if terminal(error) {
            run.input_cover = None;
            run.last_snapshot = None;
            run.cancel.cancel();
            if let Some(task) = run.task.take() {
                task.abort();
            }
            #[cfg(not(feature = "local-preview"))]
            if let Some(endpoint) = &self.endpoint_server {
                endpoint.zone_inputs.forget(&target);
            }
        }
        self.emit_shared_observation(target, generation, ZoneSharedObservationUpdate::Unavailable(error))
            .await;
    }
}

async fn observe_once(
    endpoint: Arc<crate::endpoint_server::EndpointServer>,
    myself: ActorRef<ZoneManagerMessage>,
    target: ZoneTarget,
    generation: u64,
    browse_queue_id: Option<String>,
    browse_entry_ids: Vec<MusicListEntryId>,
    reconnect: bool,
) {
    let mut changes = endpoint.transport.subscribe();
    let error = match endpoint
        .request_api()
        .zone_events(target.clone(), browse_queue_id, browse_entry_ids, reconnect)
        .await
    {
        Err(error) => observation_error(error),
        Ok(mut stream) => loop {
            let item = tokio::select! {
                item = stream.next() => item,
                event = changes.recv() => {
                    match event {
                        Ok(snapshot) if snapshot.peer_id != target.host_endpoint_id => continue,
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            if endpoint.is_peer_connected(target.host_endpoint_id) { continue; }
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {},
                    }
                    break ZoneAccessError::HostUnavailable;
                }
            };
            match item {
                Some(Ok(Ok(snapshot))) => {
                    match call!(myself, |reply| ZoneManagerMessage::AdoptSharedSnapshot {
                        target: target.clone(),
                        generation,
                        snapshot: Box::new(snapshot),
                        reply,
                    }) {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => break error,
                        Err(_) => return,
                    }
                }
                Some(Ok(Err(error))) => break error,
                Some(Err(error)) => break observation_error(error),
                None => break ZoneAccessError::HostUnavailable,
            }
        },
    };
    if myself
        .cast(ZoneManagerMessage::SharedObservationUnavailable {
            target: target.clone(),
            generation,
            error,
        })
        .is_err()
        || terminal(error)
    {
        return;
    }
    // One cancellable delay, also woken by this peer's transport changes. EOF
    // on a still-Ready connection must recover without waiting for a new event.
    let delay = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(delay);
    loop {
        tokio::select! {
            _ = &mut delay => break,
            event = changes.recv() => match event {
                Ok(snapshot) if snapshot.peer_id == target.host_endpoint_id => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                _ => {},
            }
        }
    }
    let _ = myself.cast(ZoneManagerMessage::ResumeSharedObservation { target, generation });
}

// Called from a task, never while the manager awaits a callback to itself.
async fn observe_local(
    zone: ActorRef<ZoneMessage>,
    myself: ActorRef<ZoneManagerMessage>,
    target: ZoneTarget,
    generation: u64,
    browse_queue_id: Option<String>,
    browse_entry_ids: Vec<MusicListEntryId>,
) {
    let error = match call!(zone, |reply| ZoneMessage::ObserveSharedState {
        target: target.clone(),
        client: None,
        browse_queue_id,
        browse_entry_ids,
        reply,
    }) {
        Ok(Ok(mut updates)) => loop {
            let update = updates.borrow_and_update().clone();
            match update {
                Ok(snapshot) => match call!(myself, |reply| ZoneManagerMessage::AdoptSharedSnapshot {
                    target: target.clone(),
                    generation,
                    snapshot: Box::new(snapshot),
                    reply,
                }) {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => break error,
                    Err(_) => return,
                },
                Err(error) => break error,
            }
            if updates.changed().await.is_err() {
                break ZoneAccessError::ZoneGone;
            }
        },
        Ok(Err(error)) => error,
        Err(_) => ZoneAccessError::HostUnavailable,
    };
    let _ = myself.cast(ZoneManagerMessage::SharedObservationUnavailable {
        target,
        generation,
        error,
    });
}

#[cfg(test)]
mod tests;
