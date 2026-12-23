use super::*;
#[cfg(test)]
use crate::device_access::attach_execution_tuple_allowed;

impl LocalDevice {
    pub(super) fn attached_pcm_transport_format(pipeline: &PerSessionPipeline) -> Option<(u32, u8)> {
        let PipelineData {
            attached_pcm_runtime,
            transport_metadata,
            ..
        } = &pipeline.data;
        if let Some(runtime_truth) = attached_pcm_runtime.as_ref() {
            return runtime_truth.pcm_transport_format();
        }
        crate::music_player::types::admitted_transport_format(transport_metadata.as_ref()?, false)
    }

    #[cfg(test)]
    pub(super) fn accepts_attach_binding(
        state: &LocalDeviceState,
        session_id: &SessionId,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
    ) -> bool {
        let pipeline = Self::pipeline(state, session_id);
        let binding = pipeline.and_then(|p| p.current_binding());
        let cleared_gen = Self::cleared_generation(state, session_id);
        let accepted = attach_execution_tuple_allowed(
            binding.map(|b| b.stream_id),
            binding.map(|b| b.generation),
            binding.map(|b| b.participant_epoch),
            cleared_gen,
            stream_id,
            generation,
            participant_epoch,
        );
        if !accepted {
            tracing::warn!(
                device_id = %state.device_id,
                current_stream_id = ?binding.map(|b| b.stream_id),
                current_generation = ?binding.map(|b| b.generation),
                current_participant_epoch = ?binding.map(|b| b.participant_epoch),
                cleared_generation = cleared_gen,
                requested_stream_id = %stream_id, requested_generation = generation, requested_participant_epoch = participant_epoch,
                "accepts_attach_binding: rejected stale or regressive execution tuple"
            );
        }
        accepted
    }

    pub(super) fn accepts_sync_binding(
        state: &LocalDeviceState,
        session_id: &SessionId,
        stream_id: StreamId,
        generation: Generation,
        participant_epoch: ParticipantEpoch,
    ) -> bool {
        let pipeline = Self::pipeline(state, session_id);
        let binding = pipeline.and_then(|p| p.current_binding());
        execution_tuple_matches(
            binding.map(|b| b.stream_id),
            binding.map(|b| b.generation),
            binding.map(|b| b.participant_epoch),
            stream_id,
            generation,
            participant_epoch,
        )
    }

    #[allow(dead_code)]
    pub(super) fn precise_server_now_usec(
        endpoint_clock_capability: Option<&EndpointClockSessionCapability>,
        requires_remote_clock: bool,
        local_now_usec: i64,
    ) -> Option<i64> {
        if !requires_remote_clock {
            return Some(local_now_usec);
        }
        endpoint_clock_capability.and_then(EndpointClockSessionCapability::server_now_usec)
    }
}
