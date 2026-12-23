//! One Zone CELT encoder; outputs decode the same packets before the renderer.

mod codec;

use std::{collections::VecDeque, sync::Arc};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use lianyin_audio_types::{PcmSourceTime, SyncSampleFormat, SyncTimeval};
use sendspin::audio::decode::{Decoder, OpusDecoder};
use serde::{Deserialize, Serialize};

use super::pcm_chunk::{PcmF32Le, Semantics, SyncPcmChunk};
use codec::{PacketEncoder, packet_capacity};

pub use lianyin_audio_types::OPUS_SAMPLE_RATE as OPUS_RATE;
pub const OPUS_PACKET_FRAMES: usize = 960;
const PREROLL_PACKETS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PacketSpan {
    frames: u16,
    timestamp_zone_us: i64,
    source_time: Option<PcmSourceTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OpusPacket {
    index: u64,
    first_valid: u16,
    valid_frames: u16,
    spans: Vec<PacketSpan>,
    // Only compressed bytes are retained, with no PCM or recursive history.
    preroll: Arc<[Bytes]>,
}

#[derive(Serialize, Deserialize)]
struct WirePacket {
    index: u64,
    first_valid: u16,
    valid_frames: u16,
    spans: Vec<PacketSpan>,
    preroll: Vec<Vec<u8>>,
    packet: Vec<u8>,
}

fn format(channels: u16) -> Result<SyncSampleFormat> {
    ensure!(
        packet_capacity(channels).is_some(),
        "Opus requires mono, stereo, 5.1 or 7.1"
    );
    Ok(SyncSampleFormat::new(OPUS_RATE, 32, channels))
}

fn frame_us(frames: u64) -> Result<i64> {
    i64::try_from(u128::from(frames) * 1_000_000 / u128::from(OPUS_RATE)).context("Opus frame time overflow")
}

fn advanced(time: Option<PcmSourceTime>, offset_us: i64) -> Result<Option<PcmSourceTime>> {
    time.map(|time| {
        let (linear, fixed) = time.origins();
        Ok(PcmSourceTime::from_origins(
            linear
                .map(|value| value.checked_add(offset_us).context("Opus source time overflow"))
                .transpose()?,
            fixed,
        ))
    })
    .transpose()
    .map(Option::flatten)
}

impl SyncPcmChunk {
    pub fn is_opus(&self) -> bool {
        self.opus.is_some()
    }

    pub fn decoded_span_count(&self) -> usize {
        self.opus.as_ref().map_or(1, |packet| packet.spans.len())
    }

    /// The renderer timestamps source fragments independently. The last real
    /// fragment, rather than a second aggregate rounding, defines the endpoint.
    pub fn opus_presented_end_us(&self) -> Option<i64> {
        let span = self.opus.as_ref()?.spans.last()?;
        span.timestamp_zone_us
            .checked_add(frame_us(u64::from(span.frames)).ok()?)
    }

    /// A continuous H3 body omits history after its first packet. Local readers
    /// retain the same bounded compressed history without serializing it.
    pub fn to_opus_wire(&self, include_preroll: bool) -> Result<Vec<u8>> {
        let packet = self.opus.as_ref().context("not an Opus chunk")?;
        let wire = WirePacket {
            index: packet.index,
            first_valid: packet.first_valid,
            valid_frames: packet.valid_frames,
            spans: packet.spans.clone(),
            preroll: if include_preroll {
                packet.preroll.iter().map(|bytes| bytes.to_vec()).collect()
            } else {
                Vec::new()
            },
            packet: self.data.to_vec(),
        };
        postcard::to_stdvec(&wire).context("encode Opus wire metadata")
    }

    pub fn from_opus_wire(timestamp: SyncTimeval, payload: &[u8], pcm_format: SyncSampleFormat) -> Result<Self> {
        let (wire, rest): (WirePacket, _) = postcard::take_from_bytes(payload).context("decode Opus wire metadata")?;
        ensure!(rest.is_empty(), "trailing Opus wire metadata");
        let mut chunk = Self::new(timestamp, wire.packet, pcm_format);
        chunk.opus = Some(Arc::new(OpusPacket {
            index: wire.index,
            first_valid: wire.first_valid,
            valid_frames: wire.valid_frames,
            spans: wire.spans,
            preroll: wire.preroll.into_iter().map(Bytes::from).collect(),
        }));
        validate_wire_packet(&chunk)?;
        Ok(chunk)
    }
}

fn validate_wire_packet(chunk: &SyncPcmChunk) -> Result<()> {
    let packet = chunk.opus.as_ref().context("not an Opus chunk")?;
    ensure!(
        chunk.format() == format(chunk.format().channels)?,
        "invalid Opus decoded format"
    );
    ensure!(chunk.timestamp.is_normalized(), "Opus timestamp is not normalized");
    let max_packet = packet_capacity(chunk.format().channels).context("unsupported Opus packet layout")?;
    ensure!(
        !chunk.data.is_empty() && chunk.data.len() <= max_packet,
        "invalid Opus packet length"
    );
    ensure!(
        chunk.overlay_gain.is_none(),
        "Opus packets cannot carry RAW overlay gain"
    );
    ensure!(packet.index < u64::MAX, "Opus packet index overflows its successor");
    ensure!(packet.valid_frames > 0, "Opus packet has no effective frames");
    ensure!(
        usize::from(packet.first_valid) + usize::from(packet.valid_frames) <= OPUS_PACKET_FRAMES,
        "invalid Opus frame trim"
    );
    ensure!(
        packet.spans.len() <= usize::from(packet.valid_frames),
        "too many Opus source spans"
    );
    ensure!(
        packet.spans.iter().all(|span| span.frames > 0),
        "empty Opus source span"
    );
    ensure!(
        packet.spans.iter().map(|span| usize::from(span.frames)).sum::<usize>() == usize::from(packet.valid_frames),
        "Opus source spans do not cover valid audio"
    );
    ensure!(
        packet
            .spans
            .first()
            .is_some_and(|span| span.timestamp_zone_us == chunk.start_usec()),
        "Opus packet timestamp differs from its first valid frame"
    );
    ensure!(
        packet.preroll.len() <= PREROLL_PACKETS && packet.preroll.len() as u64 <= packet.index,
        "invalid Opus history length"
    );
    ensure!(
        packet
            .preroll
            .iter()
            .all(|bytes| !bytes.is_empty() && bytes.len() <= max_packet),
        "invalid Opus history packet length"
    );
    for span in &packet.spans {
        span.timestamp_zone_us
            .checked_add(frame_us(u64::from(span.frames))?)
            .context("Opus span endpoint overflow")?;
    }
    Ok(())
}

impl OpusPacket {
    pub(super) fn offset_presentation(&mut self, offset_us: i64) {
        for span in &mut self.spans {
            span.timestamp_zone_us = span.timestamp_zone_us.saturating_add(offset_us);
        }
    }

    pub(super) fn semantics(&self, format: SyncSampleFormat) -> Semantics {
        Semantics {
            frame_size_bytes: format.frame_size_bytes(),
            frame_count: u32::from(self.valid_frames),
            duration_usec: i64::from(self.valid_frames) * 1_000_000 / i64::from(OPUS_RATE),
        }
    }
}

struct InputSpan {
    first: u64,
    frames: u64,
    timestamp_zone_us: i64,
    source_time: Option<PcmSourceTime>,
}

pub struct ZoneOpusEncoder {
    encoder: PacketEncoder,
    format: SyncSampleFormat,
    pending: Vec<f32>,
    lookahead: u64,
    spans: VecDeque<InputSpan>,
    input_frames: u64,
    packet_index: u64,
    history: VecDeque<Bytes>,
    finished: bool,
}

impl ZoneOpusEncoder {
    pub fn new(channels: u16) -> Result<Self> {
        let format = format(channels)?;
        let encoder = PacketEncoder::new(channels)?;
        let lookahead = encoder.lookahead();
        Ok(Self {
            encoder,
            format,
            pending: Vec::new(),
            lookahead,
            spans: VecDeque::new(),
            input_frames: 0,
            packet_index: 0,
            history: VecDeque::new(),
            finished: false,
        })
    }

    pub fn push(&mut self, chunk: SyncPcmChunk, mut emit: impl FnMut(SyncPcmChunk)) -> Result<()> {
        ensure!(!self.finished, "Opus encoder already finished");
        ensure!(
            !chunk.is_opus() && chunk.format() == self.format,
            "Opus encoder requires matching 48 kHz Float32 input"
        );
        ensure!(chunk.overlay_gain.is_none(), "mix RAW overlays before Opus encoding");
        let frames = u64::from(chunk.validate_semantics()?.frame_count);
        if frames == 0 {
            return Ok(());
        }
        let samples = PcmF32Le::new(&chunk.data, self.format.channels)
            .context("incomplete Opus input frame")?
            .contiguous();
        ensure!(
            samples.iter().all(|sample| sample.is_finite()),
            "non-finite Opus input sample"
        );
        self.spans.push_back(InputSpan {
            first: self.input_frames,
            frames,
            timestamp_zone_us: chunk.start_usec(),
            source_time: chunk.source_time,
        });
        self.input_frames = self
            .input_frames
            .checked_add(frames)
            .context("Opus source frame count overflow")?;
        let mut remaining = samples.as_ref();
        let packet_samples = OPUS_PACKET_FRAMES * usize::from(self.format.channels);
        while !remaining.is_empty() {
            if self.pending.is_empty() && remaining.len() >= packet_samples {
                let (packet, rest) = remaining.split_at(packet_samples);
                self.encode_packet(packet, &mut emit)?;
                remaining = rest;
            } else {
                let count = (packet_samples - self.pending.len()).min(remaining.len());
                let (prefix, rest) = remaining.split_at(count);
                self.pending.extend_from_slice(prefix);
                remaining = rest;
                if self.pending.len() == packet_samples {
                    self.encode_pending(&mut emit)?;
                }
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, mut emit: impl FnMut(SyncPcmChunk)) -> Result<()> {
        ensure!(!self.finished, "Opus encoder already finished");
        self.finished = true;
        if self.input_frames == 0 {
            return Ok(());
        }
        while self.packet_index * (OPUS_PACKET_FRAMES as u64) < self.input_frames + self.lookahead {
            self.encode_pending(&mut emit)?;
        }
        Ok(())
    }

    fn encode_pending(&mut self, emit: &mut impl FnMut(SyncPcmChunk)) -> Result<()> {
        let mut samples = std::mem::take(&mut self.pending);
        samples.resize(OPUS_PACKET_FRAMES * usize::from(self.format.channels), 0.0);
        let result = self.encode_packet(&samples, emit);
        samples.clear();
        self.pending = samples;
        result
    }

    fn encode_packet(&mut self, input: &[f32], emit: &mut impl FnMut(SyncPcmChunk)) -> Result<()> {
        let max_packet = packet_capacity(self.format.channels).expect("encoder has a supported layout");
        let mut bytes = vec![0; max_packet];
        let count = self.encoder.encode(input, &mut bytes)?;
        ensure!(
            count > 0 && count <= max_packet,
            "Opus encoder returned invalid packet length"
        );
        bytes.truncate(count);
        let bytes = Bytes::from(bytes);
        let decoded_start = self.packet_index * OPUS_PACKET_FRAMES as u64;
        let decoded_end = decoded_start + OPUS_PACKET_FRAMES as u64;
        let valid_start = decoded_start.max(self.lookahead);
        let valid_end = decoded_end.min(self.input_frames + self.lookahead);
        let first = valid_start - self.lookahead;
        let end = valid_end - self.lookahead;
        let mut spans: Vec<PacketSpan> = Vec::new();
        for span in &self.spans {
            let from = first.max(span.first);
            let to = end.min(span.first + span.frames);
            if from >= to {
                continue;
            }
            let offset_us = frame_us(from - span.first)?;
            let next = PacketSpan {
                frames: (to - from) as u16,
                timestamp_zone_us: span
                    .timestamp_zone_us
                    .checked_add(offset_us)
                    .context("Opus span timestamp overflow")?,
                source_time: advanced(span.source_time, offset_us)?,
            };
            if let Some(previous) = spans.last_mut() {
                let elapsed = frame_us(u64::from(previous.frames))?;
                if previous.timestamp_zone_us.checked_add(elapsed) == Some(next.timestamp_zone_us)
                    && advanced(previous.source_time, elapsed)? == next.source_time
                {
                    previous.frames += next.frames;
                    continue;
                }
            }
            spans.push(next);
        }
        let timestamp = spans
            .first()
            .context("encoded Opus frames have no input interval")?
            .timestamp_zone_us;
        let packet = OpusPacket {
            index: self.packet_index,
            first_valid: (valid_start - decoded_start) as u16,
            valid_frames: (valid_end - valid_start) as u16,
            spans,
            preroll: self.history.iter().cloned().collect(),
        };
        let mut chunk = SyncPcmChunk::with_bytes(SyncTimeval::from_usec(timestamp), bytes.clone(), self.format);
        chunk.opus = Some(Arc::new(packet));
        emit(chunk);
        self.history.push_back(bytes);
        if self.history.len() > PREROLL_PACKETS {
            self.history.pop_front();
        }
        self.packet_index += 1;
        while self.spans.front().is_some_and(|span| span.first + span.frames <= end) {
            self.spans.pop_front();
        }
        Ok(())
    }
}

pub struct DecodedOpusSpan {
    pub timestamp_zone_us: i64,
    pub samples: Arc<[f32]>,
    pub source_time: Option<PcmSourceTime>,
}

pub struct OpusOutputDecoder {
    // Every output owns a preparer. Allocate codec state only for an Opus stream.
    decoder: Box<OpusDecoder>,
    channels: u16,
    next_packet: Option<u64>,
}

impl OpusOutputDecoder {
    pub fn new(channels: u16) -> Result<Self> {
        format(channels)?;
        Ok(Self {
            decoder: Box::new(codec::decoder(channels)?),
            channels,
            next_packet: None,
        })
    }

    pub fn decode(&mut self, chunk: &SyncPcmChunk) -> Result<Vec<DecodedOpusSpan>> {
        ensure!(
            chunk.format().channels == self.channels,
            "Opus output channel count changed"
        );
        let packet = chunk.opus.as_ref().context("not an Opus chunk")?;
        if let Some(next) = self.next_packet {
            ensure!(packet.index >= next, "stale or duplicate Opus packet");
        }
        if self.next_packet != Some(packet.index) {
            let needed = (packet.index.min(PREROLL_PACKETS as u64)) as usize;
            ensure!(
                packet.preroll.len() == needed,
                "Opus join or packet gap requires its compressed pre-roll"
            );
            if self.next_packet.is_some() {
                *self.decoder = codec::decoder(self.channels).context("reset Sendspin Opus decoder")?;
            }
            for prior in packet.preroll.iter() {
                let samples = self.decoder.decode(prior).context("decode Opus pre-roll")?;
                ensure!(
                    samples.len() == OPUS_PACKET_FRAMES * usize::from(self.channels),
                    "invalid Opus pre-roll duration"
                );
            }
        }
        let samples = self
            .decoder
            .decode(&chunk.data)
            .context("decode Sendspin Opus packet")?;
        ensure!(
            samples.len() == OPUS_PACKET_FRAMES * usize::from(self.channels),
            "invalid Opus packet duration"
        );
        let mut offset = usize::from(packet.first_valid) * usize::from(self.channels);
        let mut decoded = Vec::with_capacity(packet.spans.len());
        for span in &packet.spans {
            let end = offset + usize::from(span.frames) * usize::from(self.channels);
            decoded.push(DecodedOpusSpan {
                timestamp_zone_us: span.timestamp_zone_us,
                samples: if offset == 0 && end == samples.len() {
                    samples.clone()
                } else {
                    Arc::from(&samples[offset..end])
                },
                source_time: span.source_time,
            });
            offset = end;
        }
        self.next_packet = Some(packet.index + 1);
        Ok(decoded)
    }
}

#[cfg(test)]
mod tests;
