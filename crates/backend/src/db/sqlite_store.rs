//! SQLite 数据存储
//!
//! 提供基于 SQLite 的持久化存储实现。
//!
//! ## 模块结构
//!
//! - `music` — Music CRUD + Loudness 操作
//! - `library` — Library CRUD + 内部辅助函数
//! - `music_list` — MusicList CRUD + 关联音乐操作
//! - `sync` — 表格管理、内容订阅者、待处理操作

mod catalog;
pub use catalog::rows::CatalogRange;
mod catalog_scope;
pub(super) mod external_source;
#[cfg(any(target_os = "ios", test))]
mod ios_paths;
mod library;
mod music;
mod music_list;
pub(super) use music_list::helpers::{sort_field_from_str, sort_field_to_str, sort_order_to_str};
mod query_guard;
mod queue_playback_state;
mod queue_sorted_baseline;
mod queue_working_order;
mod zone_queue;
mod zone_workspace;
pub(crate) use queue_working_order::QueueTracksSnapshot;
mod resource;
pub(crate) use resource::{
    AcquiredMusicResourceInput, ResourceHashTask, ResourceMetadataTask, ResourcePublicationCompensation,
};
mod search_index;
mod text_sort;

pub(crate) use music::MusicLyricsRow;
pub(crate) use music_list::SharedMusiclistRead;
pub use music_list::{FavoritedMusiclistSnapshotInput, GuardedFavoriteSnapshotPersist, MusiclistRevisionRecord};

#[cfg(test)]
mod library_remove_tests;
#[cfg(test)]
mod musiclist_cover_tests;
#[cfg(test)]
mod musiclist_export_tests;
#[cfg(test)]
mod playlist_import_tests;
#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod search_multilang_tests;
mod sync;
#[cfg(test)]
mod t45_scan_stats_tests;
#[cfg(test)]
mod windows_path_prefix_tests;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, ensure};
use iroh::PublicKey;
use rusqlite::{Connection, params};
use rusqlite_migration::{M, Migrations};
use tracing::info;

use std::path::Path;

#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    pub(super) position_updates: Arc<tokio::sync::Notify>,
    scan_path_guards: Arc<Mutex<super::ScanPathGuardIndex>>,
    pub(super) audio_cache_dir: std::path::PathBuf,
    /// 身份认证公钥，用于 P2P 端点身份验证（当前仅存储，后续对接 Iroh auth）
    #[allow(dead_code)]
    auth_public_key: PublicKey,
}

impl SqliteStore {
    // Registration and invalidation require the SQLite connection barrier first.
    fn scan_path_guard(&self, path: &str) -> super::ScanPathGuard {
        let mut index = self
            .scan_path_guards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = index.get(path).and_then(std::sync::Weak::upgrade) {
            return super::ScanPathGuard { state };
        }
        let state = Arc::new(super::ScanPathGuardState {
            path: path.to_owned(),
            valid: std::sync::atomic::AtomicBool::new(true),
            index: Arc::downgrade(&self.scan_path_guards),
        });
        index.insert(path.to_owned(), Arc::downgrade(&state));
        super::ScanPathGuard { state }
    }

    fn invalidate_scan_path(&self, path: &str) {
        let guard = {
            let mut index = self
                .scan_path_guards
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            index.remove(path)
        };
        // Release the index lock before a last strong reference can run Drop.
        if let Some(state) = guard.and_then(|guard| guard.upgrade()) {
            state.valid.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

// One migration sequence, including Rust hooks, for opening stores and historic fixtures.
fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(include_str!("../../migrations/001_init_v2.sql")),
        M::up(include_str!(
            "../../migrations/002_remote_music_localization_indexes.sql"
        )),
        M::up(include_str!("../../migrations/003_music_file_name.sql")),
        M::up_with_hook(
            include_str!("../../migrations/004_catalog_resources.sql"),
            resource::migration::migrate_legacy_resources,
        ),
        M::up(include_str!("../../migrations/005_remote_metadata_resolution.sql")),
        M::up_with_hook(
            include_str!("../../migrations/006_search_original_text.sql"),
            search_index::migrate,
        ),
        M::up(include_str!("../../migrations/007_metadata_maintenance.sql")),
        M::up(include_str!("../../migrations/008_catalog_subscription.sql")),
        M::up_with_hook(
            include_str!("../../migrations/009_catalog_identification.sql"),
            catalog::migrate,
        ),
        M::up(include_str!("../../migrations/010_external_sources.sql")),
        M::up(include_str!("../../migrations/011_resource_continuity.sql")),
        M::up(include_str!("../../migrations/012_resource_fact_lookup.sql")),
        M::up(include_str!("../../migrations/013_external_scope_lookup.sql")),
        M::up(include_str!("../../migrations/014_external_current_scope.sql")),
        M::up(include_str!("../../migrations/015_current_source_scope.sql")),
        M::up(include_str!("../../migrations/016_library_scan_policy.sql")),
        M::up(include_str!("../../migrations/017_resource_hash_eligibility.sql")),
        M::up(include_str!("../../migrations/018_external_library_tree.sql")),
        M::up(include_str!("../../migrations/019_zone_queue_sources.sql")),
        M::up(include_str!("../../migrations/020_zone_queue_entry_sources.sql")),
        M::up(include_str!("../../migrations/021_queue_audio_catalog_scope.sql")),
        M::up(include_str!("../../migrations/022_acquired_file_facts.sql")),
        M::up(include_str!("../../migrations/023_catalog_positions.sql")),
        M::up_with_hook(
            include_str!("../../migrations/024_list_selection.sql"),
            catalog::migrate_editions,
        ),
        M::up(include_str!("../../migrations/025_library_resource_policy.sql")),
        M::up(include_str!("../../migrations/026_playback_retention.sql")),
        M::up(include_str!("../../migrations/027_main_library_files.sql")),
        M::up(include_str!("../../migrations/028_catalog_scope_lookups.sql")),
        M::up(include_str!("../../migrations/029_catalog_reference_scope.sql")),
        M::up(include_str!("../../migrations/030_catalog_credit_repair.sql")),
    ])
}

impl SqliteStore {
    pub(super) fn set_profile_identity(&mut self, auth_public_key: PublicKey) {
        self.auth_public_key = auth_public_key;
    }

    pub fn new(db_path: &Path, auth_public_key: PublicKey) -> Result<Self> {
        let mut conn =
            Connection::open(db_path).with_context(|| format!("Failed to open SQLite at {}", db_path.display()))?;
        let recorded_user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .context("Failed to read SQLite user_version")?;

        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "cache_size", -8000)?; // 8MB
        conn.pragma_update(None, "temp_store", "MEMORY")?;

        #[cfg(not(target_os = "android"))]
        conn.pragma_update(None, "mmap_size", 268_435_456)?; // 256MB
        #[cfg(target_os = "android")]
        conn.pragma_update(None, "mmap_size", 67_108_864)?; // 64MB

        let migrations = migrations();
        if let Err(err) = migrations.to_latest(&mut conn) {
            if recorded_user_version >= 1 {
                return Err(err).context(format!(
                    "SQLite migration from version {recorded_user_version} failed; the migration was rolled back. Keep the database for diagnosis."
                ));
            }
            return Err(err).context("Failed to run SQLite migrations");
        }

        music::backfill_file_names(&mut conn).context("Failed to backfill SQLite music file names")?;

        if let Err(err) = music::backfill_text_sort_parts(&mut conn) {
            if recorded_user_version >= 1 {
                return Err(err).context(format!(
                    "SQLite text sort backfill from version {recorded_user_version} failed. Keep the database for diagnosis."
                ));
            }
            return Err(err).context("Failed to backfill SQLite text sort parts");
        }

        if let Err(err) = Self::assert_final_schema(&conn) {
            if recorded_user_version >= 1 {
                return Err(err).context(format!(
                    "SQLite schema validation from version {recorded_user_version} failed. Keep the database for diagnosis."
                ));
            }
            return Err(err).context("SQLite schema does not match the final baseline");
        }

        Self::initialize_metadata_work_relations(&conn)?;
        crate::local_read_limits::install_source_filter(&conn)?;
        info!(path = ?db_path, "SQLite initialized");

        Ok(Self {
            position_updates: catalog::positions::install_updates(&conn)?,
            conn: Arc::new(Mutex::new(conn)),
            scan_path_guards: Arc::default(),
            audio_cache_dir: db_path.parent().unwrap_or(Path::new(".")).join("audio-cache"),
            auth_public_key,
        })
    }

    /// 将当前 WAL 检查点到主库文件，用于应用关闭前持久化。
    ///
    /// 只在业务任务和 actor 已停止后调用；若仍有 writer 持有
    /// `busy` 连接，`TRUNCATE` 会返回非 0，调用方按错误处理。
    pub(crate) fn flush_wal(&self) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SqliteStore connection lock poisoned"))?;
        let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        ensure!(
            busy == 0,
            "SQLite WAL checkpoint returned busy={busy}; a writer may still be active"
        );
        Ok(())
    }

    /// 重装 `music_fts` 3 个同步 trigger。
    ///
    /// 仅供媒体扫描在 DROP trigger 批量写入结束后 / `scopeguard` 守卫异常恢复时使用；
    /// 生产代码路径的其它数据库访问应走 [`crate::db::AppDb`]。
    pub fn reinstall_fts_triggers(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute_batch(search_index::TRIGGERS_DDL)?;
        Ok(())
    }

    /// DROP `music_fts` 3 个同步 trigger。
    ///
    /// 仅供媒体扫描在批量写入前使用，避免每行 INSERT 都触发 FTS 重算；
    /// 生产代码路径的其它数据库访问应走 [`crate::db::AppDb`]。
    pub fn drop_fts_triggers(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS music_fts_ai;\n\
             DROP TRIGGER IF EXISTS music_fts_ad;\n\
             DROP TRIGGER IF EXISTS music_fts_au;",
        )?;
        Ok(())
    }

    /// 全量重建 `music_fts` 索引（媒体扫描结束时调用）。
    ///
    /// 仅供扫描管线与 bench 使用；生产代码路径的其它数据库访问应走 [`crate::db::AppDb`]。
    pub fn rebuild_fts_index(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute("INSERT INTO music_fts(music_fts) VALUES('rebuild')", [])?;
        Ok(())
    }

    fn assert_final_schema(conn: &Connection) -> Result<()> {
        for (table, column) in [
            ("music_resource_instance", "source_basis"),
            ("music_resource_instance", "continuity_pending"),
            ("music_resource_instance", "continuity_digest"),
            ("music_resource_instance", "previous_scope"),
            ("music_resource_instance", "previous_scope_revision"),
            ("music_resource_instance", "source_retired"),
            ("external_resource_instance", "source_basis"),
            ("external_resource_instance", "continuity_pending"),
            ("external_resource_instance", "continuity_digest"),
            ("external_resource_instance", "previous_scope"),
            ("external_resource_instance", "previous_scope_revision"),
            ("music_source_locator", "resource_facts"),
            ("music_source_locator", "resource_scope_updates"),
            ("music", "resource_revision"),
            ("catalog_position_member", "edition_id"),
        ] {
            ensure!(Self::table_has_column(conn, table, column)?, "missing {table}.{column}");
        }
        for view in [
            "catalog_music",
            "music_resource_scope",
            "catalog_reference",
            "catalog_unresolved",
        ] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'view' AND name = ?1)",
                [view],
                |row| row.get(0),
            )?;
            ensure!(exists, "missing view {view}");
        }
        for table in [
            "file_content_identity",
            "file_derivation",
            "acquired_file_source",
            "catalog_position_member",
            "catalog_position_local",
            "catalog_position_external",
            "catalog_position_remote",
            "catalog_position_library",
            "catalog_position_backfill",
            "catalog_credit_origin",
            "catalog_release_overlap",
            "music_resource_instance",
            "music_source_locator",
            "resource_fact_locator",
            "music_remote_alias",
            "music_identity_redirect",
        ] {
            ensure!(Self::table_exists(conn, table)?, "missing {table} table");
        }
        ensure!(
            Self::table_has_column(conn, "music_remote_alias", "resolved_remote_music_id")?,
            "missing music_remote_alias.resolved_remote_music_id"
        );
        ensure!(Self::table_exists(conn, "music")?, "missing music table");
        ensure!(
            Self::table_exists(conn, "music_metadata_maintenance")?,
            "missing music_metadata_maintenance table"
        );
        ensure!(
            Self::table_exists(conn, "catalog_library_member")?,
            "missing catalog membership table"
        );
        ensure!(
            Self::table_exists(conn, "music_metadata_decision")?,
            "missing metadata decision table"
        );
        for column in [
            "title_original",
            "artist_original",
            "album_original",
            "album_artist_original",
        ] {
            ensure!(Self::table_has_column(conn, "music", column)?, "missing music.{column}");
            ensure!(
                Self::table_has_column(conn, "music_fts", column)?,
                "missing music_fts.{column}"
            );
        }
        ensure!(
            Self::table_exists(conn, "artist_avatar")?,
            "missing artist_avatar table"
        );
        ensure!(Self::table_exists(conn, "music_lyrics")?, "missing music_lyrics table");
        ensure!(Self::table_exists(conn, "music_list")?, "missing music_list table");
        ensure!(
            Self::table_exists(conn, "musiclist_revision")?,
            "missing musiclist_revision table"
        );
        ensure!(Self::table_exists(conn, "list_music")?, "missing list_music table");
        ensure!(
            Self::table_exists(conn, "queue_working_order_meta")?,
            "missing queue_working_order_meta table"
        );
        ensure!(
            Self::table_exists(conn, "queue_working_order_entry")?,
            "missing queue_working_order_entry table"
        );
        ensure!(
            Self::table_exists(conn, "queue_sorted_baseline_meta")?,
            "missing queue_sorted_baseline_meta table"
        );
        ensure!(
            Self::table_exists(conn, "queue_sorted_baseline_entry")?,
            "missing queue_sorted_baseline_entry table"
        );
        ensure!(
            Self::table_exists(conn, "queue_playback_state")?,
            "missing queue_playback_state table"
        );

        for column in [
            "title_script_bucket",
            "title_script_local_key",
            "artist_script_bucket",
            "artist_script_local_key",
            "album_script_bucket",
            "album_script_local_key",
            "album_artist_script_bucket",
            "album_artist_script_local_key",
        ] {
            ensure!(Self::table_has_column(conn, "music", column)?, "missing music.{column}");
        }

        ensure!(
            Self::table_column_matches_contract(conn, "music", "file_name", "TEXT", true, "''")?,
            "music.file_name must be TEXT NOT NULL DEFAULT ''"
        );

        for column in ["description", "note"] {
            ensure!(
                Self::table_column_matches_contract(conn, "music_list", column, "TEXT", true, "''")?,
                "music_list.{column} must be TEXT NOT NULL DEFAULT ''"
            );
        }

        for column in ["is_visible", "baseline_revision"] {
            ensure!(
                Self::table_has_column(conn, "music_list", column)?,
                "missing music_list.{column}"
            );
        }

        ensure!(
            Self::table_has_column(conn, "artist_avatar", "avatar_cover_hash")?,
            "missing artist_avatar.avatar_cover_hash"
        );
        for column in [
            "music_id",
            "format",
            "source",
            "raw_text",
            "raw_size",
            "content_hash",
            "parse_status",
            "last_error",
            "sidecar_path",
            "sidecar_mtime_ms",
            "sidecar_size",
            "updated_at_ms",
        ] {
            ensure!(
                Self::table_has_column(conn, "music_lyrics", column)?,
                "missing music_lyrics.{column}"
            );
        }
        ensure!(
            Self::table_column_is_primary_key(conn, "music_lyrics", "music_id")?,
            "music_lyrics.music_id is not the primary key"
        );
        ensure!(
            Self::table_foreign_key_has_delete_action(conn, "music_lyrics", "music_id", "music", "id", "CASCADE")?,
            "music_lyrics.music_id does not cascade-delete with music.id"
        );

        ensure!(
            Self::table_has_column(conn, "list_music", "entry_id")?,
            "missing list_music.entry_id"
        );
        ensure!(
            Self::table_column_is_primary_key(conn, "list_music", "entry_id")?,
            "list_music.entry_id is not the primary key"
        );
        ensure!(
            !Self::table_has_column(conn, "list_music", "id")?,
            "legacy list_music.id column still exists"
        );
        ensure!(
            Self::table_foreign_key_has_delete_action(
                conn,
                "musiclist_revision",
                "musiclist_id",
                "music_list",
                "id",
                "CASCADE"
            )?,
            "musiclist_revision.musiclist_id does not cascade-delete with music_list.id"
        );

        for index in [
            "idx_resource_music",
            "idx_resource_legacy_music",
            "idx_resource_library",
            "idx_resource_content",
            "idx_resource_hash_work",
            "idx_source_locator_music",
            "idx_source_locator_content",
            "idx_music_remote_alias_music",
            "idx_music_redirect_effective",
            "idx_music_artist_avatar",
            "idx_music_album_key",
            "idx_music_lib_album_key",
            "idx_lm_list_entry",
            "idx_music_list_favorited_visible",
            "idx_qwo_entry_window",
            "idx_qwo_entry_id",
            "idx_qsb_entry_window",
            "idx_qsb_entry_id",
            "idx_qps_current_entry",
            "idx_qps_last_entry",
        ] {
            ensure!(Self::index_exists(conn, index)?, "missing index {index}");
        }

        Ok(())
    }

    fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
        let sql = format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1");
        let exists: i64 = conn.query_row(&sql, [column], |row| row.get(0))?;
        Ok(exists > 0)
    }

    fn table_column_matches_contract(
        conn: &Connection,
        table: &str,
        column: &str,
        expected_type: &str,
        notnull: bool,
        expected_default: &str,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT COUNT(*) FROM pragma_table_info('{table}') \
             WHERE name = ?1 AND type = ?2 AND \"notnull\" = ?3 AND dflt_value = ?4"
        );
        let notnull_value = if notnull { 1_i64 } else { 0_i64 };
        let exists: i64 = conn.query_row(
            &sql,
            params![column, expected_type, notnull_value, expected_default],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    fn table_column_is_primary_key(conn: &Connection, table: &str, column: &str) -> Result<bool> {
        let sql = format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1 AND pk = 1");
        let exists: i64 = conn.query_row(&sql, [column], |row| row.get(0))?;
        Ok(exists > 0)
    }

    fn table_foreign_key_has_delete_action(
        conn: &Connection,
        table: &str,
        from_column: &str,
        target_table: &str,
        target_column: &str,
        on_delete: &str,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT COUNT(*) FROM pragma_foreign_key_list('{table}') \
             WHERE \"from\" = ?1 AND \"table\" = ?2 AND \"to\" = ?3 AND on_delete = ?4"
        );
        let exists: i64 = conn.query_row(&sql, [from_column, target_table, target_column, on_delete], |row| {
            row.get(0)
        })?;
        Ok(exists > 0)
    }

    fn index_exists(conn: &Connection, index: &str) -> Result<bool> {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            [index],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }
}
