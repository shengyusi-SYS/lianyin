//! A single GStreamer acquisition publishes PCM into the normal Zone input path.
mod hls;
#[cfg(test)]
mod hls_test;
mod playlist;
#[cfg(test)]
mod radio_test;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;
use lianyin_share::structs::player_state::LiveProgram;
use lianyin_share::structs::request::{
    PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceOutcome, PlaybackSourceScope, PlaybackSourceStage,
};
use tokio::runtime::Handle;

use super::{
    buffered::{InputCancellation, InputTime},
    gst_pcm::{GstPcm, deliver, native_format, source_error},
    live::{LiveFeed, LiveFormat, LiveInput},
    timed::TimedPcm,
};
use crate::music_player::quality::{self, NetworkInputQuality, NetworkSourceFormat, QualityEvent};
use crate::music_player::{http_range_reader::SourceWorkerTasks, sync::monotonic_clock::monotonic_usec};

const REOPEN_DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

pub(crate) fn open(source_id: uuid::Uuid, url: &str, tasks: &SourceWorkerTasks) -> LiveInput {
    let (mut feed, input) = LiveInput::pending();
    let cancellation = input.cancellation();
    let url = url.to_owned();
    tasks.register(tokio::task::spawn_blocking(move || {
        let stats = NetworkInputQuality::new(source_id);
        let live_stats = Arc::new(parking_lot::Mutex::new(stats.clone()));
        quality::track(&live_stats);
        let mut reader = NetworkReader {
            format: None,
            live: false,
            stats,
            live_stats,
            reported_at: Instant::now(),
        };
        let outcome = match reader.run(&url, &mut feed, &cancellation) {
            _ if cancellation.is_cancelled() => PlaybackSourceOutcome::Cancelled,
            Ok(()) => PlaybackSourceOutcome::Completed,
            Err(error) => {
                let failure = error
                    .downcast_ref::<PlaybackSourceFailure>()
                    .copied()
                    .unwrap_or(PlaybackSourceFailure {
                        stage: PlaybackSourceStage::Preparation,
                        scope: PlaybackSourceScope::InputStream,
                        cause: PlaybackSourceCause::Unsupported,
                    });
                tracing::debug!(?failure, "network audio input ended with an error");
                PlaybackSourceOutcome::Failed(failure)
            }
        };
        reader.stats.outcome = Some(outcome);
        quality::record(QualityEvent::NetworkInput(reader.stats), true);
        feed.finish(outcome);
    }));
    input
}

struct NetworkReader {
    format: Option<LiveFormat>,
    live: bool,
    stats: NetworkInputQuality,
    live_stats: Arc<parking_lot::Mutex<NetworkInputQuality>>,
    reported_at: Instant,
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

impl NetworkReader {
    fn run(&mut self, url: &str, feed: &mut LiveFeed, cancel: &InputCancellation) -> Result<()> {
        let urls = Handle::current().block_on(async {
            tokio::select! {
                _ = cancel.cancelled() => Ok(Vec::new()),
                urls = playlist::resolve(url) => urls,
            }
        })?;
        let mut urls = urls.into_iter();
        let Some(mut url) = urls.next() else { return Ok(()) };
        let mut attempt = 0;
        while !cancel.is_cancelled() {
            let before = self.stats.buffers;
            let result = Pipeline::open(url.as_str()).and_then(|pipeline| self.read(&pipeline, feed, cancel));
            if self.stats.buffers > before {
                attempt = 0;
            }
            if self.format.is_none()
                && let Some(next) = urls.next()
            {
                feed.set_program(None);
                url = next;
                continue;
            }
            let Err(error) = result else { return Ok(()) };
            let Some(delay) = REOPEN_DELAYS.get(attempt).copied() else {
                return Err(error);
            };
            if !self.live || !error.downcast_ref::<PlaybackSourceFailure>().is_some_and(retryable) {
                return Err(error);
            }
            feed.set_program(None);
            attempt += 1;
            self.stats.reopen_attempts += 1;
            self.report(Instant::now());
            Handle::current().block_on(async {
                tokio::select! {
                    _ = cancel.cancelled() => {},
                    _ = tokio::time::sleep(delay) => {},
                }
            });
        }
        Ok(())
    }

    fn read(&mut self, input: &Pipeline, feed: &mut LiveFeed, cancel: &InputCancellation) -> Result<()> {
        let bus = input.pcm.pipeline.bus().context("audio pipeline bus")?;
        let mut requested = gst::State::Playing;
        let native_live = input.pcm.pipeline.set_state(requested)? == gst::StateChangeSuccess::NoPreroll;
        let mut icy = false;
        let mut webpage = false;
        let mut program = ProgramTags::default();
        let mut converter = None::<(LiveFormat, TimedPcm)>;
        let mut reopening = self.format.is_some();
        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            while let Some(message) = bus.pop() {
                match message.view() {
                    gst::MessageView::Tag(message) => program.update(&message.tags(), feed),
                    gst::MessageView::Error(error) => {
                        return Err(network_error(error, webpage && converter.is_none()).into());
                    }
                    gst::MessageView::Element(event) => {
                        if let Some(headers) = response_headers(event) {
                            icy |= is_icy_response(&headers);
                            webpage = headers.iter().any(|(name, value)| {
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
                        let previous = self.stats.buffering_percent.replace(percent);
                        let mode = status.buffering_stats().0;
                        if !native_live
                            && !icy
                            && !self.live
                            && mode != gst::BufferingMode::Live
                            && !input.is_adaptive()
                        {
                            let next = if percent < 100 {
                                gst::State::Paused
                            } else {
                                gst::State::Playing
                            };
                            if requested != next {
                                input.pcm.pipeline.set_state(next)?;
                                requested = next;
                            }
                        }
                        if previous.is_none_or(|old| (old == 100) != (percent == 100)) {
                            self.report(Instant::now());
                        }
                    }
                    _ => {}
                }
            }
            if let Some(sample) = input.pcm.sink.try_pull_sample(gst::ClockTime::from_mseconds(40)) {
                let format = native_format(&sample)?;
                let output = match self.format {
                    Some(output) => output,
                    None => {
                        feed.publish_format(format)?;
                        self.format = Some(format);
                        self.stats.delivered_format = Some(format.samples);
                        self.live =
                            native_live || icy || input.pcm.pipeline.query_duration::<gst::ClockTime>().is_none();
                        format
                    }
                };
                let buffer = sample.buffer().context("decoded PCM buffer")?;
                let interrupted = reopening
                    || converter.as_ref().is_some_and(|(previous, _)| {
                        *previous != format || buffer.flags().contains(gst::BufferFlags::DISCONT)
                    });
                if interrupted {
                    // Any converter tail belongs to the old playback interval.
                    converter = None;
                    Handle::current().block_on(feed.discontinuity())?;
                    reopening = false;
                }
                let converter = match &mut converter {
                    Some((_, converter)) => converter,
                    slot @ None => {
                        let next =
                            TimedPcm::with_layouts(format.samples, output.samples, format.layout, output.layout)?;
                        &mut slot.insert((format, next)).1
                    }
                };
                let map = buffer.map_readable()?;
                let samples = bytemuck::try_cast_slice::<u8, f32>(map.as_slice())
                    .map_err(|_| anyhow::anyhow!("unaligned decoded PCM"))?;
                let time = input.receive_window(buffer);
                let ingress = match time {
                    InputTime::Network { earliest_us, latest_us } => Some((earliest_us, latest_us)),
                    _ => None,
                };
                let now = Instant::now();
                let changed = self.stats.observe(
                    now,
                    format.samples,
                    samples.len() / usize::from(format.samples.channels),
                    input.is_adaptive(),
                    interrupted,
                    ingress,
                );
                if changed || now.duration_since(self.reported_at) >= Duration::from_secs(1) {
                    self.stats.before_conversion = input.source_format();
                    self.report(now);
                }
                deliver(feed, converter.convert(samples, time, false)?)?;
            } else if input.pcm.sink.is_eos() {
                if let Some(message) = bus.pop_filtered(&[gst::MessageType::Error])
                    && let gst::MessageView::Error(error) = message.view()
                {
                    return Err(network_error(error, webpage && converter.is_none()).into());
                }
                if let Some((_, mut converter)) = converter {
                    if (native_live || icy) && !input.is_adaptive() {
                        self.live = true;
                        return Err(PlaybackSourceFailure {
                            stage: PlaybackSourceStage::Read,
                            scope: PlaybackSourceScope::InputStream,
                            cause: PlaybackSourceCause::Transport,
                        }
                        .into());
                    }
                    deliver(feed, converter.convert(&[], InputTime::Unobserved, true)?)?;
                }
                return Ok(());
            }
        }
    }

    fn report(&mut self, now: Instant) {
        *self.live_stats.lock() = self.stats.clone();
        quality::record(QualityEvent::NetworkInput(self.stats.clone()), false);
        self.reported_at = now;
    }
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

fn webpage_failure() -> PlaybackSourceFailure {
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Read,
        scope: PlaybackSourceScope::InputStream,
        cause: PlaybackSourceCause::Unsupported,
    }
}

fn network_error(error: &gst::message::Error, webpage: bool) -> PlaybackSourceFailure {
    if webpage && error.error().is::<gst::StreamError>() {
        webpage_failure()
    } else {
        runtime_error(error)
    }
}

fn runtime_error(error: &gst::message::Error) -> PlaybackSourceFailure {
    let failure = source_error(error);
    if error.error().matches(gst::StreamError::Failed)
        && error
            .src()
            .and_then(|source| source.downcast_ref::<gst::Element>())
            .and_then(gst::Element::factory)
            .is_some_and(|factory| factory.name().starts_with("hlsdemux"))
    {
        // GStreamer has exhausted the live playlist variants. Reopening lets
        // the adaptive demuxer select the current window with fresh state.
        PlaybackSourceFailure {
            stage: PlaybackSourceStage::Read,
            cause: PlaybackSourceCause::Transport,
            ..failure
        }
    } else {
        failure
    }
}

fn retryable(failure: &PlaybackSourceFailure) -> bool {
    match failure.cause {
        PlaybackSourceCause::HttpStatus(code) => code == 408 || code == 429 || (500..=599).contains(&code),
        PlaybackSourceCause::Transport
        | PlaybackSourceCause::TransportConnection
        | PlaybackSourceCause::TransportTimeout => true,
        _ => false,
    }
}

struct Pipeline {
    pcm: GstPcm,
    decoder_output: gst::Pad,
    ingress_clock: gst::Caps,
    fragment_clock: gst::Caps,
    adaptive: Arc<AtomicBool>,
}

impl Pipeline {
    fn open(url: &str) -> Result<Self> {
        super::gst_file::init_gstreamer()?;
        #[cfg(target_os = "ios")]
        super::gst_file::ios::prepare_tls_database()?;
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("uridecodebin3")
            .property("uri", url)
            .build()?;
        let converter = gst::ElementFactory::make("audioconvert").build()?;
        // audioconvert uses the stream's channel positions. Keep its native rate
        // so the shared PCM converter performs the one rate conversion.
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("layout", "interleaved")
            .build();
        let sink = AppSink::builder()
            .caps(&caps)
            .max_buffers(2)
            .sync(false)
            .wait_on_eos(false)
            .build();
        pipeline.add_many([&source, &converter, sink.upcast_ref()])?;
        converter.link(&sink)?;
        let audio_pad = converter.static_pad("sink").context("audioconvert sink pad")?;
        let decoder_output = audio_pad.clone();
        source.connect_pad_added(move |_, pad| {
            if pad.name().starts_with("audio_") && !audio_pad.is_linked() {
                let _ = pad.link(&audio_pad);
            }
        });
        source.connect("select-stream", false, |args| {
            let stream = args[2].get::<gst::Stream>().expect("uridecodebin3 stream");
            let selected: i32 = if stream.stream_type().contains(gst::StreamType::AUDIO) {
                -1
            } else {
                0
            };
            Some(selected.to_value())
        });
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
        let fragment_clock = hls::observe_fragments(&pipeline, &sink, adaptive.clone())?;
        pipeline.connect_deep_element_added(move |_, _, child| {
            if child
                .factory()
                .is_some_and(|factory| factory.name().starts_with("hlsdemux"))
            {
                is_adaptive.store(true, Ordering::Release);
                if child.find_property("retry-backoff-factor").is_some() {
                    child.set_property("retry-backoff-factor", 0.25_f64);
                    child.set_property("retry-backoff-max", 2.0_f64);
                }
            }
        });
        Ok(Self {
            pcm: GstPcm { pipeline, sink },
            decoder_output,
            ingress_clock,
            fragment_clock,
            adaptive,
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::format::MIX_FORMAT;
    use lianyin_share::structs::sync_types::SyncSampleFormat;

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

    #[test]
    fn gst_network_input_burst_keeps_reception_time_across_resampling_and_tail() {
        let mut converter = TimedPcm::new(SyncSampleFormat::new(44_100, 32, 2), MIX_FORMAT).unwrap();
        let received = InputTime::Network {
            earliest_us: 10_000,
            latest_us: 11_000,
        };
        let mut blocks = converter.convert(&vec![0.25; 4_410 * 2], received, false).unwrap();
        blocks.extend(converter.convert(&[], InputTime::Unobserved, true).unwrap());
        assert!(blocks.iter().all(|(_, time)| *time == received));
        assert_eq!(
            blocks.iter().map(|(samples, _)| samples.len() / 2).sum::<usize>(),
            4_800
        );
    }

    #[tokio::test]
    async fn t2_heavy_gst_network_input_stop_interrupts_pending_http_body() {
        use axum::{
            body::{Body, Bytes},
            http::header::CONTENT_TYPE,
            routing::get,
        };
        use std::{convert::Infallible, time::Duration};
        let address = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}/radio", address.local_addr().unwrap());
        let requested = Arc::new(tokio::sync::Notify::new());
        let signal = requested.clone();
        let route = get(move || {
            let signal = signal.clone();
            async move {
                signal.notify_one();
                (
                    [(CONTENT_TYPE, "audio/mpeg")],
                    Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>()),
                )
            }
        });
        let server = tokio::spawn(async move {
            axum::serve(address, axum::Router::new().route("/radio", route))
                .await
                .unwrap()
        });
        let tasks = SourceWorkerTasks::default();
        let source = open(uuid::Uuid::now_v7(), &url, &tasks);
        tokio::time::timeout(Duration::from_secs(3), requested.notified())
            .await
            .expect("HTTP request");
        drop(source);
        let stopped = tokio::time::timeout(Duration::from_secs(2), tasks.join(true)).await;
        server.abort();
        let _ = server.await;
        stopped.expect("stop interrupts the outstanding network read");
    }
}
