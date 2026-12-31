//! Monkey's Audio: seek to one independently decodable frame, then discard the
//! leading interleaved samples once. No track-sized PCM or decoded cache.
use ape_decoder::{ApeDecoder, ApeError, ApeFileInfo, format};
use lianyin_media::metadata::FileFormat;
use lianyin_share::structs::request::{
    PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceScope as Scope,
    PlaybackSourceStage as Stage,
};
use symphonia::core::{conv::FromSample, io::MediaSourceStream};

use super::{decode::AudioSourceError, file_probe::FileInfo, file_source::read_failure};

pub(super) struct ApeFile {
    reader: ApeDecoder<MediaSourceStream>,
    scope: Scope,
    frame: u32,
    skip_bytes: usize,
}

impl ApeFile {
    /// The sender only needs the header and seek table. Allocating predictors
    /// is work for a decoder that will actually consume frames.
    pub(super) fn inspect(stream: &mut MediaSourceStream, scope: Scope) -> Result<FileInfo, AudioSourceError> {
        let parsed = format::parse(stream).map_err(|e| classify(e, Stage::Preparation, scope))?;
        Self::describe(&parsed)
    }

    fn describe(file: &ApeFileInfo) -> Result<FileInfo, AudioSourceError> {
        let header = &file.header;
        let unsupported = format::APE_FORMAT_FLAG_FLOATING_POINT
            | format::APE_FORMAT_FLAG_BIG_ENDIAN
            | format::APE_FORMAT_FLAG_SIGNED_8_BIT;
        if file.descriptor.version < 3950
            || !matches!(header.channels, 1 | 2)
            || !matches!(header.bits_per_sample, 8 | 16 | 24 | 32)
            || header.format_flags & unsupported != 0
            || header.sample_rate < 50
            || header.blocks_per_frame == 0
            || file.seek_table.len() < header.total_frames as usize
            || file.total_blocks <= 0
        {
            return Err(AudioSourceError::UnsupportedFormat);
        }
        let format = FileFormat {
            rate_hz: header.sample_rate,
            channels: header.channels,
            layout: None,
            source_bits: Some(header.bits_per_sample.into()),
        };
        Ok(FileInfo::pcm(format, file.length_ms as u64, Some("ape")))
    }

    pub(super) fn open(
        stream: MediaSourceStream,
        scope: Scope,
        position_ms: u64,
    ) -> Result<(Self, FileInfo), AudioSourceError> {
        let mut reader = ApeDecoder::new(stream).map_err(|e| classify(e, Stage::Preparation, scope))?;
        let media = Self::describe(reader.file_info())?;
        let info = reader.info();
        let start = position_ms.saturating_mul(u64::from(info.sample_rate)) / 1000;
        if start >= info.total_samples {
            return Err(Failure {
                stage: Stage::Seek,
                scope: Scope::Decode,
                cause: Cause::Unsupported,
            }
            .into());
        }
        let align = usize::from(info.block_align);
        let seek = reader.seek(start).map_err(|e| classify(e, Stage::Seek, scope))?;
        Ok((
            Self {
                reader,
                scope,
                frame: seek.frame_index,
                skip_bytes: seek.skip_samples as usize * align,
            },
            media,
        ))
    }

    pub(super) fn next_samples(&mut self) -> Result<Option<Vec<f32>>, Failure> {
        if self.frame >= self.reader.total_frames() {
            return Ok(None);
        }
        let bytes = self
            .reader
            .decode_frame(self.frame)
            .map_err(|e| classify(e, Stage::Codec, self.scope))?;
        self.frame += 1;
        let samples = bytes
            .get(std::mem::take(&mut self.skip_bytes)..)
            .filter(|s| !s.is_empty())
            .ok_or(Failure {
                stage: Stage::Codec,
                cause: Cause::DecodeError,
                scope: Scope::Decode,
            })?;
        let pcm = match self.reader.info().bits_per_sample {
            8 => samples.iter().copied().map(f32::from_sample).collect(),
            16 => samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&v| f32::from_sample(i16::from_le_bytes(v)))
                .collect(),
            24 => samples
                .as_chunks::<3>()
                .0
                .iter()
                .map(|&[a, b, c]| f32::from_sample(i32::from_le_bytes([0, a, b, c])))
                .collect(),
            32 => samples
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&v| f32::from_sample(i32::from_le_bytes(v)))
                .collect(),
            _ => unreachable!("sample size checked when opening"),
        };
        Ok(Some(pcm))
    }
}

fn classify(error: ApeError, stage: Stage, scope: Scope) -> Failure {
    let cause = match error {
        ApeError::Io(error) => return read_failure(&error, stage, scope),
        ApeError::UnsupportedVersion(_) => Cause::Unsupported,
        _ => Cause::DecodeError,
    };
    Failure {
        stage,
        scope: Scope::Decode,
        cause,
    }
}
