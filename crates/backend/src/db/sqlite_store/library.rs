//! Library 相关数据库操作（新 schema：结构化列，无 data JSON）

mod scan_policy;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
};

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use tracing::info;

use lianyin_share::structs::{
    external_source::{ExternalLibrarySummary, ExternalSourceKind},
    invoke::{GetLibraryPageInvoke, GetLibraryPageReturn, LibraryCursor, ParentFilter},
    library::{
        Library, LibraryId, LibraryMeta, LibraryPrivate, LibraryScanPolicy, LibraryScanPolicyError, LibraryStats,
    },
    music::MusicId,
    sharing::{ContentSource, SharedContentMode},
};

use super::SqliteStore;
use super::music::get_root_scrape_counts;
use crate::db::{
    LibrarySubscribeError, RemoveLibraryCommit, RemoveLibraryStoreOutcome, RemovedLibraryPublication,
    RemovedLibrarySubscription, RootScrapeStatsSnapshot,
};

/// 从 Row 构建 Library（结构化列直读）
fn find_subscribed_library_in_conn(conn: &Connection, endpoint_id: &str, origin_id: &str) -> Result<Option<Library>> {
    conn.prepare_cached("SELECT * FROM catalog_library_summary WHERE json_extract(source,'$.mode')='Favorited' AND json_extract(source,'$.origin_endpoint_id')=?1 AND json_extract(source,'$.origin_id')=?2 ORDER BY id LIMIT 1")?
        .query_row(params![endpoint_id, origin_id], row_to_library)
        .optional()
        .map_err(Into::into)
}

fn row_to_library(row: &Row) -> rusqlite::Result<Library> {
    let source_json: Option<String> = row.get("source")?;
    let source: Option<ContentSource> = source_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(Library {
        meta: LibraryMeta {
            id: row.get("id")?,
            path: row.get("path")?,
            name: row.get("name")?,
            cover_hash: row.get("cover_hash")?,
        },
        stats: LibraryStats {
            music_count: row.get::<_, i64>("music_count")? as u64,
            children_count: row.get::<_, i64>("children_count")? as u64,
            total_size: row.get::<_, i64>("total_size")? as u64,
        },
        private: LibraryPrivate {
            scan_policy: Default::default(),
            external: None,
            enabled: row.get("enabled")?,
            shared: row.get("shared")?,
            is_scanning: row.get("is_scanning")?,
            scrape_ready: row.get("scrape_ready")?,
            last_scanned: row.get::<_, Option<i64>>("last_scanned")?.map(|v| v as u64),
            source,
            is_default: row.get("is_default")?,
        },
        parent_id: row.get("parent_id")?,
    })
}

/// Walk only the requested branch. A missing non-root directory hides its
/// subtree, and sharing is inherited from any ancestor on the path to a root.
fn current_library_filter(shared_only: bool) -> String {
    let shared = if shared_only { " AND shared" } else { "" };
    format!(
        " AND EXISTS (
            WITH RECURSIVE lineage(id,parent_id,shared) AS (
                SELECT candidate.id,candidate.parent_id,candidate.shared
                UNION
                SELECT parent.id,parent.parent_id,parent.shared OR child.shared FROM lineage child
                JOIN library parent ON parent.id=child.parent_id
                LEFT JOIN external_library_directory directory ON directory.library_id=child.id
                WHERE COALESCE(directory.observation,'unknown')<>'missing'
            )
            SELECT 1 FROM lineage WHERE parent_id IS NULL{shared}
        )"
    )
}

fn library_read_source(current: bool, has_ids: bool, parent_filter: &ParentFilter) -> (&'static str, String) {
    if !current || (!has_ids && matches!(parent_filter, ParentFilter::Root)) {
        return ("catalog_library_summary", String::new());
    }
    if !has_ids && matches!(parent_filter, ParentFilter::Any) {
        return ("catalog_current_library", String::new());
    }
    ("catalog_library_summary", current_library_filter(false))
}

/// Library 写入参数（INSERT ... ON CONFLICT DO UPDATE，避免触发外键级联）
fn upsert_library_row(conn: &Connection, library: &Library) -> Result<()> {
    let source_json = library
        .private
        .source
        .as_ref()
        .map(|s| serde_json::to_string(s))
        .transpose()?;

    conn.execute(
        "INSERT INTO library \
         (id, path, name, cover_hash, parent_id, children_count, total_size, \
          enabled, shared, is_scanning, scrape_ready, last_scanned, source, is_default, network_mount) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
         ON CONFLICT(id) DO UPDATE SET \
          path = excluded.path, \
          name = excluded.name, \
          cover_hash = excluded.cover_hash, \
          parent_id = excluded.parent_id, \
          children_count = excluded.children_count, \
          total_size = excluded.total_size, \
          enabled = excluded.enabled, \
          shared = excluded.shared, \
          is_scanning = excluded.is_scanning, \
          scrape_ready = excluded.scrape_ready, \
          last_scanned = excluded.last_scanned, \
          source = excluded.source, \
          is_default = excluded.is_default",
        params![
            &library.meta.id,
            &library.meta.path,
            &library.meta.name,
            &library.meta.cover_hash,
            &library.parent_id,
            library.stats.children_count as i64,
            library.stats.total_size as i64,
            library.private.enabled,
            library.private.shared,
            library.private.is_scanning,
            library.private.scrape_ready,
            library.private.last_scanned.map(|v| v as i64),
            &source_json,
            library.private.is_default,
            library.parent_id.is_none()
                && !library.private.is_default
                && library.private.source.is_none()
                && library.private.external.is_none()
                && library.private.scan_policy.network_mount,
        ],
    )?;
    Ok(())
}

impl SqliteStore {
    /// Attach management-only settings in one read, including repeated requested IDs.
    pub(crate) fn attach_library_settings(&self, libraries: &mut [Library]) -> Result<HashMap<String, String>> {
        let mut roots = HashMap::new();
        if libraries.is_empty() {
            return Ok(roots);
        }
        let ids: Vec<_> = libraries.iter().map(|library| &library.meta.id).collect();
        let conn = self.query_connection("library_settings")?;
        let mut stmt = conn.prepare_cached(
            "SELECT wanted.value,p.root_library_id,p.basic_mode,p.auto_watch,p.is_local,e.library_id,e.kind,e.auto_update,p.network_mount
             FROM json_each(?1) wanted
             LEFT JOIN library_file_root d ON d.library_id=wanted.value
             LEFT JOIN library_root_policy p ON p.root_library_id=d.root_library_id
             LEFT JOIN external_source_root e ON e.library_id=p.root_library_id",
        )?;
        let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
        let mut settings = HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let root = row
                .get::<_, Option<String>>(1)?
                .ok_or(LibraryScanPolicyError::NotFound)?;
            roots.insert(id.clone(), root);
            let policy = LibraryScanPolicy {
                retention: Default::default(),
                network_mount: row.get(8)?,
                basic_mode: row.get(2)?,
                auto_watch: row.get(3)?,
                watch_supported: row.get::<_, bool>(4)? && scan_policy::watching_available(),
            };
            let external = if row.get::<_, Option<String>>(5)?.is_some() {
                Some(ExternalLibrarySummary {
                    kind: if row.get::<_, String>(6)? == "navidrome" {
                        ExternalSourceKind::Navidrome
                    } else {
                        ExternalSourceKind::WebDav
                    },
                    auto_update: row.get(7)?,
                    source_id: None,
                })
            } else {
                None
            };
            settings.insert(id, (policy, external));
        }
        for library in libraries {
            if let Some((policy, external)) = settings.get(&library.meta.id) {
                library.private.scan_policy = policy.clone();
                library.private.external = external.clone();
            }
        }
        Ok(roots)
    }

    pub fn get_list_library(&self, ids: Option<Vec<LibraryId>>, parent_filter: &ParentFilter) -> Result<Vec<Library>> {
        self.list_library_rows(ids, parent_filter, false)
    }

    pub(crate) fn is_current_library_shared(&self, id: &str) -> Result<bool> {
        let conn = self.query_connection("is_current_library_shared")?;
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM library candidate WHERE candidate.id=?1{})",
            current_library_filter(true)
        );
        Ok(conn.prepare_cached(&sql)?.query_row([id], |row| row.get(0))?)
    }

    pub(crate) fn get_current_list_library(
        &self,
        ids: Option<Vec<LibraryId>>,
        parent_filter: &ParentFilter,
    ) -> Result<Vec<Library>> {
        self.list_library_rows(ids, parent_filter, true)
    }

    fn list_library_rows(
        &self,
        ids: Option<Vec<LibraryId>>,
        parent_filter: &ParentFilter,
        current: bool,
    ) -> Result<Vec<Library>> {
        let (relation, visibility) = library_read_source(current, ids.is_some(), parent_filter);
        let conn = self.query_connection("list_library_rows")?;

        match ids {
            Some(ids) => {
                // 按 ID 精确查找（忽略 parent_filter）
                let mut result = Vec::with_capacity(ids.len());
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT * FROM {relation} AS candidate WHERE id = ?{visibility}"
                ))?;
                for id in &ids {
                    if let Some(lib) = stmt.query_row(params![id], row_to_library).optional()? {
                        result.push(lib);
                    }
                }
                Ok(result)
            }
            None => match parent_filter {
                ParentFilter::Any => {
                    let mut stmt = conn.prepare_cached(&format!("SELECT * FROM {relation}"))?;
                    let libraries = stmt
                        .query_map([], row_to_library)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(libraries)
                }
                ParentFilter::Root => {
                    let mut stmt = conn.prepare_cached(&format!("SELECT * FROM {relation} WHERE parent_id IS NULL"))?;
                    let libraries = stmt
                        .query_map([], row_to_library)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(libraries)
                }
                ParentFilter::ChildOf(pid) => {
                    let mut stmt = conn.prepare_cached(&format!(
                        "SELECT * FROM {relation} AS candidate WHERE parent_id = ?{visibility}"
                    ))?;
                    let libraries = stmt
                        .query_map(params![pid], row_to_library)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(libraries)
                }
            },
        }
    }

    pub(crate) fn get_library_page(&self, query: &GetLibraryPageInvoke, current: bool) -> Result<GetLibraryPageReturn> {
        anyhow::ensure!(
            (1..=2000).contains(&query.limit),
            "library page limit must be between 1 and 2000"
        );
        let (relation, visibility) = library_read_source(current, query.ids.is_some(), &query.parent_filter);
        let mut values = Vec::<rusqlite::types::Value>::new();
        let mut predicate = if let Some(ids) = &query.ids {
            values.push(serde_json::to_string(ids)?.into());
            "id IN (SELECT value FROM json_each(?1))".to_owned()
        } else {
            match &query.parent_filter {
                ParentFilter::Any => "1=1".to_owned(),
                ParentFilter::Root => "parent_id IS NULL".to_owned(),
                ParentFilter::ChildOf(id) => {
                    values.push(id.clone().into());
                    "parent_id=?1".to_owned()
                }
            }
        };
        if let Some(cursor) = &query.cursor {
            let name_parameter = values.len() + 1;
            let id_parameter = name_parameter + 1;
            predicate.push_str(&format!(
                " AND (name>?{name_parameter} OR (name=?{name_parameter} AND id>?{id_parameter}))"
            ));
            values.push(cursor.name.clone().into());
            values.push(cursor.id.clone().into());
        }
        predicate.push_str(&visibility);
        let limit_parameter = values.len() + 1;
        values.push((i64::from(query.limit) + 1).into());
        let conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let mut items = conn
            .prepare_cached(&format!(
                "SELECT * FROM {relation} AS candidate WHERE {predicate} ORDER BY name,id LIMIT ?{limit_parameter}"
            ))?
            .query_map(rusqlite::params_from_iter(values), row_to_library)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = items.len() > query.limit as usize;
        items.truncate(query.limit as usize);
        let next_cursor = has_more.then(|| items.last()).flatten().map(|library| LibraryCursor {
            name: library.meta.name.clone(),
            id: library.meta.id.clone(),
        });
        Ok(GetLibraryPageReturn {
            items,
            has_more,
            next_cursor,
        })
    }

    /// Return whether the committed change affects root membership or the save target.
    pub fn update_library<F>(&self, library_id: LibraryId, cb: F) -> Result<(Library, bool)>
    where
        F: Fn(Library) -> Result<Library>,
    {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        // Read existing library
        let existing: Option<Library> = tx
            .prepare_cached("SELECT * FROM catalog_library_summary WHERE id = ?")?
            .query_row(params![&library_id], row_to_library)
            .optional()?;

        let (old_parent_id, old_path) = existing
            .as_ref()
            .map(|lib| (lib.parent_id.clone(), lib.meta.path.clone()))
            .unwrap_or_default();

        let was_root = existing.as_ref().is_some_and(|lib| lib.parent_id.is_none());
        let was_main = existing.as_ref().is_some_and(|lib| lib.private.is_default);
        let old_library = existing.unwrap_or_else(|| Library::empty(library_id.clone()));

        let new_library = cb(old_library)?;
        if new_library.private.is_default
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_library_scope WHERE library_id=?1)",
                [&library_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(anyhow!("external source cannot be a filesystem write target"));
        }
        let external = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_library_scope WHERE library_id=?1)",
            [&library_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !external && !new_library.check() {
            return Err(anyhow!("Library check failed: {:#?}", new_library));
        }

        let new_library_id = new_library.meta.id.clone();
        let new_path = new_library.meta.path.clone();
        let new_parent_id = new_library.parent_id.clone();

        // Save library row
        upsert_library_row(&tx, &new_library)?;

        // Handle parent changes → update children_count
        match (&old_parent_id, &new_parent_id) {
            (None, None) => {}
            (None, Some(pid)) => {
                Self::update_children_count(&tx, pid, 1)?;
            }
            (Some(old_pid), None) => {
                Self::update_children_count(&tx, old_pid, -1)?;
            }
            (Some(old_pid), Some(new_pid)) => {
                if old_pid != new_pid {
                    Self::update_children_count(&tx, old_pid, -1)?;
                    Self::update_children_count(&tx, new_pid, 1)?;
                }
            }
        }

        // Handle path change → reassign music via library_id 列
        if old_path != new_path {
            info!(old_path, new_path, "Library path changed");

            // Unassign music under old path that no longer matches new path
            if !old_path.is_empty() {
                let escaped = old_path.replace('%', "\\%").replace('_', "\\_");
                let pattern = format!("{}%", escaped);
                tx.execute(
                    "UPDATE music SET library_id = NULL \
                     WHERE local_path LIKE ?1 ESCAPE '\\' \
                     AND library_id = ?2 \
                     AND local_path NOT LIKE ?3 ESCAPE '\\'",
                    params![
                        &pattern,
                        &new_library_id,
                        &format!("{}%", new_path.replace('%', "\\%").replace('_', "\\_")),
                    ],
                )?;
            }

            // Assign music under new path to this library
            if !new_path.is_empty() {
                let escaped = new_path.replace('%', "\\%").replace('_', "\\_");
                let pattern = format!("{}%", escaped);
                tx.execute(
                    "UPDATE music SET library_id = ?1 \
                     WHERE local_path LIKE ?2 ESCAPE '\\' \
                     AND (library_id IS NULL OR library_id != ?1)",
                    params![&new_library_id, &pattern],
                )?;
            }
        }

        // Refresh total_size from music table
        Self::refresh_library_total_size(&tx, &new_library_id)?;

        // Re-read final library state
        let final_library: Library = tx
            .prepare_cached("SELECT * FROM catalog_library_summary WHERE id = ?")?
            .query_row(params![&new_library_id], row_to_library)?;

        tx.commit()?;
        let refresh_retention =
            was_root != final_library.parent_id.is_none() || was_main || final_library.private.is_default;
        Ok((final_library, refresh_retention))
    }

    pub(crate) fn set_observed_library_cover(&self, library_id: &str, cover_hash: &str) -> Result<bool> {
        let conn = self.query_connection("set_observed_library_cover")?;
        Ok(conn.execute(
            "UPDATE library SET cover_hash = ?2 WHERE id = ?1 AND cover_hash IS NOT ?2",
            params![library_id, cover_hash],
        )? > 0)
    }

    pub fn find_library_by_path(&self, path: &Path) -> Result<Option<Library>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let path_str = lianyin_share::normalize_path(path);

        conn.prepare_cached("SELECT * FROM catalog_library_summary WHERE path = ?")?
            .query_row(params![path_str], row_to_library)
            .optional()
            .map_err(Into::into)
    }

    /// 查找主库（is_default = true）
    pub fn find_default_library(&self) -> Result<Option<Library>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.prepare_cached(
            "SELECT * FROM catalog_library_summary WHERE is_default = 1 AND id NOT IN (SELECT library_id FROM external_library_scope)",
        )?
        .query_row([], row_to_library)
        .optional()
        .map_err(Into::into)
    }

    /// 创建库（INSERT ... ON CONFLICT DO UPDATE）
    pub fn create_library(&self, library: &Library) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        upsert_library_row(&conn, library)?;
        Ok(())
    }

    pub(crate) fn find_subscribed_library(&self, endpoint_id: &str, origin_id: &str) -> Result<Option<Library>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        find_subscribed_library_in_conn(&conn, endpoint_id, origin_id)
    }

    pub(crate) fn create_or_get_subscribed_library(&self, library: &Library) -> Result<(Library, bool)> {
        let source = library
            .private
            .source
            .as_ref()
            .ok_or_else(|| anyhow!("subscription source missing"))?;
        anyhow::ensure!(
            source.mode == SharedContentMode::Favorited && library.check(),
            "invalid subscription library"
        );
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = find_subscribed_library_in_conn(&tx, &source.origin_endpoint_id, &source.origin_id)? {
            tx.commit()?;
            return Ok((existing, false));
        }
        upsert_library_row(&tx, library)?;
        tx.commit()?;
        Ok((library.clone(), true))
    }

    #[cfg(test)]
    pub(crate) fn delete_library(&self, library_id: LibraryId) -> Result<RemoveLibraryCommit> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .prepare_cached("SELECT * FROM catalog_library_summary WHERE id=?1")?
            .query_row([&library_id], row_to_library)
            .optional()?;
        let commit = if let Some(library) = existing {
            Self::delete_library_rows_in_tx(&tx, &library_id, library.parent_id.as_deref())?
        } else {
            RemoveLibraryCommit::default()
        };
        tx.commit()?;
        Ok(commit)
    }

    #[cfg(test)]
    pub(crate) fn delete_library_tree(&self, library_id: &str) -> Result<RemoveLibraryCommit> {
        self.delete_library(library_id.to_string())
    }

    /// Only changed libraries and their registered ancestors can receive a batch hint.
    pub(crate) fn library_change_subscribers(
        &self,
        changed: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<String>>> {
        let conn = self.query_connection("library_change_subscribers")?;
        let mut result = BTreeMap::<String, Vec<String>>::new();
        let mut statement = conn.prepare_cached(
            "WITH RECURSIVE affected(id) AS (
                SELECT value FROM json_each(?1)
                UNION SELECT library.parent_id FROM library JOIN affected ON library.id=affected.id
                WHERE library.parent_id IS NOT NULL
            ) SELECT content_id,subscriber_endpoint_id FROM content_subscribers
            WHERE content_type='library' AND content_id IN (SELECT id FROM affected)
            ORDER BY content_id,subscriber_endpoint_id",
        )?;
        let mut rows = statement.query([serde_json::to_string(changed)?])?;
        while let Some(row) = rows.next()? {
            result.entry(row.get(0)?).or_default().push(row.get(1)?);
        }
        Ok(result)
    }

    pub(crate) fn subscribe_shared_library_tx(
        &self,
        library_id: &str,
        subscriber_endpoint_id: &str,
    ) -> std::result::Result<(), LibrarySubscribeError> {
        let apply = || -> Result<bool> {
            let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let libraries = tx
                .prepare_cached("SELECT * FROM catalog_library_summary")?
                .query_map([], row_to_library)?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(|library| (library.meta.id.clone(), library))
                .collect();
            if !lianyin_share::structs::library::library_is_inside_public_shared_scope(&libraries, Some(library_id)) {
                return Ok(false);
            }
            tx.execute("INSERT OR IGNORE INTO content_subscribers(content_type,content_id,subscriber_endpoint_id,subscribed_at) VALUES ('library',?1,?2,?3)", params![library_id, subscriber_endpoint_id, chrono::Utc::now().timestamp()])?;
            tx.commit()?;
            Ok(true)
        };
        match apply() {
            Ok(true) => Ok(()),
            Ok(false) => Err(LibrarySubscribeError::NotSubscribable),
            Err(error) => Err(LibrarySubscribeError::Storage(error.to_string())),
        }
    }

    pub(crate) fn remove_library_subtree_tx(&self, library_id: &str) -> Result<RemoveLibraryStoreOutcome> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let target: Option<(Option<String>, String, bool)> = tx
            .prepare_cached(
                "WITH RECURSIVE ancestors(id, parent_id, is_scanning) AS (\
                   SELECT id, parent_id, is_scanning FROM library WHERE id = ?1 \
                   UNION ALL \
                   SELECT parent.id, parent.parent_id, parent.is_scanning \
                   FROM library parent JOIN ancestors child ON child.parent_id = parent.id\
                 ) \
                 SELECT (SELECT parent_id FROM library WHERE id = ?1), id, is_scanning \
                 FROM ancestors WHERE parent_id IS NULL LIMIT 1",
            )?
            .query_row(params![library_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        let Some((external_parent_id, root_id, root_is_scanning)) = target else {
            tx.commit()?;
            return Ok(RemoveLibraryStoreOutcome::NotFound);
        };
        if external_parent_id.is_some()
            && (root_is_scanning || get_root_scrape_counts(&tx, &root_id)?.unfinished_count > 0)
        {
            tx.commit()?;
            return Ok(RemoveLibraryStoreOutcome::RootBusy);
        }

        let commit = Self::delete_library_rows_in_tx(&tx, library_id, external_parent_id.as_deref())?;
        tx.commit()?;
        Ok(RemoveLibraryStoreOutcome::Removed(commit))
    }

    fn delete_library_rows_in_tx(
        conn: &Connection,
        library_id: &str,
        external_parent_id: Option<&str>,
    ) -> Result<RemoveLibraryCommit> {
        // Capture every deleted ID and upstream subscription before removal.
        // Downstream notifications cover only libraries with subscribers.
        let mut deleted_library_ids = Vec::new();
        let mut upstream_subscriptions = BTreeSet::new();
        {
            let mut stmt = conn.prepare_cached("WITH RECURSIVE descendants(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL SELECT child.id FROM library child JOIN descendants ON child.parent_id=descendants.id) SELECT id,source FROM library WHERE id IN (SELECT id FROM descendants) ORDER BY id")?;
            for row in stmt.query_map([library_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })? {
                let (id, source) = row?;
                deleted_library_ids.push(id);
                if let Some(source) = source {
                    let source: ContentSource = serde_json::from_str(&source)?;
                    if source.mode == SharedContentMode::Favorited {
                        upstream_subscriptions.insert((source.origin_endpoint_id, source.origin_id));
                    }
                }
            }
        }
        let mut recipients: BTreeMap<String, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = conn.prepare_cached("WITH RECURSIVE descendants(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL SELECT child.id FROM library child JOIN descendants ON child.parent_id=descendants.id) SELECT content_id,subscriber_endpoint_id FROM content_subscribers WHERE content_type='library' AND content_id IN (SELECT id FROM descendants) ORDER BY content_id,subscriber_endpoint_id")?;
            for row in stmt.query_map([library_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (id, endpoint) = row?;
                recipients.entry(id).or_default().push(endpoint);
            }
        }
        conn.execute("WITH RECURSIVE descendants(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL SELECT child.id FROM library child JOIN descendants ON child.parent_id=descendants.id) DELETE FROM content_subscribers WHERE content_type='library' AND content_id IN (SELECT id FROM descendants)", [library_id])?;
        // Removing the managed source is an explicit exit, unlike a missing/offline observation.
        // Keep the physical position and old key for a future explicit readmission.
        conn.execute("WITH RECURSIVE descendants(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL SELECT child.id FROM library child JOIN descendants ON child.parent_id=descendants.id) UPDATE music_resource_instance SET source_retired=1,availability='unavailable',observation_revision=observation_revision+1,hash_state=CASE WHEN hash_state='in_progress' THEN 'pending' ELSE hash_state END WHERE library_id IN (SELECT id FROM descendants)",[library_id])?;
        Self::retire_library_metadata_claims(conn, &deleted_library_ids)?;
        conn.execute(
            "WITH RECURSIVE descendants(id) AS (\
               SELECT id FROM library WHERE id = ?1 \
               UNION ALL SELECT child.id FROM library child JOIN descendants ON child.parent_id = descendants.id\
             ) DELETE FROM library WHERE id IN (SELECT id FROM descendants)",
            params![library_id],
        )?;
        if let Some(parent_id) = external_parent_id {
            Self::update_children_count(conn, parent_id, -1)?;
        }
        Ok(RemoveLibraryCommit {
            deleted_library_ids,
            upstream_subscriptions: upstream_subscriptions
                .into_iter()
                .map(|(endpoint_id, library_id)| RemovedLibrarySubscription {
                    endpoint_id,
                    library_id,
                })
                .collect(),
            subscriber_notifications: recipients
                .into_iter()
                .map(|(library_id, subscriber_endpoint_ids)| RemovedLibraryPublication {
                    library_id,
                    subscriber_endpoint_ids,
                })
                .collect(),
        })
    }

    // ========== Internal helpers ==========

    /// Reconcile derived resource membership and physical byte totals at the scan boundary.
    pub(in super::super) fn refresh_library_total_size(conn: &Connection, library_id: &str) -> Result<()> {
        super::resource::recompute_library_stats(conn, library_id)
    }

    fn update_children_count(conn: &Connection, parent_id: &str, delta: i64) -> Result<()> {
        conn.execute(
            "UPDATE library SET children_count = MAX(0, children_count + ?1) WHERE id = ?2",
            params![delta, parent_id],
        )?;
        Ok(())
    }

    /// Get children library IDs for a given library
    pub fn get_children_ids(&self, library_id: &str) -> Result<Vec<LibraryId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached("SELECT id FROM library WHERE parent_id = ?")?;
        let ids = stmt
            .query_map(params![library_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    /// Catalog membership includes independently adopted metadata and resources.
    pub fn get_library_music_ids(&self, library_id: &str) -> Result<Vec<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached("SELECT DISTINCT COALESCE(route.effective_id, scope.music_id) FROM catalog_library_scope scope LEFT JOIN music_identity_redirect route ON route.previous_id = scope.music_id WHERE scope.library_id = ?1 ORDER BY 1")?;
        let ids = stmt
            .query_map(params![library_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    /// 递归获取库及所有子库的音乐 ID
    pub fn get_library_music_ids_recursive(&self, library_id: &str) -> Result<Vec<MusicId>> {
        let mut music_ids = self.get_library_music_ids(library_id)?;
        let mut child_ids = self.get_children_ids(library_id)?;
        while !child_ids.is_empty() {
            let mut next_child_ids = Vec::new();
            for cid in &child_ids {
                music_ids.extend(self.get_library_music_ids(cid)?);
                next_child_ids.extend(self.get_children_ids(cid)?);
            }
            child_ids = next_child_ids;
        }
        music_ids.sort();
        music_ids.dedup();
        Ok(music_ids)
    }

    pub fn get_root_scrape_stats(&self, root_library_id: &str) -> Result<RootScrapeStatsSnapshot> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let counts = get_root_scrape_counts(&conn, root_library_id)?;

        Ok(RootScrapeStatsSnapshot {
            root_library_id: root_library_id.to_string(),
            total_count: counts.total_count,
            direct_count: counts.direct_count,
            completed_count: counts.completed_count,
            failed_count: counts.failed_count,
            unfinished_count: counts.unfinished_count,
        })
    }

    pub fn root_has_unfinished_scrape(&self, root_library_id: &str) -> Result<bool> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        root_has_unfinished_scrape(&conn, root_library_id)
    }

    pub fn list_busy_root_library_ids(&self) -> Result<Vec<LibraryId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        // Recovery needs busy identities, not full current-content aggregates
        // for every root. Start at indexed unfinished claims and walk upward.
        let mut statement = conn.prepare(
            "WITH RECURSIVE busy(id,parent_id) AS ( \
                SELECT id,parent_id FROM library WHERE parent_id IS NULL AND is_scanning=1 \
                UNION \
                SELECT l.id,l.parent_id FROM unfinished_local_metadata work JOIN library l ON l.id=work.library_id \
                UNION \
                SELECT parent.id,parent.parent_id FROM library parent JOIN busy child ON parent.id=child.parent_id \
             ) SELECT id FROM busy WHERE parent_id IS NULL ORDER BY id",
        )?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn has_scannable_root_library(&self) -> Result<bool> {
        let root_libraries = self.get_list_library(None, &ParentFilter::Root)?;

        for root_library in root_libraries {
            if !root_library.private.is_scanning && !self.root_has_unfinished_scrape(&root_library.meta.id)? {
                return Ok(true);
            }
        }

        Ok(false)
    }

    pub fn get_root_library_id_for_music(&self, music_id: &str) -> Result<Option<LibraryId>> {
        Ok(self.get_root_library_ids_for_music(music_id)?.into_iter().next())
    }

    pub(crate) fn get_root_library_ids_for_music(&self, music_id: &str) -> Result<Vec<LibraryId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut statement = conn.prepare_cached(
            "WITH RECURSIVE ancestors(id, parent_id) AS ( \
                SELECT library.id, library.parent_id FROM library \
                JOIN music_resource_instance r ON r.library_id = library.id WHERE r.music_id = ?1 \
                UNION \
                SELECT parent.id, parent.parent_id FROM library parent \
                JOIN ancestors ON ancestors.parent_id = parent.id \
             ) SELECT DISTINCT id FROM ancestors WHERE parent_id IS NULL ORDER BY id",
        )?;
        statement
            .query_map([music_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub fn try_mark_root_scan_started(&self, root_library_id: &str) -> Result<bool> {
        self.try_mark_root_observation_started(root_library_id, false)
    }

    pub fn try_mark_root_observation_started(&self, root_library_id: &str, allow_pending: bool) -> Result<bool> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let (is_scanning, path): (bool, String) = tx
            .prepare_cached("SELECT is_scanning, path FROM library WHERE id = ?1 AND parent_id IS NULL")?
            .query_row(params![root_library_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .ok_or_else(|| anyhow!("Root library not found: {root_library_id}"))?;
        let path_prefix = format!("{}/", path.trim_end_matches('/'));
        // An earlier scan owns every path beneath its root until settlement.
        let overlaps_active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM library WHERE parent_id IS NULL AND id <> ?1 AND is_scanning=1 \
             AND (substr(path, 1, length(?2)) = ?2 OR substr(?2, 1, length(rtrim(path, '/') || '/')) = rtrim(path, '/') || '/'))",
            params![root_library_id, path_prefix],
            |row| row.get(0),
        )?;
        if is_scanning || overlaps_active || (!allow_pending && root_has_unfinished_scrape(&tx, root_library_id)?) {
            tx.commit()?;
            return Ok(false);
        }

        tx.execute(
            "UPDATE library SET is_scanning = 1 WHERE id = ?1 AND parent_id IS NULL",
            params![root_library_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn finish_root_observation(&self, root: &str) -> Result<Option<Library>> {
        let conn = self.query_connection("finish_root_observation")?;
        conn.prepare_cached(
            "UPDATE library SET is_scanning=0, scrape_ready=0 WHERE id=?1 AND parent_id IS NULL RETURNING *, (SELECT music_count FROM catalog_library_summary WHERE id=?1) AS music_count",
        )?
        .query_row([root], row_to_library)
        .optional()
        .map_err(Into::into)
    }

    /// 重新计算所有库的 `scrape_ready` 状态
    ///
    /// 两步事务：
    /// 1. 更新每个库基于自身直属音乐的 scrape_ready
    /// 2. 对根库，递归聚合子库状态（任一子库 not ready → 根库 not ready）
    pub fn recompute_scrape_ready_all(&self) -> Result<usize> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        // Step 1: 每个库基于自身直属音乐的状态
        let step1 = tx.execute(
            "UPDATE library SET scrape_ready = (\
                NOT EXISTS(\
                    SELECT 1 FROM unfinished_local_metadata work WHERE work.library_id = library.id\
                ) AND is_scanning = 0\
            )",
            [],
        )?;

        // Step 2: 根库聚合子库状态
        tx.execute(
            "UPDATE library SET scrape_ready = 0 \
             WHERE parent_id IS NULL \
             AND id IN (\
                WITH RECURSIVE lib_tree(root_id, id) AS (\
                    SELECT id, id FROM library WHERE parent_id IS NULL \
                    UNION ALL \
                    SELECT lt.root_id, l.id FROM library l JOIN lib_tree lt ON l.parent_id = lt.id\
                ) \
                SELECT DISTINCT lt.root_id FROM lib_tree lt \
                JOIN library sub ON sub.id = lt.id \
                WHERE sub.scrape_ready = 0\
             )",
            [],
        )?;

        tx.commit()?;
        Ok(step1)
    }

    /// 启动恢复：重置所有卡在 is_scanning=true 的库
    pub fn reset_stale_scanning_libraries(&self) -> Result<usize> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let affected = conn.execute("UPDATE library SET is_scanning = 0 WHERE is_scanning = 1", [])?;
        Ok(affected)
    }
}

fn root_has_unfinished_scrape(conn: &rusqlite::Connection, root_library_id: &str) -> Result<bool> {
    conn.query_row(
        "WITH RECURSIVE scope(id) AS (SELECT id FROM library WHERE id=?1 UNION ALL \
         SELECT child.id FROM library child JOIN scope ON child.parent_id=scope.id) \
         SELECT EXISTS(SELECT 1 FROM scope JOIN unfinished_local_metadata work ON work.library_id=scope.id)",
        [root_library_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;
    use lianyin_share::structs::{
        invoke::ParentFilter,
        library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    };
    use tempfile::TempDir;

    use super::SqliteStore;

    fn tmp_store() -> (TempDir, SqliteStore) {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("lianyin.db");
        let store = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
        (temp_dir, store)
    }

    fn local_library(id: &str) -> Library {
        Library {
            meta: LibraryMeta {
                id: id.to_string(),
                path: format!("/tmp/{id}"),
                name: id.to_string(),
                cover_hash: String::new(),
            },
            stats: LibraryStats::default(),
            private: LibraryPrivate {
                scan_policy: Default::default(),
                external: None,
                enabled: true,
                shared: true,
                is_scanning: false,
                scrape_ready: true,
                last_scanned: None,
                source: None,
                is_default: false,
            },
            parent_id: None,
        }
    }

    #[test]
    fn get_list_library_propagates_row_decode_errors() {
        let (temp_dir, store) = tmp_store();
        store.create_library(&local_library("corrupt-library-row")).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "UPDATE library SET enabled = x'80' WHERE id = 'corrupt-library-row'",
                [],
            )
            .unwrap();
        }

        assert!(store.get_list_library(None, &ParentFilter::Any).is_err());
        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn get_children_ids_propagates_row_decode_errors() {
        let (temp_dir, store) = tmp_store();
        let parent = local_library("parent-library");
        let mut child = local_library("child-library");
        child.parent_id = Some(parent.meta.id.clone());
        store.create_library(&parent).unwrap();
        store.create_library(&child).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("UPDATE library SET id = x'80' WHERE id = 'child-library'", [])
                .unwrap();
        }

        assert!(store.get_children_ids("parent-library").is_err());
        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn get_library_music_ids_propagates_row_decode_errors() {
        let (temp_dir, store) = tmp_store();
        store.create_library(&local_library("music-library")).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO music (id, title, library_id) VALUES (x'80', 'corrupt', 'music-library')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO music_resource_instance(id, music_id, local_path, library_id, observed_size) \
                VALUES (?1, x'80', '/synthetic/corrupt.flac', 'music-library', 0)",
                [uuid::Uuid::now_v7().to_string()],
            )
            .unwrap();
        }

        assert!(store.get_library_music_ids("music-library").is_err());
        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn library_cover_hash_defaults_empty_and_can_be_updated() {
        use rusqlite::{Connection, params};
        use rusqlite_migration::{M, Migrations};

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("lianyin.db");

        {
            let mut conn = Connection::open(&db_path).unwrap();
            let migrations = Migrations::new(vec![M::up(include_str!("../../../migrations/001_init_v2.sql"))]);
            migrations.to_latest(&mut conn).unwrap();
            conn.execute(
                "INSERT INTO library \
                 (id, path, name, parent_id, music_count, children_count, total_size, \
                  enabled, shared, is_scanning, scrape_ready, is_default, last_scanned, source) \
                 VALUES (?1, ?2, ?3, NULL, 0, 0, 0, 1, 0, 0, 1, 1, NULL, NULL)",
                params!["library-1", "/tmp/music", "Test Library"],
            )
            .unwrap();
        }

        let auth_public_key = SecretKey::generate().public();
        let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
        let libraries = store
            .get_list_library(Some(vec!["library-1".to_string()]), &ParentFilter::Any)
            .unwrap();
        assert_eq!(libraries.len(), 1);
        assert_eq!(libraries[0].meta.cover_hash, "");

        store
            .update_library("library-1".to_string(), |mut library| {
                library.meta.cover_hash = "COVER123".to_string();
                Ok(library)
            })
            .unwrap();

        let updated = store
            .get_list_library(Some(vec!["library-1".to_string()]), &ParentFilter::Any)
            .unwrap();
        assert_eq!(updated[0].meta.cover_hash, "COVER123");

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn delete_library_tree_preserves_parent_library_and_music() {
        use lianyin_share::structs::music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus};
        use uuid::Uuid;

        fn mk_music(id: &str, library_id: &str) -> Music {
            Music {
                meta: MusicMeta {
                    id: MusicId::from(Uuid::now_v7()),
                    hash: format!("hash-{id}"),
                    title: id.to_string(),
                    artist: "artist".to_string(),
                    album: "album".to_string(),
                    album_artist: "artist".to_string(),
                    origin_type: "Local".to_string(),
                    ..Default::default()
                },
                detail: Default::default(),
                private: MusicPrivate {
                    local_path: format!("/tmp/{library_id}/{id}.mp3"),
                    library_id: Some(library_id.to_string()),
                    scrape_status: ScrapeStatus::Completed,
                    ..Default::default()
                },
            }
        }

        let (temp_dir, store) = tmp_store();

        let root = Library::new("root".to_string(), &temp_dir.path().join("root")).unwrap();
        let mut child = Library::new("child".to_string(), &temp_dir.path().join("root/child")).unwrap();
        child.parent_id = Some(root.meta.id.clone());
        let mut grandchild =
            Library::new("grandchild".to_string(), &temp_dir.path().join("root/child/grandchild")).unwrap();
        grandchild.parent_id = Some(child.meta.id.clone());

        store.create_library(&root).unwrap();
        store.create_library(&child).unwrap();
        store.create_library(&grandchild).unwrap();

        let root_song = mk_music("root-song", &root.meta.id);
        let child_song = mk_music("child-song", &child.meta.id);
        let grandchild_song = mk_music("grandchild-song", &grandchild.meta.id);
        store
            .batch_insert_music(vec![root_song.clone(), child_song, grandchild_song])
            .unwrap();

        store.delete_library_tree(&child.meta.id).unwrap();

        let libraries = store.get_list_library(None, &ParentFilter::Any).unwrap();
        let ids: std::collections::HashSet<_> = libraries.into_iter().map(|library| library.meta.id).collect();
        assert!(ids.contains(&root.meta.id));
        assert!(!ids.contains(&child.meta.id));
        assert!(!ids.contains(&grandchild.meta.id));

        let music_ids = store.get_all_music_ids().unwrap();
        assert_eq!(music_ids.len(), 3);
        assert!(music_ids.contains(&root_song.meta.id));
        assert_eq!(store.get_library_music_ids(&root.meta.id).unwrap(), [root_song.meta.id]);

        drop(store);
        temp_dir.close().unwrap();
    }
}
