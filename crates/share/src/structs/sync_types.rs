use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};
pub use lianyin_audio_types::{PcmSourceTime, SyncSampleFormat, SyncTimeval};
use serde::{Deserialize, Serialize};

use super::{
    clock::{Generation, StreamId},
    device_sync_status::ParticipantEpoch,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamExecutionTuple {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub participant_epoch: ParticipantEpoch,
}

impl StreamExecutionTuple {
    pub fn new(stream_id: StreamId, generation: Generation, participant_epoch: ParticipantEpoch) -> Self {
        Self {
            stream_id,
            generation,
            participant_epoch,
        }
    }
}

pub const SYNC_WIRE_CHUNK_HEADER_LEN: usize = 12;
pub const SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN: usize = 256 * 1024;
// Postcard enum discriminant and at most two signed 64-bit timestamps.
pub const SYNC_WIRE_SOURCE_TIME_MAX_LEN: usize = 1 + 2 * 10;
pub const SYNC_WIRE_CHUNK_MAX_FRAME_LEN: usize =
    SYNC_WIRE_CHUNK_HEADER_LEN + SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN + SYNC_WIRE_SOURCE_TIME_MAX_LEN + 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncWireChunk {
    pub timestamp: SyncTimeval,
    pub payload: Vec<u8>,
}

impl SyncWireChunk {
    pub fn checked_pcm_payload_len(format: SyncSampleFormat, frames: usize) -> Option<usize> {
        let frame_size = usize::from(format.frame_size_bytes());
        if frame_size == 0 {
            return None;
        }
        frames.checked_mul(frame_size)
    }

    pub fn pcm_payload_fits(format: SyncSampleFormat, frames: usize) -> bool {
        Self::checked_pcm_payload_len(format, frames)
            .is_some_and(|payload_len| payload_len <= SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN)
    }

    pub fn write_to(&self, writer: &mut impl Write) -> Result<()> {
        Self::write_payload(self.timestamp, &self.payload, writer)
    }

    pub fn write_payload(timestamp: SyncTimeval, payload: &[u8], writer: &mut impl Write) -> Result<()> {
        ensure!(timestamp.is_normalized(), "timestamp usec must be normalized");
        let sec = i32::try_from(timestamp.sec).context("timestamp sec out of wire i32 range")?;
        ensure!(
            payload.len() <= SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN,
            "payload exceeds {} bytes",
            SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN
        );
        let payload_len = u32::try_from(payload.len()).context("payload length does not fit in u32")?;

        writer.write_all(&sec.to_le_bytes()).context("write sec")?;
        writer.write_all(&timestamp.usec.to_le_bytes()).context("write usec")?;
        writer
            .write_all(&payload_len.to_le_bytes())
            .context("write payload length")?;
        writer.write_all(payload).context("write payload")?;
        Ok(())
    }

    pub fn read_from(reader: &mut impl Read) -> Result<Self> {
        let mut sec_bytes = [0_u8; 4];
        reader.read_exact(&mut sec_bytes).context("read sec")?;

        let mut usec_bytes = [0_u8; 4];
        reader.read_exact(&mut usec_bytes).context("read usec")?;

        let mut payload_len_bytes = [0_u8; 4];
        reader
            .read_exact(&mut payload_len_bytes)
            .context("read payload length")?;

        let timestamp = SyncTimeval {
            sec: i64::from(i32::from_le_bytes(sec_bytes)),
            usec: i32::from_le_bytes(usec_bytes),
        };
        ensure!(timestamp.is_normalized(), "timestamp usec must be normalized");

        let payload_len = u32::from_le_bytes(payload_len_bytes) as usize;
        ensure!(
            payload_len <= SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN,
            "payload exceeds {} bytes",
            SYNC_WIRE_CHUNK_MAX_PAYLOAD_LEN
        );

        let mut payload = vec![0_u8; payload_len];
        reader.read_exact(&mut payload).context("read payload")?;

        Ok(Self { timestamp, payload })
    }

    pub fn eof() -> Self {
        Self {
            timestamp: SyncTimeval::from_usec(0),
            payload: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{SyncTimeval, SyncWireChunk};

    // Test data source: handwritten values and public little-endian integer layout.
    fn decode_hex(input: &str) -> Vec<u8> {
        let hex: String = input.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(hex.len() % 2, 0, "hex input must have even length");

        hex.as_bytes()
            .chunks(2)
            .map(|pair| {
                let text = std::str::from_utf8(pair).expect("hex pairs should be valid utf-8");
                u8::from_str_radix(text, 16).expect("hex pairs should parse")
            })
            .collect()
    }

    #[test]
    fn write_then_read_roundtrip() {
        let chunk = SyncWireChunk {
            timestamp: SyncTimeval::from_usec(1_234_567),
            payload: vec![1, 2, 3, 4],
        };
        let mut encoded = Vec::new();
        chunk.write_to(&mut encoded).unwrap();

        let decoded = SyncWireChunk::read_from(&mut Cursor::new(encoded)).unwrap();
        assert_eq!(decoded, chunk);
    }

    #[test]
    fn eof_marker() {
        let chunk = SyncWireChunk::eof();
        assert_eq!(chunk.timestamp, SyncTimeval::from_usec(0));
        assert!(chunk.payload.is_empty());
    }

    #[test]
    fn read_empty_input() {
        let error = SyncWireChunk::read_from(&mut Cursor::new(Vec::<u8>::new())).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn read_truncated_payload() {
        let bytes = decode_hex(
            "
            00 00 00 00
            00 00 00 00
            04 00 00 00
            aa bb
            ",
        );
        let error = SyncWireChunk::read_from(&mut Cursor::new(bytes)).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn read_exact_payload() {
        let bytes = decode_hex(
            "
            01 00 00 00
            40 e2 01 00
            03 00 00 00
            aa bb cc
            ",
        );
        let chunk = SyncWireChunk::read_from(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(chunk.timestamp.sec, 1);
        assert_eq!(chunk.timestamp.usec, 123_456);
        assert_eq!(chunk.payload, vec![0xaa, 0xbb, 0xcc]);
    }

    #[test]
    fn oversized_payload_rejected() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0_i32.to_le_bytes());
        bytes.extend_from_slice(&0_i32.to_le_bytes());
        bytes.extend_from_slice(&(256_u32 * 1024 + 1).to_le_bytes());

        let error = SyncWireChunk::read_from(&mut Cursor::new(bytes)).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn write_rejects_sec_out_of_i32_range() {
        let chunk = SyncWireChunk {
            timestamp: SyncTimeval {
                sec: i64::from(i32::MAX) + 1,
                usec: 0,
            },
            payload: vec![1, 2, 3],
        };

        let error = chunk.write_to(&mut Vec::new()).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn write_rejects_oversized_payload() {
        let chunk = SyncWireChunk {
            timestamp: SyncTimeval::from_usec(0),
            payload: vec![0_u8; 256 * 1024 + 1],
        };

        let error = chunk.write_to(&mut Vec::new()).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn read_rejects_non_normalized_usec() {
        let bytes = decode_hex(
            "
            00 00 00 00
            40 42 0f 00
            00 00 00 00
            ",
        );
        let error = SyncWireChunk::read_from(&mut Cursor::new(bytes)).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn handwritten_hex_decode() {
        let bytes = decode_hex(
            "
            ff ff ff ff
            20 a1 07 00
            04 00 00 00
            01 02 03 04
            ",
        );
        let chunk = SyncWireChunk::read_from(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(chunk.timestamp.sec, -1);
        assert_eq!(chunk.timestamp.usec, 500_000);
        assert_eq!(chunk.payload, vec![1, 2, 3, 4]);
    }
}
