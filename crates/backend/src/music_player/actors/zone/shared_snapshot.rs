//! Zone-owned, short-lived observation projections. DB and playback owners
//! remain authoritative; observers retain neither Queue contents nor ACL truth.
use super::*;
use crate::music_player::types::ZoneSharedObservation;
use lianyin_share::{
    EndpointId,
    structs::{player_state::ZoneConfig, zone_control::*},
};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct SharedObservers {
    revision: u64,
    observers: Vec<SharedObserver>,
    attention: super::metadata_attention::MetadataAttention,
}

struct SharedObserver {
    target: ZoneTarget,
    client: Option<EndpointId>,
    membership_id: Option<Uuid>,
    browse_queue_id: Option<String>,
    browse_entry_ids: Vec<lianyin_share::structs::music::MusicListEntryId>,
    metadata: Option<ZoneQueueMetadata>,
    sender: watch::Sender<Result<ZoneSharedSnapshot, ZoneAccessError>>,
    _on_closed: AbortOnDropHandle<()>,
}

fn access_error(error: anyhow::Error) -> ZoneAccessError {
    error
        .downcast_ref::<ZoneAccessError>()
        .copied()
        .unwrap_or(ZoneAccessError::HostUnavailable)
}

fn owns_queue(config: &ZoneConfig, queue_id: &str) -> bool {
    config
        .workspace_state
        .as_ref()
        .is_some_and(|workspace| workspace.items.iter().any(|item| item.queue_id == queue_id))
}

impl Zone {
    pub(super) fn observe_shared_state(
        state: &ZoneState,
        target: ZoneTarget,
        client: Option<EndpointId>,
        browse_queue_id: Option<String>,
        mut browse_entry_ids: Vec<lianyin_share::structs::music::MusicListEntryId>,
    ) -> Result<ZoneSharedObservation, ZoneAccessError> {
        if browse_entry_ids.len() > 256 || (browse_queue_id.is_none() && !browse_entry_ids.is_empty()) {
            return Err(ZoneAccessError::InvalidRequest);
        }
        browse_entry_ids.sort();
        browse_entry_ids.dedup();
        let db = crate::db::AppDb::get();
        if target.zone_id != state.zone_id
            || target.host_endpoint_id != db.get_auth_identity().map_err(access_error)?.public_key
        {
            return Err(ZoneAccessError::InvalidRequest);
        }
        let membership_id = client
            .map(|client| {
                db.zone_control_member(&state.zone_id, client)
                    .map(|member| member.membership_id)
                    .map_err(access_error)
            })
            .transpose()?;
        // A removed browse Queue is projected as Deleted alongside live Zone state.
        let (sender, receiver) = watch::channel(Err(ZoneAccessError::HostUnavailable));
        let closed = sender.clone();
        let owner = state.myself.clone();
        let on_closed = AbortOnDropHandle::new(tokio::spawn(async move {
            closed.closed().await;
            let _ = owner.cast(ZoneMessage::PublishSharedState);
        }));
        let mut observers = state.shared_snapshot.lock().unwrap_or_else(|error| error.into_inner());
        observers.observers.retain(|observer| !observer.sender.is_closed());
        observers.observers.push(SharedObserver {
            target,
            client,
            membership_id,
            browse_queue_id,
            browse_entry_ids,
            metadata: None,
            sender,
            _on_closed: on_closed,
        });
        // Registration and baseline are one owner turn; no mutation can fall
        // between them. The receiver is not exposed until its baseline exists.
        observers.revision = observers.revision.saturating_add(1);
        let revision = observers.revision;
        let observer = observers.observers.last_mut().expect("observer was just registered");
        let snapshot = Self::shared_snapshot_for(state, observer, revision);
        if let Err(error) = snapshot {
            observers.observers.pop();
            return Err(error);
        }
        let _ = observer.sender.send_replace(snapshot);
        Self::refresh_metadata_attention(state, &mut observers);
        Ok(receiver)
    }

    pub(super) fn publish_shared_state(state: &ZoneState) {
        let mut observers = state.shared_snapshot.lock().unwrap_or_else(|error| error.into_inner());
        observers.observers.retain(|observer| !observer.sender.is_closed());
        if observers.observers.is_empty() {
            Self::refresh_metadata_attention(state, &mut observers);
            return;
        }
        observers.revision = observers.revision.saturating_add(1);
        let revision = observers.revision;
        observers.observers.retain_mut(|observer| {
            let snapshot = Self::shared_snapshot_for(state, observer, revision);
            let terminal = matches!(
                snapshot,
                Err(ZoneAccessError::NotMember
                    | ZoneAccessError::ZoneGone
                    | ZoneAccessError::CapabilityDenied
                    | ZoneAccessError::StaleRevision)
            );
            let _ = observer.sender.send_replace(snapshot);
            !terminal
        });
        Self::refresh_metadata_attention(state, &mut observers);
    }

    fn refresh_metadata_attention(state: &ZoneState, observers: &mut SharedObservers) {
        let db = crate::db::AppDb::get();
        let mut entries = std::collections::BTreeMap::<String, std::collections::BTreeMap<_, _>>::new();
        for metadata in observers
            .observers
            .iter()
            .filter_map(|observer| observer.metadata.as_ref())
        {
            for entry in &metadata.entries {
                entries
                    .entry(metadata.queue_id.clone())
                    .or_default()
                    .insert(entry.entry_id.clone(), entry.music.id.clone());
            }
        }
        let mut legacy = std::collections::BTreeSet::new();
        if let Some(music_id) = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index))
        {
            match Self::current_queue_candidate(state) {
                Some(candidate) => match candidate.cursor {
                    lianyin_share::structs::query::PlayCursor::ExplicitEntry { entry_id } => {
                        entries
                            .entry(candidate.queue_id)
                            .or_default()
                            .insert(entry_id, music_id);
                    }
                    _ => {
                        legacy.insert(music_id);
                    }
                },
                None => {
                    legacy.insert(music_id);
                }
            }
        }
        let mut sources = Vec::new();
        for (queue_id, entries) in entries {
            let entry_ids = entries.keys().cloned().collect::<Vec<_>>();
            let bindings = match db.get_queue_entry_sources(&queue_id, &entry_ids) {
                Ok(bindings) => bindings,
                Err(error) => {
                    tracing::debug!(%error, %queue_id, "Zone metadata attention cannot resolve entry sources");
                    return;
                }
            };
            for (entry_id, music_id) in entries {
                if let Some(binding) = bindings.get(&entry_id) {
                    sources.push(binding.submitter.clone());
                    sources.extend(binding.original_sources.iter().map(|original| original.source.clone()));
                } else {
                    legacy.insert(music_id);
                }
            }
        }
        observers.attention.reconcile(state, legacy, sources);
    }

    pub(super) fn close_shared_observers(state: &ZoneState, error: ZoneAccessError) {
        let mut observers = state.shared_snapshot.lock().unwrap_or_else(|error| error.into_inner());
        observers.attention = Default::default();
        for observer in observers.observers.drain(..) {
            let _ = observer.sender.send_replace(Err(error));
        }
    }

    pub(super) fn invalidate_shared_queue(state: &ZoneState, queue_id: &str) {
        let interested = {
            let mut observers = state.shared_snapshot.lock().unwrap_or_else(|error| error.into_inner());
            for observer in &mut observers.observers {
                if observer.browse_queue_id.as_deref() == Some(queue_id) {
                    observer.metadata = None;
                }
            }
            state.music_list.as_ref().is_some_and(|list| list.id == queue_id)
                || observers
                    .observers
                    .iter()
                    .any(|observer| observer.browse_queue_id.as_deref() == Some(queue_id))
        };
        if interested {
            Self::publish_shared_state(state);
        }
    }

    fn shared_snapshot_for(
        state: &ZoneState,
        observer: &mut SharedObserver,
        revision: u64,
    ) -> Result<ZoneSharedSnapshot, ZoneAccessError> {
        let db = crate::db::AppDb::get();
        let caller_capabilities = if let Some(client) = observer.client {
            let member = db.zone_control_member(&state.zone_id, client).map_err(access_error)?;
            if Some(member.membership_id) != observer.membership_id {
                return Err(ZoneAccessError::NotMember);
            }
            member.capabilities
        } else {
            ZoneCapabilities::ALL
        };
        let config = db
            .get_zone_config(state.zone_id.clone())
            .map_err(access_error)?
            .ok_or(ZoneAccessError::ZoneGone)?;
        let mut player = Self::project_player_state_snapshot(state, None, 0);
        player.control_authority_revision = None;
        player.control_authority_publication_revision = None;
        player.zone_sync_snapshot_version = None;
        let mut queue_ids = Vec::new();
        if let Some(queue) = player.music_list_id.as_ref() {
            // Only Zone-owned working Queues belong in the shared Queue scope.
            if owns_queue(&config, queue) {
                queue_ids.push(queue.clone());
            }
        }
        if let Some(queue) = observer.browse_queue_id.as_ref() {
            if !queue_ids.contains(queue) {
                queue_ids.push(queue.clone());
            }
        }
        let mut queues = Vec::with_capacity(queue_ids.len());
        for queue_id in queue_ids {
            let version = if !owns_queue(&config, &queue_id) {
                ZoneQueueVersionState::Deleted
            } else {
                match db.get_music_list(&queue_id).map_err(access_error)? {
                    Some(list) => ZoneQueueVersionState::Available {
                        baseline_revision: list.baseline_revision,
                        working_order: db.get_queue_working_order_meta(&queue_id).map_err(access_error)?,
                    },
                    None => ZoneQueueVersionState::Deleted,
                }
            };
            queues.push(ZoneQueueVersion {
                queue_id,
                state: version,
            });
        }
        if let Some(queue_id) = observer
            .browse_queue_id
            .as_ref()
            .filter(|queue| owns_queue(&config, queue))
        {
            let revision = db.metadata_publication_revision();
            if observer
                .metadata
                .as_ref()
                .is_none_or(|metadata| metadata.revision != revision)
            {
                let entries = db
                    .read_zone_entry_metadata(queue_id, &observer.browse_entry_ids)
                    .map_err(access_error)?;
                // Capture the publication floor before the read. A concurrent
                // commit is followed by a newer frame, without rejecting this
                // usable baseline because some unrelated metadata changed.
                observer.metadata = Some(ZoneQueueMetadata {
                    queue_id: queue_id.clone(),
                    epoch: db.metadata_publication_epoch(),
                    revision,
                    entries,
                });
            }
        } else {
            observer.metadata = None;
        }
        let mut sync = Self::build_zone_sync_snapshot(state);
        sync.audio_path = Self::audio_path(state, &sync.participants);
        Ok(ZoneSharedSnapshot {
            target: observer.target.clone(),
            host_runtime_epoch: state.control_requests.runtime_epoch,
            snapshot_revision: revision,
            input_id: state.source_preparation.latest_input_id,
            playback_intent: state.playback_intent,
            devices: config.member_device_ids(),
            output_levels: config.output_levels,
            output_device_names: config.output_device_names,
            name: config.name,
            player,
            sync,
            members: config.collaboration.members,
            overlay: state
                .audio_inputs
                .shared_overlay(observer.client.zip(observer.membership_id)),
            caller_capabilities,
            workspace: db
                .read_zone_queue_directory(observer.target.clone())
                .map_err(access_error)?,
            queues,
            queue_metadata: observer.metadata.clone(),
            cleanup: Self::shared_output_cleanup(state),
        })
    }

    fn shared_output_cleanup(state: &ZoneState) -> Vec<ZoneOutputCleanup> {
        use ZoneOutputCleanupState::{InProgress, Unconfirmed};
        let mut pending = std::collections::BTreeMap::new();
        let mut add = |id: DeviceId, status| {
            pending
                .entry(id)
                .and_modify(|old| {
                    if status == Unconfirmed {
                        *old = Unconfirmed;
                    }
                })
                .or_insert(status);
        };

        for transaction in state
            .zone_audio_hub
            .teardown_transaction()
            .into_iter()
            .chain(state.retiring_executions.values().map(|retired| &retired.transaction))
        {
            for id in &transaction.pending_participants {
                add(
                    id.clone(),
                    if transaction.unproven.contains(id) {
                        Unconfirmed
                    } else {
                        InProgress
                    },
                );
            }
        }
        let active_cleanups = state.zone_audio_hub.active_member_cleanup_scopes();
        for id in state.zone_audio_hub.pending_failed_participant_ids() {
            let status = if active_cleanups.contains_key(&id) {
                InProgress
            } else {
                Unconfirmed
            };
            add(id, status);
        }
        for cleanup in &state.precise_admission_cleanup {
            use super::precise_admission::cleanup::PreciseAdmissionCleanup;
            match cleanup {
                PreciseAdmissionCleanup::Running { bindings, .. } => {
                    for binding in bindings {
                        add(binding.scope.participant_id.clone(), InProgress);
                    }
                }
                PreciseAdmissionCleanup::Retained(outputs) => {
                    for id in outputs.pending_ids() {
                        add(id, Unconfirmed);
                    }
                }
            }
        }
        pending
            .into_iter()
            .map(|(device_id, state)| ZoneOutputCleanup { device_id, state })
            .collect()
    }
}
