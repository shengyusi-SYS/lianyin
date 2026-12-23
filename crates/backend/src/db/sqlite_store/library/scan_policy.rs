//! Local root policy is independent of ordinary library snapshot updates.

use anyhow::{Result, anyhow};
use lianyin_share::structs::library::{LibraryScanPolicy, LibraryScanPolicyError};
use lianyin_share::structs::settings::AudioRetention;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

use super::SqliteStore;
use crate::db::RootRetention;

// Keep this platform capability aligned with the native watcher runtime.
pub(super) fn watching_available() -> bool {
    cfg!(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    ))
}

#[cfg(test)]
mod tests;

fn policy_in_conn(conn: &Connection, library_id: &str) -> Result<LibraryScanPolicy> {
    conn.query_row(
        "SELECT basic_mode,auto_watch,is_local,network_mount FROM library_file_root JOIN library_root_policy USING(root_library_id) WHERE library_id=?1",
        [library_id],
        |row| {
            Ok(LibraryScanPolicy {
                retention: Default::default(),
                network_mount: row.get(3)?,
                basic_mode: row.get(0)?,
                auto_watch: row.get(1)?,
                watch_supported: row.get::<_, bool>(2)? && watching_available(),
            })
        },
    )
    .optional()?
    .ok_or_else(|| LibraryScanPolicyError::NotFound.into())
}

fn parse_retention(stored: Option<String>) -> Result<Option<AudioRetention>> {
    stored.map(|s| s.parse()).transpose().map_err(anyhow::Error::msg)
}

impl SqliteStore {
    /// Only local defaults and explicit choices differ from the network default.
    /// A missing root or legacy receipt needs no special lookup at playback time.
    pub(crate) fn retention_roots(&self) -> Result<HashMap<String, RootRetention>> {
        let conn = self.query_connection("retention_roots")?;
        let mut query = conn.prepare_cached(
            "SELECT l.id,l.playback_retention,p.is_local AND NOT p.network_mount
             FROM library_root_policy p JOIN library l ON l.id=p.root_library_id
             WHERE l.playback_retention IS NOT NULL OR (p.is_local AND NOT p.network_mount)",
        )?;
        let mut policies = HashMap::new();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            policies.insert(
                row.get(0)?,
                RootRetention {
                    local: row.get(2)?,
                    selected: parse_retention(row.get(1)?)?,
                },
            );
        }
        Ok(policies)
    }

    #[cfg(test)]
    pub(crate) fn library_scan_policy(&self, library_id: &str) -> Result<LibraryScanPolicy> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        policy_in_conn(&conn, library_id)
    }

    pub(crate) fn set_library_scan_policy(
        &self,
        patch: &lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke,
    ) -> Result<(LibraryScanPolicy, RootRetention)> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let library_id = patch.library_id.as_str();
        let (root, folder, main): (String, bool, bool) = tx
            .query_row(
                "SELECT root_library_id,is_local AND NOT is_default,is_default FROM library_file_root
                 JOIN library_root_policy USING(root_library_id) WHERE library_id=?1",
                [library_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(LibraryScanPolicyError::NotFound)?;
        if root != library_id {
            return Err(LibraryScanPolicyError::RootRequired.into());
        }
        if patch.retention.is_some() && main {
            return Err(LibraryScanPolicyError::FixedRetention.into());
        }
        if patch.network_mount.is_some() && !folder {
            return Err(LibraryScanPolicyError::FixedLocation.into());
        }
        if patch.auto_watch == Some(true) && !policy_in_conn(&tx, library_id)?.watch_supported {
            return Err(LibraryScanPolicyError::WatchUnsupported.into());
        }
        let stored = tx.query_row(
            "UPDATE library SET basic_mode=COALESCE(?2,basic_mode),auto_watch=COALESCE(?3,auto_watch),
                network_mount=COALESCE(?4,network_mount),
                playback_retention=CASE WHEN ?5 THEN ?6 ELSE playback_retention END WHERE id=?1
             RETURNING playback_retention",
            params![
                library_id,
                patch.basic_mode,
                patch.auto_watch,
                patch.network_mount,
                patch.retention.is_some(),
                patch.retention.flatten().map(AudioRetention::as_str)
            ],
            |row| row.get(0),
        )?;
        let policy = policy_in_conn(&tx, library_id)?;
        let retention = RootRetention {
            local: (folder || main) && !policy.network_mount,
            selected: parse_retention(stored)?,
        };
        tx.commit()?;
        Ok((policy, retention))
    }
}
