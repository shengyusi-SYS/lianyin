//! Continuous PCM conversion, shared by file decoders and streaming adapters.

mod device;
pub use device::DevicePcmAdapter;

use anyhow::{Result, ensure};
use audioadapter_buffers::direct::InterleavedSlice;
use lianyin_audio_types::{Channel, ChannelLayout, ChannelSource, OutputChannelMap, SyncSampleFormat};
use rubato::{Async, FixedAsync, Indexing, Resampler, SincInterpolationParameters};
use symphonia_core::audio::Channels;

pub const MIX_FORMAT: SyncSampleFormat = SyncSampleFormat {
    rate_hz: 48_000,
    bits_per_sample: 32,
    channels: 2,
};

pub fn decoded_channel_layout(channels: u16, mask: Option<Channels>) -> Option<ChannelLayout> {
    let Some(mask) = mask.filter(|_| channels > 1) else {
        return ChannelLayout::from_mono_or_stereo(channels);
    };
    if mask.count() != usize::from(channels) {
        return None;
    }
    let positions = mask
        .iter()
        .map(|position| match position {
            Channels::FRONT_LEFT => Some(Channel::FrontLeft),
            Channels::FRONT_RIGHT => Some(Channel::FrontRight),
            Channels::FRONT_CENTRE => Some(Channel::FrontCenter),
            Channels::LFE1 => Some(Channel::LowFrequency),
            Channels::REAR_LEFT => Some(Channel::BackLeft),
            Channels::REAR_RIGHT => Some(Channel::BackRight),
            Channels::SIDE_LEFT => Some(Channel::SideLeft),
            Channels::SIDE_RIGHT => Some(Channel::SideRight),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    ChannelLayout::from_speakers(&positions)
}

pub struct PcmConverter {
    input: SyncSampleFormat,
    output: SyncSampleFormat,
    matrix: Option<Vec<Vec<f32>>>,
    resampler: Option<Async<f32>>,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    delay_remaining: usize,
    input_frames: u64,
    output_frames: u64,
    finished: bool,
}

impl PcmConverter {
    pub fn new(input: SyncSampleFormat, output: SyncSampleFormat, layout: Option<Channels>) -> Result<Self> {
        let matrix = (input.channels != output.channels)
            .then(|| channel_matrix(usize::from(input.channels), usize::from(output.channels), layout));
        Self::with_matrix(input, output, matrix)
    }

    pub fn for_mixing(
        input: SyncSampleFormat,
        output: SyncSampleFormat,
        source: Option<ChannelLayout>,
        target: Option<ChannelLayout>,
    ) -> Result<Self> {
        if let (Some(source), Some(target)) = (source, target)
            && input.channels > 1
            && output.channels > 2
            && can_map_speakers(source, target)
        {
            let matrix = (source != target).then(|| speaker_matrix(source, target));
            return Self::with_matrix(input, output, matrix);
        }
        Self::new(input, output, source.map(speaker_mask))
    }

    fn for_device(
        input: SyncSampleFormat,
        output: SyncSampleFormat,
        source: Option<ChannelLayout>,
        target: Option<ChannelLayout>,
        mapping: Option<&OutputChannelMap>,
    ) -> Result<Self> {
        if let Some(mapping) = mapping {
            let matrix = output_matrix(input.channels, output.channels, source, mapping);
            return Self::with_matrix(input, output, matrix);
        }
        let matrix = match (source, target) {
            (Some(source), Some(target)) if source == target => None,
            (source, _) if (input.channels == 1 || output.channels <= 2) && input.channels != output.channels => {
                Some(channel_matrix(
                    usize::from(input.channels),
                    usize::from(output.channels),
                    source.map(speaker_mask),
                ))
            }
            (Some(source), Some(target)) if can_map_speakers(source, target) => Some(speaker_matrix(source, target)),
            _ if input.channels == output.channels => None,
            _ => anyhow::bail!("device speaker layout is unavailable"),
        };
        Self::with_matrix(input, output, matrix)
    }

    fn with_matrix(input: SyncSampleFormat, output: SyncSampleFormat, matrix: Option<Vec<Vec<f32>>>) -> Result<Self> {
        ensure!(
            input.rate_hz() > 0 && output.rate_hz() > 0 && input.channels > 0 && output.channels > 0,
            "invalid PCM format"
        );
        let channels = usize::from(output.channels);
        let resampler = if input.rate_hz() == output.rate_hz() {
            None
        } else {
            Some(Async::new_sinc(
                f64::from(output.rate_hz()) / f64::from(input.rate_hz()),
                1.05,
                &SincInterpolationParameters::default(),
                (input.rate_hz() as usize / 50).max(1),
                channels,
                FixedAsync::Input,
            )?)
        };
        let delay_remaining = resampler.as_ref().map_or(0, Resampler::output_delay);
        let scratch = vec![0.0; resampler.as_ref().map_or(0, Resampler::output_frames_max) * channels];
        Ok(Self {
            input,
            output,
            matrix,
            resampler,
            pending: Vec::new(),
            scratch,
            delay_remaining,
            input_frames: 0,
            output_frames: 0,
            finished: false,
        })
    }

    /// A seek starts a new contiguous interval with no old filter history.
    pub fn reset(&mut self) {
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.reset();
            self.delay_remaining = resampler.output_delay();
        }
        self.pending.clear();
        self.input_frames = 0;
        self.output_frames = 0;
        self.finished = false;
    }

    fn expected_frames(&self, input_frames: u64) -> u64 {
        (u128::from(input_frames) * u128::from(self.output.rate_hz())).div_ceil(u128::from(self.input.rate_hz())) as u64
    }

    fn next_output_frame_bound(&self, input_frames: usize) -> usize {
        let remaining = self
            .expected_frames(self.input_frames.saturating_add(input_frames as u64))
            .saturating_sub(self.output_frames);
        // The renderer reserves capacity before push can see a rewind.
        // Cover both a contiguous interval and the first block after reset.
        let fresh = self.expected_frames(input_frames as u64);
        usize::try_from(remaining.max(fresh)).unwrap_or(usize::MAX)
    }

    /// The returned samples exclude filter warm-up and include the finite tail.
    /// The converter retains its filter history across all calls.
    pub fn process(&mut self, samples: &[f32], end: bool) -> Result<Vec<f32>> {
        ensure!(!self.finished, "PCM converter already ended");
        let input_channels = usize::from(self.input.channels);
        let channels = usize::from(self.output.channels);
        ensure!(samples.len().is_multiple_of(input_channels), "incomplete PCM frame");
        self.input_frames += (samples.len() / input_channels) as u64;
        let expected = self.expected_frames(self.input_frames);
        let mapped = self.matrix.as_ref().map(|matrix| {
            let mut mapped = Vec::with_capacity(samples.len() / input_channels * channels);
            for frame in samples.chunks_exact(input_channels) {
                for row in matrix {
                    mapped.push(row.iter().zip(frame).map(|(gain, sample)| gain * sample).sum());
                }
            }
            mapped
        });
        let Some(resampler) = self.resampler.as_mut() else {
            self.finished = end;
            let mapped = mapped.unwrap_or_else(|| samples.to_vec());
            self.output_frames += (mapped.len() / channels) as u64;
            return Ok(mapped);
        };
        self.pending.extend_from_slice(mapped.as_deref().unwrap_or(samples));
        let mut result = Vec::new();
        let mut offset = 0;
        loop {
            let available = (self.pending.len() - offset) / channels;
            let needed = resampler.input_frames_next();
            if (!end && available < needed) || (end && self.output_frames >= expected) {
                break;
            }
            let frames = available.min(needed);
            let input = InterleavedSlice::new(&self.pending[offset..offset + frames * channels], channels, frames)?;
            let capacity = self.scratch.len() / channels;
            let mut output = InterleavedSlice::new_mut(&mut self.scratch, channels, capacity)?;
            let indexing = Indexing::new().partial_len(frames);
            let (consumed, produced) = resampler.process_into_buffer(&input, &mut output, Some(&indexing))?;
            offset += consumed.min(frames) * channels;
            let skip = produced.min(self.delay_remaining);
            self.delay_remaining -= skip;
            let keep = (produced - skip).min(expected.saturating_sub(self.output_frames) as usize);
            result.extend_from_slice(&self.scratch[skip * channels..(skip + keep) * channels]);
            self.output_frames += keep as u64;
        }
        self.pending.drain(..offset);
        self.finished = end;
        Ok(result)
    }
}

fn can_map_speakers(source: ChannelLayout, target: ChannelLayout) -> bool {
    source.channel_count() <= target.channel_count()
        || (source == ChannelLayout::Surround71 && target.channel_count() == 6)
}

fn speaker_mask(layout: ChannelLayout) -> Channels {
    use Channel::*;
    layout.speakers().iter().fold(Channels::empty(), |mask, channel| {
        mask | match channel {
            FrontLeft => Channels::FRONT_LEFT,
            FrontRight => Channels::FRONT_RIGHT,
            FrontCenter => Channels::FRONT_CENTRE,
            LowFrequency => Channels::LFE1,
            BackLeft => Channels::REAR_LEFT,
            BackRight => Channels::REAR_RIGHT,
            SideLeft => Channels::SIDE_LEFT,
            SideRight => Channels::SIDE_RIGHT,
        }
    })
}

/// Compile once per opened stream. Only physically present sources contribute
/// to the divisor. A present source with a silent sample still counts.
fn output_matrix(
    input: u16,
    output: u16,
    layout: Option<ChannelLayout>,
    mapping: &OutputChannelMap,
) -> Option<Vec<Vec<f32>>> {
    let layout = layout.filter(|known| u16::from(known.channel_count()) == input);
    let stereo = channel_matrix(input.into(), 2, layout.map(speaker_mask));
    let positioned = layout.filter(|known| *known != ChannelLayout::Mono);
    let mut matrix = vec![vec![0.0; input.into()]; output.into()];
    for (port, sources) in mapping {
        let Some(row) = matrix.get_mut(usize::from(port.get() - 1)) else {
            continue;
        };
        let mut present = 0;
        for &source in sources {
            match source {
                ChannelSource::L | ChannelSource::R => {
                    let side = usize::from(source == ChannelSource::R);
                    for (value, gain) in row.iter_mut().zip(&stereo[side]) {
                        *value += gain;
                    }
                }
                _ => {
                    let Some(index) = source
                        .speaker()
                        .and_then(|speaker| speaker.index_in_layout(positioned?))
                    else {
                        continue;
                    };
                    row[index] += 1.0;
                }
            }
            present += 1;
        }
        if present > 1 {
            for value in row {
                *value /= present as f32;
            }
        }
    }
    let direct = input == output
        && matrix.iter().enumerate().all(|(i, row)| {
            row.iter()
                .enumerate()
                .all(|(j, gain)| *gain == if i == j { 1.0 } else { 0.0 })
        });
    (!direct).then_some(matrix)
}

fn speaker_matrix(source: ChannelLayout, target: ChannelLayout) -> Vec<Vec<f32>> {
    use Channel::*;
    let mut matrix = vec![vec![0.0; source.speakers().len()]; target.speakers().len()];
    for (index, &speaker) in source.speakers().iter().enumerate() {
        let alternate = match speaker {
            BackLeft => SideLeft,
            BackRight => SideRight,
            SideLeft => BackLeft,
            SideRight => BackRight,
            _ => speaker,
        };
        if let Some(output) = speaker
            .index_in_layout(target)
            .or_else(|| alternate.index_in_layout(target))
        {
            matrix[output][index] = 1.0;
        }
    }
    normalize_matrix(&mut matrix);
    matrix
}

fn normalize_matrix(matrix: &mut [Vec<f32>]) {
    for row in matrix {
        let scale = row.iter().sum::<f32>().max(1.0);
        for gain in row {
            *gain /= scale;
        }
    }
}

fn channel_matrix(input: usize, output: usize, layout: Option<Channels>) -> Vec<Vec<f32>> {
    if input == 1 {
        return (0..output).map(|out| vec![if out < 2 { 1.0 } else { 0.0 }]).collect();
    }
    let mut stereo = vec![vec![0.0; input]; 2];
    let layout = layout.filter(|layout| layout.count() == input);
    let positions = layout.map(|layout| layout.iter().collect::<Vec<_>>());
    let left = Channels::FRONT_LEFT
        | Channels::FRONT_LEFT_CENTRE
        | Channels::REAR_LEFT
        | Channels::SIDE_LEFT
        | Channels::TOP_FRONT_LEFT
        | Channels::TOP_REAR_LEFT;
    let right = Channels::FRONT_RIGHT
        | Channels::FRONT_RIGHT_CENTRE
        | Channels::REAR_RIGHT
        | Channels::SIDE_RIGHT
        | Channels::TOP_FRONT_RIGHT
        | Channels::TOP_REAR_RIGHT;
    for index in 0..input {
        let gains = match positions.as_ref().map(|positions| positions[index]) {
            Some(channel) if channel == Channels::FRONT_LEFT => [1.0, 0.0],
            Some(channel) if channel == Channels::FRONT_RIGHT => [0.0, 1.0],
            Some(channel) if left.intersects(channel) => [std::f32::consts::FRAC_1_SQRT_2, 0.0],
            Some(channel) if right.intersects(channel) => [0.0, std::f32::consts::FRAC_1_SQRT_2],
            Some(channel) if channel.intersects(Channels::LFE1 | Channels::LFE2) => [0.5, 0.5],
            Some(_) => [std::f32::consts::FRAC_1_SQRT_2; 2],
            None if index == 0 => [1.0, 0.0],
            None if index == 1 => [0.0, 1.0],
            // Unknown discrete channels contribute to both sides instead of disappearing.
            None => [std::f32::consts::FRAC_1_SQRT_2; 2],
        };
        stereo[0][index] = gains[0];
        stereo[1][index] = gains[1];
    }
    normalize_matrix(&mut stereo);
    if output == 1 {
        vec![
            stereo[0]
                .iter()
                .zip(&stereo[1])
                .map(|(left, right)| (left + right) * 0.5)
                .collect(),
        ]
    } else {
        stereo.resize(output, vec![0.0; input]);
        stereo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChannelSource::*;

    fn mapped(
        layout: Option<ChannelLayout>,
        frame: &[f32],
        width: u16,
        inputs: &[(u16, &[ChannelSource])],
    ) -> Vec<f32> {
        let channels: OutputChannelMap = inputs
            .iter()
            .map(|(port, sources)| {
                (
                    std::num::NonZeroU16::new(*port).unwrap(),
                    sources.iter().copied().collect(),
                )
            })
            .collect();
        let input = SyncSampleFormat::new(48_000, 32, frame.len() as u16);
        let output = SyncSampleFormat::new(48_000, 32, width);
        let mut converter = PcmConverter::for_device(input, output, layout, None, Some(&channels)).unwrap();
        converter.process(frame, true).unwrap()
    }

    #[test]
    fn channel_mapping_preserves_ports_and_averages_unique_sources() {
        let stereo = Some(ChannelLayout::Stereo);
        let frame = [0.8, 0.0];
        assert_eq!(mapped(stereo, &frame, 2, &[(1, &[R]), (2, &[L])]), [0.0, 0.8]);
        assert_eq!(mapped(stereo, &frame, 2, &[(1, &[L]), (2, &[L])]), [0.8, 0.8]);
        assert_eq!(mapped(stereo, &frame, 1, &[(1, &[L, L, R, Fc])]), [0.4]);
        assert_eq!(mapped(stereo, &frame, 2, &[]), [0.0, 0.0]);
        let patch: &[(u16, &[ChannelSource])] = &[(1, &[L]), (6, &[L])];
        assert_eq!(mapped(stereo, &frame, 2, patch), [0.8, 0.0]);
        assert_eq!(mapped(stereo, &frame, 8, patch), [0.8, 0., 0., 0., 0., 0.8, 0., 0.]);
    }

    #[test]
    fn channel_mapping_distinguishes_exact_speakers_from_the_stereo_mix() {
        let ports: &[(u16, &[ChannelSource])] = &[(1, &[Bl]), (2, &[Sl]), (3, &[Bl, Sl]), (4, &[Fc]), (5, &[Lfe])];
        let five = [0., 0., 0.5, 0.25, 0.75, 0.];
        assert_eq!(
            mapped(Some(ChannelLayout::Surround51), &five, 5, ports),
            [0.75, 0., 0.75, 0.5, 0.25]
        );
        assert_eq!(
            mapped(Some(ChannelLayout::Surround51Side), &five, 5, ports),
            [0., 0.75, 0.75, 0.5, 0.25]
        );
        let seven = [0., 0., 0.5, 0.25, 0.75, 0., 0.25, 0.];
        assert_eq!(
            mapped(Some(ChannelLayout::Surround71), &seven, 5, ports),
            [0.75, 0.25, 0.5, 0.5, 0.25]
        );
        assert_eq!(mapped(None, &seven, 5, ports), [0.; 5]);
        assert_eq!(
            mapped(
                Some(ChannelLayout::Mono),
                &[0.5],
                3,
                &[(1, &[L]), (2, &[R]), (3, &[Fc])]
            ),
            [0.5, 0.5, 0.]
        );
        let fold = mapped(
            Some(ChannelLayout::Surround71),
            &seven,
            3,
            &[(1, &[L]), (2, &[R]), (3, &[Fl])],
        );
        assert!(fold[0] > fold[1] && fold[1] > 0.0 && fold[2] == 0.);
    }

    #[test]
    fn device_resampling_preserves_passband_and_rejects_aliases() {
        let projection = |input_hz: f64, output_hz: f64| {
            use std::f64::consts::TAU;
            let input = SyncSampleFormat::new(96_000, 32, 1);
            let output = SyncSampleFormat::new(48_000, 32, 1);
            let mut converter = PcmConverter::for_device(input, output, None, None, None).unwrap();
            let tone: Vec<_> = (0..12_000)
                .map(|frame| (0.5 * (f64::from(frame) * input_hz * TAU / 96_000.0).sin()) as f32)
                .collect();
            let rendered = converter.process(&tone, true).unwrap();
            let stable = &rendered[600..5_400];
            let (sine, cosine) = stable
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(sine, cosine), (frame, &sample)| {
                    let (sin, cos) = (frame as f64 * output_hz * TAU / 48_000.0).sin_cos();
                    (sine + f64::from(sample) * sin, cosine + f64::from(sample) * cos)
                });
            sine.hypot(cosine) * 2.0 / stable.len() as f64
        };
        let passband = projection(1_000.0, 1_000.0);
        let alias = projection(30_000.0, 18_000.0);
        assert!(passband > 0.45);
        let rejection_db = 20.0 * (passband / alias).log10();
        assert!(rejection_db >= 60.0, "30 kHz alias rejection: {rejection_db:.1} dB");
    }
}
