// SampleRateConverter - Sample Rate Converter Actor
// 预留：用于手动采样率转换。当前 rodio 自动处理重采样。

#![allow(dead_code)]

use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef};

use crate::music_player::types::{AudioBuffer, ResamplingQuality, SampleRateConverterMessage};

/// SampleRateConverter State
pub struct SampleRateConverterState {
    source_rate: u32,
    target_rates: Vec<u32>,
    quality: ResamplingQuality,
}

impl Default for SampleRateConverterState {
    fn default() -> Self {
        Self {
            source_rate: 44100,
            target_rates: vec![44100, 48000, 96000],
            quality: ResamplingQuality::High,
        }
    }
}

/// SampleRateConverter Actor
pub struct SampleRateConverter;

#[ractor::async_trait]
impl Actor for SampleRateConverter {
    type Msg = SampleRateConverterMessage;
    type State = SampleRateConverterState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("SampleRateConverter: starting");
        Ok(SampleRateConverterState::default())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SampleRateConverterMessage::SetSourceRate(rate) => {
                tracing::info!(rate, "SetSourceRate");
                state.source_rate = rate;
            }

            SampleRateConverterMessage::SetTargetRates(rates) => {
                tracing::info!(?rates, "SetTargetRates");
                state.target_rates = rates;
            }

            SampleRateConverterMessage::SetQuality(quality) => {
                tracing::info!(?quality, "SetQuality");
                state.quality = quality;
            }

            SampleRateConverterMessage::Convert {
                input,
                target_rate,
                reply,
            } => {
                tracing::debug!(source_rate = input.sample_rate, target_rate, "Convert");

                let output = resample(&input, target_rate, &state.quality);
                let _ = reply.send(output);
            }
        }
        Ok(())
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        tracing::info!("SampleRateConverter stopped");
        Ok(())
    }
}

/// Simple linear resampling (placeholder)
fn resample(input: &AudioBuffer, target_rate: u32, _quality: &ResamplingQuality) -> AudioBuffer {
    if input.sample_rate == target_rate {
        return input.clone();
    }

    let ratio = target_rate as f64 / input.sample_rate as f64;
    let new_frame_count = (input.frame_count as f64 * ratio).ceil() as usize;
    let channels = input.channels as usize;

    let mut output_data = Vec::with_capacity(new_frame_count * channels);

    for frame in 0..new_frame_count {
        let src_frame = frame as f64 / ratio;
        let src_frame_floor = src_frame.floor() as usize;
        let src_frame_ceil = (src_frame_floor + 1).min(input.frame_count as usize - 1);
        let t = src_frame - src_frame_floor as f64;

        for ch in 0..channels {
            let idx_floor = src_frame_floor * channels + ch;
            let idx_ceil = src_frame_ceil * channels + ch;

            let sample_floor = input.samples.get(idx_floor).copied().unwrap_or(0.0);
            let sample_ceil = input.samples.get(idx_ceil).copied().unwrap_or(0.0);

            // Linear interpolation
            let sample = sample_floor * (1.0 - t as f32) + sample_ceil * t as f32;
            output_data.push(sample);
        }
    }

    AudioBuffer::from_samples(output_data, target_rate, input.channels, input.interleaved)
}
