//! Audio values shared by the application contracts and playback processing.
//! Peer sessions, wire framing, and device configuration belong to the callers.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;

pub const OPUS_SAMPLE_RATE: u32 = 48_000;
const USEC_PER_SEC: i64 = 1_000_000;

/// 声道布局
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelLayout {
    Mono,
    Stereo,
    Quadraphonic,
    Surround51,
    Surround71,
    Surround51Side,
}

impl ChannelLayout {
    pub fn channel_count(&self) -> u8 {
        self.speakers().len() as u8
    }

    /// Interleaved PCM order used in file input and Zone transport.
    pub fn speakers(&self) -> &'static [Channel] {
        use Channel::*;
        match self {
            Self::Mono => &[FrontCenter],
            Self::Stereo => &[FrontLeft, FrontRight],
            Self::Quadraphonic => &[FrontLeft, FrontRight, BackLeft, BackRight],
            Self::Surround51 => &[FrontLeft, FrontRight, FrontCenter, LowFrequency, BackLeft, BackRight],
            Self::Surround51Side => &[FrontLeft, FrontRight, FrontCenter, LowFrequency, SideLeft, SideRight],
            Self::Surround71 => &[
                FrontLeft,
                FrontRight,
                FrontCenter,
                LowFrequency,
                BackLeft,
                BackRight,
                SideLeft,
                SideRight,
            ],
        }
    }

    pub fn from_speakers(speakers: &[Channel]) -> Option<Self> {
        [
            Self::Mono,
            Self::Stereo,
            Self::Quadraphonic,
            Self::Surround51,
            Self::Surround51Side,
            Self::Surround71,
        ]
        .into_iter()
        .find(|layout| layout.speakers() == speakers)
    }

    pub fn from_mono_or_stereo(channels: u16) -> Option<Self> {
        match channels {
            1 => Some(Self::Mono),
            2 => Some(Self::Stereo),
            _ => None,
        }
    }
}

impl Default for ChannelLayout {
    fn default() -> Self {
        ChannelLayout::Stereo
    }
}

/// 声道标识
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Channel {
    FrontLeft,
    FrontRight,
    FrontCenter,
    LowFrequency,
    BackLeft,
    BackRight,
    SideLeft,
    SideRight,
}

impl Channel {
    pub fn index_in_layout(&self, layout: ChannelLayout) -> Option<usize> {
        layout.speakers().iter().position(|channel| channel == self)
    }
}

/// One-based device inputs. Absence of a map means automatic output.
/// In a custom map every unconnected input is silent.
pub type OutputChannelMap = BTreeMap<NonZeroU16, BTreeSet<ChannelSource>>;

/// L/R are the stereo mix. All other tokens address exact speaker positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ChannelSource {
    L,
    R,
    Fl,
    Fr,
    Fc,
    Lfe,
    Sl,
    Sr,
    Bl,
    Br,
}

impl ChannelSource {
    /// Short labels shared by the patch panel and command-line output.
    pub const fn code(self) -> &'static str {
        match self {
            Self::L => "L",
            Self::R => "R",
            Self::Fl => "FL",
            Self::Fr => "FR",
            Self::Fc => "FC",
            Self::Lfe => "LFE",
            Self::Sl => "SL",
            Self::Sr => "SR",
            Self::Bl => "BL",
            Self::Br => "BR",
        }
    }

    pub fn speaker(self) -> Option<Channel> {
        use Channel::*;
        Some(match self {
            Self::L | Self::R => return None,
            Self::Fl => FrontLeft,
            Self::Fr => FrontRight,
            Self::Fc => FrontCenter,
            Self::Lfe => LowFrequency,
            Self::Sl => SideLeft,
            Self::Sr => SideRight,
            Self::Bl => BackLeft,
            Self::Br => BackRight,
        })
    }
}

/// Earliest contributing source time in the producing Zone clock. An advancing
/// origin follows the media offset. An encoded network burst keeps its receipt time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PcmSourceTime {
    Advancing(i64),
    Fixed(i64),
    Earliest { advancing_us: i64, fixed_us: i64 },
}

impl PcmSourceTime {
    pub fn from_origins(advancing: Option<i64>, fixed: Option<i64>) -> Option<Self> {
        match (advancing, fixed) {
            (Some(advancing_us), Some(fixed_us)) => Some(Self::Earliest { advancing_us, fixed_us }),
            (Some(time), None) => Some(Self::Advancing(time)),
            (None, Some(time)) => Some(Self::Fixed(time)),
            (None, None) => None,
        }
    }

    pub fn origins(self) -> (Option<i64>, Option<i64>) {
        match self {
            Self::Advancing(time) => (Some(time), None),
            Self::Fixed(time) => (None, Some(time)),
            Self::Earliest { advancing_us, fixed_us } => (Some(advancing_us), Some(fixed_us)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTimeval {
    pub sec: i64,
    pub usec: i32,
}

impl SyncTimeval {
    pub fn from_usec(total_usec: i64) -> Self {
        let sec = total_usec.div_euclid(USEC_PER_SEC);
        let usec = total_usec.rem_euclid(USEC_PER_SEC) as i32;
        Self { sec, usec }
    }

    pub fn to_usec(self) -> i64 {
        debug_assert!(self.is_normalized(), "SyncTimeval should remain normalized");
        let total_usec = i128::from(self.sec) * i128::from(USEC_PER_SEC) + i128::from(self.usec);
        total_usec.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    pub fn is_normalized(self) -> bool {
        (0..=999_999).contains(&self.usec)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSampleFormat {
    pub rate_hz: u32,
    pub bits_per_sample: u16,
    pub channels: u16,
}

impl SyncSampleFormat {
    pub fn new(rate_hz: u32, bits_per_sample: u16, channels: u16) -> Self {
        Self {
            rate_hz,
            bits_per_sample,
            channels,
        }
    }

    pub fn frame_size_bytes(self) -> u16 {
        if self.rate_hz == 0 || self.bits_per_sample == 0 || self.channels == 0 {
            return 0;
        }

        if self.bits_per_sample % 8 != 0 {
            return 0;
        }

        let bytes_per_sample = self.bits_per_sample / 8;
        bytes_per_sample.checked_mul(self.channels).unwrap_or(0)
    }

    pub fn rate_hz(self) -> u32 {
        self.rate_hz
    }
}

#[cfg(test)]
mod tests {
    use super::{SyncSampleFormat, SyncTimeval};

    #[test]
    fn from_usec_zero() {
        let timeval = SyncTimeval::from_usec(0);
        assert_eq!(timeval.sec, 0);
        assert_eq!(timeval.usec, 0);
    }

    #[test]
    fn from_usec_exactly_one_second() {
        let timeval = SyncTimeval::from_usec(1_000_000);
        assert_eq!(timeval.sec, 1);
        assert_eq!(timeval.usec, 0);
    }

    #[test]
    fn from_usec_negative() {
        let timeval = SyncTimeval::from_usec(-500_000);
        assert_eq!(timeval.sec, -1);
        assert_eq!(timeval.usec, 500_000);
    }

    #[test]
    fn normalized_timestamp_predicate() {
        assert!(SyncTimeval { sec: 0, usec: 0 }.is_normalized());
        assert!(SyncTimeval { sec: 0, usec: 999_999 }.is_normalized());
        assert!(!SyncTimeval { sec: 0, usec: -1 }.is_normalized());
        assert!(
            !SyncTimeval {
                sec: 0,
                usec: 1_000_000
            }
            .is_normalized()
        );
    }

    #[test]
    fn to_usec_roundtrip() {
        for input in [i64::MIN + 1, -1_234_567, -1, 0, 1, 1_234_567, i64::MAX] {
            assert_eq!(SyncTimeval::from_usec(input).to_usec(), input);
        }
    }

    #[test]
    fn from_usec_max() {
        let timeval = SyncTimeval::from_usec(i64::MAX);
        assert!(timeval.usec >= 0);
        assert!(timeval.usec <= 999_999);
    }

    #[test]
    fn new_stereo_44100() {
        let format = SyncSampleFormat::new(44_100, 32, 2);
        assert_eq!(format.rate_hz, 44_100);
        assert_eq!(format.bits_per_sample, 32);
        assert_eq!(format.channels, 2);
    }

    #[test]
    fn frame_size_stereo_32bit() {
        let format = SyncSampleFormat::new(44_100, 32, 2);
        assert_eq!(format.frame_size_bytes(), 8);
    }

    #[test]
    fn frame_size_mono_16bit() {
        let format = SyncSampleFormat::new(44_100, 16, 1);
        assert_eq!(format.frame_size_bytes(), 2);
    }

    #[test]
    fn frame_size_zero_bits() {
        let format = SyncSampleFormat::new(44_100, 0, 2);
        assert_eq!(format.frame_size_bytes(), 0);
    }

    #[test]
    fn frame_size_zero_rate() {
        let format = SyncSampleFormat::new(0, 16, 2);
        assert_eq!(format.frame_size_bytes(), 0);
        assert_eq!(format.rate_hz(), 0);
    }

    #[test]
    fn frame_size_zero_channels() {
        let format = SyncSampleFormat::new(44_100, 16, 0);
        assert_eq!(format.frame_size_bytes(), 0);
    }

    #[test]
    fn frame_size_non_byte_aligned_bits() {
        let format = SyncSampleFormat::new(44_100, 20, 2);
        assert_eq!(format.frame_size_bytes(), 0);
    }

    #[test]
    fn frame_size_overflow_returns_zero() {
        let format = SyncSampleFormat::new(44_100, 65_528, u16::MAX);
        assert_eq!(format.frame_size_bytes(), 0);
    }
}
