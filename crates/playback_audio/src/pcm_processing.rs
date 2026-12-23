//! Process two aligned PCM lanes in one Firewheel graph, off the device callback.
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use audioadapter_buffers::direct::InterleavedSlice;
use firewheel_core::{
    channel_config::{ChannelConfig, ChannelCount},
    node::{
        AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, EmptyConfig, NodeError, ProcBuffers,
        ProcExtra, ProcInfo, ProcessStatus, StreamStatus,
    },
};
use firewheel_graph::{
    ActivateInfo, FirewheelConfig, FirewheelContext, backend::BackendProcessInfo, processor::FirewheelProcessor,
};
use lianyin_audio_types::SyncSampleFormat;

/// Updated once per processed block. Unmixed audio bypasses this stage.
#[derive(Default)]
pub struct LimiterSignal {
    processed: AtomicU64,
    attenuated: AtomicU64,
}

impl LimiterSignal {
    fn add(&self, processed: usize, attenuated: u64) {
        self.processed.fetch_add(processed as u64, Ordering::Relaxed);
        self.attenuated.fetch_add(attenuated, Ordering::Relaxed);
    }

    pub fn totals(&self) -> (u64, u64) {
        (
            self.processed.load(Ordering::Relaxed),
            self.attenuated.load(Ordering::Relaxed),
        )
    }
}

/// A single aligned lane can pass through without instantiating a graph.
pub struct PcmMixer {
    format: SyncSampleFormat,
    signal: Option<Arc<LimiterSignal>>,
    graph: Option<PcmProcessing>,
}

impl PcmMixer {
    pub fn new(format: SyncSampleFormat, signal: Option<Arc<LimiterSignal>>) -> Self {
        Self {
            format,
            signal,
            graph: None,
        }
    }

    pub fn dry_ready(&self) -> bool {
        self.graph.as_ref().is_none_or(PcmProcessing::dry_ready)
    }

    pub fn mix_shared(&mut self, background: Arc<[f32]>, overlay: Option<&[f32]>, target: f32) -> Result<Arc<[f32]>> {
        if overlay.is_none() && target == 1.0 && self.dry_ready() {
            return Ok(background);
        }
        let mut output = Vec::with_capacity(background.len());
        self.append(&background, overlay, target, &mut output)?;
        Ok(output.into())
    }

    pub fn append(
        &mut self,
        background: &[f32],
        overlay: Option<&[f32]>,
        target: f32,
        output: &mut Vec<f32>,
    ) -> Result<()> {
        if background.is_empty() {
            return Ok(());
        }
        if overlay.is_none() && target == 1.0 && self.dry_ready() {
            output.extend_from_slice(background);
            return Ok(());
        }
        let graph = match &mut self.graph {
            Some(graph) => graph,
            slot @ None => slot.insert(PcmProcessing::open(self.format, self.signal.clone())?),
        };
        graph.append(background, overlay, target, output);
        Ok(())
    }
}

mod limiter;
use limiter::LinkedLimiter;

struct MixControls {
    duck_target: AtomicU32,
    background_unity: AtomicBool,
    limiter_unity: AtomicBool,
    signal: Option<Arc<LimiterSignal>>,
}

struct PcmProcessing {
    // Drop the processor before the graph that owns it.
    processor: FirewheelProcessor,
    _context: FirewheelContext,
    controls: Arc<MixControls>,
    channels: usize,
    rate: NonZeroU32,
    interleaved: Vec<f32>,
    frames_processed: u64,
}

impl PcmProcessing {
    fn open(format: SyncSampleFormat, signal: Option<Arc<LimiterSignal>>) -> Result<Self> {
        let channels = u32::from(format.channels);
        let inputs = ChannelCount::new(2 * channels).context("unsupported PCM mixer channel count")?;
        let outputs = ChannelCount::new(channels).context("unsupported PCM mixer channel count")?;
        let rate = NonZeroU32::new(format.rate_hz()).context("invalid PCM mixer sample rate")?;
        let block_frames = NonZeroU32::new((rate.get() / 50).max(1)).unwrap();
        let mut context = FirewheelContext::new(FirewheelConfig {
            num_graph_inputs: inputs,
            num_graph_outputs: outputs,
            clamp_graph_inputs_below: None,
            ..Default::default()
        });
        let controls = Arc::new(MixControls {
            duck_target: AtomicU32::new(1.0_f32.to_bits()),
            background_unity: AtomicBool::new(true),
            limiter_unity: AtomicBool::new(true),
            signal,
        });
        let duck = context
            .add_node(
                BackgroundGain {
                    channels: outputs,
                    controls: controls.clone(),
                },
                None,
            )
            .map_err(|error| anyhow::anyhow!("failed to set up background gain: {error}"))?;
        let limiter = context
            .add_node(
                PeakLimit {
                    channels: outputs,
                    controls: controls.clone(),
                },
                None,
            )
            .map_err(|error| anyhow::anyhow!("failed to set up peak limiter: {error}"))?;
        let input = context.graph_in_node_id();
        let output = context.graph_out_node_id();
        let background_ports = (0..channels).map(|index| (index, index)).collect::<Vec<_>>();
        let overlay_ports = (0..channels).map(|index| (channels + index, index)).collect::<Vec<_>>();
        context.connect(input, duck, &background_ports, true)?;
        // Firewheel sums both connections to each limiter input port.
        context.connect(duck, limiter, &background_ports, true)?;
        context.connect(input, limiter, &overlay_ports, true)?;
        context.connect(limiter, output, &background_ports, true)?;
        let processor = context.activate(ActivateInfo {
            sample_rate: rate,
            max_block_frames: block_frames,
            num_stream_in_channels: inputs.get(),
            num_stream_out_channels: outputs.get(),
            input_to_output_latency_seconds: 0.0,
        })?;
        context.update()?;
        Ok(Self {
            processor,
            _context: context,
            controls,
            channels: channels as usize,
            rate,
            interleaved: Vec::with_capacity(block_frames.get() as usize * inputs.get() as usize),
            frames_processed: 0,
        })
    }

    fn dry_ready(&self) -> bool {
        self.controls.background_unity.load(Ordering::Relaxed) && self.controls.limiter_unity.load(Ordering::Relaxed)
    }

    fn append(&mut self, background: &[f32], overlay: Option<&[f32]>, target: f32, output: &mut Vec<f32>) {
        let channels = self.channels;
        if background.is_empty() {
            return;
        }
        assert!(background.len().is_multiple_of(channels));
        assert!(overlay.is_none_or(|samples| samples.len() == background.len()));
        self.controls.duck_target.store(target.to_bits(), Ordering::Relaxed);
        self.interleaved.clear();
        for (i, frame) in background.chunks_exact(channels).enumerate() {
            self.interleaved.extend_from_slice(frame);
            if let Some(overlay) = overlay {
                self.interleaved
                    .extend_from_slice(&overlay[i * channels..(i + 1) * channels]);
            } else {
                self.interleaved.resize(self.interleaved.len() + channels, 0.0);
            }
        }
        let frames = background.len() / channels;
        let output_at = output.len();
        output.resize(output_at + background.len(), 0.0);
        let input = InterleavedSlice::new(&self.interleaved, channels * 2, frames).unwrap();
        let mut output = InterleavedSlice::new_mut(&mut output[output_at..], channels, frames).unwrap();
        self.processor.process(
            &input,
            &mut output,
            BackendProcessInfo {
                frames,
                process_timestamp: None,
                duration_since_stream_start: Duration::from_secs_f64(
                    self.frames_processed as f64 / f64::from(self.rate.get()),
                ),
                input_stream_status: StreamStatus::empty(),
                output_stream_status: StreamStatus::empty(),
                dropped_frames: 0,
                process_to_playback_delay: None,
            },
        );
        self.frames_processed += frames as u64;
    }
}

struct BackgroundGain {
    channels: ChannelCount,
    controls: Arc<MixControls>,
}

struct BackgroundProcessor {
    gain: f32,
    target: f32,
    ramp_frames: usize,
    remaining: usize,
    controls: Arc<MixControls>,
}

impl AudioNode for BackgroundGain {
    type Configuration = EmptyConfig;

    fn info(&self, _: &Self::Configuration) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("background gain")
            .channel_config(ChannelConfig {
                num_inputs: self.channels,
                num_outputs: self.channels,
            }))
    }

    fn construct_processor(
        &self,
        _: &Self::Configuration,
        cx: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        Ok(BackgroundProcessor {
            gain: 1.0,
            target: 1.0,
            ramp_frames: (cx.stream_info.sample_rate.get() / 20).max(1) as usize,
            remaining: 0,
            controls: self.controls.clone(),
        })
    }
}

impl AudioNodeProcessor for BackgroundProcessor {
    fn process(&mut self, info: &ProcInfo, buffers: ProcBuffers, extra: &mut ProcExtra) -> ProcessStatus {
        let target = f32::from_bits(self.controls.duck_target.load(Ordering::Relaxed));
        if target != self.target {
            self.target = target;
            self.remaining = self.ramp_frames;
        }
        if self.remaining == 0 && self.gain == 1.0 {
            self.controls.background_unity.store(true, Ordering::Relaxed);
            return ProcessStatus::Bypass;
        }
        // Retain the existing 50 ms linear background transition across block splits.
        let gains = &mut extra.scratch_buffers.first_mut()[..info.frames];
        let change = self.target - self.gain;
        let ramp = info.frames.min(self.remaining);
        let (rising, steady) = gains.split_at_mut(ramp);
        for (frame, level) in rising.iter_mut().enumerate() {
            *level = self.gain + change * (frame as f32 / self.remaining as f32);
        }
        steady.fill(self.target);
        if info.frames >= self.remaining {
            self.gain = self.target;
            self.remaining = 0;
        } else {
            self.gain += change * (info.frames as f32 / self.remaining as f32);
            self.remaining -= info.frames;
        }
        for (input, output) in buffers.inputs.iter().zip(buffers.outputs.iter_mut()) {
            for ((output, input), gain) in output.iter_mut().zip(input.iter()).zip(gains.iter()) {
                *output = *input * *gain;
            }
        }
        self.controls
            .background_unity
            .store(self.remaining == 0 && self.gain == 1.0, Ordering::Relaxed);
        ProcessStatus::OutputsModified
    }
}

struct PeakLimit {
    channels: ChannelCount,
    controls: Arc<MixControls>,
}

struct PeakProcessor {
    limiter: LinkedLimiter,
    controls: Arc<MixControls>,
}

impl AudioNode for PeakLimit {
    type Configuration = EmptyConfig;

    fn info(&self, _: &Self::Configuration) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("linked soft-knee limiter")
            .channel_config(ChannelConfig {
                num_inputs: self.channels,
                num_outputs: self.channels,
            }))
    }

    fn construct_processor(
        &self,
        _: &Self::Configuration,
        cx: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        let limiter = LinkedLimiter::new(
            cx.stream_info.sample_rate,
            usize::try_from(self.channels.get()).unwrap(),
        );
        Ok(PeakProcessor {
            limiter,
            controls: self.controls.clone(),
        })
    }
}

impl AudioNodeProcessor for PeakProcessor {
    fn process(&mut self, info: &ProcInfo, buffers: ProcBuffers, _: &mut ProcExtra) -> ProcessStatus {
        let mut attenuated = 0;
        for frame in 0..info.frames {
            let gain = self.limiter.gain(buffers.inputs.iter().map(|channel| channel[frame]));
            for (input, output) in buffers.inputs.iter().zip(buffers.outputs.iter_mut()) {
                let value = input[frame];
                output[frame] = value * gain;
                attenuated += u64::from(gain < 1.0 && value != 0.0);
            }
        }
        let unity = self.limiter.is_unity();
        self.controls.limiter_unity.store(unity, Ordering::Relaxed);
        if let Some(signal) = &self.controls.signal {
            signal.add(info.frames * buffers.inputs.len(), attenuated);
        }
        ProcessStatus::OutputsModified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_tracks_attenuation_and_stops_processing_after_recovery() {
        let original: Arc<[f32]> = vec![0.4; 3].into();
        let limiter = Arc::new(LimiterSignal::default());
        let mut processing = PcmMixer::new(SyncSampleFormat::new(1000, 32, 1), Some(limiter.clone()));
        let loud: Arc<[f32]> = vec![0.9; 60].into();
        let mixed = processing.mix_shared(loud.clone(), Some(&loud), 0.25).unwrap();
        let (processed, attenuated) = limiter.totals();
        assert_eq!(processed, mixed.len() as u64);
        assert!(attenuated > 0 && attenuated <= processed);
        assert!(!Arc::ptr_eq(&loud, &mixed));
        assert!(!processing.dry_ready(), "mixed peaks retain the limiter envelope");
        processing.mix_shared(vec![0.4; 5_000].into(), None, 1.0).unwrap();
        assert!(processing.dry_ready());
        let before_bypass = limiter.totals();
        let dry = processing.mix_shared(original.clone(), None, 1.0).unwrap();
        assert!(Arc::ptr_eq(&original, &dry), "after recovery no sample copy remains");
        assert_eq!(limiter.totals(), before_bypass);
    }

    #[test]
    fn unified_mix_preserves_weak_samples_and_links_peak_attack_across_channels() {
        let format = SyncSampleFormat::new(48_000, 32, 2);
        let mut mixer = PcmMixer::new(format, None);
        let weak: Arc<[f32]> = vec![0.00001; 8].into();
        let mixed = mixer.mix_shared(weak.clone(), Some(&weak), 1.0).unwrap();
        assert_eq!(&*mixed, &[0.00002; 8]);

        let background: Arc<[f32]> = vec![0.2; 8].into();
        let overlay = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let mixed = mixer.mix_shared(background, Some(&overlay), 1.0).unwrap();
        assert_eq!(mixed.len(), overlay.len());
        assert_eq!(&mixed[..2], &[0.2, 0.2]);
        assert!((mixed[2] / 0.2 - mixed[3] / 1.2).abs() < 0.00001);
        assert!(mixed[2] < 0.2 && mixed[2] > 0.199);
        assert!(!mixer.dry_ready());
    }
}
