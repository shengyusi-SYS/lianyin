//! Distributed file supply needs the decoded clock and seekable file facts only.
//! No host PCM, tag scan or decoder session is required for a remote-only output.
use lianyin_media::metadata::{AudioStream, FileFormat, audio_track, codec_name};
use lianyin_share::structs::{
    audio_format::ChannelLayout,
    music::Music,
    player_state::AudioPathSource,
    request::{PlaybackSourceScope, PlaybackSourceStage as Stage},
    resource::ResourceReadConstraint,
};
use symphonia::core::{
    errors::Error,
    formats::{SeekMode, SeekTo},
    probe::ProbeResult,
};
use tokio_util::sync::CancellationToken;

use super::{
    ape::ApeFile,
    decode::{AudioSourceError, PlaybackFileSession, SourceMetadata},
    dsd::DsdFile,
    file_source::{FileSource, OpenedMedia, is_plain_eof, read_failure},
};
use crate::music_player::{
    http_range_reader::SourceWorkerTasks,
    quality::{self, FilePreparation, QualityEvent},
    types::{LoadSource, TrackInfo},
};

#[derive(Clone)]
pub(super) struct FileInfo {
    pub(super) format: FileFormat,
    pub(super) duration_ms: u64,
    pub(super) original: Option<AudioPathSource>,
}

impl FileInfo {
    pub(super) fn pcm(format: FileFormat, duration_ms: u64, codec: Option<&'static str>) -> Self {
        Self {
            format,
            duration_ms,
            original: codec.map(|name| AudioPathSource {
                codec: Some(name.to_owned()),
                rate_hz: format.rate_hz,
                channels: format.channels as u8,
                bits_per_sample: format.source_bits,
            }),
        }
    }

    pub(super) fn track(&self, metadata: SourceMetadata) -> TrackInfo {
        let mut track = metadata.track(self.format.rate_hz, self.format.channels as u8, self.duration_ms);
        track.source_format = self.original.clone();
        track
    }
}

/// A single observation, independent of playback position. Do not keep a
/// download, peer client, relay capability or decoder alive just to reuse it.
#[derive(Clone, Default)]
pub(super) struct InspectionCache(std::sync::Arc<parking_lot::Mutex<Option<(InspectedFile, FileInfo)>>>);

impl InspectionCache {
    fn get(&self, key: &InspectedFile) -> Option<FileInfo> {
        let record = self.0.lock();
        let (stored, info) = record.as_ref()?;
        (stored == key).then(|| info.clone())
    }

    fn replace(&self, key: InspectedFile, info: &FileInfo) {
        *self.0.lock() = Some((key, info.clone()));
    }

    pub(super) fn clear(&self) {
        self.0.lock().take();
    }
}

#[derive(PartialEq, Eq)]
enum InspectedFile {
    Local(ResourceReadConstraint),
    Range(blake3::Hash),
}

impl FileSource {
    fn inspection_key(&self) -> Option<InspectedFile> {
        if let Some((origin, resource, length)) = &self.range {
            let endpoint = match &self.source {
                LoadSource::RemoteStream { source_endpoint, .. } => Some(source_endpoint.as_str()),
                _ => None,
            };
            return origin
                .playback_version(endpoint, resource, *length)
                .map(InspectedFile::Range);
        }
        let LoadSource::LocalFile {
            resource: Some(file), ..
        } = &self.source
        else {
            return None;
        };
        let identity = file.constraint();
        let size = file.file_version.map_or(0, |version| version.size);
        identity.pins_file_bytes(size).then_some(InspectedFile::Local(identity))
    }

    /// A catalog item may have several encodings. Only an exact copy can
    /// fill missing clock information in the selected stream.
    fn catalog_clock(&self, music: &Music) -> Option<(u32, u64)> {
        let selected = match (&self.range, &self.source) {
            (Some((_, version, _)), _) => version.content_key.as_ref()?,
            (
                _,
                LoadSource::LocalFile {
                    resource: Some(file), ..
                },
            ) => file.content_key.as_ref()?,
            _ => return None,
        };
        (selected == music.meta.content_key.as_ref()?)
            .then_some((music.detail.sample_rate, u64::from(music.meta.duration_ms)))
    }

    /// Inspect a finite file without decoding it. A missing fact permits a
    /// host decoder fallback. A read failure must retain its scope and stage.
    pub(crate) async fn inspect(
        &self,
        music: &Music,
        cancellation: &CancellationToken,
        tasks: &SourceWorkerTasks,
        session: Option<&PlaybackFileSession>,
    ) -> Result<Option<(TrackInfo, Option<ChannelLayout>)>, AudioSourceError> {
        let cache = session.and_then(|session| self.inspection_key().map(|key| (&session.inspected, key)));
        let cached = cache
            .as_ref()
            .and_then(|(cache, key)| cache.get(key))
            .filter(|_| self.range.is_none() || self.has_reusable_version());
        let (media, reader_id) = if let Some(info) = cached {
            // A format hit cannot prove the selected path still opens. Range
            // readers validate their own requests.
            if self.range.is_none() {
                self.with_media(cancellation, tasks, false, |_| Ok(())).await?;
            }
            (info, None)
        } else {
            let hint = self.catalog_clock(music);
            let Some((media, reader_id)) = self
                .with_media(cancellation, tasks, false, move |reader| {
                    let reader_id = reader.reader_cancel.as_ref().map(|handle| handle.reader_id());
                    Ok(probe_format(reader, hint)?
                        .filter(|media| media.duration_ms > 0)
                        .map(|media| (media, reader_id)))
                })
                .await?
            else {
                return Ok(None);
            };
            if let Some((cache, key)) = cache {
                cache.replace(key, &media);
            }
            (media, reader_id)
        };
        let format = media.format;
        quality::record(
            QualityEvent::FilePrepared(FilePreparation::new(
                music.meta.id.as_uuid(),
                &self.source,
                reader_id,
                format,
                0,
                false,
            )),
            false,
        );
        Ok(Some((
            media.track(music.into()),
            super::format::decoded_channel_layout(format.channels, format.layout),
        )))
    }
}

fn probe_format(opened: OpenedMedia, hint: Option<(u32, u64)>) -> Result<Option<FileInfo>, AudioSourceError> {
    if !opened.source.is_seekable() || opened.source.byte_len().is_none() {
        return Ok(None);
    }
    let scope = opened.scope;
    let (reader, _) = match AudioStream::open(opened.source) {
        Ok(value) => value,
        Err(Error::IoError(error)) if !is_plain_eof(&error) => {
            return Err(read_failure(&error, Stage::Preparation, scope).into());
        }
        Err(_) => return Ok(None),
    };
    match reader {
        AudioStream::Ape(mut stream) => ApeFile::inspect(&mut stream, scope).map(Some),
        AudioStream::Dsd(mut stream) => DsdFile::inspect(&mut stream, scope).map(|(_, info)| Some(info)),
        AudioStream::WavPack(mut stream) => match FileFormat::from_wavpack(&mut stream) {
            Ok(facts) => Ok(facts.map(|(format, duration)| FileInfo::pcm(format, duration, Some("wavpack")))),
            Err(error) => {
                if let Some(io) = error.chain().find_map(|err| err.downcast_ref::<std::io::Error>()) {
                    return Err(read_failure(io, Stage::Preparation, scope).into());
                }
                Ok(None)
            }
        },
        AudioStream::Demuxed(probe) => probe_demuxed(probe, scope, hint),
    }
}

fn probe_demuxed(
    mut probe: ProbeResult,
    scope: PlaybackSourceScope,
    hint: Option<(u32, u64)>,
) -> Result<Option<FileInfo>, AudioSourceError> {
    let Some(track) = audio_track(&probe) else {
        return Ok(None);
    };
    let params = &track.codec_params;
    let (known_rate, known_duration) = hint.unwrap_or_default();
    let Some((format, duration)) = FileFormat::from_track(params, known_rate) else {
        return Ok(None);
    };
    let duration_ms = if duration > 0 { duration } else { known_duration };
    if duration_ms == 0 {
        return Ok(None);
    }
    let codec = codec_name(params);
    let start = SeekTo::TimeStamp {
        ts: params.start_ts,
        track_id: track.id,
    };
    match probe.format.seek(SeekMode::Accurate, start) {
        Ok(_) => Ok(Some(FileInfo::pcm(format, duration_ms, codec))),
        Err(Error::IoError(error)) => Err(read_failure(&error, Stage::Seek, scope).into()),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
#[tokio::test]
async fn distributed_probe_reads_channels_and_pcm_clock_before_scraping() {
    use dsd_file::{dff::build_dff, dsf::build_dsf};

    // Synthetic 250 ms silence, AAC at 44.1 kHz (including encoder priming in
    // the track clock), ALAC at 96 kHz (the MP4 16.16 rate field is zero).
    // WavPack is stereo 16-bit with opposite ±1/8 pulses every 250 frames.
    let aac = include_bytes!("../../../tests/fixtures/network_audio/mono-aac.m4a");
    let alac = include_bytes!("../../../tests/fixtures/network_audio/stereo-alac.m4a");
    let mkv = include_bytes!("../../../../media/src/metadata/fixtures/opus.mka");
    let wv = include_bytes!("../../../tests/fixtures/network_audio/stereo.wv");
    let ape = include_bytes!("../../../tests/fixtures/network_audio/ape-local-pcm.ape");
    let dsf = build_dsf(2_822_400, &[vec![0x69; 44100], vec![0x96; 44100]], None);
    let dff = build_dff(5_644_800, &[vec![0x69; 88200], vec![0x96; 88200]], None);
    let cases: &[(&str, &[u8], u32, u8, u64)] = &[
        ("mono.m4a", aac, 44100, 1, 273),
        ("stereo.m4a", alac, 96000, 2, 250),
        ("opus.mka", mkv, 48000, 2, 1208),
        ("stereo.wv", wv, 44100, 2, 250),
        ("ramp.ape", ape, 8000, 2, 260),
        ("dsd.dsf", &dsf, 88200, 2, 125),
        ("dsd.dff", &dff, 88200, 2, 125),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("download.part");
    let cancel = CancellationToken::new();
    let tasks = SourceWorkerTasks::default();
    for &(name, bytes, rate, channels, duration) in cases {
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            lianyin_media::probe_preferred_audio_extension(&path).unwrap(),
            name.split_once('.').map(|(_, ext)| ext),
            "{name}"
        );
        let file = FileSource::resolve(
            LoadSource::LocalFile {
                path: path.to_string_lossy().into_owned(),
                music_id: None,
                acquisition: None,
                resource: None,
            },
            &cancel,
        )
        .await
        .unwrap();
        let (track, _) = file
            .inspect(&Music::default(), &cancel, &tasks, None)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no file supply for {name}"));
        assert_eq!(
            (track.sample_rate, track.channels, track.duration_ms),
            (rate, channels, duration),
            "{name}"
        );
        let original = track
            .source_format
            .expect("unscanned original format from the actual stream");
        if name == "opus.mka" {
            assert_eq!(original.codec.as_deref(), Some("opus"));
            assert_eq!(original.bits_per_sample, None);
        }
        if rate == 88200 {
            assert_eq!(original.bits_per_sample, Some(1));
            assert_eq!(original.rate_hz, if name == "dsd.dsf" { 2_822_400 } else { 5_644_800 });
        }
    }
    tasks.join(true).await;
}
