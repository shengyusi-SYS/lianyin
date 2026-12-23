//! Keep native audio callbacks free of I/O and resampling. Overflow resumes at current sound.
use anyhow::{Result, bail};
use cpal::{
    self, Sample,
    traits::{DeviceTrait, StreamTrait},
};
use lianyin_share::structs::sync_types::SyncSampleFormat;
use tokio::sync::{mpsc, oneshot};

use super::{InputCancellation, LiveFeed, Registered};
use crate::music_player::{
    audio_input::{buffered::InputTime, format::MIX_FORMAT, timed::TimedPcm},
    sync::monotonic_clock::monotonic_usec,
};

struct NativeBlock {
    samples: Vec<f32>,
    time: InputTime,
    interrupted: bool,
}

type ReadSamples = fn(&cpal::Data) -> Vec<f32>;

fn copy_samples<T>(data: &cpal::Data) -> Vec<f32>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    data.as_slice::<T>()
        .expect("negotiated capture format")
        .iter()
        .map(|&value| f32::from_sample(value))
        .collect()
}

fn sample_reader(format: cpal::SampleFormat) -> Result<ReadSamples> {
    use cpal::SampleFormat::*;
    Ok(match format {
        F32 => copy_samples::<f32>,
        I16 => copy_samples::<i16>,
        I32 => copy_samples::<i32>,
        I24 => copy_samples::<cpal::I24>,
        F64 => copy_samples::<f64>,
        I8 => copy_samples::<i8>,
        U8 => copy_samples::<u8>,
        U16 => copy_samples::<u16>,
        U24 => copy_samples::<cpal::U24>,
        U32 => copy_samples::<u32>,
        I64 => copy_samples::<i64>,
        U64 => copy_samples::<u64>,
        _ => bail!("The selected audio device uses an unsupported capture format."),
    })
}

pub(super) fn capture<D: DeviceTrait>(
    device: &D,
    config: cpal::SupportedStreamConfig,
    feed: &LiveFeed,
    stop: &InputCancellation,
    ready: Registered,
    route: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let format = SyncSampleFormat::new(config.sample_rate(), 32, config.channels());
    let read = sample_reader(config.sample_format())?;
    let (blocks, mut incoming) = mpsc::channel::<NativeBlock>(4);
    let (failed, mut failure) = oneshot::channel();
    let mut failed = Some(failed);
    let mut interrupted = false;
    let stream = device.build_input_stream_raw(
        config.config(),
        config.sample_format(),
        move |data, info| {
            let Ok(space) = blocks.try_reserve() else {
                interrupted = true;
                return;
            };
            let stamp = info.timestamp();
            let time = stamp
                .callback
                .checked_duration_since(stamp.capture)
                .and_then(|age| i64::try_from(age.as_micros()).ok())
                .map_or(InputTime::Unobserved, |age| InputTime::Received {
                    first_frame_us: monotonic_usec().saturating_sub(age),
                });
            space.send(NativeBlock {
                samples: read(data),
                time,
                interrupted: std::mem::take(&mut interrupted),
            });
        },
        move |error| {
            if let Some(notify) = failed.take() {
                let _ = notify.send(error);
            }
        },
        None,
    )?;
    let mut converter = TimedPcm::new(format, MIX_FORMAT)?;
    stream.play()?;
    let _ = ready.send(Ok(()));
    tokio::runtime::Handle::current().block_on(async {
        tokio::pin!(route);
        loop {
            let block = tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                result = &mut route => return result,
                issue = &mut failure => return Err(issue?.into()),
                next = incoming.recv() => match next { Some(block) => block, None => bail!("The audio device disconnected.") },
            };
            if block.interrupted {
                converter = TimedPcm::new(format, MIX_FORMAT)?;
                feed.discontinuity().await?;
            }
            for (pcm, time) in converter.convert(&block.samples, block.time, false)? {
                feed.push(pcm, time).await?;
            }
        }
    })
}
