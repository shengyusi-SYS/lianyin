//! Acquire a selected file. Only complete, played bytes can enter publication.
//! Catalog metadata and aliases are unaffected by file publication.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lianyin_media::probe_preferred_audio_extension;
use lianyin_share::structs::{
    music::MusicId,
    resource::{FileContentKey, ResourceContentConfirmation, ResourceLocator, ResourceRetention},
};
use tempfile::NamedTempFile;
use tracing::{debug, warn};

use crate::db::AppDb;

mod eligibility;
pub(crate) mod partial;
mod publication;
mod retention;
pub(crate) use eligibility::PlaybackEligibility;
pub(crate) use publication::{PublicationSender, PublicationWork, forget_removed_file, save_to_library};
pub(crate) use retention::{MainLibrary, RetentionPolicy};

pub trait ResourcePublicationNotifier: Send + Sync {
    fn resource_published(&self, confirmation: ResourceContentConfirmation);

    fn publication_committed(&self, confirmation: ResourceContentConfirmation, receipt: PathBuf) {
        self.resource_published(confirmation);
        if let Err(error) = std::fs::remove_file(receipt) {
            warn!(%error, "complete-copy notification receipt cleanup failed");
        }
    }
}

#[derive(Default)]
pub(crate) struct DefaultPublicationNotifier;

impl ResourcePublicationNotifier for DefaultPublicationNotifier {
    fn resource_published(&self, confirmation: ResourceContentConfirmation) {
        crate::handler::scrape::notify_resource_published(confirmation);
    }

    fn publication_committed(&self, confirmation: ResourceContentConfirmation, receipt: PathBuf) {
        crate::handler::scrape::notify_resource_publication_committed(confirmation, receipt);
    }
}

/// Shared by the active range readers and any already queued save.
pub(crate) enum Verification {
    Verified(FileContentKey),
    Mismatch,
}
type VerificationResult = Arc<std::sync::OnceLock<Verification>>;

pub struct CacheWriter {
    pub(crate) acquisition_id: Option<uuid::Uuid>,
    db: AppDb,
    external: Option<crate::external_source::http::ExternalReadTarget>,
    temp_file: Option<NamedTempFile>,
    policy: Option<RetentionPolicy>,
    pub(crate) facts: crate::db::AcquiredFileFacts,
    verification: VerificationResult,
    current_music_id: MusicId,
    format_hint: Option<String>,
    file_size: u64,
    expected_offset: u64,
    coverage: rangemap::RangeSet<u64>,
    resume: bool,
    dirty_bytes: u64,
    sequential: bool,
    hasher: blake3::Hasher,
    expected_key: Option<FileContentKey>,
    finalize_notifier: Arc<dyn ResourcePublicationNotifier>,
}

impl CacheWriter {
    #[cfg(test)]
    pub fn new(
        db: AppDb,
        current_music_id: Option<MusicId>,
        format_hint: Option<String>,
        file_size: u64,
        expected_key: Option<FileContentKey>,
    ) -> Option<Self> {
        Self::new_with_notifier(
            db,
            current_music_id,
            format_hint,
            file_size,
            expected_key,
            Arc::new(DefaultPublicationNotifier),
        )
    }

    #[cfg(test)]
    pub(crate) fn new_with_notifier(
        db: AppDb,
        current_music_id: Option<MusicId>,
        format_hint: Option<String>,
        file_size: u64,
        expected_key: Option<FileContentKey>,
        finalize_notifier: Arc<dyn ResourcePublicationNotifier>,
    ) -> Option<Self> {
        let current_music_id = current_music_id?;
        if file_size == 0 {
            return None;
        }
        let policy = db.complete_copy_sender().policy_for(None)?;
        let mut writer = Self::open(
            db,
            current_music_id,
            format_hint,
            file_size,
            expected_key,
            finalize_notifier,
            None,
        )?;
        writer.policy = Some(policy);
        Some(writer)
    }

    pub(crate) fn open(
        db: AppDb,
        current_music_id: MusicId,
        format_hint: Option<String>,
        file_size: u64,
        expected_key: Option<FileContentKey>,
        finalize_notifier: Arc<dyn ResourcePublicationNotifier>,
        version: Option<blake3::Hash>,
    ) -> Option<Self> {
        let tmp_dir = db.audio_cache_dir().join(".tmp");
        if let Err(error) = std::fs::create_dir_all(&tmp_dir) {
            debug!(%error, "CacheWriter: failed to create temporary directory");
            return None;
        }
        let (temp_file, coverage) = match version {
            Some(key) => {
                let file = db
                    .open_versioned_audio_part(key)
                    .inspect_err(|error| debug!(%error, "audio part unavailable"))
                    .ok()?;
                let written = partial::restore(&file, file_size)
                    .inspect_err(|error| warn!(%error, "audio cache progress unavailable, using source"))
                    .ok()?;
                (file, written)
            }
            None => (db.create_locked_audio_part(&tmp_dir).ok()?, Default::default()),
        };
        Some(Self {
            db,
            external: None,
            temp_file: Some(temp_file),
            policy: None,
            facts: Default::default(),
            verification: Default::default(),
            acquisition_id: None,
            current_music_id,
            format_hint,
            file_size,
            expected_offset: 0,
            sequential: coverage.is_empty(),
            coverage,
            resume: version.is_some(),
            dirty_bytes: 0,
            hasher: blake3::Hasher::new(),
            expected_key,
            finalize_notifier,
        })
    }

    /// Return whether the bytes are available in this acquisition.
    pub fn write_chunk(&mut self, file_offset: u64, data: &[u8]) -> bool {
        let Some(file) = self.temp_file.as_mut() else {
            return false;
        };
        if data.is_empty() {
            return true;
        }
        let Some(end) = file_offset.checked_add(data.len() as u64) else {
            self.abandon();
            return false;
        };
        if end > self.file_size {
            self.abandon();
            return false;
        }
        let first = self.coverage.is_empty();
        for gap in self.coverage.gaps(&(file_offset..end)) {
            let slice = &data[(gap.start - file_offset) as usize..(gap.end - file_offset) as usize];
            if let Err(error) = file
                .seek(SeekFrom::Start(gap.start))
                .and_then(|_| file.write_all(slice))
            {
                warn!(%error, "audio cache unavailable, continuing from origin");
                return false;
            }
            if self.sequential && self.expected_offset == gap.start {
                self.hasher.update(slice);
                self.expected_offset = gap.end;
            } else {
                self.sequential = false;
            }
            self.dirty_bytes += gap.end - gap.start;
        }
        self.coverage.insert(file_offset..end);
        if self.resume && (self.dirty_bytes >= 2 * 1024 * 1024 || first) {
            self.checkpoint();
        }
        true
    }

    pub(crate) fn restart_response(&mut self) {
        self.coverage.clear();
        self.dirty_bytes = 0;
        self.hasher.reset();
        self.sequential = true;
        self.expected_offset = 0;
    }

    pub(crate) fn checkpoint_sender(&self) -> Option<PublicationSender> {
        (self.resume && self.dirty_bytes != 0).then(|| self.db.complete_copy_sender().clone())
    }

    pub(crate) fn checkpoint(&mut self) {
        if self.resume
            && self.dirty_bytes != 0
            && let Some(file) = &mut self.temp_file
        {
            if let Err(error) = partial::checkpoint(file, self.file_size, &self.coverage) {
                warn!(%error, "audio cache progress unavailable");
                self.resume = false;
            }
            self.dirty_bytes = 0;
        }
    }

    pub(crate) fn written(&self) -> &rangemap::RangeSet<u64> {
        &self.coverage
    }

    pub(crate) fn invalidate(&mut self, range: std::ops::Range<u64>) {
        self.sequential = false;
        self.coverage.remove(range);
        self.dirty_bytes = 1;
        self.checkpoint();
    }

    pub fn is_complete(&self) -> bool {
        self.temp_file.is_some() && self.coverage.first() == Some(&(0..self.file_size))
    }

    pub(crate) fn open_read_handle(&self) -> std::io::Result<std::fs::File> {
        self.temp_file
            .as_ref()
            .ok_or_else(|| std::io::Error::other("audio acquisition file is unavailable"))?
            .as_file()
            .try_clone()
    }

    pub(crate) fn handoff_complete(slot: &mut Option<Self>) {
        if slot
            .as_ref()
            .is_some_and(|writer| writer.policy.is_some() && writer.is_complete())
        {
            if let Some(writer) = slot.take() {
                let sender = writer.db.complete_copy_sender().clone();
                sender.enqueue(writer);
            }
        }
    }

    pub fn abandon(&mut self) {
        // NamedTempFile owns cleanup of incomplete acquisition.
        self.temp_file.take();
    }

    fn preserve_temp(file: NamedTempFile) {
        if let Err(mut error) = file.keep() {
            // If a platform cannot mark it as persistent, never add an explicit
            // delete fallback. Retain the path on Drop as far as the OS permits.
            error.file.disable_cleanup(true);
            warn!(error = %error.error, "CacheWriter: could not mark complete temporary file as persistent");
        }
    }

    pub(crate) fn bind_external(&mut self, target: crate::external_source::http::ExternalReadTarget) {
        self.external = Some(target);
    }
    pub fn try_finalize(&mut self) -> Option<PathBuf> {
        if !self.is_complete() || self.policy.is_none() {
            return None;
        }
        match publication::persist_and_publish(self) {
            Ok(path) => path,
            Err(error) => {
                warn!(acquisition_id = ?self.acquisition_id, %error, "complete-copy publication retained for recovery");
                None
            }
        }
    }
}
