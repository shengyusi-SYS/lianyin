//! Local retention policy and resource lifecycle business facade.
use super::AppDb;
use anyhow::Result;
use lianyin_share::structs::{invoke::*, resource::ResourceObservation, settings::BackendSettings};
use std::path::Path;
impl AppDb {
    pub(crate) fn cleanup_incomplete_audio_parts(&self, protected: &[std::path::PathBuf]) -> Result<()> {
        self.sqlite.cleanup_incomplete_audio_parts(protected)
    }

    /// GStreamer creates its own temporary file beside this locked lease.
    pub(crate) fn create_relay_scratch(&self) -> Result<tempfile::NamedTempFile> {
        let directory = self.audio_cache_dir().join(".tmp");
        std::fs::create_dir_all(&directory)?;
        self.create_locked_audio_part(&directory)
    }

    pub(crate) fn create_locked_audio_part(&self, directory: &Path) -> Result<tempfile::NamedTempFile> {
        self.sqlite.create_locked_audio_part(directory)
    }

    pub(crate) fn open_versioned_audio_part(&self, key: blake3::Hash) -> Result<tempfile::NamedTempFile> {
        self.sqlite.open_versioned_audio_part(key)
    }

    pub(crate) fn prepare_completed_audio_for_publication(&self, file: &std::fs::File) -> Result<()> {
        self.sqlite.prepare_completed_audio_for_publication(file)
    }

    pub(crate) fn audio_cache_dir(&self) -> &Path {
        &self.sqlite.audio_cache_dir
    }
    pub fn set_audio_retention(
        &self,
        retention: lianyin_share::structs::settings::AudioRetention,
    ) -> Result<lianyin_share::structs::library::LibraryRetention> {
        self.update_audio_retention(|settings| settings.audio_retention = retention)
            .map(|(_, policy)| policy)
    }
    pub fn set_skip_lossy_upscales(&self, enabled: bool) -> Result<BackendSettings> {
        self.update_audio_retention(|settings| settings.skip_lossy_upscales = enabled)
            .map(|(settings, _)| settings)
    }
    fn update_audio_retention(
        &self,
        update: impl FnOnce(&mut BackendSettings),
    ) -> Result<(BackendSettings, lianyin_share::structs::library::LibraryRetention)> {
        self.complete_copy_sender().commit_settings(|| {
            self.json.update_backend_settings(|settings| {
                update(settings);
                Ok(())
            })
        })
    }
    pub(crate) fn audio_cache_page(&self, request: GetAudioCachePageInvoke) -> Result<GetAudioCachePageReturn> {
        self.sqlite.audio_cache_page(request)
    }

    pub(crate) fn verify_cached_audio(&self, file: &CachedAudioRef) -> Result<lianyin_share::structs::music::MusicId> {
        self.sqlite.verify_cached_audio(file)
    }

    pub fn audio_cache_stats(&self) -> Result<AudioCacheStats> {
        self.sqlite.audio_cache_stats()
    }
    pub fn main_library_audio_stats(&self) -> Result<AudioCacheStats> {
        self.sqlite.main_library_audio_stats()
    }
    pub fn clear_main_library_audio(&self) -> Result<ClearAudioCacheReturn> {
        self.sqlite.clear_main_library_audio()
    }
    pub fn clear_audio_cache(&self) -> Result<ClearAudioCacheReturn> {
        self.sqlite.clear_audio_cache()
    }
    pub(crate) fn discard_unregistered_promotion(
        &self,
        source: ResourceObservation,
        key: &lianyin_share::structs::resource::FileContentKey,
        target: &Path,
        version: lianyin_share::structs::resource::ResourceFileVersion,
    ) -> Result<bool> {
        self.sqlite.discard_unregistered_promotion(source, key, target, version)
    }

    pub(crate) fn retire_promoted_cache(
        &self,
        observation: ResourceObservation,
        key: &lianyin_share::structs::resource::FileContentKey,
        saved: &Path,
    ) -> Result<()> {
        self.sqlite.retire_promoted_cache(observation, key, saved)
    }

    pub fn delete_music_resource_file(
        &self,
        observation: ResourceObservation,
    ) -> Result<DeleteMusicResourceFileReturn> {
        self.sqlite.delete_music_resource_file(observation)
    }
    /// Complete one user cleanup action using bounded SQLite transactions.
    pub fn cleanup_catalog_all(&self, request: &CleanupCatalogInvoke) -> Result<CleanupCatalogReturn> {
        let mut total = CleanupCatalogReturn::default();
        loop {
            let batch = self.sqlite.cleanup_catalog_batch(request, false)?;
            total.deleted += batch.deleted;
            total.skipped = batch.skipped;
            if !batch.has_more {
                return Ok(total);
            }
        }
    }
    pub fn cleanup_catalog(&self, request: &CleanupCatalogInvoke) -> Result<CleanupCatalogReturn> {
        self.sqlite.cleanup_catalog(request)
    }
}
