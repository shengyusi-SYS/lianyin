//! Shared file facts for the catalog and the seekable decoder. Reading a
//! playback header never follows an ID3 pointer to the end of a remote file.
use std::io::{self, Read, Seek, SeekFrom};

use dsd_file::{Container, DsdReader, dff, dsf};
use symphonia::core::{
    io::{BufReader, MediaSourceStream},
    meta::MetadataBuilder,
};

use super::collection::CollectionMetadata;

pub enum Layout {
    Planar { block_bytes: usize, lsb_first: bool },
    Interleaved,
}

pub struct Header {
    pub rate: u32,
    pub samples: u64,
    pub data_offset: u64,
    pub layout: Layout,
    tag_offset: Option<u64>,
}

impl Header {
    pub fn read(input: &mut impl Read) -> io::Result<Self> {
        let reader = DsdReader::new(input).map_err(file_error)?;
        let rate = reader.sample_rate();
        if reader.channels() != 2 || reader.is_dst() || !matches!(rate, 2_822_400 | 5_644_800) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Expected uncompressed stereo DSD64 or DSD128",
            ));
        }
        let (data_offset, layout, tag_offset) = match reader.container() {
            Container::Dsf(header) => {
                let blocks = header
                    .payload_bytes_per_channel()
                    .div_ceil(u64::from(header.block_size));
                if blocks * u64::from(header.block_size) * 2 > header.data_size {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Incomplete DSF channel blocks",
                    ));
                }
                (
                    dsf::DATA_OFFSET,
                    Layout::Planar {
                        block_bytes: header.block_size as usize,
                        lsb_first: header.bits_per_sample == 1,
                    },
                    (header.metadata_offset != 0).then_some(header.metadata_offset),
                )
            }
            Container::Dff(header) => (header.data_offset, Layout::Interleaved, None),
        };
        let samples = reader.sample_count();
        if samples == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Empty DSD payload"));
        }
        Ok(Self {
            rate,
            samples,
            data_offset,
            layout,
            tag_offset,
        })
    }

    pub fn duration_ms(&self) -> u64 {
        self.samples.saturating_mul(1000) / u64::from(self.rate)
    }
}

fn file_error(error: dsd_file::Error) -> io::Error {
    match error {
        dsd_file::Error::Io(error) => error,
        error => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

pub(super) fn metadata(input: &mut MediaSourceStream) -> anyhow::Result<CollectionMetadata> {
    let header = Header::read(input)?;
    let mut tags = MetadataBuilder::new();
    // A damaged optional tag does not make the audio stream unplayable.
    if let Some(offset) = header.tag_offset {
        input.seek(SeekFrom::Start(offset))?;
        let _ = symphonia_metadata::id3v2::read_id3v2(input, &mut tags);
    } else if matches!(header.layout, Layout::Interleaved)
        && let Some(bytes) = dff::find_id3(input, super::MAX_STAGED_COVER_BYTES as u64).map_err(file_error)?
    {
        let _ = symphonia_metadata::id3v2::read_id3v2(&mut BufReader::new(&bytes), &mut tags);
    }
    Ok(CollectionMetadata {
        codec: "dsd",
        rate: header.rate,
        bits: 1,
        duration_ms: header.duration_ms().try_into().unwrap_or_default(),
        tags: tags.metadata(),
    })
}
