use super::*;
use crate::music_player::types::DeviceRuntimeCleanupReport;

#[cfg(not(feature = "local-preview"))]
mod admission;

#[cfg(not(feature = "local-preview"))]
pub(crate) use admission::MarkSessionReleasingResult;

async fn cleanup_temp_file(session_id: &str) {
    #[cfg(target_os = "android")]
    let tmp_dir = std::path::PathBuf::from("/data/data/com.nicepkgs.lianyin/cache/lianyin_remote");
    #[cfg(not(target_os = "android"))]
    let tmp_dir = std::env::temp_dir().join("lianyin_remote");
    let tmp_path = tmp_dir.join(format!("{}.audio", session_id));
    tokio::fs::remove_file(&tmp_path).await.ok();
}

impl DeviceAccessCoordinator {
    const EVICT_PIPELINE_TIMEOUT: Duration = Duration::from_millis(500);

    async fn retry_releasing_sessions_under_lease(
        &self,
        music_player_controller: &MusicPlayerController,
        stable_device_id: &str,
        endpoint_id: Option<EndpointId>,
    ) -> Result<usize, DeviceAdmissionMutationError> {
        let pending = {
            let sessions = self.device_sessions.lock().await;
            sessions
                .iter()
                .filter(|(_, session)| {
                    session.device_id == stable_device_id
                        && endpoint_id.is_none_or(|expected| session.endpoint_id == expected)
                        && matches!(session.state, DeviceSessionState::Releasing { .. })
                })
                .map(|(session_id, session)| (session_id.clone(), session.clone()))
                .collect::<Vec<_>>()
        };

        let mut cleaned_count = 0;
        let mut first_error = None;
        for (session_id, session) in pending {
            let DeviceSessionState::Releasing { reason } = &session.state else {
                continue;
            };
            let reason = *reason;
            match self
                .cleanup_session_if_current_under_lease(music_player_controller, session_id.clone(), session, reason)
                .await
            {
                Ok(true) => cleaned_count += 1,
                Ok(false) => {
                    tracing::debug!(
                        session_id,
                        %reason,
                        "retained session cleanup identity was already replaced or removed"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        session_id,
                        %reason,
                        "retained exact session cleanup remains pending"
                    );
                    first_error.get_or_insert(error);
                }
            }
        }

        if let Some(error) = first_error {
            return Err(DeviceAdmissionMutationError::Retryable {
                message: format!("retained exact session cleanup failed: {error}"),
            });
        }
        Ok(cleaned_count)
    }

    async fn list_remote_pipeline_sessions(
        device: &ractor::ActorRef<LocalDeviceMessage>,
    ) -> anyhow::Result<Vec<SessionId>> {
        tokio::time::timeout(Self::EVICT_PIPELINE_TIMEOUT, async {
            ractor::call!(device, |reply| LocalDeviceMessage::ListRemotePipelineSessions { reply })
        })
        .await
        .map_err(|_| anyhow::anyhow!("ListRemotePipelineSessions timed out"))?
        .map_err(|error| anyhow::anyhow!("ListRemotePipelineSessions rpc failed: {error}"))
    }

    async fn mark_revoking_sessions_for_device(&self, device_id: &str) -> Vec<(String, DeviceSession)> {
        let mut sessions = self.device_sessions.lock().await;
        let mut marked = Vec::new();
        for (session_id, session) in sessions.iter_mut() {
            if session.device_id != device_id {
                continue;
            }
            if matches!(session.state, DeviceSessionState::Active) {
                session.state = DeviceSessionState::Releasing {
                    reason: SessionLifecycleReason::PermissionRevoked,
                };
            }
            if matches!(
                session.state,
                DeviceSessionState::Releasing {
                    reason: SessionLifecycleReason::PermissionRevoked
                }
            ) {
                marked.push((session_id.clone(), session.clone()));
            }
        }
        marked
    }

    pub(crate) async fn revoke_device_runtime(
        &self,
        music_player_controller: &MusicPlayerController,
        db: &crate::db::AppDb,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> DeviceRuntimeCleanupReport {
        let mutation_lock = self.admission_mutation_lock(device_id);
        let _lease = mutation_lock.lock().await;
        self.revoke_device_runtime_locked(music_player_controller, db, device_id, cleanup_generation)
            .await
    }

    pub(crate) async fn revoke_device_runtime_with_pending_claims<F, Fut>(
        &self,
        music_player_controller: &MusicPlayerController,
        db: &crate::db::AppDb,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
        finalize_claims: F,
    ) -> DeviceRuntimeCleanupReport
    where
        F: FnOnce(Vec<PendingDeviceClaim>) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mutation_lock = self.admission_mutation_lock(device_id);
        let _lease = mutation_lock.lock().await;
        let snapshot = self.admission_snapshot(device_id);
        if !matches!(
            snapshot.gate,
            DeviceAdmissionGate::Revoking {
                cleanup_generation: current,
                ..
            } if current == cleanup_generation
        ) {
            return DeviceRuntimeCleanupReport::Retryable {
                cleanup_generation,
                attempt: 0,
                pending_claims: self.pending_claim_count_for_device(device_id).await,
                sessions: 0,
                occupancy_users: 0,
                pipeline_sessions: 0,
                reason: "cleanup generation is no longer current".to_string(),
            };
        }
        let claims = self
            .take_pending_claims_for_physical_device_terminal(device_id, cleanup_generation)
            .await;
        finalize_claims(claims).await;
        self.revoke_device_runtime_locked(music_player_controller, db, device_id, cleanup_generation)
            .await
    }

    async fn revoke_device_runtime_locked(
        &self,
        music_player_controller: &MusicPlayerController,
        db: &crate::db::AppDb,
        device_id: &str,
        cleanup_generation: lianyin_share::structs::player_state::CleanupGeneration,
    ) -> DeviceRuntimeCleanupReport {
        const CLEANUP_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);
        let snapshot = self.admission_snapshot(device_id);
        let (attempt, quarantine_fence_required) = match snapshot.gate {
            DeviceAdmissionGate::Revoking {
                cleanup_generation: current,
                attempt,
                quarantine_fence_required,
            } if current == cleanup_generation => (attempt.saturating_add(1), quarantine_fence_required),
            _ => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt: 0,
                    pending_claims: 0,
                    sessions: 0,
                    occupancy_users: 0,
                    pipeline_sessions: 0,
                    reason: "cleanup generation is no longer current".to_string(),
                };
            }
        };
        self.admission_gates.insert(
            device_id.to_string(),
            DeviceAdmissionGate::Revoking {
                cleanup_generation,
                attempt,
                quarantine_fence_required,
            },
        );

        let initial_resolution = match tokio::time::timeout(
            CLEANUP_RPC_TIMEOUT,
            music_player_controller.resolve_local_device_runtime(device_id),
        )
        .await
        {
            Ok(Ok(resolution)) => resolution,
            Ok(Err(error)) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: self.pending_claim_count_for_device(device_id).await,
                    sessions: self
                        .device_sessions
                        .lock()
                        .await
                        .values()
                        .filter(|session| session.device_id == device_id)
                        .count(),
                    occupancy_users: 0,
                    pipeline_sessions: 0,
                    reason: format!("local device resolver failed: {error}"),
                };
            }
            Err(_) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: self.pending_claim_count_for_device(device_id).await,
                    sessions: self
                        .device_sessions
                        .lock()
                        .await
                        .values()
                        .filter(|session| session.device_id == device_id)
                        .count(),
                    occupancy_users: 0,
                    pipeline_sessions: 0,
                    reason: "local device resolver timed out".to_string(),
                };
            }
        };

        let marked = self.mark_revoking_sessions_for_device(device_id).await;
        let mut involved_actors = HashMap::<ractor::ActorId, ActorRef<LocalDeviceMessage>>::new();
        let mut orphan_cleanup_actor_ids = HashSet::<ractor::ActorId>::new();
        if let Some(actor) = initial_resolution.actor.as_ref() {
            involved_actors.insert(actor.get_id(), actor.clone());
            orphan_cleanup_actor_ids.insert(actor.get_id());
        }
        for (_, session) in &marked {
            involved_actors.insert(session.device.get_id(), session.device.clone());
            orphan_cleanup_actor_ids.insert(session.device.get_id());
        }
        let mut actor_errors = HashMap::<ractor::ActorId, String>::new();
        for (session_id, session) in &marked {
            if let Err(error) =
                Self::evict_session_pipeline(session_id, session, SessionLifecycleReason::PermissionRevoked).await
            {
                actor_errors.insert(
                    session.device.get_id(),
                    format!("session actor EvictPipeline failed: {error}"),
                );
            }
        }

        let remaining_claims = self.pending_claim_count_for_device(device_id).await;
        let final_resolution = match tokio::time::timeout(
            CLEANUP_RPC_TIMEOUT,
            music_player_controller.resolve_local_device_runtime(device_id),
        )
        .await
        {
            Ok(Ok(resolution)) => resolution,
            Ok(Err(error)) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: remaining_claims,
                    sessions: self
                        .device_sessions
                        .lock()
                        .await
                        .values()
                        .filter(|session| session.device_id == device_id)
                        .count(),
                    occupancy_users: initial_resolution.remote_users.len(),
                    pipeline_sessions: 0,
                    reason: format!("final local device resolver failed: {error}"),
                };
            }
            Err(_) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: remaining_claims,
                    sessions: self
                        .device_sessions
                        .lock()
                        .await
                        .values()
                        .filter(|session| session.device_id == device_id)
                        .count(),
                    occupancy_users: initial_resolution.remote_users.len(),
                    pipeline_sessions: 0,
                    reason: "final local device resolver timed out".to_string(),
                };
            }
        };
        if let Some(actor) = final_resolution.actor.as_ref() {
            involved_actors.insert(actor.get_id(), actor.clone());
            orphan_cleanup_actor_ids.insert(actor.get_id());
        }

        let mut cleared_actor_ids = HashSet::<ractor::ActorId>::new();
        let mut pipeline_sessions = 0usize;
        for (actor_id, actor) in &involved_actors {
            if actor.get_status() == ractor::ActorStatus::Stopped {
                actor_errors.remove(actor_id);
                cleared_actor_ids.insert(*actor_id);
                continue;
            }
            let mut pipeline_result = Self::list_remote_pipeline_sessions(actor).await;
            let known_pipeline_sessions = pipeline_result
                .as_ref()
                .map(|sessions| sessions.len())
                .unwrap_or_default();
            if orphan_cleanup_actor_ids.contains(actor_id)
                && let Ok(orphaned_sessions) = pipeline_result.as_ref()
                && !orphaned_sessions.is_empty()
            {
                let mut orphan_cleanup_error = None;
                for session_id in orphaned_sessions.iter().cloned() {
                    let evict = tokio::time::timeout(Self::EVICT_PIPELINE_TIMEOUT, async {
                        ractor::call!(actor, |reply| LocalDeviceMessage::EvictPipeline {
                            session_id,
                            reason: SessionLifecycleReason::PermissionRevoked,

                            reply: Some(reply),
                        })
                    })
                    .await;
                    match evict {
                        Ok(Ok(Ok(()))) => {}
                        Ok(Ok(Err(error))) => {
                            orphan_cleanup_error =
                                Some(anyhow::anyhow!("orphan EvictPipeline rejected cleanup: {error}"));
                            break;
                        }
                        Ok(Err(error)) => {
                            orphan_cleanup_error = Some(anyhow::anyhow!("orphan EvictPipeline rpc failed: {error}"));
                            break;
                        }
                        Err(_) => {
                            orphan_cleanup_error = Some(anyhow::anyhow!("orphan EvictPipeline timed out"));
                            break;
                        }
                    }
                }
                pipeline_result = match orphan_cleanup_error {
                    Some(error) => Err(error),
                    None => Self::list_remote_pipeline_sessions(actor).await,
                };
            }
            match pipeline_result {
                Ok(sessions) if sessions.is_empty() => {
                    actor_errors.remove(actor_id);
                    cleared_actor_ids.insert(*actor_id);
                }
                Ok(sessions) => {
                    pipeline_sessions = pipeline_sessions.saturating_add(sessions.len());
                    actor_errors.insert(
                        *actor_id,
                        format!("actor {actor_id} retains {} remote pipeline sessions", sessions.len()),
                    );
                }
                Err(_) if actor.get_status() == ractor::ActorStatus::Stopped => {
                    actor_errors.remove(actor_id);
                    cleared_actor_ids.insert(*actor_id);
                }
                Err(error) => {
                    pipeline_sessions = pipeline_sessions.saturating_add(known_pipeline_sessions);
                    actor_errors.insert(
                        *actor_id,
                        format!("actor {actor_id} pipeline verification failed: {error}"),
                    );
                }
            };
        }

        for (session_id, session) in marked {
            if !cleared_actor_ids.contains(&session.device.get_id()) {
                continue;
            }
            match self
                .finalize_current_session_after_pipeline_stop(music_player_controller, &session_id, &session)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    actor_errors.insert(
                        session.device.get_id(),
                        "session clock or identity cleanup unconfirmed".into(),
                    );
                }
                Err(error) => {
                    actor_errors.insert(
                        session.device.get_id(),
                        format!("session runtime cleanup failed: {error}"),
                    );
                }
            }
        }
        let remaining_sessions = self
            .device_sessions
            .lock()
            .await
            .values()
            .filter(|session| session.device_id == device_id)
            .count();
        let pipeline_error = actor_errors.into_values().next();
        let mut ownership_error = None;
        if pipeline_error.is_none() && remaining_sessions == 0 && pipeline_sessions == 0 {
            for user in final_resolution.remote_users.iter().cloned() {
                if let Err(error) = music_player_controller
                    .unregister_device(device_id.to_string(), user)
                    .await
                {
                    ownership_error = Some(format!("remote device user cleanup failed: {error}"));
                    break;
                }
            }
            let occupancy_transition = final_resolution.occupancy.clone().and_then(|occupancy| {
                if final_resolution.actor.is_some() {
                    (!matches!(occupancy, DeviceOccupancy::OccupiedSelf))
                        .then_some((occupancy, DeviceOccupancy::OccupiedSelf))
                } else if matches!(occupancy, DeviceOccupancy::OccupiedOther { .. })
                    || (final_resolution.remote_users.is_empty() && matches!(occupancy, DeviceOccupancy::OccupiedSelf))
                {
                    Some((occupancy, DeviceOccupancy::Free))
                } else {
                    None
                }
            });
            if ownership_error.is_none()
                && let Some((expected_occupancy, target_occupancy)) = occupancy_transition
            {
                match tokio::time::timeout(
                    CLEANUP_RPC_TIMEOUT,
                    music_player_controller.compare_and_set_device_occupancy(
                        device_id.to_string(),
                        vec![expected_occupancy],
                        target_occupancy,
                    ),
                )
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        ownership_error = Some(format!("device occupancy convergence failed: {error}"));
                    }
                    Err(_) => {
                        ownership_error = Some("device occupancy convergence timed out".to_string());
                    }
                }
            }
        }
        let converged_resolution = match tokio::time::timeout(
            CLEANUP_RPC_TIMEOUT,
            music_player_controller.resolve_local_device_runtime(device_id),
        )
        .await
        {
            Ok(Ok(resolution)) => resolution,
            Ok(Err(error)) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: remaining_claims,
                    sessions: remaining_sessions,
                    occupancy_users: final_resolution.remote_users.len(),
                    pipeline_sessions,
                    reason: format!("converged local device resolver failed: {error}"),
                };
            }
            Err(_) => {
                return DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: remaining_claims,
                    sessions: remaining_sessions,
                    occupancy_users: final_resolution.remote_users.len(),
                    pipeline_sessions,
                    reason: "converged local device resolver timed out".to_string(),
                };
            }
        };
        let occupancy_is_clear = match (&converged_resolution.actor, &converged_resolution.occupancy) {
            (None, None | Some(DeviceOccupancy::Free)) => true,
            (Some(_), Some(DeviceOccupancy::OccupiedSelf)) => true,
            _ => false,
        };
        let reason = pipeline_error.or(ownership_error);
        if reason.is_none()
            && remaining_claims == 0
            && remaining_sessions == 0
            && converged_resolution.remote_users.is_empty()
            && occupancy_is_clear
            && pipeline_sessions == 0
        {
            match self.finish_cleanup_if_current(db, device_id, cleanup_generation).await {
                Ok(_) => DeviceRuntimeCleanupReport::Complete { cleanup_generation },
                Err(error) => DeviceRuntimeCleanupReport::Retryable {
                    cleanup_generation,
                    attempt,
                    pending_claims: 0,
                    sessions: 0,
                    occupancy_users: 0,
                    pipeline_sessions: 0,
                    reason: format!("cleanup persistence did not converge: {error:?}"),
                },
            }
        } else {
            DeviceRuntimeCleanupReport::Retryable {
                cleanup_generation,
                attempt,
                pending_claims: remaining_claims,
                sessions: remaining_sessions,
                occupancy_users: converged_resolution.remote_users.len(),
                pipeline_sessions,
                reason: reason.unwrap_or_else(|| "runtime ownership remains".to_string()),
            }
        }
    }

    pub(crate) async fn evict_session_pipeline(
        session_id: &str,
        session: &DeviceSession,
        reason: SessionLifecycleReason,
    ) -> anyhow::Result<()> {
        if session.device.get_status() == ractor::ActorStatus::Stopped {
            return Ok(());
        }
        let reply = session
            .device
            .call(
                |reply| LocalDeviceMessage::EvictPipeline {
                    session_id: SessionId::from(session_id.to_string()),
                    reason,
                    reply: Some(reply),
                },
                Some(Self::EVICT_PIPELINE_TIMEOUT),
            )
            .await;
        match reply {
            Ok(ractor::rpc::CallResult::Success(Ok(()))) => Ok(()),
            // A stopped local actor has released its pipelines, including when its mailbox closed before enqueue.
            _ if session.device.get_status() == ractor::ActorStatus::Stopped => Ok(()),
            Ok(ractor::rpc::CallResult::Success(Err(error))) => Err(error.into()),
            Ok(ractor::rpc::CallResult::Timeout) => anyhow::bail!(
                "EvictPipeline timed out after {}ms",
                Self::EVICT_PIPELINE_TIMEOUT.as_millis()
            ),
            Ok(ractor::rpc::CallResult::SenderError) => anyhow::bail!("EvictPipeline reply dropped"),
            Err(error) => anyhow::bail!("EvictPipeline enqueue failed: {error}"),
        }
    }

    pub(super) async fn cleanup_occupant_sessions_under_lease(
        &self,
        music_player_controller: &MusicPlayerController,
        device_id: &str,
        endpoint_id: EndpointId,
    ) -> Result<(), DeviceAdmissionMutationError> {
        let matching = {
            let mut sessions = self.device_sessions.lock().await;
            let mut matching = Vec::new();
            for (session_id, session) in sessions.iter_mut() {
                if session.device_id != device_id || session.endpoint_id != endpoint_id {
                    continue;
                }
                if !matches!(session.state, DeviceSessionState::Active) {
                    return Err(DeviceAdmissionMutationError::Retryable {
                        message: "current occupant session cleanup is already in progress".to_string(),
                    });
                }
                session.state = DeviceSessionState::Releasing {
                    reason: SessionLifecycleReason::PermissionRevoked,
                };
                matching.push((session_id.clone(), session.clone()));
            }
            matching
        };

        for (index, (session_id, session)) in matching.iter().enumerate() {
            if let Err(error) =
                Self::evict_session_pipeline(session_id, session, SessionLifecycleReason::PermissionRevoked).await
            {
                for (restore_id, _) in &matching[index..] {
                    self.restore_session_active(restore_id, SessionLifecycleReason::PermissionRevoked)
                        .await;
                }
                return Err(DeviceAdmissionMutationError::Retryable {
                    message: format!("failed to evict current occupant pipeline: {error}"),
                });
            }
            let removed = self
                .remove_session_if_cleanup_identity_matches(session_id, session)
                .await;
            if let Some(session) = removed {
                Self::finalize_detached_session(music_player_controller, session_id.clone(), session).await;
            } else {
                return Err(DeviceAdmissionMutationError::Retryable {
                    message: "current occupant session clock or identity cleanup unconfirmed".to_string(),
                });
            }
        }

        let runtime = music_player_controller
            .resolve_local_device_runtime(device_id)
            .await
            .map_err(|error| DeviceAdmissionMutationError::RuntimeUnavailable {
                message: format!("failed to verify current occupant cleanup: {error}"),
            })?;
        let matching_users: Vec<DeviceUser> = runtime
            .remote_users
            .into_iter()
            .filter(|user| {
                matches!(
                    user,
                    DeviceUser::RemoteSession {
                        endpoint_id: current,
                        ..
                    } if *current == endpoint_id
                )
            })
            .collect();
        for user in matching_users {
            music_player_controller
                .unregister_device(device_id.to_string(), user)
                .await
                .map_err(|error| DeviceAdmissionMutationError::Retryable {
                    message: format!("failed to unregister current occupant runtime: {error}"),
                })?;
        }
        let remaining = music_player_controller
            .resolve_local_device_runtime(device_id)
            .await
            .map_err(|error| DeviceAdmissionMutationError::RuntimeUnavailable {
                message: format!("failed to confirm current occupant cleanup: {error}"),
            })?
            .remote_users
            .into_iter()
            .any(|user| {
                matches!(
                    user,
                    DeviceUser::RemoteSession {
                        endpoint_id: current,
                        ..
                    } if current == endpoint_id
                )
            });
        if remaining {
            return Err(DeviceAdmissionMutationError::Retryable {
                message: "current occupant runtime remains registered after cleanup".to_string(),
            });
        }
        Ok(())
    }

    pub(crate) async fn cleanup_sessions_for_old_actor_instance(
        &self,
        device_id: &DeviceId,
        old_instance_id: u64,
    ) -> Vec<(DeviceId, DeviceUser)> {
        let marked = self
            .mark_sessions_releasing_matching(
                |session| session.device_id == *device_id && session.actor_instance_id == old_instance_id,
                SessionLifecycleReason::DeviceInstanceChanged,
            )
            .await;
        let cleaned = self
            .cleanup_marked_sessions_without_controller(marked, SessionLifecycleReason::DeviceInstanceChanged)
            .await;
        cleaned
            .iter()
            .map(|(session_id, session)| {
                (
                    session.device_id.clone(),
                    DeviceUser::RemoteSession {
                        endpoint_id: session.endpoint_id,
                        session_id: session_id.clone(),
                    },
                )
            })
            .collect()
    }

    /// 清理指向某个设备的**所有**远端 DeviceSession（不区分 actor_instance_id）。
    ///
    /// 用于设备运行时错误（MarkDeviceError）场景：actor 已失效，无法查询
    /// actor_instance_id，因此直接按 device_id 全量清理。
    pub(crate) async fn cleanup_sessions_for_device_without_controller(
        &self,
        device_id: &DeviceId,
    ) -> Vec<(DeviceId, DeviceUser)> {
        let marked = self
            .mark_sessions_releasing_matching(
                |session| session.device_id == *device_id,
                SessionLifecycleReason::DeviceInstanceChanged,
            )
            .await;
        let cleaned = self
            .cleanup_marked_sessions_without_controller(marked, SessionLifecycleReason::DeviceInstanceChanged)
            .await;
        cleaned
            .iter()
            .map(|(session_id, session)| {
                (
                    session.device_id.clone(),
                    DeviceUser::RemoteSession {
                        endpoint_id: session.endpoint_id,
                        session_id: session_id.clone(),
                    },
                )
            })
            .collect()
    }

    pub(crate) async fn mark_sessions_releasing_for_physical_removal(&self, device_id: &DeviceId) -> usize {
        self.mark_sessions_releasing_matching(
            |session| session.device_id == *device_id,
            SessionLifecycleReason::DeviceRemoved,
        )
        .await
        .len()
    }

    pub async fn cleanup_detached_session(
        &self,
        music_player_controller: &MusicPlayerController,
        session_id: String,
        session: DeviceSession,
        reason: SessionLifecycleReason,
    ) -> anyhow::Result<()> {
        Self::evict_session_pipeline(&session_id, &session, reason).await.map_err(|error| {
            tracing::warn!(error = %error, session_id, %reason, "session cleanup EvictPipeline failed; retaining Releasing owner");
            error
        })?;
        Self::finalize_detached_session(music_player_controller, session_id, session).await;
        Ok(())
    }

    pub(crate) async fn confirm_released_session_absent(
        &self,
        music_player_controller: &MusicPlayerController,
        session_id: &str,
    ) -> anyhow::Result<bool> {
        if self.device_sessions.lock().await.contains_key(session_id) {
            return Ok(false);
        }
        // Production admission generates fresh IDs; an absent released ID cannot
        // be recreated by a caller. Recheck the lookup after the runtime barrier.
        if !music_player_controller
            .confirm_session_runtime_absent(session_id)
            .await?
        {
            return Ok(false);
        }
        Ok(!self.device_sessions.lock().await.contains_key(session_id))
    }

    pub(crate) async fn cleanup_session_if_current(
        &self,
        music_player_controller: &MusicPlayerController,
        session_id: String,
        session: DeviceSession,
        reason: SessionLifecycleReason,
    ) -> anyhow::Result<bool> {
        let mutation_lock = self.admission_mutation_lock(&session.device_id);
        let _lease = mutation_lock.lock().await;
        self.cleanup_session_if_current_under_lease(music_player_controller, session_id, session, reason)
            .await
    }

    async fn cleanup_session_if_current_under_lease(
        &self,
        music_player_controller: &MusicPlayerController,
        session_id: String,
        session: DeviceSession,
        reason: SessionLifecycleReason,
    ) -> anyhow::Result<bool> {
        if !self
            .device_sessions
            .lock()
            .await
            .get(&session_id)
            .is_some_and(|current| Self::session_cleanup_identity_matches(current, &session))
        {
            return Ok(false);
        }
        Self::evict_session_pipeline(&session_id, &session, reason).await.map_err(|error| {
            tracing::warn!(error = %error, session_id, %reason, "session cleanup EvictPipeline failed; retaining Releasing owner");
            error
        })?;
        self.finalize_current_session_after_pipeline_stop(music_player_controller, &session_id, &session)
            .await
    }

    /// Keep the session as the retry owner until runtime unregister and clock
    /// cleanup succeed. The caller already stopped its exact output pipeline.
    async fn finalize_current_session_after_pipeline_stop(
        &self,
        music_player_controller: &MusicPlayerController,
        session_id: &str,
        session: &DeviceSession,
    ) -> anyhow::Result<bool> {
        let user = DeviceUser::RemoteSession {
            endpoint_id: session.endpoint_id,
            session_id: session_id.to_string(),
        };
        self.unregister_exact_session_runtime(music_player_controller, session.device_id.clone(), user)
            .await?;
        let Some(_removed_session) = self
            .remove_session_if_cleanup_identity_matches(session_id, session)
            .await
        else {
            tracing::warn!(session_id, "session identity changed before exact cleanup finalization");
            return Ok(false);
        };
        cleanup_temp_file(session_id).await;
        Ok(true)
    }

    async fn unregister_exact_session_runtime(
        &self,
        music_player_controller: &MusicPlayerController,
        device_id: DeviceId,
        user: DeviceUser,
    ) -> anyhow::Result<()> {
        #[cfg(test)]
        if self
            .exact_unregister_failures_remaining
            .try_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            anyhow::bail!("injected exact unregister failure");
        }
        music_player_controller.unregister_device(device_id, user).await
    }

    async fn finalize_detached_session(
        music_player_controller: &MusicPlayerController,
        session_id: String,
        session: DeviceSession,
    ) {
        let user = DeviceUser::RemoteSession {
            endpoint_id: session.endpoint_id,
            session_id: session_id.clone(),
        };
        if let Err(error) = music_player_controller
            .unregister_device(session.device_id.clone(), user)
            .await
        {
            tracing::warn!(error = %error, session_id, "cleanup unregister_device failed");
        }
        cleanup_temp_file(&session_id).await;
    }

    pub async fn max_session_generation_for_endpoint(&self, endpoint_id: EndpointId) -> Option<Generation> {
        self.device_sessions
            .lock()
            .await
            .values()
            .filter(|session| session.endpoint_id == endpoint_id)
            .filter_map(|session| session.generation)
            .max()
    }

    /// 清理指定远端节点的所有 DeviceSession，并删除关联临时文件。
    pub async fn drop_sessions_of(&self, music_player_controller: &MusicPlayerController, endpoint_id: EndpointId) {
        let removed = self
            .mark_sessions_releasing_matching(
                |session| session.endpoint_id == endpoint_id,
                SessionLifecycleReason::Disconnected,
            )
            .await;
        if removed.is_empty() {
            return;
        }

        tracing::info!(
            endpoint_id = %endpoint_id,
            count = removed.len(),
            "drop_sessions_of: cleared remote device sessions"
        );
        self.cleanup_marked_sessions(music_player_controller, removed, SessionLifecycleReason::Disconnected)
            .await;
    }

    /// 清理指定远端节点中不晚于 runtime cleanup 捕获事实的 DeviceSession。
    #[cfg(test)]
    pub(crate) async fn drop_sessions_of_with_runtime_cleanup_fence(
        &self,
        music_player_controller: &MusicPlayerController,
        endpoint_id: EndpointId,
        max_session_generation: Option<Generation>,
    ) -> RuntimeCleanupSessionDropResult {
        self.drop_sessions_of_with_runtime_cleanup_fences(
            music_player_controller,
            endpoint_id,
            max_session_generation,
            None,
        )
        .await
    }

    pub(crate) async fn drop_sessions_of_with_runtime_cleanup_fences(
        &self,
        music_player_controller: &MusicPlayerController,
        endpoint_id: EndpointId,
        max_session_generation: Option<Generation>,
        captured_runtime_permission_epoch: Option<u64>,
    ) -> RuntimeCleanupSessionDropResult {
        if max_session_generation.is_none() && captured_runtime_permission_epoch.is_none() {
            let has_matching_session = self
                .device_sessions
                .lock()
                .await
                .values()
                .any(|session| session.endpoint_id == endpoint_id);
            return if has_matching_session {
                RuntimeCleanupSessionDropResult::ResidualMissingIntentGeneration
            } else {
                RuntimeCleanupSessionDropResult::NoMatchingSession
            };
        };

        let mut unfenced_count = 0;
        let removed = {
            let mut sessions = self.device_sessions.lock().await;
            let mut marked = Vec::new();
            for (session_id, session) in sessions.iter_mut() {
                if session.endpoint_id != endpoint_id {
                    continue;
                }
                let captured_runtime_session = captured_runtime_permission_epoch
                    .is_some_and(|captured_epoch| session.session_auth_epoch <= captured_epoch);
                let captured_generation = max_session_generation.is_some_and(|max_session_generation| {
                    session
                        .generation
                        .is_some_and(|session_generation| session_generation <= max_session_generation)
                });
                if captured_runtime_session || captured_generation {
                    if matches!(session.state, DeviceSessionState::Active) {
                        session.state = DeviceSessionState::Releasing {
                            reason: SessionLifecycleReason::PermissionRevoked,
                        };
                    }
                    marked.push((session_id.clone(), session.clone()));
                } else if max_session_generation.is_some()
                    && captured_runtime_permission_epoch.is_none()
                    && session.generation.is_none()
                {
                    unfenced_count += 1;
                }
            }
            marked
        };
        let candidate_count = removed.len();
        if removed.is_empty() {
            return if unfenced_count > 0 {
                RuntimeCleanupSessionDropResult::ResidualUnfencedSession {
                    cleaned_count: 0,
                    count: unfenced_count,
                }
            } else {
                RuntimeCleanupSessionDropResult::NoMatchingSession
            };
        }

        tracing::info!(
            endpoint_id = %endpoint_id,
            count = candidate_count,
            ?max_session_generation,
            ?captured_runtime_permission_epoch,
            "runtime cleanup: attempting fenced remote device-session cleanup"
        );
        let cleaned_count = self
            .cleanup_marked_sessions(
                music_player_controller,
                removed,
                SessionLifecycleReason::PermissionRevoked,
            )
            .await;
        let cleanup_pending_count = self
            .device_sessions
            .lock()
            .await
            .values()
            .filter(|session| {
                if session.endpoint_id != endpoint_id || !matches!(session.state, DeviceSessionState::Releasing { .. })
                {
                    return false;
                }
                let captured_runtime_session = captured_runtime_permission_epoch
                    .is_some_and(|captured_epoch| session.session_auth_epoch <= captured_epoch);
                let captured_generation = max_session_generation.is_some_and(|max_session_generation| {
                    session
                        .generation
                        .is_some_and(|session_generation| session_generation <= max_session_generation)
                });
                captured_runtime_session || captured_generation
            })
            .count();

        if cleanup_pending_count > 0 {
            RuntimeCleanupSessionDropResult::ResidualCleanupPending {
                cleaned_count,
                pending_count: cleanup_pending_count,
                unfenced_count,
            }
        } else if unfenced_count > 0 {
            RuntimeCleanupSessionDropResult::ResidualUnfencedSession {
                cleaned_count,
                count: unfenced_count,
            }
        } else if cleaned_count > 0 {
            RuntimeCleanupSessionDropResult::Dropped { count: cleaned_count }
        } else {
            RuntimeCleanupSessionDropResult::NoMatchingSession
        }
    }

    /// 清理某个设备上的所有远端 DeviceSession。
    pub async fn drop_sessions_for_device(&self, music_player_controller: &MusicPlayerController, device_id: &str) {
        let removed = self
            .mark_sessions_releasing_matching(
                |session| session.device_id == device_id,
                SessionLifecycleReason::DeviceRemoved,
            )
            .await;
        if removed.is_empty() {
            return;
        }

        tracing::info!(
            device_id,
            count = removed.len(),
            "drop_sessions_for_device: cleared remote device sessions"
        );
        self.cleanup_marked_sessions(music_player_controller, removed, SessionLifecycleReason::DeviceRemoved)
            .await;
    }

    pub async fn drop_sessions_for_device_instance(
        &self,
        music_player_controller: &MusicPlayerController,
        device_id: &str,
        device_instance_id: Option<&str>,
    ) {
        let removed = self
            .mark_sessions_releasing_matching(
                |session| {
                    session.device_id == device_id
                        && (session.device_instance_id.as_deref() == device_instance_id
                            || session.device_instance_id.is_none())
                },
                SessionLifecycleReason::DeviceInstanceChanged,
            )
            .await;
        if removed.is_empty() {
            return;
        }

        tracing::info!(
            recovery_stage = "device_access_cleanup",
            action = "drop_sessions_for_device_instance",
            device_id,
            device_instance_id = ?device_instance_id,
            removed_session_count = removed.len(),
            "drop_sessions_for_device_instance: cleared remote device sessions"
        );
        for (_, session) in &removed {
            tracing::info!(
                recovery_stage = "remote_reference_resolution",
                action = "cleanup_remote_session",
                endpoint_id = %session.endpoint_id,
                device_id = %session.device_id,
                device_instance_id = ?session.device_instance_id,
                "Owner-side cleanup removed stale remote session reference"
            );
        }
        self.cleanup_marked_sessions(
            music_player_controller,
            removed,
            SessionLifecycleReason::DeviceInstanceChanged,
        )
        .await;
    }

    /// 清理某个设备上除指定端点之外的远端 DeviceSession。
    pub async fn drop_sessions_for_device_except_endpoint(
        &self,
        music_player_controller: &MusicPlayerController,
        device_id: &str,
        keep_endpoint_id: EndpointId,
    ) {
        let removed = self
            .mark_sessions_releasing_matching(
                |session| session.device_id == device_id && session.endpoint_id != keep_endpoint_id,
                SessionLifecycleReason::SameEndpointReplaced,
            )
            .await;
        if removed.is_empty() {
            return;
        }

        tracing::info!(
            device_id,
            keep_endpoint_id = %keep_endpoint_id,
            count = removed.len(),
            "drop_sessions_for_device_except_endpoint: cleared remote device sessions"
        );
        self.cleanup_marked_sessions(
            music_player_controller,
            removed,
            SessionLifecycleReason::SameEndpointReplaced,
        )
        .await;
    }

    /// 清理某个设备上属于指定端点的远端 DeviceSession。
    pub async fn drop_sessions_for_device_of_endpoint(
        &self,
        music_player_controller: &MusicPlayerController,
        device_id: &str,
        endpoint_id: EndpointId,
    ) {
        let removed = self
            .mark_sessions_releasing_matching(
                |session| session.device_id == device_id && session.endpoint_id == endpoint_id,
                SessionLifecycleReason::PermissionRevoked,
            )
            .await;
        if removed.is_empty() {
            return;
        }

        tracing::info!(
            device_id,
            endpoint_id = %endpoint_id,
            count = removed.len(),
            "drop_sessions_for_device_of_endpoint: cleared remote device sessions"
        );
        self.cleanup_marked_sessions(
            music_player_controller,
            removed,
            SessionLifecycleReason::PermissionRevoked,
        )
        .await;
    }

    /// 清理长时间空闲的设备会话。
    pub async fn cleanup_idle_sessions(&self, music_player_controller: &MusicPlayerController, idle_timeout: Duration) {
        let now = Instant::now();
        let idle_candidates: Vec<(String, DeviceSession)> = {
            let mut sessions = self.device_sessions.lock().await;
            let mut idle = Vec::new();
            for (session_id, session) in sessions.iter_mut() {
                if now.duration_since(session.last_active) <= idle_timeout {
                    continue;
                }
                if !matches!(session.state, DeviceSessionState::Active) {
                    continue;
                }
                // 跳过有活跃 PreciseSync 流的 session（避免误杀长时间播放的流）。
                if session.stream_id.is_some() {
                    continue;
                }
                session.state = DeviceSessionState::Releasing {
                    reason: SessionLifecycleReason::IdleTimeout,
                };
                idle.push((session_id.clone(), session.clone()));
            }
            idle
        };

        self.cleanup_marked_sessions(
            music_player_controller,
            idle_candidates,
            SessionLifecycleReason::IdleTimeout,
        )
        .await;
    }

    /// Retry only cleanup identities that already own a `Releasing` fence.
    ///
    /// This does not transition or evict any `Active` session. Successful
    /// unregisters publish the existing committed-device snapshot notification,
    /// which gives a suspended remote relation its normal authoritative wake.
    pub async fn retry_releasing_sessions(&self, music_player_controller: &MusicPlayerController) -> usize {
        let mut device_ids = self
            .device_sessions
            .lock()
            .await
            .values()
            .filter(|session| matches!(session.state, DeviceSessionState::Releasing { .. }))
            .map(|session| session.device_id.clone())
            .collect::<Vec<_>>();
        device_ids.sort();
        device_ids.dedup();

        let mut cleaned_count = 0;
        for device_id in device_ids {
            let mutation_lock = self.admission_mutation_lock(&device_id);
            let _lease = mutation_lock.lock().await;
            match self
                .retry_releasing_sessions_under_lease(music_player_controller, &device_id, None)
                .await
            {
                Ok(cleaned) => cleaned_count += cleaned,
                Err(error) => {
                    tracing::warn!(
                        stable_device_id = device_id,
                        ?error,
                        "periodic retained session cleanup remains pending"
                    );
                }
            }
        }
        cleaned_count
    }

    pub async fn list_session_device_instances(&self) -> Vec<(String, Option<String>)> {
        let sessions = self.device_sessions.lock().await;
        sessions
            .values()
            .map(|session| (session.device_id.clone(), session.device_instance_id.clone()))
            .collect()
    }

    pub async fn list_remote_session_references(&self) -> Vec<RemoteSessionReference> {
        let sessions = self.device_sessions.lock().await;
        sessions
            .values()
            .map(|session| RemoteSessionReference {
                endpoint_id: session.endpoint_id,
                device_id: session.device_id.clone(),
                device_instance_id: session.device_instance_id.clone(),
            })
            .collect()
    }

    async fn mark_sessions_releasing_matching<F>(
        &self,
        mut predicate: F,
        reason: SessionLifecycleReason,
    ) -> Vec<(String, DeviceSession)>
    where
        F: FnMut(&DeviceSession) -> bool,
    {
        let mut sessions = self.device_sessions.lock().await;
        let mut marked = Vec::new();
        for (session_id, session) in sessions.iter_mut() {
            if !predicate(session) {
                continue;
            }
            match session.state {
                DeviceSessionState::Active => {
                    session.state = DeviceSessionState::Releasing { reason };
                    marked.push((session_id.clone(), session.clone()));
                }
                DeviceSessionState::Releasing { .. } => {
                    // Reuse the exact retained owner on a later invocation of
                    // the same outer progression. Preserve the originally
                    // captured lifecycle reason instead of restamping it.
                    marked.push((session_id.clone(), session.clone()));
                }
            }
        }
        marked
    }

    pub(super) fn session_cleanup_identity_matches(current: &DeviceSession, expected: &DeviceSession) -> bool {
        current.endpoint_id == expected.endpoint_id
            && current.device_id == expected.device_id
            && current.device_instance_id == expected.device_instance_id
            && current.session_auth_epoch == expected.session_auth_epoch
            && current.actor_instance_id == expected.actor_instance_id
            && current.device.get_id() == expected.device.get_id()
            && Arc::ptr_eq(&current.instance, &expected.instance)
    }

    pub(super) async fn remove_session_if_cleanup_identity_matches(
        &self,
        session_id: &str,
        expected: &DeviceSession,
    ) -> Option<DeviceSession> {
        let mut sessions = self.device_sessions.lock().await;
        if sessions
            .get(session_id)
            .is_none_or(|current| !Self::session_cleanup_identity_matches(current, expected))
        {
            return None;
        }
        // Inbound members use the session's stable local device ID, independent
        // of the request alias. Another current session of that same device
        // retains the shared member; other devices retain their own members.
        let other_owner = sessions.iter().any(|(id, current)| {
            id != session_id && current.endpoint_id == expected.endpoint_id && current.device_id == expected.device_id
        });
        if let Some(registry) = self.endpoint_clock_registry() {
            let removed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                if other_owner {
                    call!(registry, |reply| EndpointClockRegistryMessage::RemoveRendererSession {
                        endpoint_id: expected.endpoint_id,
                        session_id: session_id.to_owned(),
                        reply,
                    })
                    .is_ok()
                } else {
                    call!(registry, |reply| EndpointClockRegistryMessage::RemoveMember {
                        endpoint_id: expected.endpoint_id,
                        device_id: expected.device_id.clone(),
                        reply: Some(reply),
                    })
                    .is_ok_and(|ack| ack.target_absent)
                }
            })
            .await;
            if !matches!(removed, Ok(true)) {
                tracing::warn!(session_id, "session clock cleanup unconfirmed; retaining session owner");
                return None;
            }
        }
        #[cfg(not(feature = "local-preview"))]
        {
            // Publish while this exact session still owns the lookup slot.
            self.retired_precise_results
                .retain(session_id, sessions.get(session_id)?);
            self.retire_stream_attach(session_id, None);
        }
        sessions.remove(session_id)
    }

    fn retained_cleanup_reason(session: &DeviceSession, fallback: SessionLifecycleReason) -> SessionLifecycleReason {
        match session.state {
            DeviceSessionState::Releasing { reason } => reason,
            DeviceSessionState::Active => fallback,
        }
    }

    async fn cleanup_marked_sessions(
        &self,
        music_player_controller: &MusicPlayerController,
        removed: Vec<(String, DeviceSession)>,
        reason: SessionLifecycleReason,
    ) -> usize {
        let mut cleaned_count = 0;
        let removed_session_count = removed.len();
        if removed_session_count > 0 {
            tracing::info!(
                recovery_stage = "device_access_cleanup",
                action = "cleanup_removed_sessions",
                removed_session_count,
                reason = %reason,
                "Cleaning up detached device sessions"
            );
        }
        for (session_id, session) in removed {
            let cleanup_reason = Self::retained_cleanup_reason(&session, reason);
            match self
                .cleanup_session_if_current(music_player_controller, session_id.clone(), session, cleanup_reason)
                .await
            {
                Ok(true) => cleaned_count += 1,
                Ok(false) => {
                    tracing::warn!(session_id, reason = %cleanup_reason, "cleanup marked session changed before exact final remove");
                }
                Err(error) => {
                    tracing::warn!(error = %error, session_id, reason = %cleanup_reason, "session exact cleanup failed; retaining Releasing owner");
                }
            }
        }
        cleaned_count
    }

    async fn cleanup_marked_sessions_without_controller(
        &self,
        removed: Vec<(String, DeviceSession)>,
        reason: SessionLifecycleReason,
    ) -> Vec<(String, DeviceSession)> {
        let mut cleaned = Vec::new();
        for (session_id, session) in removed {
            let cleanup_reason = Self::retained_cleanup_reason(&session, reason);
            if let Err(error) = Self::evict_session_pipeline(&session_id, &session, cleanup_reason).await {
                tracing::warn!(error = %error, session_id, reason = %cleanup_reason, "session cleanup EvictPipeline failed; retaining Releasing owner");
                continue;
            }
            if let Some(removed_session) = self
                .remove_session_if_cleanup_identity_matches(&session_id, &session)
                .await
            {
                cleanup_temp_file(&session_id).await;
                cleaned.push((session_id, removed_session));
            } else {
                tracing::warn!(session_id, reason = %cleanup_reason, "cleanup marked session changed before exact final remove");
            }
        }
        cleaned
    }

    async fn restore_session_active(&self, session_id: &str, reason: SessionLifecycleReason) {
        let mut sessions = self.device_sessions.lock().await;
        if let Some(session) = sessions.get_mut(session_id)
            && matches!(session.state, DeviceSessionState::Releasing { reason: current } if current == reason)
        {
            session.state = DeviceSessionState::Active;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuntimeCleanupSessionDropResult {
    /// One or more sessions at or below the captured fence were released.
    Dropped { count: usize },
    /// No session was eligible for this cleanup fence.
    NoMatchingSession,
    /// Sessions exist, but the cleanup intent did not capture a session-generation fence.
    ResidualMissingIntentGeneration,
    /// Exact Evict or exact identity finalization left fenced sessions owned in Releasing.
    ResidualCleanupPending {
        cleaned_count: usize,
        pending_count: usize,
        unfenced_count: usize,
    },
    /// Sessions exist without session generation and therefore cannot be fenced safely.
    ResidualUnfencedSession { cleaned_count: usize, count: usize },
}

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or_default()
}
