//! Adapt a prepared lane only when it joins a differently formatted background.
use super::{
    buffered::{BufferedInput, FeedMessage, InputFeedError, unobserved_failure},
    timed::{InputTime, TimedPcm},
};
use crate::music_player::http_range_reader::SourceWorkerTasks;
use lianyin_share::structs::{audio_format::ChannelLayout, sync_types::SyncSampleFormat};

impl BufferedInput {
    pub(crate) fn matches_mix_format(&self, format: SyncSampleFormat, layout: Option<ChannelLayout>) -> bool {
        self.format() == format
            && self
                .channel_layout()
                .zip(layout)
                .is_none_or(|(input, output)| input == output)
    }

    pub(crate) fn adapted(
        self,
        format: SyncSampleFormat,
        target_layout: Option<ChannelLayout>,
        tasks: &SourceWorkerTasks,
    ) -> Result<Self, InputFeedError> {
        if self.matches_mix_format(format, target_layout) {
            return Ok(self);
        }
        let input_format = self.format();
        let source_layout = self.channel_layout();
        let make_converter = move || TimedPcm::with_layouts(input_format, format, source_layout, target_layout);
        let mut converter = make_converter().map_err(|_| InputFeedError::Format)?;
        let (feed, mut output) = Self::channel(format)?;
        if let Some(layout) = target_layout {
            output.channel_layout = Some(layout);
        } else if input_format.channels == format.channels {
            output.channel_layout = source_layout;
        }
        output.clock = self.clock.clone();
        output.can_read_ahead = self.can_read_ahead;
        output.live_origin.clone_from(&self.live_origin);
        let cancel = output.cancellation();
        let worker = tokio::spawn(async move {
            let mut input = self;
            input.set_presenting(true);
            let outcome = loop {
                let block = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    block = input.next_block_message() => block,
                };
                let (samples, time, terminal) = match block {
                    FeedMessage::Pcm(block) => (block.samples, block.time, None),
                    FeedMessage::End(outcome) => (std::sync::Arc::from([]), InputTime::Unobserved, Some(outcome)),
                    FeedMessage::Discontinuity => {
                        if feed.discontinuity().await.is_err() {
                            return;
                        }
                        converter = match make_converter() {
                            Ok(converter) => converter,
                            Err(_) => break unobserved_failure(),
                        };
                        continue;
                    }
                };
                let blocks = match converter.convert(&samples, time, terminal.is_some()) {
                    Ok(blocks) => blocks,
                    Err(error) => {
                        tracing::warn!(%error, "prepared audio lane adaptation failed");
                        break unobserved_failure();
                    }
                };
                for (samples, time) in blocks {
                    if feed.push(samples, time).await.is_err() {
                        return;
                    }
                }
                if let Some(outcome) = terminal {
                    break outcome;
                }
            };
            let _ = feed.finish(outcome).await;
        });
        tasks.register(worker);
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::format::MIX_FORMAT;
    use lianyin_share::structs::request::PlaybackSourceOutcome;

    #[tokio::test]
    async fn prepared_surround_lane_preserves_the_side_when_mixing_to_stereo() {
        let tasks = SourceWorkerTasks::default();
        let format = SyncSampleFormat::new(48_000, 32, 6);
        let (feed, mut input) = BufferedInput::channel(format).unwrap();
        input.channel_layout = Some(ChannelLayout::Surround51Side);
        let mut stereo = input.adapted(MIX_FORMAT, Some(ChannelLayout::Stereo), &tasks).unwrap();
        let samples = [0.0, 0.0, 0.0, 0.0, 0.5, 0.0].repeat(80);
        feed.push(samples, InputTime::Paced).await.unwrap();
        feed.finish(PlaybackSourceOutcome::Completed).await.unwrap();
        let block = stereo.next_block().await.unwrap();
        assert_eq!(block.samples.len(), 160);
        assert!(
            block
                .samples
                .chunks_exact(2)
                .all(|frame| frame[0] > 0.0 && frame[1] == 0.0)
        );
        assert!(matches!(
            stereo.next_block().await,
            Err(PlaybackSourceOutcome::Completed)
        ));
        drop(stereo);
        tasks.join(true).await;
    }

    #[tokio::test]
    async fn prepared_surround_lane_keeps_positions_in_a_surround_background() {
        use ChannelLayout::{Surround51Side, Surround71};
        let cases: [(ChannelLayout, ChannelLayout, &[f32], &[f32]); 2] = [
            (
                Surround51Side,
                Surround71,
                &[0.125, -0.125, 0.25, 0.125, 0.5, -0.5],
                &[0.125, -0.125, 0.25, 0.125, 0.0, 0.0, 0.5, -0.5],
            ),
            (
                Surround71,
                Surround51Side,
                &[0.125, -0.125, 0.25, 0.125, 0.25, -0.5, 0.75, -0.25],
                &[0.125, -0.125, 0.25, 0.125, 0.5, -0.375],
            ),
        ];
        for (source, target, samples, expected) in cases {
            let tasks = SourceWorkerTasks::default();
            let format = |layout: ChannelLayout| SyncSampleFormat::new(48_000, 32, u16::from(layout.channel_count()));
            let (feed, mut input) = BufferedInput::channel(format(source)).unwrap();
            input.channel_layout = Some(source);
            let mut overlay = input.adapted(format(target), Some(target), &tasks).unwrap();
            assert_eq!(overlay.channel_layout(), Some(target));
            feed.push(samples.to_vec(), InputTime::Paced).await.unwrap();
            feed.finish(PlaybackSourceOutcome::Completed).await.unwrap();
            assert_eq!(overlay.next_block().await.unwrap().samples.as_ref(), expected);
            assert!(matches!(
                overlay.next_block().await,
                Err(PlaybackSourceOutcome::Completed)
            ));
            drop(overlay);
            tasks.join(true).await;
        }
    }
}
