//! A PipeWire Audio/Sink registered before the user routes sound to it.
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use super::{InputCancellation, LiveFeed, NativeCaptureError, Registered};
use crate::music_player::{
    audio_input::{
        buffered::InputTime,
        format::MIX_FORMAT,
        gst_pcm::{GstPcm, deliver, source_error},
        timed::TimedPcm,
    },
    sync::monotonic_clock::monotonic_usec,
};

const NODE_NAME: &str = "lianyin.system-capture";

pub(crate) fn is_capture_output(id: &str, description: &cpal::DeviceDescription) -> bool {
    match id.split_once(':') {
        Some(("pulseaudio", _)) => description.name() == NODE_NAME,
        Some(("pipewire", name)) => name == NODE_NAME,
        _ => false,
    }
}

pub(super) fn run(feed: &LiveFeed, stop: &InputCancellation, ready: Registered) -> Result<()> {
    gst::init()?;
    let source = gst::ElementFactory::make("pipewiresrc")
        .build()
        .context("PipeWire audio capture plugin")?;
    ensure!(
        source.has_property("autoconnect"),
        "Update the PipeWire audio capture plugin."
    );
    source.set_property("autoconnect", false);
    if source.has_property("provide-clock") {
        source.set_property("provide-clock", false);
    } else {
        source.unset_element_flags(gst::ElementFlags::PROVIDE_CLOCK);
    }
    source.set_property(
        "stream-properties",
        gst::Structure::builder("props")
            .field("media.class", "Audio/Sink")
            .field("node.name", NODE_NAME)
            .field("node.description", "涟音")
            .field("node.nick", "涟音")
            .build(),
    );
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("channels", i32::from(MIX_FORMAT.channels))
        .field("rate", MIX_FORMAT.rate_hz() as i32)
        .build();
    let sink = AppSink::builder()
        .caps(&caps)
        .max_buffers(4)
        .sync(false)
        .enable_last_sample(false)
        .wait_on_eos(false)
        .build();
    let pipeline = gst::Pipeline::new();
    let clock = gst::SystemClock::obtain();
    pipeline.use_clock(Some(&clock));
    pipeline.add_many([&source, sink.upcast_ref()])?;
    source.link(&sink)?;
    let pad = source.static_pad("src").context("PipeWire output pad")?;
    let pcm = GstPcm { pipeline, sink };
    let provider = gst::DeviceProviderFactory::by_name("pipewiredeviceprovider").context("PipeWire audio session")?;
    provider.start().context(NativeCaptureError::AudioSession)?;
    let done = CancellationToken::new();
    let control = tokio::spawn(supervise(provider, pad, ready, stop.clone(), done.clone()));
    let result = read_capture(&pcm, &clock, feed, stop);
    done.cancel();
    Handle::current().block_on(control)?;
    result
}

fn read_capture(pcm: &GstPcm, clock: &gst::Clock, feed: &LiveFeed, stop: &InputCancellation) -> Result<()> {
    let bus = pcm.pipeline.bus().context("audio pipeline bus")?;
    if stop.is_cancelled() {
        return Ok(());
    }
    pcm.pipeline.set_state(gst::State::Playing)?;
    // The PipeWire sink fixes both rate and layout. Keep the common timing
    // and chunk boundaries without negotiating the same caps on every buffer.
    let mut converter = None::<TimedPcm>;
    let check_error = || -> Result<()> {
        if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error])
            && let gst::MessageView::Error(error) = message.view()
        {
            return Err(source_error(error).into());
        }
        Ok(())
    };
    while !stop.is_cancelled() {
        check_error()?;
        if let Some(sample) = pcm.sink.try_pull_sample(gst::ClockTime::from_mseconds(40)) {
            let buffer = sample.buffer().context("decoded PCM buffer")?;
            if buffer.flags().contains(gst::BufferFlags::DISCONT)
                && let Some(mut previous) = converter.take()
            {
                deliver(feed, previous.convert(&[], InputTime::Unobserved, true)?)?;
                Handle::current().block_on(feed.discontinuity())?;
            }
            let current = match converter {
                Some(ref mut current) => current,
                None => converter.insert(TimedPcm::new(MIX_FORMAT, MIX_FORMAT)?),
            };
            let map = buffer.map_readable()?;
            let samples = bytemuck::try_cast_slice::<u8, f32>(map.as_slice())
                .map_err(|_| anyhow::anyhow!("unaligned decoded PCM"))?;
            let time = capture_time(&sample, buffer, &pcm.pipeline, clock).unwrap_or(InputTime::Unobserved);
            deliver(feed, current.convert(samples, time, false)?)?;
        } else if pcm.sink.is_eos() {
            check_error()?;
            if let Some(mut converter) = converter {
                deliver(feed, converter.convert(&[], InputTime::Unobserved, true)?)?;
            }
            break;
        }
    }
    Ok(())
}

async fn supervise(
    provider: gst::DeviceProvider,
    pad: gst::Pad,
    ready: Registered,
    stop: InputCancellation,
    done: CancellationToken,
) {
    let registered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = provider.devices().iter().any(|device| {
                device
                    .properties()
                    .is_some_and(|props| props.get::<&str>("node.name").ok() == Some(NODE_NAME))
            });
            if found {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });
    tokio::select! {
        result = registered => {
            if result.is_ok() {
                let _ = ready.send(Ok(()));
            } else {
                let _ = ready.send(Err(NativeCaptureError::AudioSession.into()));
                stop.cancel();
            }
        }
        _ = stop.cancelled() => {}
        _ = done.cancelled() => {}
    }
    provider.stop();
    tokio::select! {
        _ = done.cancelled() => return,
        _ = stop.cancelled() => {}
    }
    // Without a routed producer, pipewiresrc may still be inside READY -> PAUSED.
    // The pad accepts this out-of-band event before the element's state lock is released.
    loop {
        pad.send_event(gst::event::FlushStart::new());
        tokio::select! {
            _ = done.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
        }
    }
}

fn capture_time(
    sample: &gst::Sample,
    buffer: &gst::BufferRef,
    pipeline: &gst::Pipeline,
    clock: &gst::Clock,
) -> Option<InputTime> {
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    let running = segment.to_running_time(buffer.pts()?)?;
    let native = pipeline.base_time()?.checked_add(running)?.useconds();
    let since_capture = i64::try_from(clock.time().useconds())
        .ok()?
        .checked_sub(i64::try_from(native).ok()?)?;
    Some(InputTime::Received {
        first_frame_us: monotonic_usec().saturating_sub(since_capture),
    })
}
