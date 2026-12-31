//! Explicit playback, Add and single-output resume share the policy handoff.
use super::*;
use crate::music_player::input_authority::InputAuthority;
use uuid::Uuid;

#[derive(PartialEq, Eq, Hash)]
enum RouteTarget {
    Zone,
    Device(DeviceId),
}

impl RouteTarget {
    fn of(message: &ZoneMessage) -> Self {
        match message {
            ZoneMessage::ResumeZoneOutput { device_id, .. } => Self::Device(device_id.clone()),
            _ => Self::Zone,
        }
    }
}

#[derive(Default)]
pub(super) struct OutputRoutes {
    pending: HashMap<RouteTarget, PendingOutputRoutePlay>,
    /// DeviceManager's current observation, independent of whether a stream
    /// can be prepared to check for a newly connected headset.
    pub(super) headphones_disconnected: HashMap<DeviceId, Option<u64>>,
}

struct PendingOutputRoutePlay {
    operation_id: Uuid,
    authority: Option<InputAuthority>,
    cancellation: CancellationToken,
}

impl Drop for PendingOutputRoutePlay {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl OutputRoutes {
    pub(super) fn begin(&mut self, message: &ZoneMessage) -> (Uuid, CancellationToken) {
        let operation_id = Uuid::now_v7();
        let cancellation = CancellationToken::new();
        self.pending.insert(
            RouteTarget::of(message),
            PendingOutputRoutePlay {
                operation_id,
                authority: Zone::message_input_authority(message).cloned(),
                cancellation: cancellation.clone(),
            },
        );
        (operation_id, cancellation)
    }

    fn finish(&mut self, message: &ZoneMessage, operation_id: Uuid) -> bool {
        use std::collections::hash_map::Entry;
        match self.pending.entry(RouteTarget::of(message)) {
            Entry::Occupied(entry) if entry.get().operation_id == operation_id => {
                entry.remove();
                true
            }
            _ => false,
        }
    }

    pub(super) fn cancel_play(&mut self) {
        self.pending.remove(&RouteTarget::Zone);
    }

    pub(super) fn revoke_member(&mut self, client: EndpointId, membership_id: Uuid) -> bool {
        let revoked = self
            .pending
            .get(&RouteTarget::Zone)
            .and_then(|pending| pending.authority.as_ref())
            .is_some_and(|authority| authority.revoke_member(client, membership_id));
        if revoked {
            self.cancel_play();
        }
        revoked
    }

    fn cancel_superseded(&mut self, message: &ZoneMessage) {
        if Zone::replaces_ready_precise_operation(message)
            || matches!(
                message,
                ZoneMessage::SetPreference {
                    preference: lianyin_share::structs::player_state::ZonePreference::Transport(_),
                    ..
                }
            )
        {
            self.pending.clear();
        } else if let ZoneMessage::RemoveDevice { device_id, .. } = message {
            self.cancel_play();
            self.pending.remove(&RouteTarget::Device(device_id.clone()));
        }
    }

    #[cfg(test)]
    pub(super) fn pending_play_id(&self) -> Option<Uuid> {
        self.pending.get(&RouteTarget::Zone).map(|pending| pending.operation_id)
    }
}

impl Zone {
    // Relation recovery and readiness share the same control budget. The
    // relation owner continues to own any cleanup when the caller goes away.
    async fn resume_remote_output(
        manager: &ActorRef<DeviceManagerMessage>,
        zone_id: &ZoneId,
        device_id: &DeviceId,
        start: impl FnOnce(ractor::RpcReplyPort<bool>) -> DeviceManagerMessage,
    ) -> bool {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            matches!(ractor::call!(manager, start), Ok(true))
                && matches!(
                    ractor::call!(manager, |reply| DeviceManagerMessage::EnsureRemoteRelationReady {
                        zone_id: zone_id.clone(),
                        device_id: device_id.clone(),
                        readiness: crate::music_player::types::RemoteRelationReadiness::Attached,
                        wait_for_recovery: true,
                        reply,
                    }),
                    Ok(true)
                )
        })
        .await
        .unwrap_or(false)
    }

    pub(super) fn begin_output_route_play(state: &mut ZoneState, message: ZoneMessage) -> Option<ZoneMessage> {
        let message = match message {
            ZoneMessage::OutputRoutePlayResumed {
                operation_id,
                original,
                resumed,
                failed,
                had_restricted_outputs,
            } => {
                if !state.output_routes.finish(&original, operation_id) {
                    Self::reply_precise_replacement_failure(
                        state,
                        *original,
                        PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled),
                    );
                    return None;
                }
                if let ZoneMessage::ResumeZoneOutput { device_id, .. } = original.as_ref()
                    && (!state.device_ids.contains(device_id) || state.playback_intent != PlaybackState::Playing)
                {
                    Self::reply_precise_replacement_failure(state, *original, PreciseCommitError::StaleExecution);
                    return None;
                }
                if let Err(error) = Self::validate_precise_replacement_message(state, &original) {
                    Self::reply_precise_replacement_failure(state, *original, error);
                    return None;
                }
                let released = !resumed.is_empty();
                if released {
                    // Successful Resume is a new eligibility fact even when
                    // Actor and binding identity are unchanged. Preserve it
                    // through an earlier candidate's failure/cleanup owner.
                    state.precise_cleanup_reassessment.extend(resumed);
                    Self::wake_precise_cleanup_reassessment(state);
                }
                if failed {
                    tracing::warn!(zone = %state.zone_id, "some output route restrictions could not be released by explicit control");
                    // The playback owner decides partial success. The retained
                    // per-output policy remains visible; do not turn healthy
                    // playback success into a contradictory whole-Zone error.
                }
                if let ZoneMessage::ResumeZoneOutput { reply, .. } = *original {
                    // The caller distinguishes a committed Add from a manual
                    // resume. Neither replaces the survivor's execution.
                    let _ = reply.send(Ok(released));
                    return None;
                }
                // A route recovery is a member admission while a committed
                // survivor is still executing. Ordinary partial-state Play
                // retains its original replacement semantics below.
                if had_restricted_outputs
                    && matches!(original.as_ref(), ZoneMessage::PlayAuthorized { .. })
                    && state.playback_state == PlaybackState::Playing
                    && state.playback_intent == PlaybackState::Playing
                    && state.producer_push_gate.load(std::sync::atomic::Ordering::Acquire)
                    && state.zone_audio_hub.teardown_transaction().is_none()
                    && state.zone_audio_hub.committed_execution().is_some_and(|execution| {
                        Self::partition_precise_targets(state, &execution.participants)
                            .0
                            .iter()
                            .any(|id| {
                                state.precise_outputs.contains_key(id)
                                    && state.zone_audio_hub.participant_liveness(id).is_some_and(|fact| {
                                        fact.scope.execution_id == execution.execution_id
                                            && fact.scope.generation == execution.generation
                                    })
                            })
                    })
                {
                    if let ZoneMessage::PlayAuthorized { reply, .. } = *original {
                        let _ = reply.send(Ok(()));
                    }
                    return None;
                }
                return Some(*original);
            }
            other => other,
        };
        state.output_routes.cancel_superseded(&message);
        // An activated selection opens outputs during queue load/navigation.
        // Its follow-up Play must not release a second, newer disconnect.
        let target_device = match &message {
            ZoneMessage::ResumeZoneOutput {
                device_id,
                observed_version,
                ..
            } => {
                // An old button must not supersede the current operation, even
                // before the manager makes its authoritative version check.
                let stale = observed_version.is_some()
                    && state.output_routes.headphones_disconnected.get(device_id) != Some(observed_version);
                if stale
                    || !state.device_ids.contains(device_id)
                    || state.playback_intent != PlaybackState::Playing
                    || !matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
                {
                    if let ZoneMessage::ResumeZoneOutput { reply, .. } = message {
                        let _ = reply.send(Ok(false));
                    }
                    return None;
                }
                Some((device_id.clone(), *observed_version))
            }
            ZoneMessage::PlayAuthorized { grant, .. }
                if grant
                    .as_ref()
                    .is_none_or(|grant| grant.selection_guard().is_none() && !grant.is_internal_continuation()) =>
            {
                None
            }
            ZoneMessage::LoadMusicListAuthorized { grant: Some(grant), .. }
            | ZoneMessage::NavigateTo {
                grant: Some(grant),
                activate: true,
                ..
            } if grant.selection_guard().is_some_and(|guard| guard.activate) => None,
            _ => return Some(message),
        };
        if let Err(error) = Self::validate_precise_replacement_message(state, &message) {
            Self::reply_precise_replacement_failure(state, message, error);
            return None;
        }
        let Some(manager) = state.device_manager.clone() else {
            if let ZoneMessage::ResumeZoneOutput { reply, .. } = message {
                let _ = reply.send(Ok(false));
                return None;
            }
            return Some(message);
        };
        let (operation_id, cancellation) = state.output_routes.begin(&message);
        let may_prepare_default = target_device.is_none();
        let (device_ids, observed_version) = match target_device {
            Some((id, version)) => (vec![id], version),
            None => (state.device_ids.clone(), None),
        };
        let zone_id = state.zone_id.clone();
        let zone = state.myself.clone();
        tokio::spawn(async move {
            let mut resumed = Vec::new();
            let mut failed = false;
            let mut had_restricted_outputs = false;
            let release = async {
                use crate::music_player::types::OutputRouteResumeTarget::{Policy, UnavailableRemoteDefault};
                let targets = match ractor::call!(manager, |reply| DeviceManagerMessage::GetOutputRouteResumeTargets {
                    zone_id: zone_id.clone(),
                    device_ids,
                    may_prepare_default,
                    reply
                }) {
                    Ok(targets) => targets,
                    Err(error) => {
                        tracing::warn!(%error, "explicit control could not read current output policy");
                        failed = true;
                        return;
                    }
                };
                had_restricted_outputs = !targets.is_empty();
                for target in targets {
                    let (device_id, released) = match target {
                        UnavailableRemoteDefault(id) => {
                            let released = Self::resume_remote_output(&manager, &zone_id, &id, |reply| {
                                DeviceManagerMessage::PrepareRemoteDefaultForPlay {
                                    zone_id: zone_id.clone(),
                                    device_id: id.clone(),
                                    cancellation: cancellation.clone(),
                                    reply,
                                }
                            })
                            .await;
                            (id, released)
                        }
                        Policy { policy, .. } if observed_version.is_some_and(|seen| seen != policy.version) => {
                            continue;
                        }
                        Policy {
                            device_id: id,
                            policy,
                            remote: true,
                        } => {
                            let released = Self::resume_remote_output(&manager, &zone_id, &id, |reply| {
                                DeviceManagerMessage::ResumeRemoteRelationOutputRoute {
                                    zone_id: zone_id.clone(),
                                    device_id: id.clone(),
                                    resume: crate::music_player::types::RemoteRouteResume {
                                        operation_id,
                                        observed_version: policy.version,
                                        cancellation: cancellation.clone(),
                                    },
                                    reply,
                                }
                            })
                            .await;
                            (id, released)
                        }
                        Policy {
                            device_id: id,
                            policy,
                            remote: false,
                        } => {
                            let result = ractor::call!(manager, |reply| DeviceManagerMessage::ResumeOutputRoute {
                                device_id: id.clone(),
                                observed_version: policy.version,
                                expected_actor_id: None,
                                expected_session_id: None,
                                reply,
                            });
                            (
                                id,
                                matches!(result, Ok(Some(policy)) if !policy.headphones_disconnected),
                            )
                        }
                    };
                    if released {
                        resumed.push(device_id);
                    } else {
                        failed = true;
                    }
                }
            };
            // Dropping the call also closes the existing DeviceManager readiness waiter.
            let _ = cancellation.run_until_cancelled(release).await;
            let _ = zone.cast(ZoneMessage::OutputRoutePlayResumed {
                operation_id,
                original: Box::new(message),
                resumed,
                failed,
                had_restricted_outputs,
            });
        });
        None
    }
}
