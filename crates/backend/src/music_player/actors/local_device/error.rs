use super::*;
use crate::music_player::types::SessionId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreciseSyncDrainCompletion {
    NaturalFinish,
    Stopped,
    Errored,
    Empty,
}

impl LocalDevice {
    pub(super) async fn teardown_zone_execution(
        myself: &ActorRef<LocalDeviceMessage>,
        state: &mut LocalDeviceState,
        session_id: &SessionId,
        scope: ExecutionLivenessScope,
        member_only: bool,
    ) -> TeardownZoneExecutionResponse {
        if let Some(result) = state
            .cleared_generations
            .get(session_id)
            .and_then(|entry| entry.finalization.clone())
            .filter(|result| result.scope == scope)
        {
            // A full retirement can confirm a previously isolated member.
            // Its late request must leave an installed successor intact.
            if !member_only && !state.pipelines.contains_key(session_id) {
                state
                    .cleared_generations
                    .entry(session_id.clone())
                    .or_default()
                    .retirement
                    .retire(execution_tuple(scope), false);
            }
            return TeardownZoneExecutionResponse::Released(result.teardown_ack());
        }
        let scope_matches = state.pipelines.get(session_id).is_some_and(|pipeline| {
            (pipeline.current_binding() == Some(execution_tuple(scope))
                && pipeline
                    .data
                    .attached_pcm_runtime
                    .as_ref()
                    .and_then(|runtime| runtime.installed_execution())
                    .is_some_and(|(installed, _)| installed == scope))
                || pipeline
                    .retiring_precise_output
                    .as_ref()
                    .is_some_and(|(retiring, _, _)| *retiring == scope)
                || pipeline
                    .retained_seek_output
                    .as_ref()
                    .is_some_and(|retained| retained.result.scope == scope)
        });
        if !scope_matches {
            return TeardownZoneExecutionResponse::Rejected;
        }
        let result = match Self::finalize_precise_output(state, session_id).await {
            Ok(result) => result,
            Err(error) => {
                tracing::error!(device_id = %state.device_id, %session_id, %error, "zone execution teardown remains retryable");
                Self::schedule_expired_execution_cleanup_retry(myself, state, session_id.clone(), scope);
                return TeardownZoneExecutionResponse::Rejected;
            }
        };
        let watchdog = state.pipelines.get_mut(session_id).and_then(|pipeline| {
            pipeline.execution_liveness = None;
            pipeline.execution_liveness_watchdog.take()
        });
        if let Some(handle) = watchdog {
            handle.abort();
            let _ = handle.await;
        }
        let entry = state.cleared_generations.entry(session_id.clone()).or_default();
        entry.retirement.retire(execution_tuple(scope), member_only);
        Self::remove_precise_pipeline(state, session_id);
        result.map_or(TeardownZoneExecutionResponse::Rejected, |result| {
            TeardownZoneExecutionResponse::Released(result.teardown_ack())
        })
    }

    /// 不推进 generation tombstone。
    pub(super) fn evict_pipeline(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
        reason: &SessionLifecycleReason,
    ) {
        state.file_sessions.remove(session_id);
        let Some(mut pipeline) = state.pipelines.remove(session_id) else {
            return; // 缺失 pipeline 视为成功
        };

        {
            let PipelineData {
                broadcast_sender,
                attached_pcm_runtime,
                precise_output_open,
                push_stop_flag,
                broadcast_consumer_handle,
                ..
            } = &mut pipeline.data;
            {
                // 显式同步清理 cpal stream：cpal::Stream 的 Drop 在 macOS 上可能延迟，
                // 必须同步置 None 确保回调立即停止，避免旧 pipeline 的 cpal 输出与新 pipeline 共存。
                *broadcast_sender = None;
                if *precise_output_open || attached_pcm_runtime.is_some() {
                    push_stop_flag.store(true, Ordering::Release);
                    if let Some(handle) = broadcast_consumer_handle.take() {
                        handle.abort();
                    }
                    if let Some(runtime_truth) = attached_pcm_runtime.take() {
                        runtime_truth.deactivate();
                    }
                    *precise_output_open = false;
                    PCM_STREAM_REGISTRY.remove(&(state.device_id.clone(), session_id.clone()));
                }
                // Runtime-error eviction has no release ACK channel. Keep the
                // DeviceManager slot occupied instead of falsely claiming cleanup.
            }
        }

        // pipeline 离开作用域时 Drop impl 处理剩余清理
        drop(pipeline);

        tracing::info!(
            device_id = %state.device_id,
            %session_id,
            %reason,
            "EvictPipeline: 资源已清理"
        );
    }
    pub(super) async fn handle_runtime_error(state: &mut LocalDeviceState, session_id: Option<SessionId>, msg: String) {
        tracing::error!(device_id = %state.device_id, ?session_id, error = %msg, "LocalDevice 运行时错误");

        let affected = if let Some(sid) = &session_id {
            vec![sid.clone()]
        } else {
            // 设备级错误：清理所有 pipeline，但保留 cleared_generations。
            // tombstone 是 per-session 的，设备故障不应重置 session 级别的安全边界。
            state.pipelines.keys().cloned().collect()
        };
        for sid in affected {
            match state.pipelines.get(&sid).map(|pipeline| &pipeline.data) {
                Some(_) => {
                    if let Err(error) = Self::finalize_precise_output(state, &sid).await {
                        tracing::error!(device_id = %state.device_id, %sid, %error, "runtime-error renderer teardown remains unproven");
                        continue;
                    }
                }

                None => continue,
            }
            Self::evict_pipeline(state, &sid, &SessionLifecycleReason::RuntimeError);
        }

        if session_id.is_none()
            && let Some(dm) = &state.device_manager
        {
            let _ = dm.cast(DeviceManagerMessage::MarkDeviceError {
                device_id: state.device_id.clone(),
                error: msg,
            });
        }
    }

    /// Complete the original output's release before publishing its immutable
    /// result. Keep the original runtime/mapping through output-slot retries.
    pub(super) async fn finalize_precise_output(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
    ) -> Result<Option<crate::music_player::types::PreciseOutputFinalization>> {
        Self::stop_precise_pipeline_feeder(state, session_id).await;
        if let Some(retained) = state
            .pipelines
            .get_mut(session_id)
            .and_then(|pipeline| pipeline.retained_seek_output.as_mut())
        {
            retained.release()?;
        }
        Self::try_cleanup_precise_sync(state, session_id)?;
        // A queued cleanup handoff is not a completed slot-release acknowledgement.
        Self::release_pipeline_output_slot_with_handoff(state, session_id).await?;
        let Some(pipeline) = state.pipelines.get_mut(session_id) else {
            return Ok(None);
        };
        let result = if let Some(retained) = &pipeline.retained_seek_output {
            retained.facts.record_finalization(retained.result.clone())?;
            retained.result.clone()
        } else if let Some((scope, mapping, runtime)) = &pipeline.retiring_precise_output {
            let result = crate::music_player::types::PreciseOutputFinalization {
                rendered_media: runtime.rendered_media(),
                scope: *scope,
                failure: runtime.output_termination(*scope).map(|fact| fact.failure),
                boundary_zone_us: runtime
                    .media_boundary_us()
                    .ok()
                    .and_then(|boundary| mapping.project_media_boundary(boundary)),
            };
            runtime.record_finalization(result.clone())?;
            result
        } else {
            return Ok(None);
        };
        pipeline.retiring_precise_output = None;
        pipeline.retained_seek_output = None;
        let retired = state.cleared_generations.entry(session_id.clone()).or_default();
        retired.retirement.retire(execution_tuple(result.scope), true);
        retired.finalization = Some(result.clone());
        Ok(Some(result))
    }

    pub(super) async fn stop_precise_pipeline_feeder(state: &mut LocalDeviceState, session_id: &SessionId) {
        let feeder = state.pipelines.get_mut(session_id).and_then(|pipeline| {
            let PipelineData {
                attached_pcm_runtime,
                push_stop_flag,
                broadcast_sender,
                broadcast_consumer_handle,
                ..
            } = &mut pipeline.data;
            if pipeline.retiring_precise_output.is_none()
                && let Some(runtime) = attached_pcm_runtime.as_ref()
                && let Some((scope, mapping)) = runtime.installed_execution()
            {
                pipeline.retiring_precise_output = Some((scope, mapping, Arc::clone(runtime)));
            }
            *broadcast_sender = None;
            push_stop_flag.store(true, Ordering::Release);
            broadcast_consumer_handle.take()
        });
        if let Some(feeder) = feeder {
            feeder.abort();
            let _ = feeder.await;
        }
    }

    /// 清理指定 session 的 PreciseSync 资源。
    #[cfg(any(test, not(feature = "sync-kernel")))]
    pub(super) fn cleanup_precise_sync(state: &mut LocalDeviceState, session_id: &SessionId) {
        if let Err(error) = Self::try_cleanup_precise_sync(state, session_id) {
            tracing::error!(device_id = %state.device_id, %session_id, %error, "PreciseSync output cleanup failed");
        }
    }

    pub(super) fn try_cleanup_precise_sync(state: &mut LocalDeviceState, session_id: &SessionId) -> Result<()> {
        Self::clear_precise_pipeline(state, session_id, |runtime| runtime.try_deactivate())
    }

    pub(super) fn clear_precise_pipeline(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
        close_media: impl FnOnce(&AttachedPcmStreamRuntime) -> Result<()>,
    ) -> Result<()> {
        let Some(pipeline) = state.pipelines.get_mut(session_id) else {
            return Ok(());
        };
        let PipelineData {
            broadcast_sender,
            attached_pcm_runtime,
            precise_output_open,
            push_stop_flag,
            broadcast_consumer_handle,
            runtime_binding_identity,
            transport_metadata,
            target_queue_depth_ms,
            ..
        } = &mut pipeline.data;
        *broadcast_sender = None;
        if *precise_output_open || attached_pcm_runtime.is_some() {
            push_stop_flag.store(true, Ordering::Release);
            if let Some(handle) = broadcast_consumer_handle.take() {
                handle.abort();
            }
            if let Some(runtime_truth) = attached_pcm_runtime.as_ref() {
                close_media(runtime_truth)?;
            }
            *attached_pcm_runtime = None;
            *precise_output_open = false;
            PCM_STREAM_REGISTRY.remove(&(state.device_id.clone(), session_id.clone()));
            // 清除绑定身份字段（与 clear_sync_binding 保持一致）
            *runtime_binding_identity = None;
            *transport_metadata = None;
            *target_queue_depth_ms = None;
        }
        pipeline.zone_ref = None;
        pipeline.current_track = None;
        tracing::info!(device_id = %state.device_id, %session_id, "PreciseSync: pipeline 资源已清理");
        Ok(())
    }

    pub(super) fn precise_sync_drain_completion(
        stopped: bool,
        errored: bool,
        chunks_received: u64,
    ) -> PreciseSyncDrainCompletion {
        if errored {
            PreciseSyncDrainCompletion::Errored
        } else if stopped {
            PreciseSyncDrainCompletion::Stopped
        } else if chunks_received > 0 {
            PreciseSyncDrainCompletion::NaturalFinish
        } else {
            PreciseSyncDrainCompletion::Empty
        }
    }

    pub(super) fn precise_sync_should_report_device_track_finished(
        stopped: bool,
        errored: bool,
        chunks_received: u64,
    ) -> bool {
        matches!(
            Self::precise_sync_drain_completion(stopped, errored, chunks_received),
            PreciseSyncDrainCompletion::NaturalFinish
        )
    }

    pub(super) fn precise_sync_is_eof_marker(chunk: &SyncPcmChunk) -> bool {
        chunk.data.is_empty()
    }
}
