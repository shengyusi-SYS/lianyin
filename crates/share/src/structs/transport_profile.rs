use super::{audio_format::ChannelLayout, player_state::ZoneTransportPreference, sync_types::SyncSampleFormat};
use serde::{Deserialize, Serialize};

pub use lianyin_audio_types::OPUS_SAMPLE_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransportProfile {
    Pcm,
    Opus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportProfileMetadata {
    pub profile: TransportProfile,
    pub delay_ms: u32,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u16>,
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_layout: Option<ChannelLayout>,
}

impl TransportProfileMetadata {
    pub fn pcm_f32le(sample_rate_hz: u32, channels: u16) -> Self {
        TransportProfile::Pcm.metadata(SyncSampleFormat::new(sample_rate_hz, 32, channels), None)
    }
}

impl TransportProfile {
    /// Select one master mix format for the Zone, retaining the source channel layout.
    pub fn for_source(
        preference: ZoneTransportPreference,
        native: SyncSampleFormat,
        layout: Option<ChannelLayout>,
    ) -> (Self, SyncSampleFormat) {
        if preference == ZoneTransportPreference::Opus
            && layout.is_some()
            && Self::supports_opus_layout(native.channels, layout)
        {
            (Self::Opus, SyncSampleFormat::new(OPUS_SAMPLE_RATE, 32, native.channels))
        } else {
            (Self::Pcm, native)
        }
    }

    pub fn supports_opus_layout(channels: u16, layout: Option<ChannelLayout>) -> bool {
        matches!(
            (channels, layout),
            (1, None | Some(ChannelLayout::Mono))
                | (2, None | Some(ChannelLayout::Stereo))
                | (6, Some(ChannelLayout::Surround51 | ChannelLayout::Surround51Side))
                | (8, Some(ChannelLayout::Surround71))
        )
    }

    pub fn metadata(self, format: SyncSampleFormat, channel_layout: Option<ChannelLayout>) -> TransportProfileMetadata {
        let codec = match self {
            Self::Pcm => "pcm_f32le",
            Self::Opus => "opus",
        };
        TransportProfileMetadata {
            profile: self,
            delay_ms: 0,
            sample_rate_hz: Some(format.rate_hz()),
            channels: Some(format.channels),
            codec: Some(codec.into()),
            channel_layout,
        }
    }

    /// 此 TransportProfile 是否需要编码器。
    /// PCM → false（本地 PCM 透传），Opus → true
    pub fn needs_encoder(&self) -> bool {
        !matches!(self, TransportProfile::Pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::{TransportProfile, TransportProfileMetadata};
    use serde_json::json;

    #[test]
    fn transport_profile_round_trips_in_phase1_snapshot_contract() {
        let roundtrip: TransportProfile =
            serde_json::from_value(serde_json::to_value(TransportProfile::Pcm).unwrap()).unwrap();

        assert_eq!(roundtrip, TransportProfile::Pcm);
    }

    #[test]
    fn transport_profile_needs_encoder_distinguishes_pcm_and_opus() {
        assert!(!TransportProfile::Pcm.needs_encoder());
        assert!(TransportProfile::Opus.needs_encoder());
    }

    #[test]
    fn pcm_transport_metadata_roundtrips_sample_rate_channels_and_codec() {
        let expected = json!({
            "profile": "Pcm",
            "delay_ms": 0,
            "sample_rate_hz": 44_100,
            "channels": 2,
            "codec": "pcm_f32le"
        });

        let roundtrip =
            serde_json::to_value(serde_json::from_value::<TransportProfileMetadata>(expected.clone()).unwrap())
                .unwrap();

        assert_eq!(roundtrip, expected);
    }

    #[test]
    fn boundary_opus_metadata_stays_explicit_and_does_not_seed_pcm_defaults() {
        let opus = serde_json::to_value(TransportProfileMetadata {
            profile: TransportProfile::Opus,
            delay_ms: 60,
            sample_rate_hz: Some(48_000),
            channels: Some(2),
            codec: Some("opus".to_string()),
            channel_layout: None,
        })
        .unwrap();

        assert_eq!(opus["profile"], json!("Opus"));
        assert_eq!(opus["delay_ms"], json!(60));
        assert_eq!(opus["sample_rate_hz"], json!(48_000));
        assert_eq!(opus["channels"], json!(2));
        assert_eq!(opus["codec"], json!("opus"));
    }
}
