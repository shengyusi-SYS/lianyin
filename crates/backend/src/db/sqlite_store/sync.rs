//! 表格管理、内容订阅者和待处理操作

use anyhow::{Result, anyhow};
use chrono::Utc;
use rusqlite::params;

use super::SqliteStore;

impl SqliteStore {
    // ========== Table helpers ==========

    pub fn table_count(&self, table: &str) -> Result<usize> {
        const ALLOWED: &[&str] = &["music", "library", "music_list", "list_music", "loudness"];
        if !ALLOWED.contains(&table) {
            return Err(anyhow!("Unknown table: {table}"));
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        // Table name is from whitelist, safe to use in format!
        let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))?;
        Ok(count as usize)
    }

    pub(crate) fn clear_table(&self, table: &str) -> Result<usize> {
        const ALLOWED: &[&str] = &["library", "music_list", "loudness"];
        if !ALLOWED.contains(&table) {
            return Err(anyhow!("Unknown table: {table}"));
        }
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let count: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))?;

        // When clearing library, also null out library_id in music to prevent dangling refs
        if table == "library" {
            tx.execute("UPDATE music SET library_id = NULL WHERE library_id IS NOT NULL", [])?;
        }

        tx.execute(&format!("DELETE FROM {table}"), [])?;
        tx.commit()?;
        Ok(count as usize)
    }

    #[cfg(test)]
    pub(crate) fn drop_table_for_test(&self, table: &str) -> Result<()> {
        const ALLOWED: &[&str] = &[
            "artist_avatar",
            "catalog_object_member",
            "content_subscribers",
            "library",
            "list_music",
            "music",
            "music_lyrics",
            "music_list",
            "music_remote_alias",
            "musiclist_revision",
        ];
        if !ALLOWED.contains(&table) {
            return Err(anyhow!("Unknown test table: {table}"));
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(&format!("DROP TABLE {table}"), [])?;
        Ok(())
    }

    /// Clear profile data as one SQLite transaction. Schema and migrations stay
    /// intact; JSON reset and crash recovery remain owned by AppDb.
    pub(crate) fn factory_reset(&self) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        // Redirect targets are RESTRICT references. Delete those edges before
        // music; resource/content and catalog objects also survive ordinary
        // music deletion and must be explicitly cleared for a factory reset.
        tx.execute_batch(
            "DELETE FROM music_identity_redirect;
             DELETE FROM music_list;
             DELETE FROM music_resource_instance;
             DELETE FROM file_content_identity;
             DELETE FROM music;
             DELETE FROM catalog_object_successor;
             DELETE FROM catalog_object_key;
             DELETE FROM catalog_object;
             DELETE FROM library;
             DELETE FROM loudness;
             DELETE FROM artist_avatar;
             DELETE FROM content_subscribers;
             DELETE FROM pending_operations;",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Install legacy relations deliberately seeded by isolated scope fixtures.
    /// Joining the target permits alias-first fixture insertion without a FK gap.
    #[cfg(test)]
    pub(crate) fn install_legacy_music_routes_for_test(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute("INSERT INTO music_identity_redirect(previous_id, effective_id, basis) \
            SELECT m.id, target.id, 'legacy' FROM music m JOIN music target ON target.id = m.canonical_id \
            WHERE m.id <> target.id ON CONFLICT(previous_id) DO UPDATE SET effective_id = excluded.effective_id, basis = excluded.basis", [])?;
        Ok(())
    }

    // ========== Content Subscribers ==========

    pub fn add_subscriber(&self, content_type: &str, content_id: &str, subscriber_endpoint_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO content_subscribers (content_type, content_id, subscriber_endpoint_id, subscribed_at) VALUES (?1, ?2, ?3, ?4)",
            params![content_type, content_id, subscriber_endpoint_id, Utc::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn remove_subscriber(&self, content_type: &str, content_id: &str, subscriber_endpoint_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "DELETE FROM content_subscribers WHERE content_type = ?1 AND content_id = ?2 AND subscriber_endpoint_id = ?3",
            params![content_type, content_id, subscriber_endpoint_id],
        )?;
        Ok(())
    }

    pub fn get_subscribers(&self, content_type: &str, content_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare(
            "SELECT subscriber_endpoint_id FROM content_subscribers WHERE content_type = ?1 AND content_id = ?2",
        )?;
        let ids = stmt
            .query_map(params![content_type, content_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    pub fn remove_all_subscriptions_for_endpoint(&self, subscriber_endpoint_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "DELETE FROM content_subscribers WHERE subscriber_endpoint_id = ?1",
            params![subscriber_endpoint_id],
        )?;
        Ok(())
    }

    pub fn remove_all_subscribers_for_content(&self, content_type: &str, content_id: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "DELETE FROM content_subscribers WHERE content_type = ?1 AND content_id = ?2",
            params![content_type, content_id],
        )?;
        Ok(())
    }

    pub fn count_total_subscribers(&self) -> Result<u32> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let count: u32 = conn.query_row(
            "SELECT COUNT(DISTINCT subscriber_endpoint_id) FROM content_subscribers",
            [],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    // ========== Pending Operations ==========

    pub fn add_pending_operation(&self, endpoint_id: &str, operation: &str, payload: &str) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "INSERT INTO pending_operations (endpoint_id, operation, payload, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                endpoint_id,
                operation,
                payload,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64,
            ],
        )?;
        Ok(())
    }

    pub fn get_pending_operations(&self, endpoint_id: &str) -> Result<Vec<(i64, String, String, i32)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, operation, payload, retry_count FROM pending_operations WHERE endpoint_id = ? ORDER BY id",
        )?;
        let rows = stmt
            .query_map(params![endpoint_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i32>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn remove_pending_operation(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute("DELETE FROM pending_operations WHERE id = ?", params![id])?;
        Ok(())
    }

    pub fn increment_pending_retry_count(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "UPDATE pending_operations SET retry_count = retry_count + 1 WHERE id = ?",
            params![id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use iroh::SecretKey;
    use rusqlite::params;

    use super::SqliteStore;

    fn tmp_store() -> (TempDir, SqliteStore) {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("lianyin.db");
        let store = SqliteStore::new(&db_path, SecretKey::generate().public()).unwrap();
        (temp_dir, store)
    }

    #[test]
    fn get_subscribers_propagates_row_decode_errors() {
        let (temp_dir, store) = tmp_store();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO content_subscribers \
                 (content_type, content_id, subscriber_endpoint_id, subscribed_at) \
                 VALUES (?1, ?2, x'80', 1)",
                params!["musiclist", "corrupt-list"],
            )
            .unwrap();
        }

        assert!(store.get_subscribers("musiclist", "corrupt-list").is_err());
        drop(store);
        temp_dir.close().unwrap();
    }
}
