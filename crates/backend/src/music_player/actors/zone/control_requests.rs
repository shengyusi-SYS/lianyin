//! Zone-local remote admission only. Playback work stays in the existing owner.

use std::collections::HashMap;

use lianyin_share::{EndpointId, structs::zone_control::*};
use moka::sync::Cache;
use uuid::Uuid;

struct InputSession {
    identity: ZoneInputSession,
    transport: u64,
    parameter: u64,
}

#[derive(Clone)]
struct RetainedResult {
    command: ZoneCommand,
    result: Result<ZoneCommandReceipt, ZoneCommandError>,
}

pub(super) struct ControlRequests {
    pub(super) runtime_epoch: Uuid,
    sessions: HashMap<EndpointId, InputSession>,
    local_edit_sequence: u64,
    results: Cache<(EndpointId, ZoneOperationId), RetainedResult>,
    shutdown: tokio_util::sync::CancellationToken,
}

impl Default for ControlRequests {
    fn default() -> Self {
        Self {
            runtime_epoch: Uuid::new_v4(),
            sessions: HashMap::new(),
            local_edit_sequence: 0,
            results: Cache::new(256),
            shutdown: tokio_util::sync::CancellationToken::new(),
        }
    }
}

impl ControlRequests {
    pub(super) fn session_is_current(&self, client: EndpointId, identity: ZoneInputSession) -> bool {
        self.sessions
            .get(&client)
            .is_some_and(|session| session.identity == identity)
    }

    pub(super) fn validate_edit_session(
        &self,
        client: EndpointId,
        operation: ZoneEditOperationId,
    ) -> Result<(), ZoneEditError> {
        if !self
            .sessions
            .get(&client)
            .is_some_and(|session| session.identity == operation.session)
        {
            return Err(ZoneEditError::SessionInvalid);
        }
        if operation.sequence == 0 {
            return Err(ZoneAccessError::InvalidRequest.into());
        }
        Ok(())
    }

    pub(super) fn next_local_edit_operation(&mut self) -> Result<ZoneEditOperationId, ZoneEditError> {
        self.local_edit_sequence = self
            .local_edit_sequence
            .checked_add(1)
            .ok_or(ZoneAccessError::InvalidRequest)?;
        // Gaps between Queues are harmless: SQLite compares the high-water mark
        // per Queue. A single counter needs no per-Queue runtime lifecycle.
        Ok(ZoneEditOperationId {
            session: ZoneInputSession {
                host_runtime_epoch: self.runtime_epoch,
                session_id: self.runtime_epoch,
                membership_id: Uuid::nil(),
            },
            sequence: self.local_edit_sequence,
        })
    }

    pub(super) fn open(
        &mut self,
        member: &ZoneClientMembership,
        resume: Option<ZoneInputSession>,
    ) -> Result<ZoneInputSession, ZoneCommandError> {
        if member.capabilities.permissions().is_empty() {
            return Err(ZoneAccessError::CapabilityDenied.into());
        }
        if let Some(current) = self.sessions.get(&member.endpoint_id)
            && current.identity.membership_id == member.membership_id
            && resume == Some(current.identity)
        {
            return Ok(current.identity);
        }
        let identity = ZoneInputSession {
            host_runtime_epoch: self.runtime_epoch,
            session_id: Uuid::new_v4(),
            membership_id: member.membership_id,
        };
        self.sessions.insert(
            member.endpoint_id,
            InputSession {
                identity,
                transport: 0,
                parameter: 0,
            },
        );
        Ok(identity)
    }

    pub(super) fn process(
        &mut self,
        member: &ZoneClientMembership,
        request: &ZoneCommandRequest,
        adopt: impl FnOnce(u64) -> Result<(), ZoneCommandError>,
    ) -> Result<ZoneCommandReceipt, ZoneCommandError> {
        let operation = request.operation_id;
        let session = self
            .sessions
            .get_mut(&member.endpoint_id)
            .filter(|session| {
                session.identity == operation.session && session.identity.membership_id == member.membership_id
            })
            .ok_or(ZoneCommandError::SessionInvalid)?;
        // These checks precede admission: denied inputs cannot cancel older work.
        if !member.capabilities.allows(request.command.capability()) {
            return Err(ZoneAccessError::CapabilityDenied.into());
        }
        if operation.sequence == 0 || operation.domain != request.command.domain() {
            return Err(ZoneAccessError::InvalidRequest.into());
        }
        if let ZoneCommand::SetVolume { volume, .. } = request.command
            && (!volume.is_finite() || !(0.0..=1.0).contains(&volume))
        {
            return Err(ZoneAccessError::InvalidRequest.into());
        }
        if let Some(retained) = self.results.get(&(member.endpoint_id, operation)) {
            return if retained.command == request.command {
                retained.result
            } else {
                Err(ZoneAccessError::Conflict.into())
            };
        }
        let upper = match operation.domain {
            ZoneCommandDomain::Transport => &mut session.transport,
            ZoneCommandDomain::Parameter => &mut session.parameter,
        };
        if operation.sequence <= *upper {
            return Err(ZoneCommandError::OutcomeUnavailable);
        }
        *upper = operation.sequence;
        let input_id = crate::music_player::selection::next_selection_id();
        let result = adopt(input_id).map(|()| ZoneCommandReceipt {
            operation_id: operation,
            input_id,
        });
        self.results.insert(
            (member.endpoint_id, operation),
            RetainedResult {
                command: request.command.clone(),
                result,
            },
        );
        result
    }

    pub(super) fn result(
        &self,
        member: &ZoneClientMembership,
        operation: ZoneOperationId,
    ) -> Result<ZoneCommandReceipt, ZoneCommandError> {
        if operation.session.host_runtime_epoch != self.runtime_epoch
            || operation.session.membership_id != member.membership_id
        {
            return Err(ZoneCommandError::SessionInvalid);
        }
        if let Some(result) = self.results.get(&(member.endpoint_id, operation)) {
            return result.result;
        }
        let unprocessed = self.sessions.get(&member.endpoint_id).is_some_and(|session| {
            session.identity == operation.session
                && operation.sequence
                    > match operation.domain {
                        ZoneCommandDomain::Transport => session.transport,
                        ZoneCommandDomain::Parameter => session.parameter,
                    }
        });
        Err(if unprocessed {
            ZoneAccessError::OperationUnknown.into()
        } else {
            ZoneCommandError::OutcomeUnavailable
        })
    }

    pub(super) fn remove_member(&mut self, client: EndpointId, membership_id: Uuid) {
        if self
            .sessions
            .get(&client)
            .is_some_and(|session| session.identity.membership_id == membership_id)
        {
            self.sessions.remove(&client);
        }
    }

    pub(super) fn shutdown(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ControlRequests {
    fn drop(&mut self) {
        self.shutdown();
    }
}

use super::{Zone, ZoneState};
use crate::music_player::{
    input_authority::{AcceptedZoneCommand, InputAuthority},
    types::{PreciseOperationGrant, PreciseOperationKind, ZoneMessage},
};

impl Zone {
    pub(super) fn message_input_authority(message: &ZoneMessage) -> Option<&InputAuthority> {
        match message {
            ZoneMessage::ControlRequest { command, .. } => Self::message_input_authority(command),
            ZoneMessage::SelectTrack { request, .. } => Some(&request.authority),
            ZoneMessage::SelectionCommand { guard, .. } | ZoneMessage::CompleteSelectionRetirement { guard } => {
                Some(&guard.authority)
            }
            ZoneMessage::PlayAuthorized { grant, .. }
            | ZoneMessage::SeekAuthorized { grant, .. }
            | ZoneMessage::NextAuthorized { grant, .. }
            | ZoneMessage::PreviousAuthorized { grant, .. }
            | ZoneMessage::LoadMusicListAuthorized { grant, .. }
            | ZoneMessage::NavigateTo { grant, .. } => grant.as_ref().and_then(PreciseOperationGrant::input_authority),
            _ => None,
        }
    }

    pub(super) fn revoke_member_message(message: &ZoneMessage, client: EndpointId, membership_id: Uuid) -> bool {
        Self::message_input_authority(message).is_some_and(|authority| authority.revoke_member(client, membership_id))
    }

    pub(super) async fn revoke_member_preparation(state: &mut ZoneState, client: EndpointId, membership_id: Uuid) {
        Self::revoke_overlays(state, client, membership_id).await;
        let mut changed = Self::revoke_member_selection(state, client, membership_id).await;
        changed |= Self::revoke_member_audio_preparation(state, client, membership_id).await;
        changed |= Self::revoke_member_supply_preparation(state, client, membership_id).await;
        if state
            .source_preparation
            .current
            .as_ref()
            .is_some_and(|pending| Self::revoke_member_message(&pending.message, client, membership_id))
        {
            Self::cancel_source_preparation(state);
            changed = true;
        }
        changed |= Self::revoke_member_precise_admission(state, client, membership_id);

        if state
            .pending_output_route_play
            .as_ref()
            .and_then(|pending| pending.authority.as_ref())
            .is_some_and(|authority| authority.revoke_member(client, membership_id))
        {
            state.pending_output_route_play = None;
            changed = true;
        }
        if state
            .ready_precise_operation
            .as_ref()
            .is_some_and(|ready| Self::revoke_member_message(&ready.operation.successor, client, membership_id))
        {
            Self::discard_ready_precise_operation(state);
            changed = true;
        }
        let removed = state.zone_audio_hub.teardown_transaction_mut().and_then(|transaction| {
            transaction
                .pending_operation
                .as_ref()
                .is_some_and(|pending| Self::revoke_member_message(&pending.successor, client, membership_id))
                .then(|| transaction.pending_operation.take())
                .flatten()
        });
        if let Some(removed) = removed {
            Self::reply_precise_replacement_failure(
                state,
                removed.successor,
                crate::music_player::types::PreciseCommitError::StaleExecution,
            );
            changed = true;
        }

        // No committed execution is removed here. Outputs still have their
        // existing exact retirement owners; another member's successor remains.
        if changed {
            if state.playback_state == lianyin_share::structs::player_state::PlaybackState::Buffering
                && state.source_preparation.current.is_none()
                && state.precise_playback_admission.is_none()
                && state.ready_precise_operation.is_none()
                && state.zone_audio_hub.committed_execution().is_none()
            {
                state.playback_intent = lianyin_share::structs::player_state::PlaybackState::Paused;
                state.playback_state = lianyin_share::structs::player_state::PlaybackState::Paused;
                Self::stop_position_clock(state);
            }
            Self::emit_zone_sync_snapshot(state).await;
            Self::emit_player_state_snapshot(state, None).await;
        }
    }

    pub(super) fn input_authority_from_grant(grant: Option<&PreciseOperationGrant>, revision: u64) -> InputAuthority {
        grant
            .and_then(PreciseOperationGrant::input_authority)
            .cloned()
            .unwrap_or(InputAuthority::LocalSelection { revision })
    }

    pub(super) fn command_member(
        state: &ZoneState,
        client: EndpointId,
    ) -> Result<ZoneClientMembership, ZoneCommandError> {
        crate::db::AppDb::get()
            .zone_control_member(&state.zone_id, client)
            .map_err(|error| {
                error
                    .downcast_ref::<ZoneAccessError>()
                    .copied()
                    .unwrap_or(ZoneAccessError::HostUnavailable)
                    .into()
            })
    }

    fn retained_control_reply<T: Send + std::fmt::Debug + 'static>(state: &ZoneState) -> ractor::RpcReplyPort<T> {
        let (reply, received) = tokio::sync::oneshot::channel::<T>();
        let shutdown = state.control_requests.shutdown.clone();
        // Keep the original execution reply alive independently of the HTTP
        // receipt. The existing source worker owner retains join responsibility.
        state.source_preparation.tasks.register(tokio::spawn(async move {
            tokio::select! {
                result = received => tracing::debug!(?result, "accepted Zone control completed"),
                _ = shutdown.cancelled() => {},
            }
        }));
        reply.into()
    }

    pub(super) fn entry_intent_is_current(state: &ZoneState, entry: &ZoneEntryIntent, pause: bool) -> bool {
        let snapshot = Self::project_player_state_snapshot(state, None, Self::current_control_authority_revision());
        let input_id = state.source_preparation.latest_input_id;
        let current = if pause {
            ZoneEntryIntent::queue_background(&snapshot, input_id)
        } else {
            ZoneEntryIntent::from_player_state(&snapshot, Some(input_id))
        };
        current.as_ref() == Some(entry)
    }

    pub(super) fn validate_prepared_entry(
        state: &ZoneState,
        prepared: &crate::music_player::selection::PreparedEntrySelection,
    ) -> Result<(), ZoneCommandError> {
        let db = crate::db::AppDb::get();
        let config = db
            .get_zone_config(state.zone_id.clone())
            .map_err(|_| ZoneAccessError::HostUnavailable)?
            .ok_or(ZoneAccessError::ZoneGone)?;
        if !config
            .workspace_state
            .as_ref()
            .is_some_and(|workspace| workspace.items.iter().any(|item| item.queue_id == prepared.queue_id))
        {
            return Err(ZoneAccessError::InvalidRequest.into());
        }
        let current = db
            .resolve_zone_queue_entry(&prepared.queue_id, &prepared.entry.entry_id)
            .map_err(|error| match error.downcast_ref::<ZoneMediaError>() {
                Some(ZoneMediaError::EntryMissing) => ZoneCommandError::StaleEntry,
                _ => ZoneCommandError::Access(
                    error
                        .downcast_ref::<ZoneAccessError>()
                        .copied()
                        .unwrap_or(ZoneAccessError::HostUnavailable),
                ),
            })?;
        if prepared.entry.music_id != current.music_id {
            return Err(ZoneCommandError::StaleEntry);
        }
        Ok(())
    }

    pub(super) fn accept_remote_control(
        state: &mut ZoneState,
        client: EndpointId,
        request: ZoneCommandRequest,
        mut selection: Option<Result<crate::music_player::selection::PreparedEntrySelection, ZoneCommandError>>,
        reply: ractor::RpcReplyPort<Result<ZoneCommandReceipt, ZoneCommandError>>,
    ) -> Option<ZoneMessage> {
        let member = match Self::command_member(state, client) {
            Ok(member) => member,
            Err(error) => {
                let _ = reply.send(Err(error));
                return None;
            }
        };
        let validation = match &request.command {
            ZoneCommand::SelectEntry { queue_id, entry_id } | ZoneCommand::ResumeEntry { queue_id, entry_id, .. } => {
                (|| {
                    let prepared = selection
                        .as_ref()
                        .ok_or(ZoneAccessError::InvalidRequest)?
                        .as_ref()
                        .map_err(|error| *error)?;
                    if &prepared.queue_id != queue_id || &prepared.entry.entry_id != entry_id {
                        return Err(ZoneCommandError::StaleEntry);
                    }
                    Self::validate_prepared_entry(state, prepared)
                })()
            }
            ZoneCommand::PauseIfCurrent { entry } if !Self::entry_intent_is_current(state, entry, true) => {
                Err(ZoneCommandError::StaleEntry)
            }
            ZoneCommand::Seek { entry, .. } if !Self::entry_intent_is_current(state, entry, false) => {
                Err(ZoneCommandError::StaleEntry)
            }
            _ => Ok(()),
        };
        let mut new_input = false;
        let mut output_level = None;
        let result = state.control_requests.process(&member, &request, |_| {
            new_input = true;
            validation?;
            if let ZoneCommand::SetVolume {
                volume,
                output: Some(output),
            } = &request.command
            {
                let percent = Self::persist_output_level(&state.zone_id, &state.device_ids, output, *volume)?;
                output_level = Some((output, percent));
            }
            Ok(())
        });
        let accepted = match result {
            Ok(accepted) if new_input => accepted,
            result => {
                let _ = reply.send(result);
                return None;
            }
        };
        if let Some((output, percent)) = output_level {
            Self::apply_output_level(state, output, percent);
            let _ = reply.send(Ok(accepted));
            return None;
        }
        let origin = AcceptedZoneCommand::new(accepted.input_id, state.zone_lifetime_id, client, member.membership_id);
        let grant = |operation| {
            Some(PreciseOperationGrant::for_accepted_command(
                state.zone_id.clone(),
                Self::current_control_authority_revision(),
                origin.clone(),
                operation,
            ))
        };
        let command = match request.command {
            ZoneCommand::SelectContent { preview } => ZoneMessage::SelectTrack {
                request: crate::music_player::selection::SelectionContent::into_request(
                    crate::music_player::selection::SelectionContentId::Remote {
                        client,
                        receipt: accepted,
                    },
                    InputAuthority::AcceptedZoneCommand {
                        revision: Self::current_control_authority_revision(),
                        command: origin.clone(),
                    },
                    preview.map(|music| *music),
                ),
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::SelectEntry { .. } | ZoneCommand::ResumeEntry { .. } => {
                let selected = selection
                    .take()
                    .expect("validated entry preparation")
                    .expect("validated entry preparation");
                let selected = selected.into_request(
                    accepted.input_id,
                    InputAuthority::AcceptedZoneCommand {
                        revision: Self::current_control_authority_revision(),
                        command: origin.clone(),
                    },
                );
                ZoneMessage::SelectTrack {
                    request: selected,
                    reply: Self::retained_control_reply(state),
                }
            }
            ZoneCommand::Play => ZoneMessage::PlayAuthorized {
                grant: grant(Self::precise_play_operation(state)),
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::Pause | ZoneCommand::PauseIfCurrent { .. } => ZoneMessage::Pause,
            ZoneCommand::Stop => ZoneMessage::Stop,
            ZoneCommand::Next => ZoneMessage::NextAuthorized {
                grant: grant(PreciseOperationKind::TrackReplacement),
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::Previous => ZoneMessage::PreviousAuthorized {
                grant: grant(PreciseOperationKind::TrackReplacement),
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::Seek { position_ms, .. } => ZoneMessage::SeekAuthorized {
                position_ms,
                grant: grant(PreciseOperationKind::Seek),
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::SetVolume { volume, .. } => ZoneMessage::SetVolume {
                volume,
                reply: Self::retained_control_reply(state),
            },
            ZoneCommand::SetLoopMode { mode } => ZoneMessage::SetPlaybackLoopMode(mode),
        };
        let ordered = request.operation_id.domain == ZoneCommandDomain::Transport
            || matches!(command, ZoneMessage::SeekAuthorized { .. });
        let command = if ordered {
            ZoneMessage::ControlRequest {
                entry: None, // Validated in this same owner turn above.
                id: accepted.input_id,
                command: Box::new(command),
            }
        } else {
            command
        };
        let _ = reply.send(Ok(accepted));
        Some(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::permission::Permissions;
    use std::cell::Cell;

    fn member(seed: u8) -> ZoneClientMembership {
        ZoneClientMembership {
            endpoint_id: iroh::SecretKey::from_bytes(&[seed; 32]).public(),
            membership_id: Uuid::new_v4(),
            relationship_epoch: 0,
            capabilities: ZoneCapabilities::ALL,
        }
    }

    fn request(session: ZoneInputSession, sequence: u64, command: ZoneCommand) -> ZoneCommandRequest {
        ZoneCommandRequest {
            operation_id: ZoneOperationId {
                session,
                domain: command.domain(),
                sequence,
            },
            command,
        }
    }

    // T0: an evicted result must never turn an old input into a new execution.
    #[test]
    fn zone_shared_control_receipt_eviction_does_not_reexecute_old_inputs() {
        let mut intake = ControlRequests::default();
        let member = member(4);
        let session = intake.open(&member, None).unwrap();
        let effects = Cell::new(0);
        let apply = |_| {
            effects.set(effects.get() + 1);
            Ok(())
        };
        let next = request(session, 1, ZoneCommand::Next);
        let first = intake.process(&member, &next, apply).unwrap();
        assert_eq!(intake.process(&member, &next, apply), Ok(first));
        let mut conflict = next.clone();
        conflict.command = ZoneCommand::Previous;
        assert_eq!(
            intake.process(&member, &conflict, apply),
            Err(ZoneAccessError::Conflict.into())
        );
        let pause = request(session, 3, ZoneCommand::Pause);
        intake.process(&member, &pause, apply).unwrap();
        assert_eq!(
            intake.process(&member, &request(session, 2, ZoneCommand::Next), apply),
            Err(ZoneCommandError::OutcomeUnavailable)
        );
        intake.results.invalidate(&(member.endpoint_id, next.operation_id));
        assert_eq!(
            intake.process(&member, &next, apply),
            Err(ZoneCommandError::OutcomeUnavailable)
        );
        assert_eq!(effects.get(), 2);
    }

    // T0: authority failures do not adopt/cancel an input; the two sequence
    // domains and different clients remain independent after an urgent action.
    #[test]
    fn zone_shared_control_admission_keeps_permissions_domains_and_members_separate() {
        let mut intake = ControlRequests::default();
        let mut first = member(5);
        let second = member(6);
        let first_session = intake.open(&first, None).unwrap();
        let second_session = intake.open(&second, None).unwrap();
        let effects = Cell::new(0);
        let apply = |_| {
            effects.set(effects.get() + 1);
            Ok(())
        };
        first.capabilities = Permissions::ZONE_VOLUME.try_into().unwrap();
        assert_eq!(
            intake.process(&first, &request(first_session, 9, ZoneCommand::Pause), apply),
            Err(ZoneAccessError::CapabilityDenied.into())
        );
        first.capabilities = ZoneCapabilities::ALL;
        intake
            .process(&first, &request(first_session, 1, ZoneCommand::Next), apply)
            .unwrap();
        intake
            .process(&first, &request(first_session, 10, ZoneCommand::Pause), apply)
            .unwrap();
        assert_eq!(
            intake.process(
                &first,
                &request(
                    first_session,
                    100,
                    ZoneCommand::SetVolume {
                        volume: 2.0,
                        output: None
                    }
                ),
                apply
            ),
            Err(ZoneAccessError::InvalidRequest.into())
        );
        intake
            .process(
                &first,
                &request(
                    first_session,
                    1,
                    ZoneCommand::SetVolume {
                        volume: 0.25,
                        output: None,
                    },
                ),
                apply,
            )
            .unwrap();
        intake
            .process(&second, &request(second_session, 1, ZoneCommand::Next), apply)
            .unwrap();
        let rejected = request(
            first_session,
            2,
            ZoneCommand::SetVolume {
                volume: 0.5,
                output: None,
            },
        );
        assert_eq!(
            intake.process(&first, &rejected, |_| Err(ZoneCommandError::StaleEntry)),
            Err(ZoneCommandError::StaleEntry)
        );
        assert_eq!(
            intake.process(&first, &rejected, apply),
            Err(ZoneCommandError::StaleEntry)
        );
        intake.results.invalidate(&(first.endpoint_id, rejected.operation_id));
        assert_eq!(
            intake.process(&first, &rejected, apply),
            Err(ZoneCommandError::OutcomeUnavailable)
        );
        let replacement = intake.open(&first, None).unwrap();
        assert_ne!(replacement, first_session);
        assert_eq!(
            intake.process(&first, &request(first_session, 11, ZoneCommand::Stop), apply),
            Err(ZoneCommandError::SessionInvalid)
        );
        assert_eq!(effects.get(), 4);
    }
}
