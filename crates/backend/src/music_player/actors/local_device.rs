//! 本地设备负责在所选音频输出上渲染 Zone 已排定的声音。
//! 原文件在本端解码，PCM 与 Opus 复用同一套 Sendspin 时钟、渲染器和输出路由。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
#[cfg(not(feature = "sync-kernel"))]
use cpal::traits::StreamTrait;
use ractor::{Actor, ActorProcessingErr, ActorRef, call};
use tokio_util::sync::CancellationToken;

use lianyin_share::structs::clock::{Generation, StreamId};
use lianyin_share::structs::device_sync_status::ParticipantEpoch;
use lianyin_share::structs::request::{OutputPlaybackBudget, TeardownZoneExecutionResponse};
use lianyin_share::structs::transport_profile::TransportProfileMetadata;

use crate::device_access::{PCM_STREAM_REGISTRY, RetiredStreamBindings, execution_tuple_matches};
use crate::music_player::actors::EndpointClockSessionCapability;
use crate::music_player::http_range_reader::SourceWorkerTasks;
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;
use crate::music_player::types::{
    AttachedPcmStreamRuntime, DeviceId, DeviceManagerMessage, ExecutionLivenessGrant, ExecutionLivenessScope,
    LocalDeviceMessage, OutputExecutionTeardownError, OutputRouteFailureReason, PipelineData, PreciseAttachError,
    PreciseExecutionMapping, PreciseOutputReservation, PreciseTransportRole, RendererOutputScope, SessionId,
    SessionLifecycleReason, StreamExecutionTuple, TrackInfo, ZoneMessage,
};

use error::PreciseSyncDrainCompletion;
pub(crate) use file_supply::FileFeedExecutor;
pub use file_supply::{FileOutputPreparation, OutputFile};
use seek_output::execution_tuple;
pub use state::LocalDeviceArguments;
use state::*;

#[cfg(feature = "sync-kernel")]
pub(crate) mod output_slot;
#[cfg(feature = "sync-kernel")]
pub(crate) mod renderer_binding;
mod state;

/// LocalDevice Actor
///
/// 管理单个本地音频输出设备的播放。
pub(crate) struct LocalDevice;

#[allow(clippy::too_many_arguments)]
fn precise_attach_state_matches(
    existing_scope: Option<&RendererOutputScope>,
    existing_reservation: Option<&PreciseOutputReservation>,
    incoming_scope: &RendererOutputScope,
    incoming_reservation: &PreciseOutputReservation,
    existing_transport: Option<&TransportProfileMetadata>,
    incoming_transport: &TransportProfileMetadata,
    existing_device_delay: Option<crate::music_player::types::PreciseDeviceDelayUs>,
    incoming_device_delay: crate::music_player::types::PreciseDeviceDelayUs,
    existing_target_queue_depth_ms: Option<i64>,
    incoming_target_queue_depth_ms: i64,
) -> bool {
    existing_scope == Some(incoming_scope)
        && existing_reservation == Some(incoming_reservation)
        && existing_transport == Some(incoming_transport)
        && existing_device_delay == Some(incoming_device_delay)
        && existing_target_queue_depth_ms == Some(incoming_target_queue_depth_ms)
}

fn precise_attach_tuple_allowed(
    current: Option<StreamExecutionTuple>,
    retirement: RetiredStreamBindings,
    incoming: StreamExecutionTuple,
) -> bool {
    match current {
        Some(current) => current == incoming,
        None => retirement.allows(incoming),
    }
}

#[ractor::async_trait]
impl Actor for LocalDevice {
    type Msg = LocalDeviceMessage;
    type State = LocalDeviceState;
    type Arguments = LocalDeviceArguments;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!(device_id = %args.device_id, "LocalDevice 启动");

        let probe_device = args.cpal_device.clone();
        let mut state = LocalDeviceState {
            device_id: args.device_id.clone(),
            actor_instance_id: args.actor_instance_id,
            device_manager: args.device_manager.clone(),
            lifecycle_clock: args.lifecycle_clock,
            file_feeds: args.file_feeds,
            cpal_device_handle: Some(probe_device.clone()),
            #[cfg(feature = "sync-kernel")]
            output_route: Some(args.output_route.clone()),
            ..Default::default()
        };

        Self::update_default_route_probe_from_device(&mut state, &probe_device);

        Ok(state)
    }

    #[tracing::instrument(skip_all, fields(device_id = %state.device_id))]
    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        state.source_worker_tasks.join(false).await;
        match message {
            #[cfg(test)]
            LocalDeviceMessage::InspectTestOutputs { reply } => {
                let _ = reply.send(
                    state
                        .pipelines
                        .iter()
                        .map(|(session, pipeline)| {
                            let runtime = {
                                let PipelineData {
                                    attached_pcm_runtime, ..
                                } = &pipeline.data;
                                attached_pcm_runtime.clone()
                            };
                            (session.clone(), runtime, false)
                        })
                        .collect(),
                );
            }
            #[cfg(test)]
            LocalDeviceMessage::ObserveTestCallbacks {
                outputs,
                format,
                warmup,
                reply,
            } => {
                state.callback_outputs = Some(outputs);
                state.callback_format = format;
                state.callback_warmup = warmup;
                let _ = reply.send(());
            }

            LocalDeviceMessage::SetVolume {
                session_id,
                volume,
                execution,
            } => {
                Self::set_pipeline_volume(state, &session_id, volume, execution);
            }

            LocalDeviceMessage::ResumeOutputRoute {
                observed_version,
                reply,
            } => {
                let result = if let Some(manager) = &state.device_manager {
                    match ractor::call!(manager, |reply| DeviceManagerMessage::ResumeOutputRoute {
                        device_id: state.device_id.clone(),
                        observed_version,
                        expected_actor_id: Some(myself.get_id()),
                        expected_session_id: None,
                        reply,
                    }) {
                        Ok(Some(policy)) => Ok(lianyin_share::structs::request::ResumeOutputRouteResponse {
                            released: !policy.headphones_disconnected,
                            policy,
                        }),
                        Ok(None) => Err(crate::endpoint_client::DeviceControlError::RuntimeUnavailable(
                            "output route changed".into(),
                        )),
                        Err(error) => Err(crate::endpoint_client::DeviceControlError::Transport(anyhow::anyhow!(
                            error
                        ))),
                    }
                } else {
                    Err(crate::endpoint_client::DeviceControlError::RuntimeUnavailable(
                        "output owner unavailable".into(),
                    ))
                };
                let _ = reply.send(result);
            }

            LocalDeviceMessage::GetActorInstanceId(reply) => {
                let _ = reply.send(state.actor_instance_id);
            }

            LocalDeviceMessage::BeginFileOutputPreparation {
                binding,
                execution,
                reuse_output_from,
                reply,
            } => {
                if reply.is_closed() {
                    return Ok(());
                }
                let session_id = binding.session_id();
                let pipeline = state.pipelines.get(&session_id);
                let current = pipeline.and_then(PerSessionPipeline::current_binding);
                let retirement = Self::stream_retirement(state, &session_id);
                let result = if pipeline.is_some_and(|pipeline| pipeline.cleanup_binding().is_some())
                    || !precise_attach_tuple_allowed(current, retirement, execution)
                {
                    Err(PreciseAttachError::LeaseExpired)
                } else if current == Some(execution) {
                    Ok(None)
                } else {
                    if let Some(previous_execution) = reuse_output_from {
                        Self::transfer_seek_file_session(state, &session_id, &binding, previous_execution);
                    }
                    state
                        .file_sessions
                        .entry(session_id)
                        .or_default()
                        .begin(execution, state.source_worker_tasks.clone())
                        .map(Some)
                };
                let _ = reply.send(result);
            }

            LocalDeviceMessage::AttachZoneStream {
                session_id,
                output_scope,
                stream_id,
                generation,
                participant_epoch,
                runtime_binding_identity,
                reservation_manager,
                output_reservation,
                transport_role,
                transport_metadata,
                device_delay,
                target_queue_depth_ms,
                reuse_output_from,
                reply,
            } => {
                let execution = StreamExecutionTuple::new(stream_id, generation, participant_epoch);
                let defer_start = match &transport_role {
                    PreciseTransportRole::File { defer_start, .. }
                    | PreciseTransportRole::ZoneBroadcastConsumer { defer_start, .. }
                    | PreciseTransportRole::RemoteStreamReceiver { defer_start, .. } => *defer_start,
                };
                // The software sink without a callback consumes on enqueue. Only
                // the canonical callback fixture can exercise a deferred start.
                #[cfg(test)]
                let defer_start = defer_start && (!state.hermetic_pcm_output || state.callback_outputs.is_some());
                if output_scope.session_id() != session_id
                    || !output_reservation.matches_attempt(&output_scope, execution)
                {
                    let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                    return Ok(());
                }
                // 1. per-session tombstone 校验
                let retirement = Self::stream_retirement(state, &session_id);
                let pipeline_binding = state.pipelines.get(&session_id).and_then(|p| p.current_binding());
                if !precise_attach_tuple_allowed(pipeline_binding, retirement, execution) {
                    let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                    return Ok(());
                }
                let reservation_valid = matches!(
                    call!(reservation_manager.clone(), |reply| {
                        DeviceManagerMessage::ValidatePreciseOutputReservation {
                            reservation: output_reservation.clone(),
                            reply,
                        }
                    }),
                    Ok(Ok(()))
                );
                if !reservation_valid {
                    let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                    return Ok(());
                }

                // 2. 幂等检查：同 tuple + 同 metadata
                if let Some(existing) = state.pipelines.get(&session_id) {
                    if existing.cleanup_binding().is_some()
                        || existing
                            .seek_output_deadline
                            .is_some_and(|deadline| state.lifecycle_clock.now() >= deadline)
                    {
                        let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                        return Ok(());
                    }
                    let binding = existing.current_binding();
                    let same_tuple = execution_tuple_matches(
                        binding.map(|b| b.stream_id),
                        binding.map(|b| b.generation),
                        binding.map(|b| b.participant_epoch),
                        stream_id,
                        generation,
                        participant_epoch,
                    );
                    if same_tuple {
                        let same_source = match (&existing.file, &transport_role) {
                            (Some(file), PreciseTransportRole::File { input, .. }) => file.identity.same_reader(input),
                            (None, PreciseTransportRole::File { .. }) | (Some(_), _) => false,
                            _ => true,
                        };
                        if !same_source {
                            let _ = reply.send(Err(PreciseAttachError::Rejected));
                            return Ok(());
                        }
                        let PipelineData {
                            attached_pcm_runtime: existing_runtime,
                            output_scope: existing_scope,
                            output_reservation: existing_reservation,
                            transport_metadata: existing_tm,
                            device_delay: existing_delay,
                            target_queue_depth_ms: existing_tqd,
                            ..
                        } = &existing.data;
                        if !precise_attach_state_matches(
                            existing_scope.as_ref(),
                            existing_reservation.as_ref().map(|(_, reservation)| reservation),
                            &output_scope,
                            &output_reservation,
                            existing_tm.as_ref(),
                            &transport_metadata,
                            *existing_delay,
                            device_delay,
                            *existing_tqd,
                            target_queue_depth_ms,
                        ) {
                            let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                            return Ok(());
                        }
                        // The original attachment owns its start protocol for this tuple.
                        let result = existing_runtime
                            .as_ref()
                            .filter(|runtime| runtime.defers_start() == defer_start)
                            .map(|runtime| runtime.attach_receipt())
                            .ok_or(PreciseAttachError::Rejected);
                        let _ = reply.send(result);
                        return Ok(());
                    }
                }

                // 3. 检查远端 pipeline 数量上限
                if !output_scope.is_local() && !state.pipelines.contains_key(&session_id) {
                    let remote_count = state
                        .pipelines
                        .values()
                        .filter(|pipeline| {
                            matches!(
                                &pipeline.data,
                                PipelineData { output_scope: Some(scope), .. }
                                    if !scope.is_local()
                            )
                        })
                        .count();
                    if remote_count >= Self::MAX_REMOTE_PIPELINES {
                        let _ = reply.send(Err(PreciseAttachError::OutputRoute(
                            OutputRouteFailureReason::OutputCapacityReached,
                        )));
                        return Ok(());
                    }
                }

                // 4. Staging: 先在栈上创建候选 pipeline，不触碰现有 pipeline
                let mut candidate = PerSessionPipeline::new(session_id.clone(), state.device_id.clone());
                let PipelineData {
                    output_scope: candidate_scope,
                    runtime_binding_identity: cand_rbi,
                    transport_metadata: cand_tm,
                    device_delay: cand_delay,
                    target_queue_depth_ms: cand_tqd,
                    broadcast_sender: cand_bs,
                    ..
                } = &mut candidate.data;
                *candidate_scope = Some(output_scope.clone());
                *cand_rbi = Some(runtime_binding_identity);
                *cand_tm = Some(transport_metadata.clone());
                *cand_delay = Some(device_delay);
                *cand_tqd = Some(target_queue_depth_ms);
                let mut file_overlays = None;
                let (broadcast_sender, endpoint_clock_capability, uses_zone_clock) = match transport_role {
                    PreciseTransportRole::File {
                        input,
                        clock,
                        overlays,
                        prepared,
                        ..
                    } => {
                        let Some((rate, channels)) = transport_metadata.sample_rate_hz.zip(transport_metadata.channels)
                        else {
                            let _ = reply.send(Err(PreciseAttachError::CapabilityMismatch));
                            return Ok(());
                        };
                        let format = lianyin_share::structs::sync_types::SyncSampleFormat::new(rate, 32, channels);
                        let Some(file) = prepared.filter(|file| file.is_prepared_for(&output_scope, &input, format))
                        else {
                            let _ = reply.send(Err(PreciseAttachError::LeaseExpired));
                            return Ok(());
                        };
                        candidate.file = Some(*file);
                        file_overlays =
                            Some(overlays.unwrap_or_else(|| {
                                crate::music_player::sync::file_overlay::FileOverlayBus::new(format)
                            }));
                        match clock {
                            crate::music_player::types::FileSupplyClock::Zone => (None, None, true),
                            crate::music_player::types::FileSupplyClock::Peer(cap) => (None, cap, false),
                        }
                    }
                    PreciseTransportRole::ZoneBroadcastConsumer { broadcast_sender, .. } => {
                        (Some(broadcast_sender), None, true)
                    }
                    PreciseTransportRole::RemoteStreamReceiver {
                        endpoint_clock_capability,
                        ..
                    } => (None, endpoint_clock_capability, false),
                };
                *cand_bs = broadcast_sender;

                // 从 ::local:: pipeline 复制输出探测数据到候选 pipeline。
                // 从旧 pipeline 复制 zone_ref 和 current_track 到候选。
                // 这些字段在 PerSessionPipeline 上，重新 Attach 时会被候选的 None 值覆盖，
                // Zone source owner now owns AutoNext; consumers only report scoped boundary/failure facts.
                if let Some(old) = state.pipelines.get(&session_id) {
                    candidate.zone_ref = old.zone_ref.clone();
                    candidate.current_track = old.current_track.clone();
                }

                // 5. 在候选上创建 cpal stream（consumer/remote buffer）
                let attach_result = if uses_zone_clock {
                    Self::attach_precise_sync_consumer(
                        state,
                        &mut candidate,
                        &session_id,
                        output_scope.clone(),
                        stream_id,
                        generation,
                        participant_epoch,
                        device_delay,
                        target_queue_depth_ms,
                        defer_start,
                        Some(myself.clone()),
                        reuse_output_from,
                    )
                    .await
                } else {
                    Self::attach_remote_stream_buffer(
                        state,
                        &mut candidate,
                        &session_id,
                        output_scope,
                        stream_id,
                        generation,
                        participant_epoch,
                        device_delay,
                        target_queue_depth_ms,
                        defer_start,
                        Some(myself.clone()),
                        endpoint_clock_capability,
                        reuse_output_from,
                    )
                    .await
                };

                if let Err(error) = attach_result {
                    // 候选创建失败：销毁候选（不碰旧 pipeline），不推进 tombstone
                    drop(candidate);
                    if error.output_route_reason() == Some(OutputRouteFailureReason::TeardownUnproven)
                        && let Some(device_manager) = state.device_manager.as_ref()
                    {
                        let _ = device_manager.cast(DeviceManagerMessage::RetryOutputRouteFailureDeliveries);
                    }
                    let _ = reply.send(Err(error));
                    return Ok(());
                }

                // Ownership transfers only after every fallible staging step succeeded.
                // Until this point the caller retains the reservation and may release it
                // only after an exact-scope Clear proves a timed-out Attach is absent.
                let PipelineData {
                    output_reservation: candidate_reservation,
                    attached_pcm_runtime: Some(candidate_runtime),
                    ..
                } = &mut candidate.data
                else {
                    unreachable!("a staged synchronized candidate always retains its prepared runtime");
                };
                if let Some(overlays) = file_overlays {
                    candidate_runtime.file_overlays.set(overlays).expect("new file output");
                }
                // Keep the output budget held until authorized renewal or explicit release.
                candidate_runtime.apply_output_budget(OutputPlaybackBudget::Hold);
                *candidate_reservation = Some((reservation_manager, output_reservation));
                if let Some(deadline) = candidate.seek_output_deadline {
                    Self::schedule_seek_output_expiry(
                        &myself,
                        &mut candidate,
                        Arc::clone(&state.lifecycle_clock),
                        execution,
                        deadline,
                    );
                }

                // 6. 候选全部就绪，清理旧 pipeline 并原子替换
                #[cfg(not(feature = "sync-kernel"))]
                Self::cleanup_precise_sync(state, &session_id);
                if candidate.file.is_none() {
                    state.file_sessions.remove(&session_id);
                }
                let old = state.pipelines.insert(session_id.clone(), candidate);
                if let Some(old) = old {
                    // 旧 pipeline（已清理资源）自然 drop
                    drop(old);
                }

                // 7. 替换成功后发布新 runtime 到全局 registry（不在 staging 阶段写入，避免 cleanup 误删）
                if let Some(new_pipeline) = state.pipelines.get(&session_id) {
                    let runtime = {
                        let PipelineData {
                            attached_pcm_runtime, ..
                        } = &new_pipeline.data;
                        attached_pcm_runtime.as_ref()
                    };
                    if let Some(runtime) = runtime {
                        PCM_STREAM_REGISTRY.insert((state.device_id.clone(), session_id.clone()), Arc::clone(runtime));
                    }
                }

                let receipt = match &state.pipelines[&session_id].data {
                    PipelineData {
                        attached_pcm_runtime: Some(runtime),
                        ..
                    } => runtime.attach_receipt(),
                    _ => unreachable!("successful attach installs the original runtime"),
                };
                let _ = reply.send(Ok(receipt));
            }

            LocalDeviceMessage::RemoteRendererClockReady { .. }
            | LocalDeviceMessage::RemoteZoneStreamAttachProgress { .. }
            | LocalDeviceMessage::RemoteSeekRetirementResolved { .. } => {}

            LocalDeviceMessage::PrepareOutputAudio {
                session_id,
                execution,
                chunks,
                eof,
                cancelled,
                reply,
            } => {
                let result = if cancelled.is_cancelled() {
                    Err(anyhow::anyhow!("output audio preparation was cancelled"))
                } else {
                    state
                        .pipelines
                        .get(&session_id)
                        .filter(|pipeline| {
                            pipeline.current_binding() == Some(execution) && pipeline.cleanup_binding().is_none()
                        })
                        .and_then(|pipeline| pipeline.data.attached_pcm_runtime.as_ref())
                        .context("prepared audio binding is stale")
                        .and_then(|runtime| runtime.prepare_pcm_prefix(chunks, eof))
                };
                let _ = reply.send(result);
            }

            LocalDeviceMessage::ScheduleStart {
                session_id,
                stream_id,
                generation,
                participant_epoch,
                execution_id,
                authority_revision,
                mapping,
                reply,
            } => {
                if !Self::accepts_sync_binding(state, &session_id, stream_id, generation, participant_epoch) {
                    let _ = reply.send(Err(anyhow::anyhow!("stale sync schedule")));
                    return Ok(());
                }
                let pipeline = match state.pipelines.get_mut(&session_id) {
                    Some(p) => p,
                    None => {
                        let _ = reply.send(Err(anyhow::anyhow!("pipeline not found for session {session_id}")));
                        return Ok(());
                    }
                };
                // 提前计算 broadcast_transport_format，避免后续在 &mut pipeline.data 借用中冲突
                let broadcast_transport_format = Self::attached_pcm_transport_format(pipeline);
                let cleanup_pending = pipeline.cleanup_binding().is_some()
                    || pipeline
                        .seek_output_deadline
                        .is_some_and(|deadline| state.lifecycle_clock.now() >= deadline);
                if broadcast_transport_format.is_none_or(|(rate, _)| rate != mapping.transport_sample_rate_hz)
                    || mapping.transport_sample_rate_hz == 0
                    || mapping.timeline_origin_zone_us < 0
                {
                    let _ = reply.send(Err(anyhow::anyhow!("invalid precise execution mapping")));
                    return Ok(());
                }
                let scope = ExecutionLivenessScope {
                    stream_id,
                    generation,
                    participant_epoch,
                    execution_id,
                    authority_revision,
                };
                let renderer_terminal_zone = pipeline.zone_ref.clone();
                let renderer_terminal_device_id = state.device_id.clone();

                let PipelineData {
                    broadcast_sender,
                    push_stop_flag,
                    attached_pcm_runtime,
                    precise_output_open,
                    broadcast_consumer_handle,
                    ..
                } = &mut pipeline.data;
                let is_broadcaster = broadcast_sender.is_some();
                tracing::info!(
                    device_id = %state.device_id,
                    %stream_id,
                    generation,
                    participant_epoch,
                    %execution_id,
                    authority_revision,
                    timeline_origin_zone_us = mapping.timeline_origin_zone_us,
                    is_broadcast = is_broadcaster,
                    "ScheduleStart 接受"
                );

                let Some(runtime) = attached_pcm_runtime.as_ref().map(Arc::clone) else {
                    let _ = reply.send(Err(anyhow::anyhow!("canonical audio runtime is missing")));
                    return Ok(());
                };
                if runtime.defers_start() {
                    if cleanup_pending || !runtime.is_active() || runtime.output_failure().is_some() {
                        let _ = reply.send(Err(anyhow::anyhow!("prepared output binding is inactive")));
                        return Ok(());
                    }
                    if let Some((installed_scope, installed_mapping)) = runtime.installed_execution() {
                        let result = if installed_scope == scope && installed_mapping == mapping {
                            Ok(())
                        } else {
                            Err(anyhow::anyhow!("prepared output already has a different schedule"))
                        };
                        let _ = reply.send(result);
                        return Ok(());
                    }
                    if pipeline.file.as_ref().is_some_and(|file| file.input.is_none()) {
                        let _ = reply.send(Err(anyhow::anyhow!("prepared file input is missing")));
                        return Ok(());
                    }
                }

                // Resolve every fallible consumer input before arming the canonical player. Once
                // armed, the remaining timeline and task-handle updates are infallible commits.
                let broadcast_consumer = if *precise_output_open {
                    match broadcast_sender.clone() {
                        Some(sender) => match broadcast_transport_format {
                            Some((track_rate, _)) => Some((sender, track_rate)),
                            None => {
                                tracing::warn!(
                                    device_id = %state.device_id,
                                    %stream_id,
                                    generation,
                                    participant_epoch,
                                    "ScheduleStart 被拒绝: 缺少有效的 attached transport_metadata"
                                );
                                let _ = reply.send(Err(anyhow::anyhow!("missing validated transport metadata")));
                                return Ok(());
                            }
                        },
                        None => None,
                    }
                } else {
                    None
                };

                if let Err(error) = runtime.arm_scheduled_start(mapping.timeline_origin_zone_us) {
                    tracing::warn!(
                        device_id = %state.device_id,
                        %stream_id,
                        generation,
                        participant_epoch,
                        timeline_origin_zone_us = mapping.timeline_origin_zone_us,
                        %error,
                        "ScheduleStart 被 canonical Sendspin scheduled-start 拒绝"
                    );
                    let _ = reply.send(Err(error));
                    return Ok(());
                }
                if let Err(error) = runtime.schedule_pcm_prefix(mapping.timeline_origin_zone_us) {
                    tracing::warn!(device_id = %state.device_id, %error, "failed to queue the prepared audio prefix");
                    let _ = reply.send(Err(error));
                    return Ok(());
                }

                let callback: Arc<
                    dyn Fn(
                            crate::music_player::sendspin_adapter::output::RendererTerminalObservation,
                            Option<lianyin_share::structs::request::PlaybackOutputFailure>,
                        ) + Send
                        + Sync,
                > = if let Some(zone) = renderer_terminal_zone {
                    let terminal_mapping = mapping.clone();
                    let terminal_scope = scope;
                    let terminal_device_id = renderer_terminal_device_id;
                    Arc::new(move |observation, failure| {
                        if let Some(boundary_zone_us) = terminal_mapping.project_media_boundary(observation.boundary_us)
                        {
                            let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(
                                crate::music_player::types::PreciseExecutionEvent::PresentationBoundary {
                                    execution_id: terminal_scope.execution_id,
                                    authority_revision: terminal_scope.authority_revision,
                                    device_id: terminal_device_id.clone(),
                                    participant_epoch: terminal_scope.participant_epoch,
                                    boundary_zone_us,
                                },
                            ));
                        }
                        let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(
                            crate::music_player::types::PreciseExecutionEvent::ParticipantFailed {
                                execution_id: terminal_scope.execution_id,
                                authority_revision: terminal_scope.authority_revision,
                                device_id: terminal_device_id.clone(),
                                participant_epoch: terminal_scope.participant_epoch,
                                failure: failure
                                    .map(Into::into)
                                    .unwrap_or(crate::music_player::types::PreciseParticipantFailure::RendererTerminal),
                            },
                        ));
                    })
                } else {
                    // Remote receivers have no local Zone actor, but the watch must still sample
                    // their sync diagnostics. They do not emit local Zone terminal events.
                    Arc::new(|_, _| {})
                };
                let decoded_progress = pipeline.file.as_ref().map(|file| Arc::clone(&file.decoded_progress));
                if let Err(error) = runtime.install_renderer_terminal_watch(decoded_progress, callback) {
                    tracing::warn!(device_id = %state.device_id, %error, "failed to install renderer terminal watch");
                    let _ = reply.send(Err(error));
                    return Ok(());
                }

                if let Some(file) = &mut pipeline.file
                    && let Some(input) = file.input.take()
                {
                    push_stop_flag.store(false, Ordering::Release);
                    let job = state
                        .file_feeds
                        .spawn(
                            input,
                            file.identity.clone(),
                            file.binding.clone(),
                            mapping.clone(),
                            Arc::clone(&runtime),
                            Arc::clone(push_stop_flag),
                        )
                        .await;
                    match job {
                        Ok(job) => *broadcast_consumer_handle = Some(job),
                        Err(error) => {
                            let _ = reply.send(Err(error));
                            return Ok(());
                        }
                    }
                }
                runtime.install_execution(scope, mapping.clone());

                // Phase B: subscribe to Zone broadcast + start per-device consumer
                if *precise_output_open {
                    if let Some((broadcast_sender_val, track_rate)) = broadcast_consumer {
                        // 重置 stop_flag：上轮 Clear 可能已将其设为 true，新 consumer 需要干净标志
                        push_stop_flag.store(false, Ordering::Release);
                        // 中止旧 consumer：暂停/恢复或 Seek 重建时新 ScheduleStart 会创建新 consumer，
                        // 旧 consumer 必须中止，否则会双流叠加导致 receiver_count>1、队列溢出、破音
                        let prev_receiver_count_before_abort = broadcast_sender_val.receiver_count();
                        if let Some(old_handle) = broadcast_consumer_handle.take() {
                            old_handle.abort();
                            tracing::debug!(
                                device_id = %state.device_id,
                                prev_receiver_count = prev_receiver_count_before_abort,
                                "PreciseSync: old consumer aborted"
                            );
                        }
                        let mut chunk_rx = broadcast_sender_val.subscribe();
                        let receiver_count = broadcast_sender_val.receiver_count();
                        tracing::debug!(
                            device_id = %state.device_id,
                            receiver_count,
                            "PreciseSync: consumer subscribed to Zone broadcast"
                        );
                        let stop_flag = Arc::clone(push_stop_flag);
                        let device_id_consumer = state.device_id.clone();
                        let myself_consumer = myself.clone();
                        let runtime_truth_consumer = Arc::clone(&runtime);
                        let zone_ref_consumer = pipeline.zone_ref.clone();
                        let session_id_consumer = session_id.clone();
                        let execution_id_consumer = execution_id;
                        let authority_revision_consumer = authority_revision;
                        let participant_epoch_consumer = participant_epoch;
                        let mapping_consumer = mapping.clone();

                        let consumer_handle = tokio::spawn(async move {
                            const CONSUMER_DIAGNOSTIC_INTERVAL_CHUNKS: u64 = 200;
                            let mut chunks_received: u64 = 0;
                            let mut stopped = false;
                            let mut errored = false;
                            let mut failure = crate::music_player::types::PreciseParticipantFailure::TransportMalformed;
                            let mut runtime_error_message = None;

                            loop {
                                let chunk = match Self::precise_sync_receive_chunk(
                                    &mut chunk_rx,
                                    &stop_flag,
                                    &device_id_consumer,
                                )
                                .await
                                {
                                    Ok(Some(chunk)) => chunk,
                                    Ok(None) => {
                                        stopped = true;
                                        break;
                                    }
                                    Err(error) => {
                                        failure = crate::music_player::types::PreciseParticipantFailure::TransportDisconnected;
                                        runtime_error_message = Some(error.to_string());
                                        errored = true;
                                        break;
                                    }
                                };

                                if stop_flag.load(Ordering::Acquire) {
                                    stopped = true;
                                    break;
                                }

                                if Self::precise_sync_is_eof_marker(&chunk) {
                                    if let Err(error) = runtime_truth_consumer.finish_pcm_input() {
                                        failure = Self::precise_pcm_enqueue_failure(
                                            &error,
                                            runtime_truth_consumer.output_failure(),
                                        );
                                        runtime_error_message = Some(format!("canonical PCM finish failed: {error}"));
                                        errored = true;
                                    }
                                    break;
                                }

                                chunks_received += 1;

                                let input_frames = match chunk.validate_semantics() {
                                    Ok(semantics) => semantics.frame_count,
                                    Err(error) => {
                                        tracing::error!(
                                            device_id = %device_id_consumer,
                                            error = %error,
                                            bytes = chunk.data.len(),
                                            "precise sync transport chunk failed semantic validation"
                                        );
                                        runtime_error_message = Some(format!(
                                            "precise sync transport chunk failed semantic validation: {error}"
                                        ));
                                        errored = true;
                                        break;
                                    }
                                };

                                if let Err(error) = runtime_truth_consumer.enqueue_pcm(chunk) {
                                    failure = Self::precise_pcm_enqueue_failure(
                                        &error,
                                        runtime_truth_consumer.output_failure(),
                                    );
                                    runtime_error_message = Some(format!("canonical PCM enqueue failed: {error}"));
                                    errored = true;
                                    break;
                                }
                                if chunks_received == 1 {
                                    tracing::debug!(
                                        device_id = %device_id_consumer,
                                        chunks_received,
                                        track_rate,
                                        input_frames,
                                        "PreciseSync transport chunk 已直接进入 canonical Sendspin player"
                                    );
                                } else if chunks_received % CONSUMER_DIAGNOSTIC_INTERVAL_CHUNKS == 0 {
                                    tracing::trace!(
                                        device_id = %device_id_consumer,
                                        chunks_received,
                                        track_rate,
                                        input_frames,
                                        "PreciseSync consumer pacing"
                                    );
                                }
                            }

                            if !stopped {
                                if let (Some(zone), Ok(source_boundary)) =
                                    (&zone_ref_consumer, runtime_truth_consumer.media_boundary_us())
                                {
                                    if let Some(boundary_zone_us) =
                                        mapping_consumer.project_media_boundary(source_boundary)
                                    {
                                        let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(
                                            crate::music_player::types::PreciseExecutionEvent::PresentationBoundary {
                                                execution_id: execution_id_consumer,
                                                authority_revision: authority_revision_consumer,
                                                device_id: device_id_consumer.clone(),
                                                participant_epoch: participant_epoch_consumer,
                                                boundary_zone_us,
                                            },
                                        ));
                                    }
                                }
                            }
                            if errored {
                                if let Some(zone) = &zone_ref_consumer {
                                    let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(
                                        crate::music_player::types::PreciseExecutionEvent::ParticipantFailed {
                                            execution_id: execution_id_consumer,
                                            authority_revision: authority_revision_consumer,
                                            device_id: device_id_consumer.clone(),
                                            participant_epoch: participant_epoch_consumer,
                                            failure,
                                        },
                                    ));
                                }
                            }

                            if let Some(message) = runtime_error_message {
                                stop_flag.store(true, Ordering::Release);
                                runtime_truth_consumer.deactivate();
                                let _ = myself_consumer.cast(LocalDeviceMessage::RuntimeError {
                                    session_id: Some(session_id_consumer),
                                    msg: message,
                                });
                            }

                            let drain_completion =
                                Self::precise_sync_drain_completion(stopped, errored, chunks_received);
                            if Self::precise_sync_should_report_device_track_finished(stopped, errored, chunks_received)
                            {
                                tracing::debug!(device_id = %device_id_consumer, chunks_received, "consumer drain 完成（自然结束）");
                            } else {
                                match drain_completion {
                                    PreciseSyncDrainCompletion::NaturalFinish => {}
                                    PreciseSyncDrainCompletion::Stopped => {
                                        tracing::debug!(device_id = %device_id_consumer, chunks_received, "consumer drain: 由 stop_flag 触发停止（不通知切歌）");
                                    }
                                    PreciseSyncDrainCompletion::Errored => {
                                        tracing::error!(device_id = %device_id_consumer, chunks_received, "consumer drain: 运行时错误停止（不通知切歌）");
                                    }
                                    PreciseSyncDrainCompletion::Empty => {
                                        tracing::warn!(device_id = %device_id_consumer, "consumer drain: 未收到任何 chunk");
                                    }
                                }
                            }
                        });

                        // Store consumer handle for cleanup
                        *broadcast_consumer_handle = Some(consumer_handle);
                    }
                }

                tracing::debug!(device_id = %state.device_id, "PreciseSync: broadcast consumer started + cpal gate activated");

                // 注意：PreciseSync broadcaster 不应在此 seek（Stream buffer 负责时间对齐），
                // 保留此检查为防御性编程，防止未来 Attach 序列变化导致重复 seek。
                let _ = reply.send(Ok(()));
            }

            LocalDeviceMessage::ReleasePreparedOutput {
                session_id,
                scope,
                mapping,
                gain,
                output_budget,
                reply,
            } => {
                let result = Self::release_prepared_output(state, &session_id, scope, &mapping, gain, output_budget);
                let _ = reply.send(result);
            }

            LocalDeviceMessage::ClearZoneStream {
                member_only,
                session_id,
                stream_id,
                generation,
                participant_epoch,
                reply,
            } => {
                let execution = StreamExecutionTuple::new(stream_id, generation, participant_epoch);
                let _ = reply.send(Self::clear_zone_stream(state, &session_id, execution, member_only).await);
            }

            LocalDeviceMessage::RetireUnscheduledZoneStream {
                session_id,
                execution,
                zone_id,
                reply,
            } => {
                // ScheduleStart and this check-and-release share the output actor.
                let replaceable = state.pipelines.get(&session_id).is_none_or(|pipeline| {
                    pipeline.cleanup_binding().is_none()
                        && pipeline.retained_seek_output.is_none()
                        && match &pipeline.data.attached_pcm_runtime {
                            None => true,
                            Some(runtime) => {
                                runtime.execution() == execution
                                    && pipeline
                                        .data
                                        .output_scope
                                        .as_ref()
                                        .is_some_and(|scope| !scope.is_local() && scope.zone_id == zone_id)
                                    && runtime.is_unscheduled_preparation()
                            }
                        }
                });
                let result = if replaceable {
                    Self::clear_zone_stream(state, &session_id, execution, true).await
                } else {
                    Err(anyhow::anyhow!("output cannot exit as an unscheduled preparation"))
                };
                let _ = reply.send(result);
            }

            LocalDeviceMessage::RenewExecutionLiveness {
                session_id,
                scope,
                output_budget,
                reply,
            } => {
                let terminal = state
                    .pipelines
                    .get(&session_id)
                    .and_then(|pipeline| pipeline.output_termination(scope))
                    .or_else(|| {
                        state
                            .cleared_generations
                            .get(&session_id)
                            .and_then(|entry| entry.finalization.clone())
                            .filter(|result| result.scope == scope)
                            .and_then(|result| result.termination())
                    });
                if let Some(fact) = terminal {
                    let _ = reply.send(
                        lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(fact),
                    );
                    return Ok(());
                }
                let now = state.lifecycle_clock.now();
                // Rejection must not secretly extend the remote lease. Sample the
                // exact execution before committing its deadline or watchdog.
                let ack = state
                    .pipelines
                    .get(&session_id)
                    .and_then(|pipeline| pipeline.execution_liveness_ack(scope));
                let accepted = if ack.is_none() {
                    false
                } else if let Some(pipeline) = state.pipelines.get_mut(&session_id) {
                    if pipeline.current_binding() != Some(execution_tuple(scope))
                        || pipeline.cleanup_binding().is_some()
                        || pipeline.seek_output_deadline.is_some_and(|deadline| now >= deadline)
                    {
                        false
                    } else if let Some(grant) = pipeline.execution_liveness.as_mut() {
                        grant.renew(scope, now)
                    } else {
                        pipeline.execution_liveness = Some(ExecutionLivenessGrant::new(scope, now));
                        true
                    }
                } else {
                    false
                };
                let response = if accepted {
                    let mut ack = ack.expect("accepted renewal has an exact execution sample");
                    if let Some(PerSessionPipeline {
                        data:
                            PipelineData {
                                attached_pcm_runtime: Some(runtime),
                                ..
                            },
                        ..
                    }) = state.pipelines.get(&session_id)
                    {
                        let feedback = runtime.output_latency_feedback(output_budget);
                        if output_budget.is_some() || feedback.file_mix_lead_us.is_some() {
                            ack.latency = Some(feedback);
                        }
                    }
                    lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)
                } else {
                    lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Rejected
                };
                if accepted && let Some(pipeline) = state.pipelines.get_mut(&session_id) {
                    pipeline.seek_output_deadline = None;
                    if let Some(previous) = pipeline.execution_liveness_watchdog.take() {
                        previous.abort();
                    }
                    let myself = myself.clone();
                    let session_id = session_id.clone();
                    let lifecycle_clock = Arc::clone(&state.lifecycle_clock);
                    let deadline = pipeline
                        .execution_liveness
                        .as_ref()
                        .map(ExecutionLivenessGrant::deadline)
                        .expect("accepted liveness installs a deadline");
                    pipeline.execution_liveness_watchdog = Some(tokio::spawn(async move {
                        lifecycle_clock.wait_until(deadline).await;
                        let _ = myself.cast(LocalDeviceMessage::ExecutionLivenessExpired { session_id, scope });
                    }));
                }
                let _ = reply.send(response);
            }

            LocalDeviceMessage::ExecutionLivenessExpired { session_id, scope } => {
                let now = state.lifecycle_clock.now();
                let expired = state
                    .pipelines
                    .get_mut(&session_id)
                    .and_then(|pipeline| pipeline.execution_liveness.as_mut())
                    .is_some_and(|grant| grant.scope() == scope && (!grant.has_audio_resources() || grant.expire(now)));
                if !expired {
                    return Ok(());
                }
                if let Err(error) = Self::finalize_precise_output(state, &session_id).await {
                    tracing::error!(device_id = %state.device_id, %session_id, %error, "execution liveness expiry teardown remains retryable");
                    Self::schedule_expired_execution_cleanup_retry(&myself, state, session_id, scope);
                    return Ok(());
                }
                state.pipelines.remove(&session_id);
                if session_id.is_scoped_local_precise() {
                    state.file_sessions.remove(&session_id);
                }
            }

            LocalDeviceMessage::RetainedSeekOutputExpired { session_id, execution } => {
                let now = state.lifecycle_clock.now();
                let expired = state.pipelines.get_mut(&session_id).is_some_and(|pipeline| {
                    if pipeline.current_binding().or_else(|| pipeline.cleanup_binding()) != Some(execution)
                        || pipeline.seek_output_deadline.is_none_or(|deadline| now < deadline)
                    {
                        return false;
                    }
                    pipeline.data.cleanup_pending_execution = Some(execution);
                    true
                });
                if !expired {
                    return Ok(());
                }
                if let Err(error) = Self::finalize_precise_output(state, &session_id).await {
                    tracing::error!(device_id = %state.device_id, %session_id, %error, "reused output expiry teardown remains retryable");
                    let pipeline = state
                        .pipelines
                        .get_mut(&session_id)
                        .expect("expired output still owns cleanup");
                    Self::schedule_seek_output_expiry(
                        &myself,
                        pipeline,
                        Arc::clone(&state.lifecycle_clock),
                        execution,
                        now.saturating_add(Duration::from_millis(250)),
                    );
                    return Ok(());
                }
                let cleared = state.cleared_generations.entry(session_id.clone()).or_default();
                cleared.retirement.retire(execution, false);
                Self::remove_precise_pipeline(state, &session_id);
            }

            LocalDeviceMessage::RetireSeekOutput {
                session_id,
                scope,
                reply,
            } => {
                let response = match Self::retire_seek_output(state, &session_id, scope).await {
                    Ok(Some(result)) => TeardownZoneExecutionResponse::MediaRetired(result.media_retired_ack()),
                    result => {
                        if let Err(error) = result {
                            tracing::debug!(%session_id, %error, "retained output unavailable, finalizing original binding");
                        }
                        Self::teardown_zone_execution(&myself, state, &session_id, scope, false).await
                    }
                };
                let _ = reply.send(response);
            }

            LocalDeviceMessage::TeardownZoneExecution {
                member_only,
                session_id,
                scope,
                reply,
            } => {
                let response = Self::teardown_zone_execution(&myself, state, &session_id, scope, member_only).await;
                let _ = reply.send(response);
            }

            LocalDeviceMessage::EvictPipeline {
                session_id,
                reason,

                reply,
            } => {
                tracing::info!(device_id = %state.device_id, %session_id, %reason, "EvictPipeline");
                match state.pipelines.get(&session_id).map(|pipeline| &pipeline.data) {
                    Some(_) => {
                        if let Err(error) = Self::finalize_precise_output(state, &session_id).await {
                            if let Some(reply) = reply {
                                let _ = reply.send(Err(OutputExecutionTeardownError::Other(error)));
                            }
                            return Ok(());
                        }
                    }

                    None => {}
                }
                Self::evict_pipeline(state, &session_id, &reason);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(()));
                }
            }

            LocalDeviceMessage::ListRemotePipelineSessions { reply } => {
                let mut sessions = state
                    .pipelines
                    .keys()
                    .filter(|session_id| !session_id.is_local_reserved())
                    .cloned()
                    .collect::<Vec<_>>();
                sessions.sort_by(|left, right| left.as_ref().cmp(right.as_ref()));
                let _ = reply.send(sessions);
            }

            LocalDeviceMessage::SetZoneRef { session_id, zone_ref } => {
                if let Some(pipeline) = state.pipelines.get_mut(&session_id) {
                    pipeline.zone_ref = Some(zone_ref);
                }
            }

            LocalDeviceMessage::RuntimeError { session_id, msg } => {
                Self::handle_runtime_error(state, session_id, msg).await;
            }

            LocalDeviceMessage::ResetGenerationTombstone => {
                // 全局清除所有 session tombstone（核选项）。
                // 当前产品代码不再调用此消息（新 session 天然隔离），
                // 保留用于测试和未来可能的全局重置场景。
                // 生产路径中如需 per-session 重置，应使用带 session_id 的新消息。
                state.cleared_generations.clear();
            }
        }
        Ok(())
    }

    async fn post_stop(&self, _myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        tracing::info!(device_id = %state.device_id, "LocalDevice 停止");
        let all_sids: Vec<SessionId> = state.pipelines.keys().cloned().collect();
        for sid in &all_sids {
            let teardown_proven = match state.pipelines.get(sid).map(|pipeline| &pipeline.data) {
                Some(_) => match Self::finalize_precise_output(state, sid).await {
                    Ok(_) => true,
                    Err(error) => {
                        tracing::warn!(%sid, %error, "retrying original output finalization during shutdown");
                        match Self::finalize_precise_output(state, sid).await {
                            Ok(_) => true,
                            Err(error) => {
                                tracing::error!(%sid, %error, "shutdown output cleanup remains unproven");
                                false
                            }
                        }
                    }
                },

                None => true,
            };
            if teardown_proven {
                Self::evict_pipeline(state, sid, &SessionLifecycleReason::Shutdown);
            } else {
                tracing::error!(device_id = %state.device_id, %sid, teardown_proven, "LocalDevice post_stop could not prove output cleanup");
            }
        }
        // All pipelines have received cancellation before waiting for their
        // actual load workers, including workers whose pipelines were evicted.
        state.file_sessions.clear();
        state.source_worker_tasks.join(true).await;
        Ok(())
    }
}

impl LocalDevice {
    async fn clear_zone_stream(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
        execution: StreamExecutionTuple,
        member_only: bool,
    ) -> Result<()> {
        if let Some(file_session) = state.file_sessions.get_mut(session_id) {
            file_session.cancel_preparation(execution);
        }
        let Some(pipeline) = state.pipelines.get_mut(session_id) else {
            // Fence late Attach even when the original task never opened a renderer.
            if session_id.is_scoped_local_precise() {
                state.file_sessions.remove(session_id);
            }
            state
                .cleared_generations
                .entry(session_id.clone())
                .or_default()
                .retirement
                .retire(execution, member_only);
            return Ok(());
        };
        let binding = pipeline
            .current_binding()
            .or_else(|| pipeline.cleanup_binding())
            .or_else(|| {
                pipeline
                    .retained_seek_output
                    .as_ref()
                    .map(|retained| retained.execution())
            });
        if binding != Some(execution) {
            // An exact clear cannot mutate a different execution.
            return Ok(());
        }
        pipeline.data.cleanup_pending_execution = Some(execution);
        if pipeline.retained_seek_output.is_some() {
            Self::finalize_precise_output(state, session_id).await?;
            Self::remove_precise_pipeline(state, session_id);
            return Ok(());
        }
        let reservation = pipeline.data.output_reservation.clone();
        if let Err(error) = Self::try_cleanup_precise_sync(state, session_id) {
            if let Some((manager, _)) = reservation {
                let _ = manager.cast(DeviceManagerMessage::RetryOutputRouteFailureDeliveries);
            }
            return Err(error);
        }
        if let Some((manager, reservation)) = reservation {
            match call!(manager, |reply| DeviceManagerMessage::ReleasePreciseOutputReservation {
                reservation,
                reply: Some(reply),
            }) {
                Ok(true) => {}
                Ok(false) => anyhow::bail!("DeviceManager rejected exact output-slot release"),
                Err(error) => anyhow::bail!("DeviceManager output-slot release failed: {error}"),
            }
        }
        // Remove the reservation from the pipeline before its Drop runs.
        if let Some(pipeline) = state.pipelines.get_mut(session_id) {
            pipeline.data.output_reservation = None;
            pipeline.data.cleanup_pending_execution = None;
        }
        state
            .cleared_generations
            .entry(session_id.clone())
            .or_default()
            .retirement
            .retire(execution, member_only);
        state.pipelines.remove(session_id);
        if session_id.is_scoped_local_precise() {
            state.file_sessions.remove(session_id);
        }
        Ok(())
    }

    fn release_prepared_output(
        state: &LocalDeviceState,
        session_id: &SessionId,
        scope: ExecutionLivenessScope,
        mapping: &PreciseExecutionMapping,
        gain: f32,
        output_budget: OutputPlaybackBudget,
    ) -> Result<()> {
        let pipeline = state
            .pipelines
            .get(session_id)
            .context("prepared output session is missing")?;
        anyhow::ensure!(
            pipeline.current_binding()
                == Some(StreamExecutionTuple::new(
                    scope.stream_id,
                    scope.generation,
                    scope.participant_epoch
                ))
                && pipeline.cleanup_binding().is_none(),
            "prepared output binding is stale"
        );
        let runtime = pipeline
            .data
            .attached_pcm_runtime
            .as_ref()
            .context("prepared output runtime is missing")?;
        anyhow::ensure!(
            runtime
                .installed_execution()
                .is_some_and(|(installed_scope, installed_mapping)| {
                    installed_scope == scope && &installed_mapping == mapping
                }),
            "prepared output release does not match the installed schedule"
        );
        anyhow::ensure!(
            runtime.is_active() && runtime.output_failure().is_none(),
            "prepared output runtime is inactive"
        );
        let now = state.lifecycle_clock.now();
        anyhow::ensure!(
            pipeline
                .execution_liveness
                .as_ref()
                .is_some_and(|grant| grant.scope() == scope && grant.is_alive(now)),
            "prepared output liveness grant is missing or expired"
        );
        runtime.release_prepared_output(mapping.timeline_origin_zone_us, gain, output_budget)
    }

    // One retained item per call; never drain ahead or invent sender-time expiry.
    async fn precise_sync_receive_chunk(
        rx: &mut tokio::sync::broadcast::Receiver<crate::music_player::sync::pcm_chunk::SyncPcmChunk>,
        stop: &AtomicBool,
        device_id: &str,
    ) -> anyhow::Result<Option<crate::music_player::sync::pcm_chunk::SyncPcmChunk>> {
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            match rx.recv().await {
                Ok(chunk) => return Ok(Some(chunk)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!(%device_id, n, "PCM broadcast lagged; continuing retained chunks");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    if stop.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    anyhow::bail!("broadcast channel closed before EOF marker");
                }
            }
        }
    }

    fn precise_pcm_enqueue_failure(
        error: &anyhow::Error,
        fault: Option<lianyin_share::structs::request::PlaybackOutputFailure>,
    ) -> crate::music_player::types::PreciseParticipantFailure {
        use crate::music_player::sendspin_adapter::pcm::{CanonicalPcmEnqueueError, Gate0PcmEnqueueOutcome};
        use crate::music_player::types::PreciseParticipantFailure;
        use sendspin::audio::EnqueueOutcome;
        match error.downcast_ref::<CanonicalPcmEnqueueError>() {
            Some(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Closed))) => {
                if fault == Some(lianyin_share::structs::request::PlaybackOutputFailure::RouteInvalidated) {
                    PreciseParticipantFailure::RouteInvalidated
                } else {
                    PreciseParticipantFailure::RendererTerminal
                }
            }
            Some(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::StaleScope))) => {
                PreciseParticipantFailure::RendererTerminal
            }
            Some(CanonicalPcmEnqueueError(Gate0PcmEnqueueOutcome::Enqueue(EnqueueOutcome::Full { .. }))) => {
                PreciseParticipantFailure::PcmStreamFailed
            }
            _ => PreciseParticipantFailure::TransportMalformed,
        }
    }

    fn schedule_expired_execution_cleanup_retry(
        myself: &ActorRef<LocalDeviceMessage>,
        state: &mut LocalDeviceState,
        session_id: SessionId,
        scope: ExecutionLivenessScope,
    ) {
        let lifecycle_clock = Arc::clone(&state.lifecycle_clock);
        let retry_at = lifecycle_clock.now().saturating_add(Duration::from_millis(250));
        let Some(pipeline) = state.pipelines.get_mut(&session_id) else {
            return;
        };
        let Some(grant) = pipeline.execution_liveness.as_mut() else {
            return;
        };
        if grant.scope() != scope {
            return;
        }
        // Once teardown has started, renewal must not revive an execution whose
        // renderer or output-slot cleanup is still owned by this actor.
        grant.invalidate();
        if let Some(previous) = pipeline.execution_liveness_watchdog.take() {
            previous.abort();
        }
        let myself = myself.clone();
        pipeline.execution_liveness_watchdog = Some(tokio::spawn(async move {
            lifecycle_clock.wait_until(retry_at).await;
            let _ = myself.cast(LocalDeviceMessage::ExecutionLivenessExpired { session_id, scope });
        }));
    }

    async fn release_pipeline_output_slot(state: &mut LocalDeviceState, session_id: &SessionId) -> Result<()> {
        let reservation = state.pipelines.get(session_id).and_then(|pipeline| {
            let PipelineData { output_reservation, .. } = &pipeline.data;
            output_reservation.clone()
        });
        let Some((manager, reservation)) = reservation else {
            return Ok(());
        };
        let release = call!(manager, |reply| DeviceManagerMessage::ReleasePreciseOutputReservation {
            reservation,
            reply: Some(reply),
        });
        match release {
            Ok(true) => {
                if let Some(pipeline) = state.pipelines.get_mut(session_id) {
                    {
                        let PipelineData { output_reservation, .. } = &mut pipeline.data;
                        *output_reservation = None;
                    }
                }
                Ok(())
            }
            Ok(false) => anyhow::bail!("DeviceManager rejected exact output-slot release"),
            Err(error) => anyhow::bail!("DeviceManager output-slot release failed: {error}"),
        }
    }

    async fn release_pipeline_output_slot_with_handoff(
        state: &mut LocalDeviceState,
        session_id: &SessionId,
    ) -> Result<()> {
        let is_precise = state.pipelines.get(session_id).is_some_and(|pipeline| {
            matches!(
                &pipeline.data,
                PipelineData {
                    output_reservation: Some(_),
                    ..
                }
            )
        });
        let release_result = Self::release_pipeline_output_slot(state, session_id).await;
        if release_result.is_ok() {
            return Ok(());
        }
        if !is_precise {
            return release_result;
        }
        let held = state.pipelines.get(session_id).and_then(|pipeline| {
            let PipelineData { output_reservation, .. } = &pipeline.data;
            output_reservation.clone()
        });
        let Some((manager, reservation)) = held else {
            return Ok(());
        };
        let handoff = crate::music_player::types::OutputSlotCleanupHandoff {
            reservation,
            teardown_proof: crate::music_player::types::OutputSlotTeardownProof::LocalDevice {
                device_id: state.device_id.clone(),
                actor_instance_id: state.actor_instance_id,
                session_id: session_id.clone(),
            },
        };
        match call!(manager.clone(), |reply| {
            DeviceManagerMessage::HandoffOutputSlotCleanup {
                handoff: handoff.clone(),
                reply: Some(reply),
            }
        }) {
            Ok(outcome) => {
                if outcome == crate::music_player::types::OutputSlotCleanupHandoffOutcome::Stale {
                    anyhow::bail!("output-slot cleanup did not confirm release of the original reservation");
                }
                if let Some(pipeline) = state.pipelines.get_mut(session_id) {
                    {
                        let PipelineData { output_reservation, .. } = &mut pipeline.data;
                        *output_reservation = None;
                    }
                }
                Ok(())
            }
            Err(error) => anyhow::bail!("output-slot cleanup completion unavailable: {error}"),
        }
    }

    /// 每个 LocalDevice 允许的最大远端 pipeline 数。
    pub(super) const MAX_REMOTE_PIPELINES: usize = 8;

    /// 获取指定 session 的 pipeline 的不可变引用。
    pub(super) fn pipeline<'a>(state: &'a LocalDeviceState, session_id: &SessionId) -> Option<&'a PerSessionPipeline> {
        state.pipelines.get(session_id)
    }

    #[cfg(test)]
    pub(super) fn cleared_generation(state: &LocalDeviceState, session_id: &SessionId) -> Generation {
        Self::stream_retirement(state, session_id).generation
    }

    fn stream_retirement(state: &LocalDeviceState, session_id: &SessionId) -> RetiredStreamBindings {
        state
            .cleared_generations
            .get(session_id)
            .map_or_else(RetiredStreamBindings::default, |entry| entry.retirement)
    }

    pub(super) fn set_pipeline_volume(
        state: &LocalDeviceState,
        session_id: &SessionId,
        volume: f32,
        execution: Option<StreamExecutionTuple>,
    ) {
        if let Some(runtime) = state
            .pipelines
            .get(session_id)
            .and_then(|pipeline| pipeline.data.attached_pcm_runtime.as_ref())
            && execution.is_none_or(|scope| runtime.execution() == scope)
        {
            runtime.gain_control().set_linear_gain(volume.clamp(0.0, 1.0));
        }
    }
}

mod error;

mod audio_pipeline;

mod sync_binding;

mod file_supply;
mod remote_stream;
mod seek_output;

#[cfg(test)]
pub(crate) mod tests;
