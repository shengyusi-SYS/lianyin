//! Turn negotiated GStreamer audio into timed PCM for the common Zone inputs.
use anyhow::{Context, Result};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;
use gstreamer_audio::{AudioChannelPosition, AudioInfo};
use lianyin_share::structs::{
    request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
    sync_types::SyncSampleFormat,
};
use symphonia::core::audio::Channels;
use tokio::runtime::Handle;

use super::{
    buffered::InputTime,
    format::decoded_channel_layout,
    live::{LiveFeed, LiveFormat},
};

pub(super) struct GstPcm {
    pub(super) pipeline: gst::Pipeline,
    pub(super) sink: AppSink,
}

impl Drop for GstPcm {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

pub(super) fn native_format(sample: &gst::Sample) -> Result<LiveFormat> {
    let caps = sample.caps().context("decoded PCM caps")?;
    let info = AudioInfo::from_caps(caps)?;
    let channels = u16::try_from(info.channels())?;
    Ok(LiveFormat {
        samples: SyncSampleFormat::new(info.rate(), 32, channels),
        layout: decoded_channel_layout(channels, channel_mask(&info)),
    })
}

pub(super) fn channel_mask(info: &AudioInfo) -> Option<Channels> {
    use AudioChannelPosition as Position;
    if info.channels() == 1 {
        return Some(Channels::FRONT_LEFT);
    }
    // The common positioned layouts keep the same interleaved order across these APIs.
    info.positions()?
        .iter()
        .try_fold(Channels::empty(), |layout, position| {
            let channel = match position {
                Position::FrontLeft => Channels::FRONT_LEFT,
                Position::FrontRight => Channels::FRONT_RIGHT,
                Position::FrontCenter => Channels::FRONT_CENTRE,
                Position::Lfe1 => Channels::LFE1,
                Position::RearLeft => Channels::REAR_LEFT,
                Position::RearRight => Channels::REAR_RIGHT,
                Position::FrontLeftOfCenter => Channels::FRONT_LEFT_CENTRE,
                Position::FrontRightOfCenter => Channels::FRONT_RIGHT_CENTRE,
                Position::RearCenter => Channels::REAR_CENTRE,
                Position::SideLeft => Channels::SIDE_LEFT,
                Position::SideRight => Channels::SIDE_RIGHT,
                _ => return None,
            };
            Some(layout | channel)
        })
}

pub(super) fn source_error(message: &gst::message::Error) -> PlaybackSourceFailure {
    let error = message.error();
    let (stage, cause) = if error.is::<gst::ResourceError>() {
        let status = message
            .details()
            .and_then(|details| details.get::<u32>("http-status-code").ok())
            .and_then(|status| u16::try_from(status).ok());
        (
            PlaybackSourceStage::Read,
            status.map_or(PlaybackSourceCause::Transport, PlaybackSourceCause::HttpStatus),
        )
    } else if error.matches(gst::StreamError::CodecNotFound) {
        (PlaybackSourceStage::Codec, PlaybackSourceCause::Unsupported)
    } else if error.is::<gst::StreamError>() {
        (PlaybackSourceStage::Codec, PlaybackSourceCause::DecodeError)
    } else {
        (PlaybackSourceStage::Preparation, PlaybackSourceCause::Unsupported)
    };
    PlaybackSourceFailure {
        stage,
        scope: PlaybackSourceScope::InputStream,
        cause,
    }
}

pub(super) fn deliver(feed: &LiveFeed, blocks: Vec<(Vec<f32>, InputTime)>) -> Result<()> {
    let runtime = Handle::current();
    for (samples, time) in blocks {
        runtime.block_on(feed.push(samples, time))?;
    }
    Ok(())
}
