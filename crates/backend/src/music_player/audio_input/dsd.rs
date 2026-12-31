//! The catalog describes DSD. The zone clock and the output devices see the
//! actual PCM from the decimator. Never hand a MHz bit clock to the PCM mixer.
use std::io::{self, Read, Seek, SeekFrom};

use dsd_pcm::{BitOrder, Decimator};
use lianyin_media::metadata::{
    FileFormat,
    dsd::{Header, Layout},
};
use lianyin_share::structs::request::{
    PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceScope as Scope,
    PlaybackSourceStage as Stage,
};
use symphonia::core::io::MediaSourceStream;

use super::{decode::AudioSourceError, file_probe::FileInfo, file_source::read_failure};

pub(super) struct DsdFile {
    stream: MediaSourceStream,
    scope: Scope,
    filter: Decimator,
    planar: bool,
    bytes: Vec<u8>,
    remaining_per_channel: u64,
    discard_frames: u64,
    pcm: Vec<f64>,
}

const MAX_PCM_RATE: u32 = 88_200;

impl DsdFile {
    /// A host offering the original file only needs the decimation ratio.
    /// Build filter coefficients and history on the devices that play it.
    pub(super) fn inspect(
        stream: &mut MediaSourceStream,
        scope: Scope,
    ) -> Result<(Header, FileInfo), AudioSourceError> {
        let source = Header::read(stream).map_err(|err| match err.kind() {
            io::ErrorKind::Unsupported | io::ErrorKind::InvalidData => AudioSourceError::UnsupportedFormat,
            _ => read_failure(&err, Stage::Preparation, scope).into(),
        })?;
        let factor =
            dsd_pcm::decimation_factor(source.rate, MAX_PCM_RATE).ok_or(AudioSourceError::UnsupportedFormat)?;
        if let Layout::Planar { block_bytes, .. } = source.layout
            && !block_bytes.is_multiple_of((factor / 8) as usize)
        {
            return Err(AudioSourceError::UnsupportedFormat);
        }
        let info = FileInfo {
            format: FileFormat {
                rate_hz: source.rate / factor,
                channels: 2,
                layout: None,
                source_bits: None,
            },
            duration_ms: source.duration_ms(),
            original: Some(lianyin_share::structs::player_state::AudioPathSource {
                codec: Some("dsd".to_owned()),
                rate_hz: source.rate,
                bits_per_sample: Some(1),
                channels: 2,
            }),
        };
        Ok((source, info))
    }

    pub(super) fn open(
        mut stream: MediaSourceStream,
        scope: Scope,
        position_ms: u64,
    ) -> Result<(Self, FileInfo), AudioSourceError> {
        let (source, info) = Self::inspect(&mut stream, scope)?;
        let (block, order, planar) = match source.layout {
            Layout::Planar { block_bytes, lsb_first } => (
                block_bytes,
                if lsb_first {
                    BitOrder::LsbFirst
                } else {
                    BitOrder::MsbFirst
                },
                true,
            ),
            Layout::Interleaved => (4096, BitOrder::MsbFirst, false),
        };
        let filter = Decimator::with_max_output_rate(source.rate, 2, MAX_PCM_RATE)
            .map_err(|_| AudioSourceError::UnsupportedFormat)?
            .with_bit_order(order);
        let target = position_ms.saturating_mul(u64::from(info.format.rate_hz)) / 1000;
        if target >= filter.output_frames(source.samples) {
            return Err(Failure {
                stage: Stage::Seek,
                scope: Scope::Decode,
                cause: Cause::Unsupported,
            }
            .into());
        }
        // Seek on a channel block and a decimation boundary. Decode enough
        // history for every tap, then discard only samples before the target.
        let bytes_per_frame = u64::from(filter.factor() / 8);
        let preroll = (filter.latency() as u64 + 1) * 2;
        let start = target.saturating_sub(preroll) * bytes_per_frame;
        let start = start / block as u64 * block as u64;
        if start > 0 {
            stream
                .seek(SeekFrom::Start(source.data_offset + 2 * start))
                .map_err(|err| read_failure(&err, Stage::Seek, scope))?;
        }
        Ok((
            Self {
                stream,
                scope,
                filter,
                planar,
                bytes: vec![0; 2 * block],
                remaining_per_channel: source.samples / 8 - start,
                discard_frames: target - start / bytes_per_frame,
                pcm: Vec::new(),
            },
            info,
        ))
    }

    pub(super) fn next_samples(&mut self) -> Result<Option<Vec<f32>>, Failure> {
        while self.remaining_per_channel > 0 {
            self.pcm.clear();
            let block = self.bytes.len() / 2;
            let count = self.remaining_per_channel.min(block as u64) as usize;
            // DSF pads both channels independently, DFF ends exactly at the payload.
            let size = if self.planar { 2 * block } else { 2 * count };
            self.stream
                .read_exact(&mut self.bytes[..size])
                .map_err(|err| read_failure(&err, Stage::Read, self.scope))?;
            if self.planar {
                let (left, right) = self.bytes.split_at(block);
                self.filter
                    .process_planar(&[&left[..count], &right[..count]], &mut self.pcm)
            } else {
                self.filter.process_interleaved(&self.bytes[..size], &mut self.pcm)
            }
            .map_err(|_| Failure {
                stage: Stage::Codec,
                scope: Scope::Decode,
                cause: Cause::DecodeError,
            })?;
            self.remaining_per_channel -= count as u64;
            if self.remaining_per_channel == 0 {
                self.filter.finish(&mut self.pcm);
            }
            let skip = self.discard_frames.min(self.pcm.len() as u64 / 2);
            self.discard_frames -= skip;
            let samples = &self.pcm[2 * skip as usize..];
            if !samples.is_empty() {
                return Ok(Some(samples.iter().map(|&s| s as f32).collect()));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
#[test]
fn dsd_planar_and_interleaved_have_identical_seek_and_tail() {
    use super::{direct::DirectFile, file_source::OpenedMedia};
    use dsd_file::{dff::build_dff, dsf::build_dsf};
    use std::io::Cursor;

    fn decode(bytes: &[u8], rate: u32, ms: u64) -> Vec<f32> {
        let opened = OpenedMedia {
            source: Box::new(Cursor::new(bytes.to_vec())),
            reader_cancel: None,
            scope: Scope::LocalFileRead,
        };
        let mut file = DirectFile::open(opened, ms).unwrap().unwrap();
        let source = file.info.original.as_ref().unwrap();
        assert_eq!((source.rate_hz, source.bits_per_sample), (rate, Some(1)));
        assert_eq!((file.info.format.rate_hz, file.info.format.channels), (88_200, 2));
        let mut output = Vec::new();
        while let Some(block) = file.next_samples().unwrap() {
            output.extend(block);
        }
        output
    }

    let dir = tempfile::tempdir().unwrap();
    let tag = Some(b"ID3\x03\0\0\0\0\0\x0fTIT2\0\0\0\x05\0\0\0Tone".as_slice());
    for rate in [2_822_400, 5_644_800] {
        // Uneven final block, two channels with opposite polarity.
        let n = rate as usize / 64 + 23;
        let left: Vec<_> = (0..n).map(|i| if i % 281 < 133 { 0x69u8 } else { 0x6b }).collect();
        let mut channels = [left.clone(), left.into_iter().map(|x| !x).collect()];
        let dff = build_dff(rate, &channels, tag);
        for byte in channels.iter_mut().flatten() {
            *byte = byte.reverse_bits();
        }
        let dsf = build_dsf(rate, &channels, tag);
        let expected = decode(&dff, rate, 0);
        assert_eq!(expected.len(), n * 8 / (rate as usize / 88_200) * 2);
        assert!(expected.iter().any(|s| s.abs() > 0.1));
        assert!(expected.chunks_exact(2).all(|frame| (frame[0] + frame[1]).abs() < 1e-6));
        assert!(decode(&dsf, rate, 0) == expected);
        for (name, bytes) in [("probe.dsf", dsf), ("probe.dff", dff)] {
            let path = dir.path().join(name);
            std::fs::write(&path, &bytes).unwrap();
            let music = lianyin_media::metadata::scrape_local_move_metadata(&path).unwrap();
            assert_eq!(music.meta.title, "Tone");
            assert_eq!(music.detail.sample_rate, rate);
            assert_eq!(music.detail.bits_per_sample, 1);
            assert!(decode(&bytes, rate, 73) == expected[73 * 88_200 / 1000 * 2..]);
        }
    }
}
