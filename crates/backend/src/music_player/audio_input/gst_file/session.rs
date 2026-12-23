//! Keep one decoder across playback attempts. Its origin decides whether
//! the selected input can continue. Byte reuse belongs to the file reader.

use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{AudioSourceError, FileMedia, GstFile, gst};
use crate::music_player::types::FileSupplyInput;
use gst::prelude::ElementExt;

type DecoderSlot = Arc<Mutex<Option<GstFile>>>;
type DecoderLease = OwnedMutexGuard<Option<GstFile>>;

#[derive(Clone, Default)]
pub(in crate::music_player::audio_input) struct FileSession {
    selected: Arc<parking_lot::Mutex<Selection>>,
    inspected: Arc<parking_lot::Mutex<Option<(FileSupplyInput, FileMedia)>>>,
}

#[derive(Default)]
enum Selection {
    #[default]
    Empty,
    File(Uuid, DecoderSlot),
    Closed,
}

impl FileSession {
    pub(in crate::music_player::audio_input) fn inspected_media(&self, input: &FileSupplyInput) -> Option<FileMedia> {
        self.inspected
            .lock()
            .as_ref()
            .filter(|(identity, _)| identity.same_reader(input))
            .map(|(_, media)| *media)
    }

    pub(in crate::music_player::audio_input) fn remember_media(&self, input: FileSupplyInput, media: FileMedia) {
        *self.inspected.lock() = Some((input, media));
    }

    pub(super) async fn claim(
        &self,
        track: Uuid,
        wait_for_idle: bool,
        cancellation: &CancellationToken,
    ) -> Result<Option<DecoderLease>, AudioSourceError> {
        let (slot, retired) = {
            let mut selected = self.selected.lock();
            match &*selected {
                Selection::Closed => return Err(AudioSourceError::Join),
                Selection::File(id, slot) if *id == track => (slot.clone(), Selection::Empty),
                _ => {
                    let slot = DecoderSlot::default();
                    let retired = std::mem::replace(&mut *selected, Selection::File(track, slot.clone()));
                    (slot, retired)
                }
            }
        };
        drop(retired);
        if !wait_for_idle {
            return Ok(slot.try_lock_owned().ok());
        }
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(AudioSourceError::Join),
            lease = slot.lock_owned() => Ok(Some(lease)),
        }
    }

    pub(in crate::music_player::audio_input) fn clear(&self) {
        self.inspected.lock().take();
        let previous = {
            let mut selected = self.selected.lock();
            if matches!(*selected, Selection::Closed) {
                return;
            }
            std::mem::take(&mut *selected)
        };
        drop(previous);
    }

    pub(in crate::music_player::audio_input) fn close(&self) {
        self.inspected.lock().take();
        let previous = std::mem::replace(&mut *self.selected.lock(), Selection::Closed);
        drop(previous);
    }
}

pub(in crate::music_player::audio_input) struct FileLease {
    file: Option<GstFile>,
    slot: Option<DecoderLease>,
}

impl FileLease {
    pub(super) fn new(file: GstFile, slot: Option<DecoderLease>) -> Self {
        Self { file: Some(file), slot }
    }

    pub(in crate::music_player::audio_input) fn file(&self) -> &GstFile {
        self.file.as_ref().expect("active file lease")
    }

    pub(in crate::music_player::audio_input) fn decode<T>(
        &mut self,
        read: impl FnOnce(&GstFile) -> Result<T, AudioSourceError>,
    ) -> Result<T, super::Outcome> {
        let result = read(self.file()).map_err(super::playback_outcome);
        // Reading consumes the bus error. Discard a failed decoder here,
        // preserving the ordinary cancellation path for seek and resume.
        if matches!(result, Err(super::Outcome::Failed(_))) {
            self.slot = None;
        }
        result
    }
}

impl Drop for FileLease {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.as_mut()
            && let Some(file) = self.file.take()
            && file.pcm.pipeline.set_state(gst::State::Paused).is_ok()
        {
            **slot = Some(file);
        }
    }
}
