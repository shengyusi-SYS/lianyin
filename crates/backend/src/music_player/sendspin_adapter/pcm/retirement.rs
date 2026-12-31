use super::*;
use crate::music_player::sendspin_adapter::device_format::adapt_output_pcm;
use crate::music_player::sendspin_adapter::output::RetainedLeasedStream;
use crate::music_player::types::RendererOutputScope;
use sendspin::audio::SyncedPlayerConfig;
use std::time::Instant;

/// The route itself remains open while its old media and format adapter retire.
pub(crate) struct RetainedDeviceAudio {
    stream: RetainedLeasedStream,
    device_layout: Option<ChannelLayout>,
    callback_window: Option<CallbackWindow>,
}

impl RetainedDeviceAudio {
    pub(crate) fn callback_window(&self) -> Option<CallbackWindow> {
        self.callback_window
    }

    pub(crate) fn is_open(&self) -> bool {
        self.stream.is_open()
    }

    pub(crate) fn release(&mut self) -> Result<(), OpenError> {
        self.stream.release()
    }

    pub(crate) fn was_transferred(&self) -> bool {
        self.stream.was_transferred()
    }

    /// Prepare a fresh media path over the selected device format. The caller
    /// must fully release the original lease if the stream did not transfer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rebind(
        &mut self,
        route: SharedOutputRoute,
        device: cpal::Device,
        output_scope: RendererOutputScope,
        format: &AudioFormat,
        source_layout: Option<ChannelLayout>,
        clock: Arc<Mutex<ClockSync>>,
        settings: &PreciseOutputSettings,
    ) -> Result<Option<Gate0AudioPath>, Gate0OutputEstablishmentFailure> {
        let selected = self.stream.device_format();
        let Ok((adapter, device_stream_format)) = adapt_output_pcm(
            format,
            source_layout,
            selected,
            self.device_layout,
            settings.channel_map.as_ref(),
        ) else {
            return Ok(None);
        };
        let media_output = Arc::new(super::super::media_output::MediaOutputLog::new());
        let config = SyncedPlayerConfig::new(device.clone())
            .with_device_format(selected.clone(), adapter)
            .with_media_output_callback(media_output.callback());
        let (Ok(limits), Ok(generation)) = (
            precise_renderer_queue_limits(device_stream_format.rate_hz),
            PreparedOutputLease::route_generation(&route),
        ) else {
            return Ok(None);
        };
        let Ok(prepared) =
            PreparedOutputLease::prepare_scoped_with_limits(route, device, limits, output_scope, generation)
        else {
            return Ok(None);
        };
        let player = self.stream.take_for(&prepared).and_then(|stream| {
            SyncedPlayer::rebind_with_renderer(
                stream,
                format.clone(),
                Arc::clone(&clock),
                config,
                prepared.renderer().clone(),
                prepared.scope(),
            )
        });
        let output = match player {
            Ok(player) => prepared.bind_synced_player(player)?,
            Err(primary) => {
                tracing::debug!(error = %primary, "Retained output did not accept the replacement renderer");
                prepared
                    .cleanup_failed_player_open()
                    .map_err(|cleanup| OutputOpenFailure::cleanup(primary, cleanup))?;
                return Ok(None);
            }
        };
        let path = Gate0AudioPath {
            media_output,
            pcm: Gate0PcmPreparer::default(),
            output,
            device_stream_format,
            clock,
        };
        apply_establishment_delay(
            path,
            settings.device_delay,
            |candidate, delay_ms| candidate.set_device_delay(delay_ms).map(|_| ()),
            Gate0AudioPath::teardown,
        )
        .map(Some)
    }
}

impl Gate0AudioPath {
    pub(crate) fn retire_for_seek(
        &mut self,
        deadline: Instant,
    ) -> Result<(Option<i64>, Option<RetainedDeviceAudio>), OpenError> {
        let callback_window = self.output.player().callback_window().ok().flatten();
        let retired = self.output.retire_for_seek(deadline)?;
        let retained = retired.stream.map(|stream| RetainedDeviceAudio {
            stream,
            device_layout: self.device_stream_format.layout,
            callback_window,
        });
        Ok((retired.media_boundary_us, retained))
    }
}
