//! # Data 模块
//!
//! 提供数据库清理和封面缓存管理。
//!
//! ## 方法列表
//!
//! - [`Handler::get_db_stats`] - 获取数据库各分区的统计信息
//! - [`Handler::clear_db_table`] - 清除指定数据库分区的所有数据
//! - [`Handler::clear_cover_cache`] - 清除封面缓存（磁盘文件）

use anyhow::Result;
use lianyin_share::{
    covers_dir,
    structs::{
        emit::EmitSenderTrait,
        invoke::{
            CleanupCatalogInvoke, CleanupCatalogReturn, ClearAudioCacheReturn, ClearCoverCacheReturn,
            ClearDbTableInvoke, ClearDbTableReturn, DbStats, DbTableKind, FactoryResetInvoke, GetAudioCachePageInvoke,
            GetAudioCachePageReturn, GetDbStatsReturn, SaveToLibraryInvoke, SaveToLibraryReturn,
        },
    },
};
use tracing::{debug, info};

use super::Handler;

impl Handler {
    pub(super) async fn publish_retention_scope_changes(&self) -> Result<()> {
        self.emit_sender
            .catalog_scope_changed(lianyin_share::structs::emit::CatalogScopeChangedMsg {
                library_id: None,
                ..Default::default()
            })
            .await;
        Ok(())
    }
    #[tracing::instrument(skip_all)]
    pub async fn cleanup_catalog(&self, request: CleanupCatalogInvoke) -> Result<CleanupCatalogReturn> {
        let db = self.db.clone();
        let result = tokio::task::spawn_blocking(move || db.cleanup_catalog_all(&request)).await??;
        self.publish_retention_scope_changes().await?;
        Ok(result)
    }

    /// 获取数据库各分区的统计信息
    pub async fn get_db_stats(&self) -> Result<GetDbStatsReturn> {
        debug!("Received get_db_stats request");

        let db = &self.db;

        let music_count = db.table_count("music")? as u64;
        let library_count = db.table_count("library")? as u64;
        let music_list_count = db.table_count("music_list")? as u64;
        let device_config_count = db.get_all_device_configs()?.len() as u64;
        let zone_config_count = db.get_all_zone_configs()?.len() as u64;
        let loudness_count = db.table_count("loudness")? as u64;

        // All three sizes may require walking the filesystem.
        let cache_db = db.clone();
        let (cover_cache_size_bytes, audio_cache, main_library_audio) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((
                    Self::calc_cover_cache_size(),
                    cache_db.audio_cache_stats()?,
                    cache_db.main_library_audio_stats()?,
                ))
            })
            .await??;

        let settings = db.get_backend_settings()?;
        Ok(DbStats {
            music_count,
            library_count,
            music_list_count,
            device_config_count,
            zone_config_count,
            loudness_count,
            cover_cache_size_bytes,
            audio_cache,
            main_library_audio,
            audio_retention: settings.audio_retention,
            main_shared: db.find_default_library()?.is_some_and(|library| library.private.shared),
            skip_lossy_upscales: settings.skip_lossy_upscales,
            automatic_auxiliary_fetch: settings.automatic_auxiliary_fetch,
            retain_referenced_covers: settings.retain_referenced_covers,
            catalog_update_policy: settings.catalog_update_policy,
            cleanup_libraries: db
                .get_list_library(None, &lianyin_share::structs::invoke::ParentFilter::Any)?
                .into_iter()
                .filter(|library| library.private.source.is_none() && library.private.external.is_none())
                .map(|library| library.meta)
                .collect(),
        })
    }

    /// 清除指定数据库分区的所有数据
    pub async fn clear_db_table(&self, params: ClearDbTableInvoke) -> Result<ClearDbTableReturn> {
        let count = match params.table_kind {
            DbTableKind::Library => self.db.clear_table("library")?,
            DbTableKind::MusicList => self.db.clear_table("music_list")?,
            DbTableKind::Loudness => self.db.clear_table("loudness")?,
            DbTableKind::DeviceConfig => self.db.clear_all_device_configs()?,
            DbTableKind::ZoneConfig => self.db.clear_all_zone_configs()?,
        };

        debug!(count, table_kind = ?params.table_kind, "Cleared entries");
        Ok(count as u64)
    }

    /// 清除封面缓存（磁盘文件，含子目录）
    pub async fn clear_cover_cache(&self) -> Result<ClearCoverCacheReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.clear_unreferenced_covers()).await?
    }

    /// 计算封面缓存目录总大小（字节），含子目录
    fn calc_cover_cache_size() -> u64 {
        let covers_path = covers_dir();
        if !covers_path.exists() {
            return 0;
        }
        let mut total: u64 = 0;
        for entry in walkdir::WalkDir::new(&covers_path).min_depth(1) {
            if let Ok(e) = entry {
                if e.file_type().is_file() {
                    if let Ok(metadata) = e.metadata() {
                        total += metadata.len();
                    }
                }
            }
        }
        total
    }

    /// 清理实际 Cache 与应用所有的临时文件；保留长期音频及目录引用。
    pub async fn clear_audio_cache(&self) -> Result<ClearAudioCacheReturn> {
        let db = self.db.clone();
        let result = tokio::task::spawn_blocking(move || db.clear_audio_cache()).await??;
        self.publish_retention_scope_changes().await?;
        Ok(result)
    }

    pub async fn get_audio_cache_page(&self, request: GetAudioCachePageInvoke) -> Result<GetAudioCachePageReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.audio_cache_page(request)).await?
    }

    pub async fn save_to_library(&self, request: SaveToLibraryInvoke) -> Result<SaveToLibraryReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || crate::resource_publication::save_to_library(&db, request)).await?
    }

    pub async fn clear_main_library_audio(&self) -> Result<ClearAudioCacheReturn> {
        let db = self.db.clone();
        let result = tokio::task::spawn_blocking(move || db.clear_main_library_audio()).await??;
        self.publish_retention_scope_changes().await?;
        Ok(result)
    }

    /// Persist the reset selection before signalling the process host to exit.
    pub async fn factory_reset(&self, params: FactoryResetInvoke) -> Result<()> {
        self.db.request_factory_reset(params.mode)?;
        self.shutdown_requested.cancel();
        info!("Factory reset requested");
        Ok(())
    }
}
