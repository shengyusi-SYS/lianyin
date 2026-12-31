//! CAF compatibility when GStreamer cannot decode the authorized file.

use lianyin_media::metadata::FileFormat;
use lianyin_share::structs::request::{
    PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceScope as Scope,
    PlaybackSourceStage as Stage,
};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{Decoder, DecoderOptions},
    errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::MediaSourceStream,
};
use symphonia::default::formats::CafReader;

use super::{
    decode::AudioSourceError,
    file_source::{is_plain_eof, read_failure},
};

pub(super) struct CafFile {
    reader: CafReader,
    codec: Box<dyn Decoder>,
    scope: Scope,
    start_frame: u64,
}

impl CafFile {
    pub(super) fn open(
        stream: MediaSourceStream,
        scope: Scope,
        position_ms: u64,
    ) -> Result<(Self, FileFormat, u64), AudioSourceError> {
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
        let (format, duration_ms) = FileFormat::from_track(parameters, 0).ok_or(AudioSourceError::UnsupportedFormat)?;
        let codec = symphonia::default::get_codecs()
            .make(parameters, &DecoderOptions::default())
            .map_err(|error| classify(error, Stage::Codec, scope))?;
        let start_frame = position_ms.saturating_mul(u64::from(format.rate_hz)) / 1000;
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
        Ok((
            Self {
                reader,
                codec,
                scope,
                start_frame,
            },
            format,
            duration_ms,
        ))
    }

    pub(super) fn next_samples(&mut self) -> Result<Option<Vec<f32>>, Failure> {
        loop {
            let packet = match self.reader.next_packet() {
                Err(Error::IoError(error)) if is_plain_eof(&error) => return Ok(None),
                result => result.map_err(|error| classify(error, Stage::Demux, self.scope))?,
            };
            let decoded = self
                .codec
                .decode(&packet)
                .map_err(|error| classify(error, Stage::Codec, self.scope))?;
            let channels = decoded.spec().channels.count();
            let mut pcm = SampleBuffer::new(decoded.capacity() as u64, *decoded.spec());
            pcm.copy_interleaved_ref(decoded);
            let first = self.start_frame.saturating_sub(packet.ts());
            let first = (first.min((pcm.samples().len() / channels) as u64) as usize) * channels;
            if first < pcm.samples().len() {
                return Ok(Some(pcm.samples()[first..].to_vec()));
            }
        }
    }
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
