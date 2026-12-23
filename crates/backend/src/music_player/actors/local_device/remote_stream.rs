use super::*;
use crate::music_player::sendspin_adapter::clock::{CanonicalEndpointClock, EndpointClockCapability};
use crate::music_player::sendspin_adapter::pcm::Gate0AudioPath;
use crate::music_player::types::{
    OutputRouteFailureReason, PreciseAttachError, PreciseDeviceDelayUs, RendererOutputScope, SessionId,
};
use lianyin_share::structs::request::OutputAttachment;
use sendspin::audio::{AudioFormat, Codec};

impl LocalDevice {
    pub(super) async fn attach_precise_sync_consumer(
        state: &mut LocalDeviceState,
        pipeline: &mut PerSessionPipeline,
        session_id: &SessionId,
        output_scope: RendererOutputScope,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
        defer_start: bool,
        runtime_error_target: Option<ActorRef<LocalDeviceMessage>>,
        reuse_output_from: Option<uuid::Uuid>,
    ) -> Result<(), PreciseAttachError> {
        let local_clock = CanonicalEndpointClock::new_local_zone_session();
        Self::attach_canonical_audio_path(
            state,
            pipeline,
            session_id,
            output_scope,
            stream_id,
            generation,
            participant_epoch,
            device_delay,
            target_queue_depth_ms,
            defer_start,
            runtime_error_target,
            reuse_output_from,
            local_clock.capability(),
            None,
        )
        .await
    }

    pub(super) async fn attach_remote_stream_buffer(
        state: &mut LocalDeviceState,
        pipeline: &mut PerSessionPipeline,
        session_id: &SessionId,
        output_scope: RendererOutputScope,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
        defer_start: bool,
        runtime_error_target: Option<ActorRef<LocalDeviceMessage>>,
        endpoint_clock_capability: Option<EndpointClockSessionCapability>,
        reuse_output_from: Option<uuid::Uuid>,
    ) -> Result<(), PreciseAttachError> {
        let Some(capability) =
            endpoint_clock_capability.filter(EndpointClockSessionCapability::is_ready_for_precise_sync)
        else {
            tracing::warn!(
                device_id = %state.device_id,
                %stream_id,
                generation,
                participant_epoch,
                "remote canonical clock is not ready"
            );
            return Err(PreciseAttachError::CapabilityMismatch);
        };
        let clock = capability.clone();
        Self::attach_canonical_audio_path(
            state,
            pipeline,
            session_id,
            output_scope,
            stream_id,
            generation,
            participant_epoch,
            device_delay,
            target_queue_depth_ms,
            defer_start,
            runtime_error_target,
            reuse_output_from,
            clock.clock_capability(),
            Some(capability),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn attach_canonical_audio_path(
        state: &mut LocalDeviceState,
        pipeline: &mut PerSessionPipeline,
        _session_id: &SessionId,
        output_scope: RendererOutputScope,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
        device_delay: PreciseDeviceDelayUs,
        target_queue_depth_ms: i64,
        defer_start: bool,
        _runtime_error_target: Option<ActorRef<LocalDeviceMessage>>,
        reuse_output_from: Option<uuid::Uuid>,
        clock: EndpointClockCapability,
        retained_remote_clock: Option<EndpointClockSessionCapability>,
    ) -> Result<(), PreciseAttachError> {
        let Some((transport_rate, channels)) = Self::attached_pcm_transport_format(pipeline) else {
            return Err(PreciseAttachError::CapabilityMismatch);
        };
        let PipelineData {
            transport_metadata,
            attached_pcm_runtime,
            precise_output_open,
            ..
        } = &mut pipeline.data;
        let Some(metadata) = transport_metadata.clone() else {
            return Err(PreciseAttachError::CapabilityMismatch);
        };
        let source_layout = pipeline
            .file
            .as_ref()
            .map_or(metadata.channel_layout, |file| file.channel_layout());
        let stream_format =
            lianyin_share::structs::sync_types::SyncSampleFormat::new(transport_rate, 32, u16::from(channels));
        let format = AudioFormat {
            codec: Codec::Pcm,
            sample_rate: transport_rate,
            channels,
            bit_depth: 32,
            codec_header: None,
        };
        let clock_sync = match clock.clock_sync() {
            Ok(clock_sync) => clock_sync,
            Err(error) => {
                tracing::warn!(device_id = %state.device_id, %error, "canonical clock capability was fenced");
                return Err(PreciseAttachError::LeaseExpired);
            }
        };
        // Replace only the hardware open in hermetic receiver tests. Admission,
        // reservation, clock fencing and pipeline publication remain production paths.
        #[cfg(test)]
        if state.hermetic_pcm_output {
            *attached_pcm_runtime = Some(Arc::new(
                AttachedPcmStreamRuntime::new_with_device_delay(
                    StreamExecutionTuple::new(stream_id, generation, participant_epoch),
                    metadata,
                    device_delay,
                    target_queue_depth_ms,
                    stream_format,
                    retained_remote_clock,
                )
                .with_hermetic_route(state.output_route.clone().expect("receiver route"), output_scope)
                .and_then(|runtime| match &state.callback_outputs {
                    Some(outputs) => runtime.with_callback_driver(
                        format,
                        source_layout,
                        state.callback_format,
                        clock_sync,
                        state.callback_warmup,
                        outputs,
                    ),
                    None => Ok(runtime),
                })
                .and_then(|runtime| runtime.with_deferred_start(defer_start))
                .map_err(|error| {
                    tracing::warn!(%error, "Precise hardwareless output open failed");
                    PreciseAttachError::OutputRoute(OutputRouteFailureReason::OutputOpenFailed)
                })?,
            ));
            *precise_output_open = true;
            return Ok(());
        }
        let Some(device) = state.cpal_device_handle.clone() else {
            tracing::error!(device_id = %state.device_id, "canonical audio path missing injected device handle");
            return Err(PreciseAttachError::OutputRoute(
                OutputRouteFailureReason::OutputOpenFailed,
            ));
        };
        let Some(route) = state.output_route.clone() else {
            tracing::error!(device_id = %state.device_id, "canonical audio path missing injected output route");
            return Err(PreciseAttachError::OutputRoute(
                OutputRouteFailureReason::OutputOpenFailed,
            ));
        };
        let reused = Self::rebind_seek_output(state, &output_scope, reuse_output_from, |retained| {
            retained.rebind(
                route.clone(),
                device.clone(),
                output_scope.clone(),
                &format,
                source_layout,
                Arc::clone(&clock_sync),
                device_delay,
            )
        })
        .await?;
        let (audio_path, output_attachment) = match reused {
            Some(rebound) => {
                pipeline.seek_output_deadline = Some(rebound.deadline);
                let timing = rebound
                    .path
                    .local_start_window_reader(device_delay)
                    .reused_output_timing(rebound.callback);
                (
                    Ok(rebound.path),
                    OutputAttachment::Reused {
                        previous_execution_id: rebound.execution_id,
                        timing,
                    },
                )
            }
            None => (
                Gate0AudioPath::open_with_delay(
                    route,
                    device,
                    output_scope,
                    format,
                    source_layout,
                    clock_sync,
                    device_delay,
                ),
                OutputAttachment::Opened,
            ),
        };
        let audio_path = match audio_path {
            Ok(path) => path,
            Err(error) => {
                let reason = error.reason();
                tracing::error!(
                    device_id = %state.device_id,
                    transport_rate,
                    channels,
                    %error,
                    ?reason,
                    "failed to open canonical Sendspin audio path"
                );
                return Err(PreciseAttachError::OutputRoute(reason));
            }
        };
        let runtime = AttachedPcmStreamRuntime::with_audio_path(
            StreamExecutionTuple::new(stream_id, generation, participant_epoch),
            metadata,
            device_delay,
            target_queue_depth_ms,
            stream_format,
            audio_path,
            retained_remote_clock,
            output_attachment,
        )
        .with_deferred_start(defer_start)
        .map_err(|error| {
            tracing::debug!(device_id = %state.device_id, %stream_id, %error, "deferred start could not be installed");
            PreciseAttachError::LeaseExpired
        })?;
        *attached_pcm_runtime = Some(Arc::new(runtime));
        *precise_output_open = true;
        tracing::info!(
            device_id = %state.device_id,
            %stream_id,
            generation,
            participant_epoch,
            transport_rate,
            clock_id = clock.diagnostic_id(),
            clock_now_endpoint_us = ?clock.now_endpoint_us().ok(),
            clock_now_zone_us = ?clock.zone_now_us().ok().flatten(),
            local_boottime_us = crate::music_player::sync::monotonic_clock::monotonic_usec(),
            "opened canonical Sendspin synced output"
        );
        Ok(())
    }
}
