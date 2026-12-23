use anyhow::{Result, ensure};
use bytes::Bytes;
use lianyin_audio_types::{PcmSourceTime, SyncSampleFormat, SyncTimeval};
use std::{borrow::Cow, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Semantics {
    pub frame_size_bytes: u16,
    pub frame_count: u32,
    pub duration_usec: i64,
}

/// Interleaved PCM payload. A complete frame need not start at a native f32 address.
#[derive(Clone, Copy)]
pub struct PcmF32Le<'a> {
    words: &'a [[u8; 4]],
    channels: usize,
}

impl<'a> PcmF32Le<'a> {
    pub fn new(bytes: &'a [u8], channels: u16) -> Option<Self> {
        let (words, rest) = bytes.as_chunks::<4>();
        let channels = usize::from(channels);
        (rest.is_empty() && channels != 0 && words.len().is_multiple_of(channels)).then_some(Self { words, channels })
    }

    pub fn frames(self) -> usize {
        self.words.len() / self.channels
    }

    /// Keep just the intersection with the requested frame interval before any conversion.
    pub fn window(self, skip: usize, limit: usize) -> Option<Self> {
        let count = self.frames().checked_sub(skip)?.min(limit);
        let words = &self.words[skip * self.channels..(skip + count) * self.channels];
        Some(Self { words, ..self })
    }

    pub fn samples(self) -> impl ExactSizeIterator<Item = f32> + 'a {
        self.words.iter().copied().map(f32::from_le_bytes)
    }

    pub fn contiguous(self) -> Cow<'a, [f32]> {
        if cfg!(target_endian = "little")
            && let Ok(samples) = bytemuck::try_cast_slice(self.words)
        {
            return Cow::Borrowed(samples);
        }
        Cow::Owned(self.samples().collect())
    }
}

/// A timestamped Zone block: native Float32 samples or one compressed Opus packet.
/// The format and frame count describe its decoded presentation in either case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPcmChunk {
    pub timestamp: SyncTimeval,
    pub data: Bytes,
    pub source_time: Option<PcmSourceTime>,
    /// Present on timed overlay samples. Gain is the background percentage.
    pub overlay_gain: Option<u8>,
    format: SyncSampleFormat,
    read_cursor_bytes: usize,
    pub(super) opus: Option<Arc<super::opus::OpusPacket>>,
}

impl SyncPcmChunk {
    pub fn new(timestamp: SyncTimeval, data: Vec<u8>, format: SyncSampleFormat) -> Self {
        Self::with_bytes(timestamp, data.into(), format)
    }

    pub fn with_bytes(timestamp: SyncTimeval, data: Bytes, format: SyncSampleFormat) -> Self {
        Self {
            timestamp,
            data,
            source_time: None,
            overlay_gain: None,
            format,
            read_cursor_bytes: 0,
            opus: None,
        }
    }

    pub fn from_samples(timestamp: SyncTimeval, samples: Arc<[f32]>, format: SyncSampleFormat) -> Self {
        struct NativeSamples(Arc<[f32]>);
        impl AsRef<[u8]> for NativeSamples {
            fn as_ref(&self) -> &[u8] {
                bytemuck::cast_slice(&self.0)
            }
        }
        Self::with_bytes(timestamp, Bytes::from_owner(NativeSamples(samples)), format)
    }

    pub fn start_usec(&self) -> i64 {
        self.timestamp.to_usec()
    }

    /// Place relative media on the committed timeline. Source observations
    /// already use the producing Zone's clock and keep their original times.
    pub fn offset_presentation(&mut self, offset_us: i64) {
        if offset_us == 0 {
            return;
        }
        self.timestamp = SyncTimeval::from_usec(self.start_usec().saturating_add(offset_us));
        if let Some(packet) = &mut self.opus {
            Arc::make_mut(packet).offset_presentation(offset_us);
        }
    }

    pub fn format(&self) -> SyncSampleFormat {
        self.format
    }

    pub fn validate_semantics(&self) -> Result<Semantics> {
        if let Some(packet) = &self.opus {
            return Ok(packet.semantics(self.format));
        }
        let frame_size_bytes = self.format.frame_size_bytes();
        ensure!(self.timestamp.is_normalized(), "timestamp usec must be normalized");
        ensure!(self.format.rate_hz() > 0, "sample rate must be greater than zero");
        ensure!(frame_size_bytes > 0, "frame size must be greater than zero");
        ensure!(
            self.data.len() % usize::from(frame_size_bytes) == 0,
            "payload length must align to frame size"
        );

        let frame_count = u32::try_from(self.data.len() / usize::from(frame_size_bytes))?;
        let duration_usec = duration_usec_for_frames(frame_count, self.format.rate_hz());
        Ok(Semantics {
            frame_size_bytes,
            frame_count,
            duration_usec,
        })
    }

    pub fn try_duration_usec(&self) -> Result<i64> {
        self.validate_semantics().map(|semantics| semantics.duration_usec)
    }

    pub fn duration_usec(&self) -> i64 {
        self.try_duration_usec().unwrap_or(0)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn read_frames(&mut self, output: &mut [u8], frames: u32) -> u32 {
        if self.is_opus() {
            return 0;
        }
        let Ok(semantics) = self.validate_semantics() else {
            return 0;
        };

        let frame_size = usize::from(semantics.frame_size_bytes);
        if frame_size == 0 || frames == 0 || output.is_empty() || self.read_cursor_bytes >= self.data.len() {
            return 0;
        }

        let remaining_frames = (self.data.len() - self.read_cursor_bytes) / frame_size;
        let output_frames = output.len() / frame_size;
        let readable_frames = remaining_frames.min(output_frames).min(frames as usize);
        let readable_bytes = readable_frames * frame_size;
        if readable_bytes == 0 {
            return 0;
        }

        let end = self.read_cursor_bytes + readable_bytes;
        output[..readable_bytes].copy_from_slice(&self.data[self.read_cursor_bytes..end]);
        self.read_cursor_bytes = end;
        readable_frames as u32
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_end(&self) -> bool {
        self.read_cursor_bytes >= self.data.len()
    }
}

fn duration_usec_for_frames(frame_count: u32, rate_hz: u32) -> i64 {
    if rate_hz == 0 {
        return 0;
    }

    i64::from(frame_count) * 1_000_000 / i64::from(rate_hz)
}

#[cfg(test)]
mod tests {
    use lianyin_audio_types::{SyncSampleFormat, SyncTimeval};

    use super::{PcmF32Le, SyncPcmChunk};

    #[test]
    fn stereo_window_reads_the_same_frames_at_an_odd_packet_offset() {
        let samples = [0.0_f32, 0.25, -1.25, 1.5, 0.75, -0.5];
        let mut packet = [0_u32; 7];
        let bytes = bytemuck::cast_slice_mut::<_, u8>(&mut packet);
        for offset in [0, 1] {
            let payload = &mut bytes[offset..offset + 24];
            for (word, sample) in payload.chunks_exact_mut(4).zip(samples) {
                word.copy_from_slice(&sample.to_le_bytes());
            }
            let pcm = PcmF32Le::new(payload, 2).unwrap();
            assert!(pcm.samples().eq(samples));
            let middle = pcm.window(1, 1).unwrap().contiguous();
            assert_eq!(middle.as_ref(), &[-1.25, 1.5]);
            if cfg!(target_endian = "little") && offset == 0 {
                assert!(matches!(middle, std::borrow::Cow::Borrowed(_)));
            }
        }
    }

    fn f32_stereo_format() -> SyncSampleFormat {
        SyncSampleFormat::new(44_100, 32, 2)
    }

    fn payload_for_frames(frames: usize) -> Vec<u8> {
        let frame_size = usize::from(f32_stereo_format().frame_size_bytes());
        (0..frames * frame_size).map(|byte| byte as u8).collect()
    }

    #[test]
    fn validate_aligned_f32_stereo() {
        let chunk = SyncPcmChunk::new(
            SyncTimeval::from_usec(1_000),
            payload_for_frames(4),
            f32_stereo_format(),
        );

        let semantics = chunk.validate_semantics().expect("aligned chunk should validate");

        assert_eq!(semantics.frame_size_bytes, 8);
        assert_eq!(semantics.frame_count, 4);
        assert_eq!(semantics.duration_usec, 90);
    }

    #[test]
    fn validate_unaligned_data() {
        let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(1_000), vec![0; 7], f32_stereo_format());

        assert!(chunk.validate_semantics().is_err());
    }

    #[test]
    fn validate_zero_rate() {
        let format = SyncSampleFormat::new(0, 32, 2);
        let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(1_000), vec![0; 8], format);

        assert!(chunk.validate_semantics().is_err());
    }

    #[test]
    fn validate_zero_frame_size() {
        let format = SyncSampleFormat::new(44_100, 0, 2);
        let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(1_000), vec![0; 8], format);

        assert!(chunk.validate_semantics().is_err());
    }

    #[test]
    fn validate_rejects_non_normalized_timestamp() {
        let chunk = SyncPcmChunk::new(
            SyncTimeval {
                sec: 1,
                usec: 1_000_000,
            },
            vec![0; 8],
            f32_stereo_format(),
        );

        assert!(chunk.validate_semantics().is_err());
    }

    #[test]
    fn try_duration_invalid_chunk_returns_error() {
        let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(1_000), vec![0; 7], f32_stereo_format());

        assert!(chunk.try_duration_usec().is_err());
    }

    #[test]
    fn try_duration_empty_payload_returns_zero() {
        let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(1_000), Vec::new(), f32_stereo_format());

        assert_eq!(chunk.try_duration_usec().expect("empty chunk should validate"), 0);
        assert!(chunk.is_end());
    }

    #[test]
    fn read_frames_partial() {
        let mut chunk = SyncPcmChunk::new(
            SyncTimeval::from_usec(1_000),
            payload_for_frames(3),
            f32_stereo_format(),
        );
        let mut first = vec![0; 8];
        let mut second = vec![0; 16];

        assert_eq!(chunk.read_frames(&mut first, 1), 1);
        assert_eq!(chunk.read_frames(&mut second, 2), 2);
        assert!(chunk.is_end());
    }

    #[test]
    fn read_frames_past_end() {
        let mut chunk = SyncPcmChunk::new(
            SyncTimeval::from_usec(1_000),
            payload_for_frames(2),
            f32_stereo_format(),
        );
        let mut output = vec![0; 32];

        assert_eq!(chunk.read_frames(&mut output, 4), 2);
    }

    #[test]
    fn read_frames_output_too_short() {
        let mut chunk = SyncPcmChunk::new(
            SyncTimeval::from_usec(1_000),
            payload_for_frames(2),
            f32_stereo_format(),
        );
        let mut output = vec![0; 12];

        assert_eq!(chunk.read_frames(&mut output, 2), 1);
        assert!(!chunk.is_end());
    }

    #[test]
    fn is_end_after_full_read() {
        let mut chunk = SyncPcmChunk::new(
            SyncTimeval::from_usec(1_000),
            payload_for_frames(2),
            f32_stereo_format(),
        );
        let mut output = vec![0; 16];

        assert!(!chunk.is_end());
        assert_eq!(chunk.read_frames(&mut output, 2), 2);
        assert!(chunk.is_end());
    }
}
