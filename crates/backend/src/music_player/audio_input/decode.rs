//! Open finite audio and prepare its native PCM for playback.
use lianyin_media::metadata::FileFormat;
use lianyin_share::structs::request::{PlaybackSourceFailure, PlaybackSourceScope};
use lianyin_share::structs::{music::Music, sync_types::SyncSampleFormat};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use super::{file_probe::InspectionCache, file_source::FileSource};

use crate::music_player::{
    audio_input::AudioInput,
    http_range_reader::SourceWorkerTasks,
    quality::FilePreparation,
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
    pub(super) inspected: InspectionCache,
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
        self.inspected.clear();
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
        self.inspected.clear();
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

/// Catalog facts only guide reader selection. The authorized bytes decide.
#[derive(Default)]
pub(crate) struct SourceMetadata {
    format_hint: Option<&'static str>,
    id: uuid::Uuid,
    title: String,
    artist: Option<String>,
    album: Option<String>,
}

impl From<&Music> for SourceMetadata {
    fn from(music: &Music) -> Self {
        Self {
            format_hint: lianyin_media::normalize_audio_format(&music.detail.format)
                .or_else(|| lianyin_media::metadata::audio_file_format(std::path::Path::new(&music.meta.file_name))),
            id: music.meta.id.as_uuid(),
            title: music.meta.title.clone(),
            artist: (!music.meta.artist.is_empty()).then(|| music.meta.artist.clone()),
            album: (!music.meta.album.is_empty()).then(|| music.meta.album.clone()),
        }
    }
}

fn track_hint(track: &TrackInfo) -> Option<&'static str> {
    track
        .source_format
        .as_ref()?
        .codec
        .as_deref()
        .and_then(super::direct::reader_hint)
}

impl SourceMetadata {
    pub(crate) fn named(id: uuid::Uuid, title: String) -> Self {
        Self {
            id,
            title,
            ..Default::default()
        }
    }

    /// An inserted input may have a different execution ID from the catalog track.
    pub(crate) fn from_track(id: uuid::Uuid, track: &TrackInfo) -> Self {
        Self {
            id,
            format_hint: track_hint(track),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
        }
    }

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
            source_format: None,
        }
    }
}

#[cfg(not(feature = "local-preview"))]
pub(crate) async fn open_file_reader(
    path: String,
    id: uuid::Uuid,
    title: String,
    position_ms: u64,
    lifetime: CancellationToken,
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
    cancellation: CancellationToken,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, AudioSourceError> {
    prepare_audio_source(
        LoadSource::LocalFile {
            path,
            music_id: None,
            acquisition: None,
            resource: None,
        },
        SourceMetadata::named(id, title),
        Some(position_ms),
        cancellation,
        tasks,
    )
    .await
}

pub(crate) async fn prepare_audio_source(
    source: LoadSource,
    metadata: SourceMetadata,
    resume_position_ms: Option<u64>,
    cancellation: CancellationToken,
    tasks: &SourceWorkerTasks,
) -> Result<PreparedAudioSource, AudioSourceError> {
    FileSource::resolve(source, &cancellation)
        .await?
        .decode(metadata, resume_position_ms, cancellation, tasks, None)
        .await
}

impl FileSupplyInput {
    /// On a receiver, the read grant carries no decoder selection.
    pub(crate) fn new(source: LoadSource, track_id: uuid::Uuid, position_ms: u64) -> Self {
        Self {
            source,
            track_id,
            position_ms,
            format_hint: None,
        }
    }

    /// Local outputs can use the host's observation even on extensionless files.
    pub(crate) fn for_track(source: LoadSource, track: &TrackInfo, position_ms: u64) -> Self {
        Self {
            format_hint: track_hint(track),
            ..Self::new(source, track.id, position_ms)
        }
    }

    pub(crate) async fn decode(
        &self,
        cancellation: CancellationToken,
        tasks: &SourceWorkerTasks,
        session: &PlaybackFileSession,
    ) -> Result<PreparedAudioSource, AudioSourceError> {
        let metadata = SourceMetadata {
            id: self.track_id,
            format_hint: self.format_hint,
            ..Default::default()
        };
        FileSource::resolve(self.source.clone(), &cancellation)
            .await?
            .decode(
                metadata,
                Some(self.position_ms),
                cancellation,
                tasks,
                Some(FileSessionReuse::AfterRetirement(session)),
            )
            .await
    }
}

impl FileSource {
    pub(crate) async fn decode(
        self,
        metadata: SourceMetadata,
        resume_position_ms: Option<u64>,
        cancellation: CancellationToken,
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
            let prefer_direct = super::direct::preferred(&self.source, metadata.format_hint);
            let direct = || {
                self.with_media(&cancellation, tasks, true, move |opened| {
                    super::direct::DirectFile::open(opened, start_position_ms)
                })
            };
            if prefer_direct && let Some(file) = direct().await? {
                return Ok(prepared_direct(file, self.source, metadata, start_position_ms));
            }
            let result = super::gst_file::prepare_source(&self, start_position_ms, &cancellation, tasks, session).await;
            let (file, media) = match result {
                Err(AudioSourceError::MissingDecoder) if !prefer_direct => {
                    // Extensionless or mislabeled sources can still be identified by signature.
                    let file = direct().await?.ok_or(AudioSourceError::MissingDecoder)?;
                    return Ok(prepared_direct(file, self.source, metadata, start_position_ms));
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
            let _ = (self, metadata, resume_position_ms, cancellation, tasks, reuse);
            Err(AudioSourceError::UnsupportedFormat)
        }
    }
}

fn prepared_direct(
    file: super::direct::DirectFile,
    load_source: LoadSource,
    metadata: SourceMetadata,
    position_ms: u64,
) -> PreparedAudioSource {
    let format = file.info.format;
    let track_info = file.info.track(metadata);
    let info = FilePreparation::new(track_info.id, &load_source, file.reader_id(), format, position_ms, true);
    let input = AudioInput::direct(file, SyncSampleFormat::new(format.rate_hz, 32, format.channels))
        .with_file_preparation(info);
    PreparedAudioSource {
        load_source,
        input,
        track_info,
        start_position_ms: position_ms,
        seekable: true,
    }
}
