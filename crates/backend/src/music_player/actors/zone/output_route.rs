//! Explicit playback and Add share the output-policy handoff. Automatic admission never calls it.
use super::*;

pub(super) struct PendingOutputRoutePlay {
    pub(super) operation_id: uuid::Uuid,
    pub(super) authority: Option<crate::music_player::input_authority::InputAuthority>,
    pub(super) cancellation: tokio_util::sync::CancellationToken,
}

impl Drop for PendingOutputRoutePlay {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl Zone {
    async fn wait_for_resumed_output(manager: &ActorRef<DeviceManagerMessage>, zone_id: &str, device_id: &str) -> bool {
        matches!(
            ractor::call!(manager, |reply| {
                DeviceManagerMessage::EnsureRemoteRelationReady {
                    zone_id: zone_id.to_owned(),
                    device_id: device_id.to_owned(),
                    readiness: crate::music_player::types::RemoteRelationReadiness::Attached,
                    wait_for_recovery: true,
                    reply,
                }
            }),
            Ok(true)
        )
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
                let added_device = match original.as_ref() {
                    ZoneMessage::ResumeAddedOutput { device_id, .. } => Some(device_id.clone()),
                    _ => None,
                };
                let current = if let Some(device_id) = &added_device {
                    state.pending_output_route_add.get(device_id) == Some(&operation_id)
                } else {
                    state
                        .pending_output_route_play
                        .as_ref()
                        .is_some_and(|pending| pending.operation_id == operation_id)
                };
                if !current {
                    Self::reply_precise_replacement_failure(
                        state,
                        *original,
                        PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled),
                    );
                    return None;
                }
                if let Some(device_id) = &added_device {
                    state.pending_output_route_add.remove(device_id);
                    if !state.device_ids.contains(device_id) || state.playback_intent != PlaybackState::Playing {
                        Self::reply_precise_replacement_failure(state, *original, PreciseCommitError::StaleExecution);
                        return None;
                    }
                } else {
                    state.pending_output_route_play = None;
                }
                if let Err(error) = Self::validate_precise_replacement_message(state, &original) {
                    Self::reply_precise_replacement_failure(state, *original, error);
                    return None;
                }
                if !resumed.is_empty() {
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
                if let ZoneMessage::ResumeAddedOutput { reply, .. } = *original {
                    // Membership is already committed. Only wake this member's
                    // existing admission; never turn Add into whole-Zone Play.
                    let _ = reply.send(Ok(()));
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
        if Self::replaces_ready_precise_operation(&message)
            || matches!(
                message,
                ZoneMessage::SetPreference {
                    preference: lianyin_share::structs::player_state::ZonePreference::Transport(_),
                    ..
                }
            )
        {
            state.pending_output_route_play = None;
            state.pending_output_route_add.clear();
        } else if let ZoneMessage::RemoveDevice { device_id, .. } = &message {
            state.pending_output_route_play = None;
            state.pending_output_route_add.remove(device_id);
        }
        // An activated selection opens outputs during queue load/navigation.
        // Its follow-up Play must not release a second, newer disconnect.
        let added_device = match &message {
            ZoneMessage::ResumeAddedOutput { device_id, .. } => {
                if !state.device_ids.contains(device_id)
                    || state.playback_intent != PlaybackState::Playing
                    || !matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
                {
                    if let ZoneMessage::ResumeAddedOutput { reply, .. } = message {
                        let _ = reply.send(Ok(()));
                    }
                    return None;
                }
                Some(device_id.clone())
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
            if let ZoneMessage::ResumeAddedOutput { reply, .. } = message {
                let _ = reply.send(Ok(()));
                return None;
            }
            return Some(message);
        };
        let operation_id = uuid::Uuid::now_v7();
        let may_prepare_default = added_device.is_none();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let device_ids = if let Some(device_id) = added_device {
            state.pending_output_route_add.insert(device_id.clone(), operation_id);
            vec![device_id]
        } else {
            state.pending_output_route_play = Some(PendingOutputRoutePlay {
                operation_id,
                authority: Self::message_input_authority(&message).cloned(),
                cancellation: cancellation.clone(),
            });
            state.device_ids.clone()
        };
        let zone_id = state.zone_id.clone();
        let zone = state.myself.clone();
        tokio::spawn(async move {
            let mut resumed = Vec::new();
            let mut failed = false;
            let mut had_restricted_outputs = false;
            match ractor::call!(manager, |reply| DeviceManagerMessage::GetOutputRouteResumeTargets {
                zone_id: zone_id.clone(),
                device_ids,
                may_prepare_default,
                reply
            }) {
                Ok(targets) => {
                    had_restricted_outputs = !targets.is_empty();
                    for target in targets {
                        use crate::music_player::types::OutputRouteResumeTarget;
                        let (device_id, policy, remote) = match target {
                            OutputRouteResumeTarget::UnavailableRemoteDefault(device_id) => {
                                let prepare = async {
                                    matches!(
                                        ractor::call!(manager, |reply| {
                                            DeviceManagerMessage::PrepareRemoteDefaultForPlay {
                                                zone_id: zone_id.clone(),
                                                device_id: device_id.clone(),
                                                cancellation: cancellation.clone(),
                                                reply,
                                            }
                                        }),
                                        Ok(true)
                                    ) && Self::wait_for_resumed_output(&manager, &zone_id, &device_id).await
                                };
                                let released = tokio::select! {
                                    _ = cancellation.cancelled() => false,
                                    result = tokio::time::timeout(std::time::Duration::from_secs(10), prepare) => {
                                        result.unwrap_or(false)
                                    }
                                };
                                if released {
                                    resumed.push(device_id);
                                } else {
                                    failed = true;
                                }
                                continue;
                            }
                            OutputRouteResumeTarget::Policy {
                                device_id,
                                policy,
                                remote,
                            } => (device_id, policy, remote),
                        };
                        let released = if remote {
                            // Session replacement can occur in either stage.
                            // Bound the whole control wait; timeout does not
                            // cancel the relation owner's resource release.
                            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                                let resumed = matches!(
                                    ractor::call!(manager, |reply| {
                                        DeviceManagerMessage::ResumeRemoteRelationOutputRoute {
                                            zone_id: zone_id.clone(),
                                            device_id: device_id.clone(),
                                            operation_id,
                                            observed_version: policy.version,
                                            reply,
                                        }
                                    }),
                                    Ok(true)
                                );
                                resumed && Self::wait_for_resumed_output(&manager, &zone_id, &device_id).await
                            })
                            .await
                            .unwrap_or(false)
                        } else {
                            matches!(ractor::call!(manager, |reply| DeviceManagerMessage::ResumeOutputRoute {
                                device_id: device_id.clone(), observed_version: policy.version,
                                expected_actor_id: None, expected_session_id: None, reply,
                            }), Ok(Some(policy)) if !policy.headphones_disconnected)
                        };
                        if released {
                            resumed.push(device_id);
                        } else {
                            failed = true;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "explicit control could not read current output policy");
                    failed = true;
                }
            }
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
