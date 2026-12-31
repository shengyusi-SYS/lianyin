//! Audio samples and their read lifetime, independent of tracks and Zone control.
//! Blocking decoders hand PCM to independent, bounded input feeds.

mod adapted;
mod ape;
pub(crate) mod buffered;
mod caf;
pub(crate) mod capture;
pub(crate) mod decode;
mod direct;
mod dsd;
mod fanout;
mod file_probe;
mod file_source;
pub(crate) use file_source::FileSource;
pub(crate) use lianyin_playback_audio::format;
#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
))]
pub(crate) mod gst_file;
#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
))]
mod gst_pcm;
pub(crate) mod live;
#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos",
    target_os = "android",
    target_os = "ios"
))]
pub(crate) mod network;
pub(crate) mod queue;
#[cfg(not(feature = "local-preview"))]
pub(crate) mod shared;
#[cfg(test)]
pub(crate) mod test_samples;
pub(crate) mod timed;

pub(crate) fn peer_read_failure() -> lianyin_share::structs::request::PlaybackSourceFailure {
    use lianyin_share::structs::request::{
        PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
    };
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Read,
        scope: PlaybackSourceScope::InputStream,
        cause: PlaybackSourceCause::Transport,
    }
}

use lianyin_share::structs::{
    audio_format::ChannelLayout, request::PlaybackSourceOutcome, sync_types::SyncSampleFormat,
};

use buffered::InputCancellation;

enum SampleReader {
    #[cfg(test)]
    Memory {
        samples: Option<Vec<f32>>,
        terminal: PlaybackSourceOutcome,
    },
    Direct(Box<direct::DirectFile>),
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    GStreamer(Box<gst_file::FileLease>),
}

/// Owns a prepared source through gate waiting, consumption and unwinding.
/// Dropping a rejected prepared result also releases its original reader.
pub(crate) struct AudioInput {
    reader: SampleReader,
    remainder: std::vec::IntoIter<f32>,
    terminal: Option<PlaybackSourceOutcome>,
    format: SyncSampleFormat,
    layout: Option<symphonia::core::audio::Channels>,
    file_observation: Option<std::sync::Arc<super::quality::LiveFact>>,
}

impl AudioInput {
    #[cfg(test)]
    pub(crate) fn samples(samples: Vec<f32>, format: SyncSampleFormat) -> Self {
        Self::samples_with_outcome(samples, format, PlaybackSourceOutcome::Completed)
    }

    #[cfg(test)]
    pub(crate) fn samples_with_outcome(
        samples: Vec<f32>,
        format: SyncSampleFormat,
        terminal: PlaybackSourceOutcome,
    ) -> Self {
        Self::new(
            SampleReader::Memory {
                samples: Some(samples),
                terminal,
            },
            format,
        )
    }

    fn direct(file: direct::DirectFile, format: SyncSampleFormat) -> Self {
        Self::new(SampleReader::Direct(Box::new(file)), format)
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    fn gst_file(file: gst_file::FileLease, format: SyncSampleFormat) -> Self {
        Self::new(SampleReader::GStreamer(Box::new(file)), format)
    }

    fn new(reader: SampleReader, format: SyncSampleFormat) -> Self {
        Self {
            reader,
            format,
            remainder: Vec::new().into_iter(),
            terminal: None,
            layout: None,
            file_observation: None,
        }
    }

    pub(crate) fn format(&self) -> SyncSampleFormat {
        self.format
    }

    pub(crate) fn channel_layout(&self) -> Option<ChannelLayout> {
        format::decoded_channel_layout(self.format.channels, self.layout)
    }

    fn with_file_preparation(mut self, preparation: super::quality::FilePreparation) -> Self {
        self.layout = preparation.format.layout;
        self.file_observation = Some(super::quality::retain(super::quality::QualityEvent::FilePrepared(
            preparation,
        )));
        self
    }

    fn start_reading(&mut self) -> Result<(), PlaybackSourceOutcome> {
        match &mut self.reader {
            #[cfg(test)]
            SampleReader::Memory { .. } => Ok(()),
            SampleReader::Direct(_) => Ok(()),
            #[cfg(any(
                target_os = "linux",
                target_os = "windows",
                target_os = "macos",
                target_os = "android",
                target_os = "ios"
            ))]
            SampleReader::GStreamer(file) => file.decode(gst_file::GstFile::play),
        }
    }

    fn read_block(
        &mut self,
        samples_per_block: usize,
        cancel: &InputCancellation,
    ) -> Result<Vec<f32>, PlaybackSourceOutcome> {
        let mut block = Vec::with_capacity(samples_per_block);
        while block.len() < samples_per_block {
            if cancel.is_cancelled() {
                return Err(PlaybackSourceOutcome::Cancelled);
            }
            block.extend(self.remainder.by_ref().take(samples_per_block - block.len()));
            if block.len() == samples_per_block {
                break;
            }
            if let Some(outcome) = self.terminal {
                return if block.is_empty() { Err(outcome) } else { Ok(block) };
            }
            let next = match &mut self.reader {
                #[cfg(test)]
                SampleReader::Memory { samples, terminal } => samples.take().map(Some).ok_or(*terminal),
                SampleReader::Direct(file) => file.next_samples().map_err(PlaybackSourceOutcome::Failed),
                #[cfg(any(
                    target_os = "linux",
                    target_os = "windows",
                    target_os = "macos",
                    target_os = "android",
                    target_os = "ios"
                ))]
                SampleReader::GStreamer(file) => file.decode(|reader| reader.next_block(cancel.token())),
            };
            match next {
                Ok(Some(samples)) => self.remainder = samples.into_iter(),
                Ok(None) => self.terminal = Some(PlaybackSourceOutcome::Completed),
                Err(outcome) => self.terminal = Some(outcome),
            }
        }
        Ok(block)
    }

    pub(crate) fn reader_id(&self) -> Option<u64> {
        if let Some(super::quality::QualityEvent::FilePrepared(file)) =
            self.file_observation.as_deref().map(|fact| fact.event())
        {
            file.reader_id
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(crate) fn first_decoded_sample(&mut self) -> Option<f32> {
        self.start_reading().expect("prepared file starts decoding");
        self.read_block(1, &InputCancellation::new()).ok()?.first().copied()
    }
}

#[cfg(test)]
pub(crate) fn test_signal() -> Vec<u8> {
    let rate = 16_000_u32;
    test_wav_mono(
        rate,
        (0..rate * 3).map(|index| if index % 32 < 16 { 8_000 } else { -8_000 }),
    )
}

#[cfg(test)]
pub(crate) fn test_wav_mono(rate: u32, samples: impl ExactSizeIterator<Item = i16>) -> Vec<u8> {
    test_wav(rate, 1, samples)
}

#[cfg(test)]
pub(crate) fn test_wav(rate: u32, channels: u16, samples: impl ExactSizeIterator<Item = i16>) -> Vec<u8> {
    let frame_bytes = channels * 2;
    let data_len = u32::try_from(samples.len() * 2).unwrap();
    let mut wav = Vec::with_capacity((44 + data_len) as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * u32::from(frame_bytes)).to_le_bytes());
    wav.extend_from_slice(&frame_bytes.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}
