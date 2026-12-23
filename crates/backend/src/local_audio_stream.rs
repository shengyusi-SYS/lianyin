//! Paced interleaved PCM from any asynchronous byte source.

use lianyin_share::structs::{
    audio_input::{PcmInputFormat, PcmSampleFormat},
    request::{PlaybackSourceOutcome, PlaybackSourceScope, PlaybackSourceStage},
};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::Instant,
};

use crate::music_player::{
    audio_input::{
        buffered::{InputCancellation, InputTime},
        live::LiveFeed,
    },
    source_outcome::io_failure,
    sync::monotonic_clock::monotonic_usec,
};

pub(crate) fn read_failure(error: io::Error) -> PlaybackSourceOutcome {
    PlaybackSourceOutcome::Failed(io_failure(
        error.kind(),
        PlaybackSourceStage::Read,
        PlaybackSourceScope::InputStream,
    ))
}

pub(crate) async fn receive(
    mut stream: impl AsyncRead + Unpin,
    format: PcmInputFormat,
    frames: usize,
    feed: &LiveFeed,
    cancellation: &InputCancellation,
    deadline: Instant,
) -> PlaybackSourceOutcome {
    use cpal::Sample;
    let width = match format.sample_format {
        PcmSampleFormat::F32le => 4,
        PcmSampleFormat::S16le => 2,
    };
    let frame_bytes = usize::from(format.channels) * width;
    let mut bytes = vec![0_u8; frames * frame_bytes];
    let mut next_read = Instant::now();
    let mut started = false;
    let mut filled = 0;
    let mut first_frame_us = 0;
    loop {
        let read = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return PlaybackSourceOutcome::Cancelled,
            _ = tokio::time::sleep_until(deadline), if !started => return read_failure(io::ErrorKind::TimedOut.into()),
            read = async {
                if next_read.saturating_duration_since(Instant::now()) >= Duration::from_millis(1) { tokio::time::sleep_until(next_read).await; }
                stream.read(&mut bytes[filled..]).await
            } => read,
        };
        let count = match read {
            Ok(0) if started && filled == 0 => return PlaybackSourceOutcome::Completed,
            Ok(0) => return read_failure(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => count,
            Err(error) => return read_failure(error),
        };
        let received = monotonic_usec();
        if filled == 0 {
            first_frame_us = received;
        }
        filled += count;
        // Coalesce already available fragments without waiting for a sender
        // that paused after a short but playable block.
        while filled < bytes.len() {
            use futures_util::FutureExt;
            match stream.read(&mut bytes[filled..]).now_or_never() {
                Some(Ok(0)) | None => break,
                Some(Ok(n)) => filled += n,
                Some(Err(error)) => return read_failure(error),
            }
        }
        let complete = filled / frame_bytes * frame_bytes;
        if complete == 0 {
            continue;
        }
        let samples: Vec<f32> = match format.sample_format {
            PcmSampleFormat::F32le => bytes[..complete]
                .chunks_exact(4)
                .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
                .collect(),
            PcmSampleFormat::S16le => bytes[..complete]
                .chunks_exact(2)
                .map(|v| i16::from_le_bytes(v.try_into().unwrap()).to_sample::<f32>())
                .collect(),
        };
        if samples.iter().any(|sample| !sample.is_finite()) {
            return read_failure(io::ErrorKind::InvalidData.into());
        }
        if feed
            .push(samples, InputTime::Received { first_frame_us })
            .await
            .is_err()
        {
            return PlaybackSourceOutcome::Cancelled;
        }
        started = true;
        bytes.copy_within(complete..filled, 0);
        filled -= complete;
        first_frame_us = received;
        let duration = Duration::from_secs_f64((complete / frame_bytes) as f64 / f64::from(format.sample_rate));
        // Keep sub-millisecond debt. After a stall catch up by at most one block.
        let now = Instant::now();
        if now.saturating_duration_since(next_read)
            > Duration::from_secs_f64(frames as f64 / f64::from(format.sample_rate))
        {
            next_read = now;
        }
        next_read += duration;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::buffered::InputRead;
    use crate::music_player::{audio_input::live::LiveInput, sync::queue_depth::precise_producer_chunk_frames};
    use lianyin_share::structs::request::{PlaybackSourceCause, PlaybackSourceIo};
    use lianyin_share::structs::sync_types::SyncSampleFormat;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn local_audio_stream_preserves_frames_and_classifies_partial_eof() {
        use PcmSampleFormat::*;
        use lianyin_share::structs::audio_format::ChannelLayout::*;
        for (sample_rate, channels, sample_format, layout, incomplete_tail) in [
            (24_000, 1, S16le, None, false),
            (44_100, 2, F32le, None, true),
            (96_000, 6, F32le, Some(Surround51Side), false),
            (96_000, 6, F32le, None, false),
        ] {
            let format = PcmInputFormat {
                sample_rate,
                channels,
                sample_format,
                layout,
            };
            let native = SyncSampleFormat::new(sample_rate, 32, channels);
            let (feed, source) = LiveInput::pcm(native, layout).unwrap();
            let mut idle = source.subscribe().await.unwrap();
            let mut input = source.subscribe().await.unwrap();
            assert_eq!(input.format(), native);
            assert_eq!(
                input.channel_layout(),
                match channels {
                    1 => Some(Mono),
                    2 => Some(Stereo),
                    _ => layout,
                }
            );
            let expected = [0.25_f32, -0.5].repeat(sample_rate as usize / 16 * channels as usize);
            let mut bytes: Vec<_> = match sample_format {
                F32le => expected.iter().flat_map(|v| v.to_le_bytes()).collect(),
                S16le => expected
                    .iter()
                    .flat_map(|v| ((*v * 32768.) as i16).to_le_bytes())
                    .collect(),
            };
            if incomplete_tail {
                bytes.push(1);
            }
            let (mut client, reader) = tokio::io::duplex(if channels == 1 { 2 } else { 4096 });
            let cancel = source.cancellation();
            let worker = tokio::spawn(async move {
                let result = receive(
                    reader,
                    format,
                    precise_producer_chunk_frames(sample_rate).unwrap(),
                    &feed,
                    &cancel,
                    Instant::now() + Duration::from_secs(3),
                )
                .await;
                feed.finish(result);
            });
            let writer = tokio::spawn(async move {
                client.write_all(&bytes[..3]).await.unwrap();
                tokio::task::yield_now().await;
                client.write_all(&bytes[3..]).await.unwrap();
            });
            let exercise = tokio::time::timeout(Duration::from_secs(3), async {
                let mut actual = Vec::new();
                loop {
                    let mut frame = vec![0.0; channels as usize];
                    match input.read_frame(&mut frame) {
                        InputRead::Frame(InputTime::Received { .. }) => {
                            actual.extend_from_slice(&frame);
                        }
                        InputRead::Pending => tokio::task::yield_now().await,
                        InputRead::End(outcome) => return Ok::<_, anyhow::Error>((actual, outcome)),
                        state => anyhow::bail!("closed PCM source: {state:?}"),
                    }
                }
            })
            .await;
            let (actual, terminal) = exercise.unwrap().unwrap();
            writer.await.unwrap();
            worker.await.unwrap();
            assert_eq!(
                idle.read_frame(&mut vec![0.0; channels as usize]),
                InputRead::Discontinuity
            );
            assert_eq!(actual, expected);
            if incomplete_tail {
                assert!(
                    matches!(terminal, PlaybackSourceOutcome::Failed(failure) if failure.cause == PlaybackSourceCause::Io(PlaybackSourceIo::UnexpectedEof))
                );
            } else {
                assert_eq!(terminal, PlaybackSourceOutcome::Completed);
            }
        }
    }
}

pub(crate) type Upload = (axum::body::Body, tokio::sync::oneshot::Sender<PlaybackSourceOutcome>);
pub(crate) type Writer = tokio::sync::oneshot::Sender<Upload>;
