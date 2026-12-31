//! One GStreamer connection. Reopening drops its bus, converter and partial programme tags together.
#[cfg(test)]
mod hls_test;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gst::prelude::*;
use gstreamer as gst;
use lianyin_share::structs::{
    player_state::LiveProgram,
    request::{PlaybackSourceCause, PlaybackSourceFailure},
};

use super::super::{
    buffered::InputTime,
    gst_pcm::{GstPcm, deliver, native_format, source_error},
    live::{LiveFeed, LiveFormat},
    timed::TimedPcm,
};
use super::{NetworkReader, Recovery, hls, read_failure};
use crate::music_player::{quality::NetworkSourceFormat, sync::monotonic_clock::monotonic_usec};

const LIVE_AUDIO_STALL: Duration = Duration::from_secs(6);

pub(super) fn read(url: &str, reader: &mut NetworkReader) -> Result<()> {
    let mut input = Pipeline::open(url)?;
    let bus = input.pcm.pipeline.bus().context("audio pipeline bus")?;
    if input.pcm.pipeline.set_state(input.requested)? == gst::StateChangeSuccess::NoPreroll {
        reader.recovery = Recovery::Continuous;
    }
    let mut empty_since = None;
    while !reader.cancellation.is_cancelled() {
        while let Some(message) = bus.pop() {
            input.handle_message(reader, &message)?;
        }
        if let Some(sample) = input.pcm.sink.try_pull_sample(gst::ClockTime::from_mseconds(40)) {
            empty_since = None;
            input.publish(reader, &sample)?;
        } else if input.pcm.sink.is_eos() {
            // A streaming error may arrive while pulling the last sample.
            if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error]) {
                input.handle_message(reader, &message)?;
            }
            if input.can_rejoin_live(reader) {
                return Err(read_failure(PlaybackSourceCause::Transport).into());
            }
            if let Some((_, mut converter)) = input.converter {
                deliver(&reader.feed, converter.convert(&[], InputTime::Unobserved, true)?)?;
            }
            break;
        } else if input.can_rejoin_live(reader) && input.requested == gst::State::Playing && reader.feed.has_readers() {
            // Only count consecutive empty pulls. Delivering to a slow reader can block.
            if empty_since.get_or_insert_with(Instant::now).elapsed() >= LIVE_AUDIO_STALL {
                return Err(read_failure(PlaybackSourceCause::TransportTimeout).into());
            }
        } else {
            empty_since = None;
        }
    }
    Ok(())
}

struct Pipeline {
    pcm: GstPcm,
    decoder_output: gst::Pad,
    ingress_clock: gst::Caps,
    fragment_clock: gst::Caps,
    adaptive: Arc<AtomicBool>,
    requested: gst::State,
    webpage: bool,
    program: ProgramTags,
    converter: Option<(LiveFormat, TimedPcm)>,
}

impl Pipeline {
    fn open(url: &str) -> Result<Self> {
        let (pcm, source, decoder_output) = GstPcm::live(url)?;
        let ingress_clock = gst::Caps::builder("timestamp/x-lianyin-http-ingress").build();
        let reference = ingress_clock.clone();
        source.connect("source-setup", false, move |args| {
            let http = args[1].get::<gst::Element>().expect("source-setup element");
            if http.factory().is_some_and(|factory| factory.name() == "souphttpsrc")
                && let Some(pad) = http.static_pad("src")
            {
                let reference = reference.clone();
                pad.add_probe(gst::PadProbeType::BUFFER, move |_, probe| {
                    if let Some(buffer) = probe.buffer_mut() {
                        let now = gst::ClockTime::from_useconds(monotonic_usec().max(0) as u64);
                        gst::ReferenceTimestampMeta::add(buffer.make_mut(), &reference, now, None);
                    }
                    gst::PadProbeReturn::Ok
                });
            }
            None
        });
        let adaptive = Arc::new(AtomicBool::new(false));
        let is_adaptive = adaptive.clone();
        let fragment_clock = hls::observe_fragments(&pcm.pipeline, &pcm.sink, adaptive.clone())?;
        pcm.pipeline.connect_deep_element_added(move |_, _, child| {
            if is_hls_demux(child) {
                is_adaptive.store(true, Ordering::Release);
                if child.find_property("retry-backoff-factor").is_some() {
                    child.set_property("retry-backoff-factor", 0.25_f64);
                    child.set_property("retry-backoff-max", 2.0_f64);
                }
            }
        });
        Ok(Self {
            pcm,
            decoder_output,
            ingress_clock,
            fragment_clock,
            adaptive,
            requested: gst::State::Playing,
            webpage: false,
            program: ProgramTags::default(),
            converter: None,
        })
    }

    fn handle_message(&mut self, reader: &mut NetworkReader, message: &gst::MessageRef) -> Result<()> {
        match message.view() {
            gst::MessageView::Tag(tag) => self.program.update(&tag.tags(), &reader.feed),
            gst::MessageView::Error(error) => return Err(self.network_error(reader, error).into()),
            gst::MessageView::Element(event) => {
                if let Some(headers) = response_headers(event) {
                    if is_icy_response(&headers) {
                        reader.recovery = Recovery::Continuous;
                    }
                    self.webpage = headers.iter().any(|(name, value)| {
                        name.as_str().eq_ignore_ascii_case("content-type")
                            && value.get::<&str>().is_ok_and(|content_type| {
                                content_type
                                    .split(';')
                                    .next()
                                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
                            })
                    });
                }
            }
            gst::MessageView::Buffering(status) => {
                let percent = status.percent().clamp(0, 100) as u8;
                if reader.recovery == Recovery::Disabled
                    && status.buffering_stats().0 != gst::BufferingMode::Live
                    && !self.is_adaptive()
                {
                    let next = if percent < 100 {
                        gst::State::Paused
                    } else {
                        gst::State::Playing
                    };
                    if self.requested != next {
                        self.pcm.pipeline.set_state(next)?;
                        self.requested = next;
                    }
                }
                reader.buffering(percent);
            }
            _ => {}
        }
        Ok(())
    }

    fn publish(&mut self, reader: &mut NetworkReader, sample: &gst::Sample) -> Result<()> {
        let format = native_format(sample)?;
        let buffer = sample.buffer().context("decoded PCM buffer")?;
        if self
            .converter
            .as_ref()
            .is_some_and(|(previous, _)| *previous != format || buffer.flags().contains(gst::BufferFlags::DISCONT))
        {
            self.converter = None;
        }
        let interrupted = self.converter.is_none() && reader.format.is_some();
        let time = self.receive_window(buffer);
        let map = buffer.map_readable()?;
        let samples = bytemuck::try_cast_slice::<u8, f32>(map.as_slice())
            .map_err(|_| anyhow::anyhow!("unaligned decoded PCM"))?;
        let now = Instant::now();
        let blocks = {
            let converter = match &mut self.converter {
                Some((_, converter)) => converter,
                slot @ None => {
                    if reader.format.is_none()
                        && reader.recovery == Recovery::Disabled
                        && self.pcm.pipeline.query_duration::<gst::ClockTime>().is_none()
                    {
                        reader.recovery = Recovery::OnError;
                    }
                    let output = reader.start_segment(format)?;
                    let next = TimedPcm::with_layouts(format.samples, output.samples, format.layout, output.layout)?;
                    &mut slot.insert((format, next)).1
                }
            };
            converter.convert(samples, time, false)?
        };
        let ingress = match time {
            InputTime::Network { earliest_us, latest_us } => Some((earliest_us, latest_us)),
            _ => None,
        };
        let changed = reader.stats.observe(
            now,
            format.samples,
            samples.len() / usize::from(format.samples.channels),
            self.is_adaptive(),
            interrupted,
            ingress,
        );
        if changed || now.duration_since(reader.reported_at) >= Duration::from_secs(1) {
            reader.stats.before_conversion = self.source_format();
            reader.report(now);
        }
        deliver(&reader.feed, blocks)
    }

    fn can_rejoin_live(&self, reader: &NetworkReader) -> bool {
        reader.format.is_some() && reader.recovery == Recovery::Continuous && !self.is_adaptive()
    }

    fn network_error(&self, reader: &NetworkReader, error: &gst::message::Error) -> PlaybackSourceFailure {
        let gst_error = error.error();
        if self.webpage && self.converter.is_none() && gst_error.is::<gst::StreamError>() {
            return read_failure(PlaybackSourceCause::Unsupported);
        }
        let failure = source_error(error);
        // A station can answer a byte-range retry with the current broadcast (200, not 206).
        if self.can_rejoin_live(reader)
            && gst_error.matches(gst::ResourceError::Seek)
            && failure.cause == PlaybackSourceCause::HttpStatus(200)
        {
            return read_failure(PlaybackSourceCause::Transport);
        }
        if gst_error.matches(gst::StreamError::Failed)
            && error
                .src()
                .and_then(|source| source.downcast_ref::<gst::Element>())
                .is_some_and(is_hls_demux)
        {
            // The adaptive demuxer has exhausted its playlist variants.
            return read_failure(PlaybackSourceCause::Transport);
        }
        failure
    }

    fn is_adaptive(&self) -> bool {
        self.adaptive.load(Ordering::Acquire)
    }

    fn source_format(&self) -> Option<NetworkSourceFormat> {
        let caps = self.decoder_output.current_caps()?;
        let raw = caps.structure(0)?;
        Some(NetworkSourceFormat {
            sample_format: raw.get::<String>("format").ok()?,
            rate_hz: raw.get::<i32>("rate").ok()?.try_into().ok()?,
            channels: raw.get::<i32>("channels").ok()?.try_into().ok()?,
            channel_mask: raw.get::<gst::Bitmask>("channel-mask").ok().map(|mask| mask.0),
            interleaved: raw.get::<String>("layout").ok().map(|layout| layout == "interleaved"),
        })
    }

    fn receive_window(&self, buffer: &gst::BufferRef) -> InputTime {
        // For HLS only fragment observations date the media; the outer HTTP request fetches a manifest.
        let reference = if self.is_adaptive() {
            &self.fragment_clock
        } else {
            &self.ingress_clock
        };
        let mut observed = buffer
            .iter_meta::<gst::ReferenceTimestampMeta>()
            .filter(|meta| meta.reference() == reference.as_ref())
            .map(|meta| {
                let first = meta.timestamp().useconds() as i64;
                (first, first + meta.duration().map_or(0, |d| d.useconds() as i64))
            });
        let Some(window) = observed.next() else {
            return InputTime::Unobserved;
        };
        let (earliest_us, latest_us) =
            observed.fold(window, |(min, max), (first, last)| (min.min(first), max.max(last)));
        InputTime::Network { earliest_us, latest_us }
    }
}

fn is_hls_demux(element: &gst::Element) -> bool {
    element
        .factory()
        .is_some_and(|factory| factory.name().starts_with("hlsdemux"))
}

fn response_headers(event: &gst::message::Element) -> Option<gst::Structure> {
    event
        .structure()
        .filter(|message| message.has_name("http-headers"))
        .and_then(|message| message.get::<gst::Structure>("response-headers").ok())
}

fn is_icy_response(headers: &gst::StructureRef) -> bool {
    headers.fields().any(|name| {
        let name = name.as_str();
        name.eq_ignore_ascii_case("icy-metaint")
            || name.eq_ignore_ascii_case("icy-name")
            || name.eq_ignore_ascii_case("ice-audio-info")
    })
}

#[derive(Default)]
struct ProgramTags {
    title: Option<String>,
    artist: Option<String>,
}

impl ProgramTags {
    fn update(&mut self, tags: &gst::TagListRef, feed: &LiveFeed) {
        let title = tags.get::<gst::tags::Title>();
        let artist = tags.get::<gst::tags::Artist>();
        if title.is_none() && artist.is_none() {
            return;
        }
        if let Some(title) = title
            && self.title.as_deref() != Some(title.get())
        {
            if self.title.is_some() {
                self.artist = None;
            }
            self.title = Some(title.get().to_owned());
        }
        if let Some(artist) = artist {
            self.artist = Some(artist.get().to_owned());
        }
        feed.set_program(self.title.as_ref().map(|title| LiveProgram {
            track_id: None,
            title: title.clone(),
            artist: self.artist.clone(),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::live::LiveInput;

    #[test]
    fn live_program_accepts_separate_artist_tags_and_clears_artist_on_title_change() {
        gst::init().unwrap();
        let (feed, input) = LiveInput::pending();
        let mut newest = input.program().unwrap();
        let mut program = ProgramTags::default();
        let mut title = gst::TagList::new();
        title
            .get_mut()
            .unwrap()
            .add::<gst::tags::Title>(&"Track A", gst::TagMergeMode::Replace);
        program.update(&title, &feed);
        assert!(newest.borrow_and_update().as_ref().unwrap().artist.is_none());

        let mut artist = gst::TagList::new();
        artist
            .get_mut()
            .unwrap()
            .add::<gst::tags::Artist>(&"Artist A", gst::TagMergeMode::Replace);
        program.update(&artist, &feed);
        assert_eq!(
            newest.borrow_and_update().as_ref().unwrap().artist.as_deref(),
            Some("Artist A")
        );
        program.update(&title, &feed);
        assert!(!newest.has_changed().unwrap());

        title
            .get_mut()
            .unwrap()
            .add::<gst::tags::Title>(&"Show B", gst::TagMergeMode::Replace);
        program.update(&title, &feed);
        assert_eq!(
            newest.borrow().as_ref(),
            Some(&LiveProgram {
                track_id: None,
                title: "Show B".into(),
                artist: None
            })
        );
    }
}
