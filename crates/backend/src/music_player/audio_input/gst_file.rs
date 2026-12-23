//! One finite GStreamer input. A seek changes position within the same pipeline and download.

#[cfg(target_os = "ios")]
pub(super) mod ios;
mod origin;
mod session;

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::{AppSink, AppSrc, AppSrcCallbacks, AppStreamType};
use gstreamer_audio::AudioInfo;
use lianyin_share::structs::{
    request::{
        PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceOutcome as Outcome,
        PlaybackSourceScope as Scope, PlaybackSourceStage as Stage,
    },
    sync_types::SyncSampleFormat,
};
use parking_lot::Mutex;
use symphonia::core::audio::Channels;
use tokio_util::sync::CancellationToken;

use crate::music_player::{
    http_range_reader::SourceWorkerTasks,
    source_outcome::io_failure,
    types::{LoadSource, RemoteAudioTarget},
};

use super::{
    decode::AudioSourceError,
    file_source::{FileSource, open_local_media},
    gst_pcm::{GstPcm, channel_mask, source_error},
};
use origin::RangeOrigin;
pub(super) use session::{FileLease, FileSession};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileMedia {
    pub(crate) format: SyncSampleFormat,
    pub(in crate::music_player::audio_input) layout: Option<Channels>,
    pub(in crate::music_player::audio_input) source_bits: Option<u32>,
    pub(crate) duration_ms: u64,
    pub(crate) seekable: bool,
}

pub(super) async fn prepare_source(
    source: &FileSource,
    position_ms: u64,
    cancellation: &CancellationToken,
    tasks: &SourceWorkerTasks,
    session: Option<(&FileSession, uuid::Uuid, bool)>,
) -> Result<(FileLease, FileMedia), AudioSourceError> {
    let prepare = cancellation.child_token();
    let _cancel_on_drop = prepare.clone().drop_guard();
    let mut slot = match session {
        Some((session, track_id, wait_for_idle)) if source.can_retain_decoder() => {
            session.claim(track_id, wait_for_idle, &prepare).await?
        }
        _ => None,
    };
    let previous = slot.as_mut().and_then(|slot| slot.take());
    let mut file = if let Some(mut file) = previous
        && file.refresh(source)
    {
        file
    } else {
        source.open_gstreamer(&prepare, tasks).await?
    };
    let (sender, result) = tokio::sync::oneshot::channel();
    tasks.register(tokio::task::spawn_blocking(move || {
        // A failed seek may already have consumed the pipeline's error.
        // A retained decoder must also support a flush seek, even back to zero.
        let result = file
            .prepare(position_ms, &prepare)
            .map(|media| (FileLease::new(file, slot.filter(|_| media.seekable)), media));
        let _ = sender.send(result);
    }));
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AudioSourceError::Join),
        result = result => result.map_err(|_| AudioSourceError::Join)?,
    }
}

fn playback_outcome(error: AudioSourceError) -> Outcome {
    match error {
        AudioSourceError::Join => Outcome::Cancelled,
        AudioSourceError::SourceFailure(failure) => Outcome::Failed(failure),
        AudioSourceError::MissingDecoder | AudioSourceError::UnsupportedFormat => {
            Outcome::Failed(failure(Stage::Codec, Scope::Decode, Cause::Unsupported))
        }
        _ => super::buffered::unobserved_failure(),
    }
}

pub(crate) struct GstFile {
    // Stop the origin before unwinding the GStreamer source and its sockets.
    origin: Option<RangeOrigin>,
    pcm: GstPcm,
    // Only an output consuming a relay needs a decoder-local scratch file.
    _relay_scratch: Option<tempfile::NamedTempFile>,
    decoded_pad: gst::Pad,
    remote_pcm_queue: Option<gst::Element>,
    bus: gst::Bus,
    source: LoadSource,
    scope: Scope,
    media: Option<FileMedia>,
}

// Refill enough decoded PCM before a remote file starts or recovers from a gap.
const REMOTE_FILE_PREROLL_NS: u64 = 500_000_000;

impl GstFile {
    fn build(source: LoadSource, origin: Option<RangeOrigin>, scope: Scope) -> Result<Self, AudioSourceError> {
        let local = if origin.is_none()
            && let Some(opened) = open_local_media(&source)?
        {
            let len = opened
                .metadata()
                .map_err(|error| {
                    AudioSourceError::SourceFailure(io_failure(error.kind(), Stage::Preparation, Scope::LocalFileOpen))
                })?
                .len();
            Some((opened, len))
        } else {
            None
        };
        // Relay-only outputs have no host acquisition. Keep GStreamer's random
        // access for the life of this decoder, never publish that scratch file.
        let relay_scratch = match &source {
            LoadSource::RemoteStream {
                target: RemoteAudioTarget::Relay { .. },
                resource,
                file_size: Some(size),
                acquisition: None,
                ..
            } if resource.pins_file_bytes(*size) => relay_scratch_lease(),
            _ => None,
        };
        let remote = origin
            .as_ref()
            .map(|origin| (origin.uri.as_str(), origin.byte_len(), relay_scratch.as_ref()));
        let (pcm, decoded_pad, remote_buffering) = pipeline(local, remote).map_err(|error| {
            tracing::debug!(%error, "could not build GStreamer file input");
            AudioSourceError::UnsupportedFormat
        })?;
        let bus = pcm.pipeline.bus().ok_or(AudioSourceError::UnsupportedFormat)?;
        Ok(Self {
            origin,
            pcm,
            decoded_pad,
            remote_pcm_queue: remote_buffering,
            _relay_scratch: relay_scratch,
            bus,
            source,
            scope,
            media: None,
        })
    }

    pub(crate) fn source(&self) -> &LoadSource {
        &self.source
    }

    pub(super) fn reader_id(&self) -> Option<u64> {
        self.origin.as_ref().map(RangeOrigin::reader_id)
    }

    fn refresh(&mut self, selected: &FileSource) -> bool {
        if self.check_error().is_err() {
            return false;
        }
        let (Some(origin), Some((target, identity, length))) = (&self.origin, &selected.range) else {
            return false;
        };
        if origin.serves_selection(target) {
            return true;
        }
        if !same_remote_scope(&self.source, &selected.source) || !origin.refresh(target, identity, *length) {
            return false;
        }
        self.source = selected.source.clone();
        true
    }
}

fn same_remote_scope(previous: &LoadSource, next: &LoadSource) -> bool {
    match (previous, next) {
        (LoadSource::External { target: left, .. }, LoadSource::External { target: right, .. }) => left == right,
        (
            LoadSource::RemoteStream {
                source_endpoint: left,
                current_music_id: left_record,
                target: left_target,
                ..
            },
            LoadSource::RemoteStream {
                source_endpoint: right,
                current_music_id: right_record,
                target: right_target,
                ..
            },
        ) if left == right && left_record == right_record => match (left_target, right_target) {
            (RemoteAudioTarget::Library { music_id: left }, RemoteAudioTarget::Library { music_id: right }) => {
                left == right
            }
            (RemoteAudioTarget::Relay { .. }, RemoteAudioTarget::Relay { .. }) => true,
            _ => false,
        },
        _ => false,
    }
}

impl FileSource {
    async fn open_gstreamer(
        &self,
        lifetime: &CancellationToken,
        tasks: &SourceWorkerTasks,
    ) -> Result<GstFile, AudioSourceError> {
        let source = self.source.clone();
        let scope = self.scope;
        let range = self.range.clone();
        let origin = match range {
            Some((target, identity, length)) => Some(
                RangeOrigin::bind(target, identity, length, tasks)
                    .await
                    .map_err(|error| {
                        AudioSourceError::RemoteHead(error.context(failure(
                            Stage::Preparation,
                            scope,
                            Cause::Transport,
                        )))
                    })?,
            ),
            None => None,
        };
        let (ready, result) = tokio::sync::oneshot::channel();
        tasks.register(tokio::task::spawn_blocking(move || {
            let _ = ready.send(GstFile::build(source, origin, scope));
        }));
        tokio::select! {
            biased;
            _ = lifetime.cancelled() => Err(AudioSourceError::Join),
            result = result => result.map_err(|_| AudioSourceError::Join)?,
        }
    }
}

impl GstFile {
    pub(crate) fn prepare(
        &mut self,
        position_ms: u64,
        lifetime: &CancellationToken,
    ) -> Result<FileMedia, AudioSourceError> {
        if lifetime.is_cancelled() {
            return Err(AudioSourceError::Join);
        }
        if let Some(queue) = &self.remote_pcm_queue {
            queue.set_property("min-threshold-time", REMOTE_FILE_PREROLL_NS);
        }
        self.pcm
            .pipeline
            .set_state(gst::State::Paused)
            .map_err(|_| self.state_error(Stage::Preparation))?;
        let fresh = self.media.is_none();
        if fresh {
            let preroll = self.preroll(lifetime, Stage::Preparation)?;
            self.media = Some(self.describe(&preroll)?);
        }
        let media = self.media.ok_or(AudioSourceError::UnsupportedFormat)?;
        if !fresh || position_ms > 0 {
            if !media.seekable {
                return Err(AudioSourceError::SourceFailure(failure(
                    Stage::Seek,
                    Scope::Decode,
                    Cause::Unsupported,
                )));
            }
            let position = gst::ClockTime::try_from(Duration::from_millis(position_ms))
                .map_err(|_| AudioSourceError::SourceFailure(failure(Stage::Seek, Scope::Decode, Cause::LimitError)))?;
            if let Some(origin) = &self.origin {
                origin.begin_seek();
            }
            self.pcm
                .pipeline
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position)
                .map_err(|_| self.state_error(Stage::Seek))?;
            self.preroll(lifetime, Stage::Seek)?;
        }
        self.wait_for_remote_pcm(lifetime)?;
        Ok(media)
    }

    pub(crate) fn play(&self) -> Result<(), AudioSourceError> {
        self.pcm
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|_| self.state_error(Stage::Preparation))?;
        Ok(())
    }

    pub(crate) fn next_block(&self, cancel: &CancellationToken) -> Result<Option<Vec<f32>>, AudioSourceError> {
        loop {
            if cancel.is_cancelled() {
                return Err(AudioSourceError::Join);
            }
            self.check_error()?;
            if let Some(sample) = self.pcm.sink.try_pull_sample(gst::ClockTime::from_mseconds(40)) {
                let buffer = sample.buffer().ok_or(AudioSourceError::UnsupportedFormat)?;
                let map = buffer.map_readable().map_err(|_| AudioSourceError::UnsupportedFormat)?;
                let samples = bytemuck::try_cast_slice::<u8, f32>(map.as_slice())
                    .map_err(|_| AudioSourceError::UnsupportedFormat)?;
                if samples.is_empty() {
                    continue;
                }
                return Ok(Some(samples.to_vec()));
            }
            if self.pcm.sink.is_eos() {
                self.check_error()?;
                if let Some(origin) = &self.origin {
                    origin.finish_decoding();
                }
                return Ok(None);
            }
        }
    }

    fn preroll(&self, lifetime: &CancellationToken, stage: Stage) -> Result<gst::Sample, AudioSourceError> {
        loop {
            if lifetime.is_cancelled() {
                return Err(AudioSourceError::Join);
            }
            self.check_error()?;
            // decodebin3 links its audio pad asynchronously. Until then appsink also reports EOS.
            match self.pcm.pipeline.state(gst::ClockTime::from_mseconds(40)).0 {
                Ok(gst::StateChangeSuccess::Async) => continue,
                Ok(gst::StateChangeSuccess::Success) => {
                    return self
                        .pcm
                        .sink
                        .try_pull_preroll(gst::ClockTime::ZERO)
                        .ok_or_else(|| self.state_error(stage));
                }
                Ok(gst::StateChangeSuccess::NoPreroll) | Err(_) => return Err(self.state_error(stage)),
            }
        }
    }

    fn wait_for_remote_pcm(&self, lifetime: &CancellationToken) -> Result<(), AudioSourceError> {
        let Some(queue) = &self.remote_pcm_queue else {
            return Ok(());
        };
        let sink_pad = queue.static_pad("sink").expect("file queue sink pad");
        loop {
            if lifetime.is_cancelled() {
                return Err(AudioSourceError::Join);
            }
            self.check_error()?;
            // The paused appsink retains the target preroll. Serialized events
            // can deliver it before the queue reaches the requested watermark.
            if queue.property::<u64>("min-threshold-time") == 0
                || queue.property::<u64>("current-level-time") >= REMOTE_FILE_PREROLL_NS
                || sink_pad.sticky_event::<gst::event::Eos>(0).is_some()
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn describe(&self, sample: &gst::Sample) -> Result<FileMedia, AudioSourceError> {
        let info = sample
            .caps()
            .and_then(|caps| AudioInfo::from_caps(caps).ok())
            .filter(|info| info.rate() >= 50)
            .ok_or(AudioSourceError::UnsupportedFormat)?;
        let channels = u8::try_from(info.channels())
            .ok()
            .filter(|count| *count > 0)
            .ok_or(AudioSourceError::UnsupportedFormat)?;
        let source_bits = self
            .decoded_pad
            .current_caps()
            .and_then(|caps| AudioInfo::from_caps(&caps).ok())
            .map(|info| info.depth());
        let mut seeking = gst::query::Seeking::new(gst::Format::Time);
        let seekable = self.pcm.pipeline.query(&mut seeking) && seeking.result().0;
        Ok(FileMedia {
            format: SyncSampleFormat::new(info.rate(), 32, channels.into()),
            layout: channel_mask(&info),
            source_bits,
            duration_ms: self
                .pcm
                .pipeline
                .query_duration::<gst::ClockTime>()
                .map_or(0, |duration| duration.mseconds()),
            seekable,
        })
    }

    fn state_error(&self, stage: Stage) -> AudioSourceError {
        self.check_error()
            .err()
            .unwrap_or_else(|| AudioSourceError::SourceFailure(failure(stage, Scope::Decode, Cause::Unsupported)))
    }

    fn check_error(&self) -> Result<(), AudioSourceError> {
        if let Some(message) = self.bus.pop_filtered(&[gst::MessageType::Error])
            && let gst::MessageView::Error(error) = message.view()
        {
            let cause = error.error();
            if cause.matches(gst::CoreError::MissingPlugin) || cause.matches(gst::StreamError::CodecNotFound) {
                return Err(AudioSourceError::MissingDecoder);
            }
            let mut failure = source_error(error);
            failure.scope = if failure.stage == Stage::Read {
                self.scope
            } else {
                Scope::Decode
            };
            // Restore the causes encoded by the local Range origin.
            failure.cause = match failure.cause {
                Cause::HttpStatus(412) => Cause::SourceResolutionUnavailable,
                Cause::HttpStatus(504) => Cause::TransportTimeout,
                cause => cause,
            };
            return Err(AudioSourceError::SourceFailure(failure));
        }
        Ok(())
    }
}

fn failure(stage: Stage, scope: Scope, cause: Cause) -> Failure {
    Failure { stage, scope, cause }
}

pub(super) fn init_gstreamer() -> Result<()> {
    #[cfg(target_os = "ios")]
    ios::register_tls_module();
    gst::init()?;
    #[cfg(target_os = "ios")]
    ios::register_plugins();
    Ok(())
}

fn pipeline(
    local: Option<(File, u64)>,
    remote: Option<(&str, u64, Option<&tempfile::NamedTempFile>)>,
) -> Result<(GstPcm, gst::Pad, Option<gst::Element>)> {
    init_gstreamer()?;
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
    let (decoder, remote_buffering) = if local.is_some() {
        (gst::ElementFactory::make("decodebin3").build()?, None)
    } else {
        let (uri, file_size, scratch) = remote.context("file input origin")?;
        (remote_file_decoder(uri, file_size, scratch)?, Some(remote_pcm_queue()?))
    };
    let converter = gst::ElementFactory::make("audioconvert").build()?;
    let pipeline = gst::Pipeline::new();
    pipeline.add_many([&decoder, &converter, sink.upcast_ref()])?;
    let sink_pad = converter.static_pad("sink").context("file converter sink pad")?;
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
    if let Some((file, length)) = local {
        decoder.connect("select-stream", false, |args| {
            let stream = args[2].get::<gst::Stream>().expect("decodebin3 selected stream");
            let selection: i32 = if stream.stream_type().contains(gst::StreamType::AUDIO) {
                -1
            } else {
                0
            };
            Some(selection.to_value())
        });
        converter.link(&sink)?;
        let app = AppSrc::builder().build();
        setup_local_file(&app, Arc::new(Mutex::new(file)), i64::try_from(length)?);
        pipeline.add(&app)?;
        app.link(&decoder)?;
    } else if let Some(queue) = &remote_buffering {
        pipeline.add(queue)?;
        gst::Element::link_many([&converter, queue, sink.upcast_ref()])?;
    }
    Ok((GstPcm { pipeline, sink }, sink_pad, remote_buffering))
}

fn relay_scratch_lease() -> Option<tempfile::NamedTempFile> {
    let db = crate::db::AppDb::get();
    db.create_relay_scratch()
        .inspect_err(|error| tracing::debug!(%error, "relay playback without local seek buffering"))
        .ok()
}

fn remote_file_decoder(uri: &str, file_size: u64, scratch: Option<&tempfile::NamedTempFile>) -> Result<gst::Element> {
    i64::try_from(file_size).context("file extent exceeds GStreamer's byte format")?;
    let template = scratch.and_then(|d| d.path().to_str().map(|path| format!("{path}-relay-XXXXXX")));
    let decoder = gst::ElementFactory::make("uridecodebin")
        .property("uri", uri)
        .property("caps", gst::Caps::builder("audio/x-raw").build())
        .property("expose-all-streams", false)
        .property("download", template.is_some())
        .property("use-buffering", false)
        .build()?;
    if let Some(template) = template {
        decoder.connect("element-added", false, move |args| {
            let element = args[1].get::<gst::Element>().expect("URI decoder child");
            if element
                .factory()
                .is_some_and(|factory| factory.name() == "downloadbuffer")
            {
                element.set_property("temp-template", &template);
            }
            None
        });
    }
    let length = gst::format::Bytes::from_bytes(file_size);
    decoder.connect("source-setup", false, move |args| {
        let source = args[1].get::<gst::Element>().expect("URI decoder source");
        source.set_property("proxy", "direct://");
        source.set_property("automatic-redirect", false);
        if let Some(pad) = source.static_pad("src") {
            pad.add_probe(gst::PadProbeType::QUERY_UPSTREAM, move |_, probe| {
                if let Some(gst::QueryViewMut::Duration(duration)) = probe.query_mut().map(|query| query.view_mut())
                    && duration.format() == gst::Format::Bytes
                {
                    duration.set(length);
                    return gst::PadProbeReturn::Handled;
                }
                gst::PadProbeReturn::Ok
            });
        }
        None
    });
    Ok(decoder)
}

fn remote_pcm_queue() -> Result<gst::Element> {
    let queue = gst::ElementFactory::make("queue")
        .property("min-threshold-time", REMOTE_FILE_PREROLL_NS)
        .build()?;
    queue.connect("underrun", false, |values| {
        let queue = values[0].get::<gst::Element>().expect("queue signal sender");
        queue.set_property("min-threshold-time", REMOTE_FILE_PREROLL_NS);
        None
    });
    queue.connect("pushing", false, |values| {
        let queue = values[0].get::<gst::Element>().expect("queue signal sender");
        // Serialized events, including EOS, may also let the queue push.
        if queue.property::<u64>("current-level-time") >= REMOTE_FILE_PREROLL_NS {
            queue.set_property("min-threshold-time", 0u64);
        }
        None
    });
    queue.connect("overrun", false, |values| {
        // The paused sink holds the target frame. More time cannot accumulate
        // once either the buffer count or the byte limit has been reached.
        let queue = values[0].get::<gst::Element>().expect("queue signal sender");
        queue.set_property("min-threshold-time", 0u64);
        None
    });
    Ok(queue)
}

#[cfg(test)]
#[test]
fn remote_file_playback_waits_for_continuity_after_underrun() {
    use std::sync::atomic::{AtomicBool, Ordering};
    gst::init().unwrap();
    let queue = remote_pcm_queue().unwrap();
    let primed = Arc::new(AtomicBool::new(false));
    let started = primed.clone();
    queue.connect("pushing", false, move |values| {
        let queue = values[0].get::<gst::Element>().unwrap();
        if queue.property::<u64>("current-level-time") >= REMOTE_FILE_PREROLL_NS {
            started.store(true, Ordering::Release);
        }
        None
    });
    let (drained, underrun) = std::sync::mpsc::channel();
    queue.connect("underrun", false, move |_| {
        if primed.load(Ordering::Acquire) {
            let _ = drained.send(());
        }
        None
    });

    let source = AppSrc::builder().format(gst::Format::Time).build();
    let sink = AppSink::builder().sync(false).build();
    let pcm = GstPcm {
        pipeline: gst::Pipeline::new(),
        sink,
    };
    pcm.pipeline
        .add_many([source.upcast_ref(), &queue, pcm.sink.upcast_ref()])
        .unwrap();
    gst::Element::link_many([source.upcast_ref(), &queue, pcm.sink.upcast_ref()]).unwrap();
    pcm.pipeline.set_state(gst::State::Playing).unwrap();
    let push = |start, duration| {
        let mut buffer = gst::Buffer::with_size(48 * 4 * duration as usize).unwrap();
        let timing = buffer.get_mut().unwrap();
        timing.set_pts(gst::ClockTime::from_mseconds(start));
        timing.set_duration(gst::ClockTime::from_mseconds(duration));
        source.push_buffer(buffer).unwrap();
    };
    let next = || pcm.sink.try_pull_sample(gst::ClockTime::SECOND);
    push(0, 500);
    assert!(next().is_some());
    underrun.recv_timeout(Duration::from_secs(1)).unwrap();
    push(500, 100);
    assert!(pcm.sink.try_pull_sample(gst::ClockTime::from_mseconds(100)).is_none());
    push(600, 400);
    let recovered = next().expect("a half-second of continuous media resumes the queue");
    assert_eq!(
        recovered.buffer().unwrap().pts(),
        Some(gst::ClockTime::from_mseconds(500))
    );
    assert!(next().is_some());
    source.end_of_stream().unwrap();
}

fn setup_local_file(app: &AppSrc, file: Arc<Mutex<File>>, length: i64) {
    app.set_size(length);
    app.set_format(gst::Format::Bytes);
    app.set_stream_type(AppStreamType::RandomAccess);
    let seeker = file.clone();
    app.set_callbacks(
        AppSrcCallbacks::builder()
            .seek_data(move |_, offset| seeker.lock().seek(SeekFrom::Start(offset)).is_ok())
            .need_data(move |app, length| {
                let mut data = Vec::new();
                let result = file.lock().by_ref().take(u64::from(length)).read_to_end(&mut data);
                match result {
                    Ok(0) => {
                        let _ = app.end_of_stream();
                    }
                    Ok(_) => {
                        let _ = app.push_buffer(gst::Buffer::from_mut_slice(data));
                    }
                    Err(error) => {
                        gst::element_error!(app, gst::ResourceError::Read, ("{}", error.kind()));
                        let _ = app.end_of_stream();
                    }
                }
            })
            .build(),
    );
}
