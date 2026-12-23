//! CAF compatibility when GStreamer cannot decode the authorized file.

use std::io;

use lianyin_share::structs::request::{
    PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceScope as Scope,
    PlaybackSourceStage as Stage,
};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{Decoder, DecoderOptions},
    errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::{MediaSource, MediaSourceStream},
};
use symphonia::default::formats::CafReader;

use crate::music_player::{http_range_reader::ReaderCancelHandle, quality::FileFormat};

use super::{
    decode::AudioSourceError,
    file_source::{OpenedMedia, read_failure},
};

pub(super) struct CafFile {
    reader: CafReader,
    codec: Box<dyn Decoder>,
    reader_cancel: Option<ReaderCancelHandle>,
    scope: Scope,
    start_frame: u64,
    pub(super) format: FileFormat,
    pub(super) duration_ms: u64,
}

impl CafFile {
    pub(super) fn open(
        OpenedMedia {
            mut source,
            reader_cancel,
            scope,
        }: OpenedMedia,
        position_ms: u64,
    ) -> Result<Option<Self>, AudioSourceError> {
        if !has_caf_header(&mut *source).map_err(|error| read_failure(&error, Stage::Preparation, scope))? {
            return Ok(None);
        }
        // The CAF signature identifies the demuxer. Open it directly to preserve read errors.
        let stream = MediaSourceStream::new(source, Default::default());
        let mut reader = CafReader::try_new(
            stream,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
        )
        .map_err(|error| classify(error, Stage::Preparation, scope))?;
        let track = reader.default_track().ok_or(AudioSourceError::UnsupportedFormat)?;
        let parameters = &track.codec_params;
        let channels = parameters
            .channels
            .filter(|channels| channels.count() != 0 && channels.count() <= u8::MAX as usize)
            .ok_or(AudioSourceError::UnsupportedFormat)?;
        let rate_hz = parameters
            .sample_rate
            .filter(|rate| *rate >= 50)
            .ok_or(AudioSourceError::UnsupportedFormat)?;
        let format = FileFormat {
            rate_hz,
            channels: u16::try_from(channels.count()).map_err(|_| AudioSourceError::UnsupportedFormat)?,
            layout: Some(channels),
            source_bits: parameters.bits_per_sample,
        };
        let duration_ms = parameters.n_frames.unwrap_or(0).saturating_mul(1000) / u64::from(rate_hz);
        let codec = symphonia::default::get_codecs()
            .make(parameters, &DecoderOptions::default())
            .map_err(|error| classify(error, Stage::Codec, scope))?;
        let start_frame = position_ms.saturating_mul(u64::from(rate_hz)) / 1000;
        if start_frame != 0 {
            if parameters.n_frames.is_some_and(|frames| start_frame >= frames) {
                return Err(AudioSourceError::SourceFailure(Failure {
                    stage: Stage::Seek,
                    scope: Scope::Decode,
                    cause: Cause::Unsupported,
                }));
            }
            let track_id = track.id;
            reader
                .seek(
                    SeekMode::Accurate,
                    SeekTo::TimeStamp {
                        ts: start_frame,
                        track_id,
                    },
                )
                .map_err(|error| classify(error, Stage::Seek, scope))?;
        }
        Ok(Some(Self {
            reader,
            codec,
            reader_cancel,
            scope,
            start_frame,
            format,
            duration_ms,
        }))
    }

    pub(super) fn reader_id(&self) -> Option<u64> {
        self.reader_cancel.as_ref().map(ReaderCancelHandle::reader_id)
    }

    pub(super) fn reader_cancel(&self) -> Option<ReaderCancelHandle> {
        self.reader_cancel.clone()
    }

    pub(super) fn next_samples(&mut self) -> Result<Option<Vec<f32>>, Failure> {
        loop {
            let packet = match self.reader.next_packet() {
                Err(Error::IoError(error)) if is_end_of_stream(&error) => return Ok(None),
                result => result.map_err(|error| classify(error, Stage::Demux, self.scope))?,
            };
            let decoded = self
                .codec
                .decode(&packet)
                .map_err(|error| classify(error, Stage::Codec, self.scope))?;
            let mut pcm = SampleBuffer::new(decoded.capacity() as u64, *decoded.spec());
            pcm.copy_interleaved_ref(decoded);
            let channels = usize::from(self.format.channels);
            let first = self.start_frame.saturating_sub(packet.ts());
            let first = (first.min((pcm.samples().len() / channels) as u64) as usize) * channels;
            if first < pcm.samples().len() {
                return Ok(Some(pcm.samples()[first..].to_vec()));
            }
        }
    }
}

fn has_caf_header(source: &mut dyn MediaSource) -> io::Result<bool> {
    let mut signature = [0; 4];
    match source.read_exact(&mut signature) {
        Err(error) if is_end_of_stream(&error) => Ok(false),
        Err(error) => Err(error),
        Ok(()) if &signature != b"caff" => Ok(false),
        Ok(()) => source.rewind().map(|_| true),
    }
}

fn is_end_of_stream(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::UnexpectedEof && !error.get_ref().is_some_and(|inner| inner.is::<Failure>())
}

fn classify(error: Error, stage: Stage, scope: Scope) -> Failure {
    let cause = match error {
        Error::IoError(error) => return read_failure(&error, stage, scope),
        Error::DecodeError(_) => Cause::DecodeError,
        Error::Unsupported(_) | Error::SeekError(_) => Cause::Unsupported,
        Error::LimitError(_) => Cause::LimitError,
        Error::ResetRequired => Cause::ResetRequired,
    };
    Failure {
        cause,
        stage,
        scope: Scope::Decode,
    }
}

#[cfg(test)]
mod tests {
    use crate::music_player::{
        audio_input::{buffered::BufferedInput, decode::prepare_file},
        http_range_reader::SourceWorkerTasks,
    };
    use lianyin_share::structs::request::PlaybackSourceOutcome;

    #[tokio::test]
    async fn direct_caf_playback_seeks_and_preserves_the_tail() {
        // A mono 8 kHz, 2,087-frame PCM ramp encoded as CAF.
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            include_bytes!("../../../tests/fixtures/network_audio/caf-local-pcm.caf"),
        )
        .unwrap();
        let tasks = SourceWorkerTasks::default();
        let prepared = prepare_file(
            file.path().to_string_lossy().into_owned(),
            uuid::Uuid::now_v7(),
            "CAF fixture".to_owned(),
            75,
            Default::default(),
            &tasks,
        )
        .await
        .unwrap();
        let format = prepared.input.format();
        assert_eq!((format.rate_hz(), format.channels), (8_000, 1));
        let mut input = BufferedInput::decoded(prepared.input, format, &tasks).unwrap();
        let mut frames = Vec::new();
        let end = loop {
            match input.next_block().await {
                Ok(block) => frames.extend_from_slice(&block.samples),
                Err(outcome) => break outcome,
            }
        };
        assert_eq!(end, PlaybackSourceOutcome::Completed);
        assert_eq!(frames.len(), 2087 - 600);
        assert_eq!(frames[0], f32::from(600_i16 - 1024) / 32768.0);
        assert_eq!(*frames.last().unwrap(), f32::from(2086_i16 - 1024) / 32768.0);
        drop(input);
        tasks.join(true).await;
    }
}
