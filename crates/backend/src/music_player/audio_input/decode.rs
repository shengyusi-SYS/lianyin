//! Open finite audio and prepare its native PCM for playback.
use lianyin_share::structs::request::{PlaybackSourceFailure, PlaybackSourceScope};
use lianyin_share::structs::{audio_format::ChannelLayout, music::Music, sync_types::SyncSampleFormat};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::file_source::{FileSource, OpenedMedia, read_failure};

use crate::music_player::{
    audio_input::AudioInput,
    http_range_reader::SourceWorkerTasks,
    quality::{self, FileFormat, FilePreparation, QualityEvent},
    types::{BitDepth, FileSupplyInput, LoadSource, TrackInfo},
};

#[derive(Debug, Error)]
pub(crate) enum AudioSourceError {
    #[error("{0}")]
    SourceFailure(#[from] PlaybackSourceFailure),
    #[error("remote source length request failed")]
    RemoteHead(#[source] anyhow::Error),
    #[error("remote source length is zero")]
    RemoteLengthZero(PlaybackSourceScope),
    #[error("unsupported decoded source format")]
    UnsupportedFormat,
    #[error("GStreamer has no decoder for the source format")]
    MissingDecoder,
    #[error("source preparation worker failed")]
    Join,
}

pub(crate) struct PreparedAudioSource {
    pub(crate) load_source: LoadSource,
    pub(crate) input: AudioInput,
    pub(crate) track_info: TrackInfo,
    pub(crate) start_position_ms: u64,
    pub(crate) seekable: bool,
}

/// The reader owns one selected file across output generations.
#[derive(Clone, Default)]
pub(crate) struct PlaybackFileSession {
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    session: super::gst_file::FileSession,
}

impl PlaybackFileSession {
    pub(crate) fn clear(&self) {
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        ))]
        self.session.clear();
    }

    pub(crate) fn close(&self) {
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        ))]
        self.session.close();
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FileSessionReuse<'a> {
    Preflight(&'a PlaybackFileSession),
    AfterRetirement(&'a PlaybackFileSession),
}

/// Display identity is independent of how the audio is opened and decoded.
pub(crate) struct SourceMetadata {
    pub(crate) id: uuid::Uuid,
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
}

impl From<&Music> for SourceMetadata {
    fn from(music: &Music) -> Self {
        Self {
            id: music.meta.id.as_uuid(),
            title: music.meta.title.clone(),
            artist: (!music.meta.artist.is_empty()).then(|| music.meta.artist.clone()),
            album: (!music.meta.album.is_empty()).then(|| music.meta.album.clone()),
        }
    }
}

impl SourceMetadata {
    pub(crate) fn track(self, sample_rate: u32, channels: u8, duration_ms: u64) -> TrackInfo {
        TrackInfo {
            id: self.id,
            title: self.title,
            artist: self.artist,
            album: self.album,
            duration_ms,
            sample_rate,
            bit_depth: BitDepth::Float32,
            channels,
        }
    }
}

#[cfg(not(feature = "local-preview"))]
pub(crate) async fn open_file_reader(
    path: String,
    id: uuid::Uuid,
    title: String,
    position_ms: u64,
    lifetime: tokio_util::sync::CancellationToken,
    tasks: &SourceWorkerTasks,
) -> anyhow::Result<super::shared::OpenedFile> {
    let prepared = prepare_file(path, id, title, position_ms, lifetime.clone(), tasks).await?;
    let cancellation = super::buffered::InputCancellation::with_token(lifetime);
    let reader =
        super::buffered::BufferedInput::decode(prepared.input, super::format::MIX_FORMAT, tasks, cancellation, None)?;
    Ok(super::shared::OpenedFile {
        reader,
        duration_ms: if prepared.seekable {
            prepared.track_info.duration_ms
        } else {
            0
        },
    })
}

pub(crate) async fn prepare_file(
    path: String,
    id: uuid::Uuid,
    title: String,
    position_ms: u64,
    cancellation: tokio_util::sync::CancellationToken,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, AudioSourceError> {
    prepare_audio_source(
        LoadSource::LocalFile {
            path,
            music_id: None,
            acquisition: None,
            resource: None,
        },
        SourceMetadata {
            id,
            title,
            artist: None,
            album: None,
        },
        Some(position_ms),
        cancellation,
        tasks,
    )
    .await
}

/// Inspect a file for distributed RAW delivery without decoding it on the host.
pub(crate) async fn probe_file_supply(
    source: LoadSource,
    music: &Music,
    cancellation: &CancellationToken,
    tasks: &SourceWorkerTasks,
    session: Option<&PlaybackFileSession>,
) -> Result<Option<(LoadSource, TrackInfo, Option<ChannelLayout>)>, AudioSourceError> {
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    {
        let source = FileSource::resolve(source, cancellation).await?;
        let metadata = SourceMetadata::from(music);
        let key = FileSupplyInput {
            source: source.source.clone(),
            track_id: metadata.id,
            position_ms: 0,
        };
        let cache = session.filter(|_| {
            source.has_reusable_version()
                || matches!(
                    &source.source,
                    LoadSource::LocalFile { resource: Some(identity), .. }
                        if identity.file_version.is_some() || identity.content_key.is_some()
                )
        });
        let (media, reader_id) = if let Some(media) = cache.and_then(|session| session.session.inspected_media(&key)) {
            // A format hit cannot prove the selected path still opens. Let the
            // local reader check the file before reserving any outputs, without
            // parsing its tags again. Range readers validate on each request.
            if source.range.is_none() {
                source.with_media(cancellation, tasks, false, |_| Ok(())).await?;
            }
            (media, None)
        } else {
            let hint = catalog_format_hint(music, &source.source);
            let Some((media, reader_id)) = source
                .with_media(cancellation, tasks, false, move |reader| {
                    let reader_id = reader.reader_cancel.as_ref().map(|handle| handle.reader_id());
                    Ok(probe_format(reader, hint)?.map(|media| (media, reader_id)))
                })
                .await?
            else {
                return Ok(None);
            };
            if let Some(session) = cache {
                session.session.remember_media(key, media);
            }
            (media, reader_id)
        };
        let format = FileFormat {
            rate_hz: media.format.rate_hz(),
            channels: media.format.channels,
            layout: media.layout,
            source_bits: media.source_bits,
        };
        quality::record(
            QualityEvent::FilePrepared(FilePreparation::new(
                metadata.id,
                &source.source,
                reader_id,
                format,
                0,
                false,
            )),
            false,
        );
        Ok(Some((
            source.source,
            metadata.track(media.format.rate_hz(), media.format.channels as u8, media.duration_ms),
            super::format::decoded_channel_layout(media.format.channels, media.layout),
        )))
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        let _ = (source, music, cancellation, tasks, session);
        Err(AudioSourceError::UnsupportedFormat)
    }
}

fn catalog_format_hint(music: &Music, source: &LoadSource) -> Option<(u32, u64)> {
    let selected = match source {
        LoadSource::QueueAudio { .. } => return None,
        LoadSource::LocalFile { resource, .. } => resource.as_ref().and_then(|resource| resource.content_key.as_ref()),
        LoadSource::RemoteStream { resource, .. } => resource.content_key.as_ref(),
        LoadSource::External { target, .. } => target.resource.content_key.as_ref(),
    };
    let content = music.meta.content_key.as_ref()?;
    (selected == Some(content)).then_some((music.detail.sample_rate, u64::from(music.meta.duration_ms)))
}

#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
))]
fn probe_format(
    opened: OpenedMedia,
    hint: Option<(u32, u64)>,
) -> Result<Option<super::gst_file::FileMedia>, AudioSourceError> {
    use lianyin_share::structs::request::PlaybackSourceStage as Stage;
    use symphonia::core::{
        errors::Error,
        formats::{FormatOptions, SeekMode, SeekTo},
    };

    if !opened.source.is_seekable() || opened.source.byte_len().is_none() {
        return Ok(None);
    }
    let scope = opened.scope;
    let options = FormatOptions {
        enable_gapless: true,
        ..Default::default()
    };
    let mut format = match lianyin_media::metadata::probe_audio_format(opened.source, options) {
        Ok(probed) => probed.format,
        Err(Error::IoError(error)) if error.kind() != std::io::ErrorKind::UnexpectedEof => {
            return Err(read_failure(&error, Stage::Preparation, scope).into());
        }
        Err(_) => return Ok(None),
    };
    let Some(track) = format.default_track() else {
        return Ok(None);
    };
    let params = &track.codec_params;
    let (known_rate, known_duration) = hint.unwrap_or_default();
    let rate = params.sample_rate.unwrap_or(known_rate);
    let Some(layout) = params.channels else {
        return Ok(None);
    };
    let channels = layout.count();
    if rate < 50 || !(1..=usize::from(u8::MAX)).contains(&channels) {
        return Ok(None);
    }
    let duration_ms = params
        .n_frames
        .and_then(|frames| {
            params.time_base.map(|base| {
                let time = base.calc_time(frames);
                time.seconds
                    .saturating_mul(1000)
                    .saturating_add((time.frac * 1000.0) as u64)
            })
        })
        .filter(|duration| *duration != 0)
        .unwrap_or(known_duration);
    if duration_ms == 0 {
        return Ok(None);
    }
    let media = super::gst_file::FileMedia {
        format: SyncSampleFormat::new(rate, 32, channels as u16),
        layout: Some(layout),
        source_bits: params.bits_per_sample,
        duration_ms,
        seekable: true,
    };
    let start = SeekTo::TimeStamp {
        ts: params.start_ts,
        track_id: track.id,
    };
    match format.seek(SeekMode::Accurate, start) {
        Ok(_) => Ok(Some(media)),
        Err(Error::IoError(error)) => Err(read_failure(&error, Stage::Seek, scope).into()),
        Err(_) => Ok(None),
    }
}

pub(crate) async fn prepare_audio_source(
    source: LoadSource,
    metadata: SourceMetadata,
    resume_position_ms: Option<u64>,
    cancellation: tokio_util::sync::CancellationToken,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, AudioSourceError> {
    prepare_audio_source_in_session(source, metadata, resume_position_ms, cancellation, tasks, None).await
}

pub(crate) async fn prepare_audio_source_in_session(
    source: LoadSource,
    metadata: SourceMetadata,
    resume_position_ms: Option<u64>,
    cancellation: tokio_util::sync::CancellationToken,
    tasks: &SourceWorkerTasks,
    reuse: Option<FileSessionReuse<'_>>,
) -> Result<PreparedAudioSource, AudioSourceError> {
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    {
        let session = match reuse {
            Some(FileSessionReuse::Preflight(session)) => Some((&session.session, metadata.id, false)),
            Some(FileSessionReuse::AfterRetirement(session)) => Some((&session.session, metadata.id, true)),
            None => None,
        };
        let start_position_ms = resume_position_ms.unwrap_or(0);
        let source = FileSource::resolve(source, &cancellation).await?;
        let result = super::gst_file::prepare_source(&source, start_position_ms, &cancellation, tasks, session).await;
        let (file, media) = match result {
            Err(AudioSourceError::MissingDecoder) => {
                return open_caf(source, metadata, start_position_ms, &cancellation, tasks).await;
            }
            result => result?,
        };
        let load_source = file.file().source().clone();
        let preparation = FilePreparation::new(
            metadata.id,
            &load_source,
            file.file().reader_id(),
            FileFormat {
                rate_hz: media.format.rate_hz(),
                channels: media.format.channels,
                layout: media.layout,
                source_bits: media.source_bits,
            },
            start_position_ms,
            true,
        );
        Ok(PreparedAudioSource {
            load_source,
            track_info: metadata.track(media.format.rate_hz(), media.format.channels as u8, media.duration_ms),
            start_position_ms,
            seekable: media.seekable,
            input: AudioInput::gst_file(file, media.format).with_file_preparation(preparation),
        })
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        let _ = (source, metadata, resume_position_ms, cancellation, tasks, reuse);
        Err(AudioSourceError::UnsupportedFormat)
    }
}

async fn open_caf(
    source: FileSource,
    metadata: SourceMetadata,
    position_ms: u64,
    cancellation: &CancellationToken,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, AudioSourceError> {
    let file = source
        .with_media(cancellation, tasks, true, move |opened| {
            super::caf::CafFile::open(opened, position_ms)?.ok_or(AudioSourceError::MissingDecoder)
        })
        .await?;
    let format = file.format;
    let track_info = metadata.track(format.rate_hz, format.channels as u8, file.duration_ms);
    let load_source = source.source;
    let info = FilePreparation::new(track_info.id, &load_source, file.reader_id(), format, position_ms, true);
    let input =
        AudioInput::caf(file, SyncSampleFormat::new(format.rate_hz, 32, format.channels)).with_file_preparation(info);
    Ok(PreparedAudioSource {
        load_source,
        input,
        track_info,
        start_position_ms: position_ms,
        seekable: true,
    })
}
