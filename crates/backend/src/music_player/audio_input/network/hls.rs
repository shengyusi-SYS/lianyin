//! Match the adaptive demuxer's fragment reception interval to decoded audio in stream time.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use gst::{glib::translate::IntoGlib, prelude::*};
use gstreamer as gst;
use gstreamer_app::AppSink;

use crate::music_player::sync::monotonic_clock::monotonic_usec;

struct Fragment {
    stream: String,
    segment: u32,
    period: u32,
    start_ns: u64,
    end_ns: u64,
    first_us: u64,
    last_us: u64,
}

impl Fragment {
    fn from_message(s: &gst::StructureRef) -> Option<Self> {
        let start_ns = u64::try_from(s.get::<i64>("start").ok()?).ok()?;
        let duration = s.get::<gst::ClockTime>("duration").ok()?.nseconds();
        let native_now = s.get::<gst::ClockTime>("now").ok()?;
        let first = s.get::<gst::ClockTime>("first").ok()?;
        let last = s.get::<gst::ClockTime>("last").ok()?;
        if last < first || duration == 0 {
            return None;
        }
        let local_now = u64::try_from(monotonic_usec()).ok()?;
        Some(Self {
            stream: s.get("stream-id").ok()?,
            segment: s.get("segment").ok()?,
            period: s.get("period").ok()?,
            start_ns,
            end_ns: start_ns.checked_add(duration)?,
            first_us: local_now.checked_sub(native_now.checked_sub(first)?.useconds())?,
            last_us: local_now.checked_sub(native_now.checked_sub(last)?.useconds())?,
        })
    }
}

#[derive(Default)]
struct FragmentTimeline(VecDeque<Fragment>);

impl FragmentTimeline {
    fn push(&mut self, fragment: Fragment) {
        // Only the current decoder backlog is useful. Long-running stations retain bounded history.
        if self.0.len() == 256 {
            self.0.pop_front();
        }
        self.0.push_back(fragment);
    }

    fn window(&self, stream: &str, segment: u32, at: u64, end: u64) -> Option<(u64, u64)> {
        let mut covered = at;
        let mut period = None;
        let mut first = u64::MAX;
        let mut last = 0;
        for f in self
            .0
            .iter()
            .filter(|f| f.segment == segment && f.stream == stream && f.end_ns > at && f.start_ns < end)
        {
            if f.start_ns > covered || period.is_some_and(|previous| previous != f.period) {
                return None;
            }
            period = Some(f.period);
            covered = covered.max(f.end_ns);
            first = first.min(f.first_us);
            last = last.max(f.last_us);
        }
        (period.is_some() && covered >= end).then_some((first, last))
    }
}

pub(super) fn observe_fragments(
    pipeline: &gst::Pipeline,
    sink: &AppSink,
    adaptive: Arc<AtomicBool>,
) -> Result<gst::Caps> {
    let timeline = Arc::new(Mutex::new(FragmentTimeline::default()));
    let received = timeline.clone();
    pipeline
        .bus()
        .context("GStreamer bus")?
        .set_sync_handler(move |_, message| {
            if let Some(s) = message.structure()
                && s.name() == "adaptive-fragment-received"
                && let Some(f) = Fragment::from_message(s)
            {
                received.lock().unwrap().push(f);
                return gst::BusSyncReply::Drop;
            }
            gst::BusSyncReply::Pass
        });
    let reference = gst::Caps::builder("timestamp/x-lianyin-hls-ingress").build();
    let tag = reference.clone();
    sink.static_pad("sink")
        .context("audio sink pad")?
        .add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            if !adaptive.load(Ordering::Acquire) {
                return gst::PadProbeReturn::Ok;
            }
            let mark = || -> Option<(u64, u64)> {
                let buffer = info.buffer()?;
                let event = pad.sticky_event::<gst::event::Segment>(0)?;
                let segment = event.segment().downcast_ref::<gst::ClockTime>()?;
                let at = segment.to_stream_time(buffer.pts()?)?.nseconds();
                let end = at.checked_add(buffer.duration()?.nseconds())?;
                let stream = pad.stream_id()?;
                timeline
                    .lock()
                    .unwrap()
                    .window(&stream, event.seqnum().into_glib(), at, end)
            };
            if let Some((first, last)) = mark()
                && let Some(buffer) = info.buffer_mut()
            {
                gst::ReferenceTimestampMeta::add(
                    buffer.make_mut(),
                    &tag,
                    gst::ClockTime::from_useconds(first),
                    gst::ClockTime::from_useconds(last - first),
                );
            }
            gst::PadProbeReturn::Ok
        });
    Ok(reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gst_network_input_hls_frame_spans_fragments_in_its_playback_segment() {
        let mut timeline = FragmentTimeline::default();
        for (segment, start_ns, first_us) in [(9, 0, 10), (9, 100, 20), (10, 0, 500)] {
            timeline.push(Fragment {
                stream: "audio".into(),
                segment,
                period: 0,
                start_ns,
                end_ns: start_ns + 100,
                first_us,
                last_us: first_us + 2,
            });
        }
        assert_eq!(timeline.window("audio", 9, 90, 110), Some((10, 22)));
        assert_eq!(timeline.window("audio", 10, 0, 100), Some((500, 502)));
        assert_eq!(timeline.window("audio", 10, 90, 110), None);
    }
}
