use super::*;
use crate::music_player::sendspin_adapter::clock::CanonicalEndpointClock;
use crate::music_player::sendspin_adapter::pcm::Gate0AudioPath;
use lianyin_share::structs::request::OutputAttachment;
use sendspin::audio::{AudioFormat, Codec};

impl LocalDevice {
    pub(super) async fn attach_canonical_audio_path(
        state: &mut LocalDeviceState,
        pipeline: &mut PerSessionPipeline,
        output_scope: RendererOutputScope,
        execution: StreamExecutionTuple,
        settings: PreciseOutputSettings,
        origin: OutputClock,
        defer_start: bool,
        reuse_output_from: Option<uuid::Uuid>,
    ) -> Result<(), PreciseAttachError> {
        let StreamExecutionTuple {
            stream_id,
            generation,
            participant_epoch,
        } = execution;
        let (clock, retained_remote_clock) = match origin {
            OutputClock::Zone => (CanonicalEndpointClock::new_local_zone_session().capability(), None),
            OutputClock::Peer(Some(peer)) if peer.is_ready_for_precise_sync() => (peer.clock_capability(), Some(peer)),
            OutputClock::Peer(_) => {
                tracing::warn!(device_id = %state.device_id, %stream_id, generation, participant_epoch, "remote canonical clock is not ready");
                return Err(PreciseAttachError::CapabilityMismatch);
            }
        };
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
                AttachedPcmStreamRuntime::new_with_settings(
                    execution,
                    metadata,
                    settings,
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
                &settings,
            )
        })
        .await?;
        let (audio_path, output_attachment) = match reused {
            Some(rebound) => {
                pipeline.seek_output_deadline = Some(rebound.deadline);
                let timing = rebound
                    .path
                    .local_start_window_reader(settings.device_delay)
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
                    &settings,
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
            execution,
            metadata,
            settings,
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
