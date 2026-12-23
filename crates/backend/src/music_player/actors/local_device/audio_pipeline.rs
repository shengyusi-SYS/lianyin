use super::*;

impl LocalDevice {
    #[cfg(test)]
    pub(super) fn precise_sync_callback_playback_delay_usec(
        playback: cpal::StreamInstant,
        callback: cpal::StreamInstant,
    ) -> Option<i64> {
        playback
            .checked_duration_since(callback)
            .and_then(|duration| i64::try_from(duration.as_micros()).ok())
    }

    #[cfg(test)]
    pub(super) fn precise_sync_should_scan_callback_output(
        callback_count: u64,
        filled_from_stream: bool,
        first_audio_logged: bool,
    ) -> bool {
        callback_count < 2 || callback_count % 200 == 0 || (filled_from_stream && !first_audio_logged)
    }

    pub(super) fn update_default_route_probe_from_device(state: &mut LocalDeviceState, _device: &cpal::Device) {
        state
            .pipelines
            .entry(SessionId::local())
            .or_insert_with(|| PerSessionPipeline::new(SessionId::local(), state.device_id.clone()));
    }
}
