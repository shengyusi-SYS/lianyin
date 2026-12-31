//! Turn negotiated GStreamer audio into timed PCM for the common Zone inputs.
#[cfg(target_os = "ios")]
mod ios;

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

pub(super) fn init() -> Result<()> {
    #[cfg(target_os = "ios")]
    ios::register_tls_module();
    gst::init()?;
    #[cfg(target_os = "ios")]
    ios::register_plugins();
    Ok(())
}

impl GstPcm {
    /// Live streams need adaptive stream selection, including audio-only HLS.
    pub(super) fn live(uri: &str) -> Result<(Self, gst::Element, gst::Pad)> {
        init()?;
        #[cfg(target_os = "ios")]
        ios::prepare_tls_database()?;
        let decoder = gst::ElementFactory::make("uridecodebin3")
            .property("uri", uri)
            .build()?;
        decoder.connect("select-stream", false, |args| {
            let stream = args[2].get::<gst::Stream>().expect("decodebin3 selected stream");
            let selection: i32 = if stream.stream_type().contains(gst::StreamType::AUDIO) {
                -1
            } else {
                0
            };
            Some(selection.to_value())
        });
        let (pcm, decoded_pad) = Self::from_decoder(&decoder, None)?;
        Ok((pcm, decoder, decoded_pad))
    }

    /// Negotiate interleaved float PCM without changing the rate or channel layout.
    pub(super) fn from_decoder(decoder: &gst::Element, queue: Option<&gst::Element>) -> Result<(Self, gst::Pad)> {
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("layout", "interleaved")
            .build();
        let sink = AppSink::builder()
            .caps(&caps)
            .sync(false)
            .max_buffers(2)
            .wait_on_eos(false)
            .build();
        let converter = gst::ElementFactory::make("audioconvert").build()?;
        let pipeline = gst::Pipeline::new();
        pipeline.add_many([decoder, &converter, sink.upcast_ref()])?;
        let sink_pad = converter.static_pad("sink").context("audio converter sink pad")?;
        let audio = sink_pad.clone();
        decoder.connect_pad_added(move |element, pad| {
            let is_audio = pad.name().starts_with("audio_")
                || pad.current_caps().is_some_and(|caps| {
                    caps.structure(0)
                        .is_some_and(|format| format.name().as_str() == "audio/x-raw")
                });
            if is_audio
                && !audio.is_linked()
                && let Err(error) = pad.link(&audio)
            {
                gst::element_error!(
                    element,
                    gst::StreamError::Format,
                    ("audio decoder link failed: {error}")
                );
            }
        });
        if let Some(queue) = queue {
            pipeline.add(queue)?;
            gst::Element::link_many([&converter, queue, sink.upcast_ref()])?;
        } else {
            converter.link(&sink)?;
        }
        Ok((Self { pipeline, sink }, sink_pad))
    }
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
