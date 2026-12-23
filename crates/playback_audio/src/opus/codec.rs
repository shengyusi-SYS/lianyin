//! Family 1 Opus uses Vorbis order. The rest of the pipeline uses speaker order.

use anyhow::{Context, Result};
use opus_rs::{
    Application, OpusEncoder,
    multistream_encoder::{MultistreamEncoder, MultistreamEncoderHeader},
};
use sendspin::audio::decode::OpusDecoder;

use super::{OPUS_PACKET_FRAMES, OPUS_RATE};

const SURROUND_FAMILY: i32 = 1;
const APPLICATION: Application = Application::RestrictedLowDelay;
const MAX_SINGLE_PACKET_BYTES: usize = 1_275;

fn surround(channels: u16) -> Option<(&'static [usize], usize)> {
    match channels {
        6 => Some((&[0, 2, 1, 4, 5, 3], 4)),
        8 => Some((&[0, 2, 1, 6, 7, 4, 5, 3], 5)),
        _ => None,
    }
}

pub(super) fn packet_capacity(channels: u16) -> Option<usize> {
    match channels {
        1 | 2 => Some(MAX_SINGLE_PACKET_BYTES),
        _ => surround(channels).map(|(_, streams)| {
            // Family 1 packs one self-delimited stream per elementary encoder.
            (MAX_SINGLE_PACKET_BYTES + 1) * streams + 2 * (streams - 1)
        }),
    }
}

pub(super) enum PacketEncoder {
    Single(Box<OpusEncoder>),
    Surround {
        encoder: Box<MultistreamEncoder>,
        order: &'static [usize],
        reordered: Vec<f32>,
    },
}

impl PacketEncoder {
    pub(super) fn new(channels: u16) -> Result<Self> {
        if let Some((order, _)) = surround(channels) {
            let encoder =
                MultistreamEncoder::new_surround(OPUS_RATE as i32, usize::from(channels), SURROUND_FAMILY, APPLICATION)
                    .map_err(|error| anyhow::anyhow!("create surround Opus encoder: {error}"))?;
            return Ok(Self::Surround {
                encoder: Box::new(encoder),
                order,
                reordered: vec![0.0; OPUS_PACKET_FRAMES * order.len()],
            });
        }
        let mut encoder = OpusEncoder::new(OPUS_RATE as i32, usize::from(channels), APPLICATION)
            .map_err(|error| anyhow::anyhow!("create Opus encoder: {error:?}"))?;
        encoder.bitrate_bps = if channels == 1 { 64_000 } else { 96_000 };
        Ok(Self::Single(Box::new(encoder)))
    }

    pub(super) fn lookahead(&self) -> u64 {
        let samples = match self {
            Self::Single(encoder) => encoder.lookahead(),
            Self::Surround { encoder, .. } => encoder.first_stream().lookahead(),
        };
        samples as u64
    }

    pub(super) fn encode(&mut self, samples: &[f32], output: &mut [u8]) -> Result<usize> {
        match self {
            Self::Single(encoder) => encoder
                .encode(samples, OPUS_PACKET_FRAMES, output)
                .map_err(|error| anyhow::anyhow!("encode Opus packet: {error:?}")),
            Self::Surround {
                encoder,
                order,
                reordered,
            } => {
                for (source, target) in samples
                    .chunks_exact(order.len())
                    .zip(reordered.chunks_exact_mut(order.len()))
                {
                    for (cell, &speaker) in target.iter_mut().zip(*order) {
                        *cell = source[speaker];
                    }
                }
                encoder
                    .encode(reordered, OPUS_PACKET_FRAMES, output)
                    .map_err(|error| anyhow::anyhow!("encode surround Opus packet: {error}"))
            }
        }
    }
}

pub(super) fn decoder(channels: u16) -> Result<OpusDecoder> {
    let Some((order, _)) = surround(channels) else {
        return OpusDecoder::new(OPUS_RATE, channels as u8).context("create Sendspin Opus decoder");
    };
    let header =
        MultistreamEncoderHeader::new_surround(OPUS_RATE as i32, usize::from(channels), SURROUND_FAMILY, APPLICATION)
            .map_err(|error| anyhow::anyhow!("read Opus channel mapping: {error}"))?;
    let mut mapping = [0; 8];
    for (&speaker, &decoded) in order.iter().zip(header.mapping()) {
        mapping[speaker] = decoded;
    }
    OpusDecoder::with_channel_mapping(
        OPUS_RATE,
        header.streams() as u8,
        header.coupled_streams() as u8,
        &mapping[..order.len()],
    )
    .context("create Sendspin surround Opus decoder")
}
