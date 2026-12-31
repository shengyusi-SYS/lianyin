//! Seekable decoders that use the existing authorized file and Range reader.
//! A catalog hint can skip an unsuccessful GStreamer attempt, never the signature check.
use std::{io::Read, path::Path};

use lianyin_share::structs::request::{PlaybackSourceFailure as Failure, PlaybackSourceStage as Stage};
use symphonia::core::io::{MediaSourceStream, SeekBuffered};

use super::{
    ape::ApeFile,
    caf::CafFile,
    decode::AudioSourceError,
    dsd::DsdFile,
    file_probe::FileInfo,
    file_source::{OpenedMedia, is_plain_eof, read_failure},
};
use crate::music_player::{http_range_reader::ReaderCancelHandle, types::LoadSource};

pub(super) fn signature_hint(signature: [u8; 4]) -> Option<&'static str> {
    match &signature {
        b"MAC " => Some("ape"),
        b"DSD " => Some("dsf"),
        b"FRM8" => Some("dff"),
        b"caff" => Some("caf"),
        _ => None,
    }
}

pub(super) fn reader_hint(value: &str) -> Option<&'static str> {
    ["ape", "dsd", "dsf", "dff"]
        .into_iter()
        .find(|hint| value.eq_ignore_ascii_case(hint))
}

pub(super) fn preferred(source: &LoadSource, catalog: Option<&str>) -> bool {
    let hint = match source {
        LoadSource::LocalFile { path, .. } => Path::new(path).extension().and_then(|s| s.to_str()),
        LoadSource::RemoteStream { format_hint, .. } => format_hint.as_deref(),
        _ => None,
    };
    hint.into_iter().chain(catalog).any(|name| reader_hint(name).is_some())
}

enum Frames {
    Caf(CafFile),
    Ape(ApeFile),
    Dsd(DsdFile),
}

pub(super) struct DirectFile {
    frames: Frames,
    reader_cancel: Option<ReaderCancelHandle>,
    pub(super) info: FileInfo,
}

impl DirectFile {
    pub(super) fn open(
        OpenedMedia {
            source,
            reader_cancel,
            scope,
        }: OpenedMedia,
        position_ms: u64,
    ) -> Result<Option<Self>, AudioSourceError> {
        let mut stream = MediaSourceStream::new(source, Default::default());
        let mut signature = [0; 4];
        if let Err(error) = stream.read_exact(&mut signature) {
            if is_plain_eof(&error) {
                return Ok(None);
            }
            return Err(read_failure(&error, Stage::Preparation, scope).into());
        }
        stream.seek_buffered(0);
        let (frames, info) = match signature_hint(signature) {
            Some("caf") => {
                let (file, format, duration) = CafFile::open(stream, scope, position_ms)?;
                (Frames::Caf(file), FileInfo::pcm(format, duration, None))
            }
            Some("ape") => {
                let (file, info) = ApeFile::open(stream, scope, position_ms)?;
                (Frames::Ape(file), info)
            }
            Some("dsf" | "dff") => {
                let (file, info) = DsdFile::open(stream, scope, position_ms)?;
                (Frames::Dsd(file), info)
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            frames,
            reader_cancel,
            info,
        }))
    }

    pub(super) fn reader_id(&self) -> Option<u64> {
        self.reader_cancel.as_ref().map(ReaderCancelHandle::reader_id)
    }

    pub(super) fn reader_cancel(&self) -> Option<ReaderCancelHandle> {
        self.reader_cancel.clone()
    }

    pub(super) fn next_samples(&mut self) -> Result<Option<Vec<f32>>, Failure> {
        match &mut self.frames {
            Frames::Caf(file) => file.next_samples(),
            Frames::Ape(file) => file.next_samples(),
            Frames::Dsd(file) => file.next_samples(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::music_player::{
        audio_input::{buffered::BufferedInput, decode::prepare_file},
        http_range_reader::SourceWorkerTasks,
    };
    use lianyin_share::structs::request::PlaybackSourceOutcome;

    #[tokio::test]
    async fn seekable_files_preserve_source_precision_and_exact_tail() {
        // 2,087 frames at 8 kHz. CAF tests extensionless fallback, APE a 24-bit stereo ramp.
        let directory = tempfile::tempdir().unwrap();
        let tasks = SourceWorkerTasks::default();
        for (name, bytes, channels) in [
            (
                "raw",
                include_bytes!("../../../tests/fixtures/network_audio/caf-local-pcm.caf").as_slice(),
                1,
            ),
            (
                "ramp.ape",
                include_bytes!("../../../tests/fixtures/network_audio/ape-local-pcm.ape").as_slice(),
                2,
            ),
        ] {
            let path = directory.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let prepared = prepare_file(
                path.to_string_lossy().into_owned(),
                uuid::Uuid::now_v7(),
                name.to_owned(),
                75,
                Default::default(),
                &tasks,
            )
            .await
            .unwrap();
            let format = prepared.input.format();
            assert_eq!((format.rate_hz(), format.channels), (8_000, channels));
            let mut input = BufferedInput::decoded(prepared.input, format, &tasks).unwrap();
            let mut frames = Vec::new();
            let end = loop {
                match input.next_block().await {
                    Ok(block) => frames.extend_from_slice(&block.samples),
                    Err(outcome) => break outcome,
                }
            };
            assert_eq!(end, PlaybackSourceOutcome::Completed);
            assert_eq!(frames.len(), (2087 - 600) * channels as usize);
            if channels == 1 {
                assert_eq!(frames[0], f32::from(600_i16 - 1024) / 32768.0);
                assert_eq!(*frames.last().unwrap(), f32::from(2086_i16 - 1024) / 32768.0);
            } else {
                let metadata = lianyin_media::metadata::scrape_local_move_metadata(&path).unwrap();
                assert_eq!(metadata.detail.codec, "ape");
                assert_eq!(metadata.detail.bits_per_sample, 24);
                for (frame, i) in frames.chunks_exact(2).zip(600..2087) {
                    assert_eq!(
                        frame,
                        [
                            (i * 7193 - 7680000) as f32 / 8388608.,
                            (6000000 - i * 6173) as f32 / 8388608.
                        ]
                    );
                }
            }
        }
        tasks.join(true).await;
    }
}
