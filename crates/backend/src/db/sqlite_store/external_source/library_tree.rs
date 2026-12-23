//! Persistent WebDAV directory identity and atomic parent observations.
use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::external_source::ExternalSourceConnection;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashMap};
use tokio_util::sync::CancellationToken;

use super::super::SqliteStore;
use crate::external_source::{base_url, webdav};

fn directory_href(path: &str) -> String {
    format!("{}/", path.trim_end_matches('/'))
}

/// Work is bounded by path depth; the root/href unique index owns identity.
fn ensure_directory(
    conn: &Connection,
    root: &str,
    root_href: &str,
    href: &str,
    present: bool,
    cache: &mut HashMap<String, String>,
    changed: &mut BTreeSet<String>,
) -> Result<String> {
    ensure!(href.starts_with(root_href), "directory escaped external root");
    if present {
        if conn.execute("UPDATE external_library_directory SET observation='present' WHERE library_id=?1 AND observation<>'present'", [root])? != 0 {
            changed.insert(root.to_owned());
        }
    }
    let mut parent = root.to_owned();
    let mut path = root_href.to_owned();
    for component in href[root_href.len()..]
        .trim_end_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
    {
        path.push_str(component);
        path.push('/');
        let id = if let Some(id) = cache.get(&path) {
            id.clone()
        } else if let Some(id) = conn
            .query_row(
                "SELECT library_id FROM external_library_directory WHERE root_id=?1 AND href=?2",
                params![root, path],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            cache.insert(path.clone(), id.clone());
            id
        } else {
            let id = uuid::Uuid::now_v7().to_string();
            let name = webdav::decode_name(component)?;
            conn.execute(
                "INSERT INTO library(id,path,name,parent_id,enabled,scrape_ready) VALUES (?1,'',?2,?3,1,1)",
                params![id, name, parent],
            )?;
            conn.execute(
                "INSERT INTO external_library_directory(library_id,root_id,href) VALUES (?1,?2,?3)",
                params![id, root, path],
            )?;
            changed.insert(id.clone());
            changed.insert(parent.clone());
            cache.insert(path.clone(), id.clone());
            id
        };
        if present {
            if conn.execute("UPDATE external_library_directory SET observation='present' WHERE library_id=?1 AND observation<>'present'", [&id])? != 0 {
                changed.insert(id.clone());
                changed.insert(parent.clone());
            }
        }
        parent = id;
    }
    Ok(parent)
}

/// Transaction-local directory lookups and real changes for one file page.
pub(super) struct DirectoryBatch {
    root_href: Option<String>,
    cache: HashMap<String, String>,
    pub(super) changed: BTreeSet<String>,
}
impl DirectoryBatch {
    pub(super) fn new(conn: &Connection, root: &str) -> Result<Self> {
        Ok(Self {
            root_href: conn
                .query_row(
                    "SELECT href FROM external_library_directory WHERE library_id=?1 AND root_id=?1",
                    [root],
                    |r| r.get(0),
                )
                .optional()?,
            cache: HashMap::new(),
            changed: BTreeSet::new(),
        })
    }
    pub(super) fn file_library(&mut self, conn: &Connection, root: &str, native: &str) -> Result<String> {
        let Some(root_href) = &self.root_href else {
            return Ok(root.to_owned());
        };
        let Some((parent, _)) = native.rsplit_once('/') else {
            return Ok(root.to_owned());
        };
        let href = directory_href(parent);
        if !href.starts_with(root_href) {
            return Ok(root.to_owned());
        }
        if let Some(library) = self.cache.get(&href) {
            return Ok(library.clone());
        }
        let library = ensure_directory(conn, root, root_href, &href, true, &mut self.cache, &mut self.changed)?;
        self.cache.insert(href, library.clone());
        Ok(library)
    }
}

pub(super) fn recompute_stats(conn: &Connection, selected: &BTreeSet<String>) -> Result<()> {
    if selected.is_empty() {
        return Ok(());
    }
    conn.execute("WITH selected AS MATERIALIZED (
        SELECT value AS library_id FROM json_each(?1)
    ), sizes AS MATERIALIZED (
        SELECT COALESCE(library_id,root_id) AS library_id,SUM(size) AS size FROM current_external_resource
        WHERE COALESCE(library_id,root_id) IN (SELECT library_id FROM selected) GROUP BY COALESCE(library_id,root_id)
    ), children AS MATERIALIZED (
        SELECT parent_id,COUNT(*) AS count FROM current_library WHERE parent_id IN (SELECT library_id FROM selected) GROUP BY parent_id
    ) UPDATE library SET
        total_size=COALESCE((SELECT size FROM sizes WHERE sizes.library_id=library.id),0),
        children_count=COALESCE((SELECT count FROM children WHERE children.parent_id=library.id),0)
    WHERE id IN (SELECT library_id FROM selected)", [serde_json::to_string(selected)?])?;
    Ok(())
}

// Reserved for legacy backfill and identity convergence affecting an entire root.
pub(super) fn recompute_root_stats(conn: &Connection, root: &str) -> Result<()> {
    let selected = conn
        .prepare("SELECT library_id FROM external_library_scope WHERE root_id=?1")?
        .query_map([root], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    recompute_stats(conn, &selected)
}

impl SqliteStore {
    /// Root mapping is also the idempotence boundary for the offline legacy backfill.
    /// A failed root transaction leaves no mapping and is retried on next open.
    pub(crate) fn initialize_external_library_tree(
        &self,
        root: &str,
        connection: &ExternalSourceConnection,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_library_directory WHERE library_id=?1)",
            [root],
            |row| row.get(0),
        )?;
        if exists {
            return Ok(());
        }
        let root_href = directory_href(base_url(connection)?.path());
        tx.execute(
            "INSERT INTO external_library_directory(library_id,root_id,href) VALUES (?1,?1,?2)",
            params![root, root_href],
        )?;
        let resources = tx
            .prepare("SELECT id,native_id FROM external_resource_instance WHERE root_id=?1")?
            .query_map([root], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut cache = HashMap::new();
        let mut changed = BTreeSet::new();
        for (id, native) in resources {
            // Unparseable historic locations retain the compatible root assignment.
            let Ok(url) = webdav::href_url(connection, &native) else {
                continue;
            };
            let Some((parent, _)) = url.path().rsplit_once('/') else {
                continue;
            };
            let href = directory_href(parent);
            if !href.starts_with(&root_href) {
                continue;
            }
            if href[root_href.len()..]
                .split('/')
                .any(|part| webdav::decode_name(part).is_err())
            {
                continue;
            }
            let library = ensure_directory(&tx, root, &root_href, &href, false, &mut cache, &mut changed)?;
            tx.execute(
                "UPDATE external_resource_instance SET library_id=?2 WHERE id=?1",
                params![id, library],
            )?;
        }
        recompute_root_stats(&tx, root)?;
        tx.commit()?;
        Ok(())
    }

    /// Positive observations are always safe. Negative settlement requires a
    /// complete Depth:1 page and a live root/operation at the transaction boundary.
    pub(crate) fn observe_external_directory(
        &self,
        root: &str,
        revision: u64,
        connection: &ExternalSourceConnection,
        parent_href: &str,
        page: &webdav::DavDirectory,
        cancelled: &CancellationToken,
    ) -> Result<Vec<String>> {
        let parent = directory_href(webdav::href_url(connection, parent_href)?.path());
        let root_href = directory_href(base_url(connection)?.path());
        let children = page
            .directories
            .iter()
            .map(|href| Ok(directory_href(webdav::href_url(connection, href)?.path())))
            .collect::<Result<Vec<_>>>()?;
        let direct = children.iter().all(|href| {
            href.strip_prefix(&parent)
                .is_some_and(|tail| !tail.trim_end_matches('/').is_empty() && !tail.trim_end_matches('/').contains('/'))
        }) && page.files.iter().all(|entry| {
            entry
                .native_id
                .strip_prefix(&parent)
                .is_some_and(|tail| !tail.is_empty() && !tail.contains('/'))
        });
        let complete = page.is_directory && !page.partial && page.failed_hrefs.is_empty() && direct;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(!cancelled.is_cancelled(), "external directory observation cancelled");
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id=?1 AND revision=?2)",
                params![root, revision as i64],
                |row| row.get::<_, bool>(0)
            )?,
            crate::db::CatalogSourceChanged
        );
        let mut cache = HashMap::new();
        let mut affected = BTreeSet::new();
        let parent_id = if page.is_directory {
            ensure_directory(&tx, root, &root_href, &parent, true, &mut cache, &mut affected)?
        } else {
            tx.query_row(
                "SELECT library_id FROM external_library_directory WHERE root_id=?1 AND href=?2",
                params![root, parent],
                |row| row.get(0),
            )
            .optional()?
            .context("unobserved external parent")?
        };
        let mut observed = Vec::new();
        for href in children {
            observed.push(ensure_directory(
                &tx,
                root,
                &root_href,
                &href,
                true,
                &mut cache,
                &mut affected,
            )?);
        }
        if complete {
            let json = serde_json::to_string(&observed)?;
            let missing = tx.prepare("WITH RECURSIVE missing(id) AS (
                SELECT directory.library_id FROM external_library_directory directory JOIN library ON library.id=directory.library_id
                WHERE directory.root_id=?1 AND library.parent_id=?2 AND directory.observation<>'missing'
                AND directory.library_id NOT IN (SELECT value FROM json_each(?3))
                UNION ALL SELECT child.id FROM library child JOIN missing parent ON child.parent_id=parent.id
            ) SELECT id FROM missing")?.query_map(params![root,parent_id,json], |r|r.get::<_,String>(0))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
            if !missing.is_empty() {
                let json = serde_json::to_string(&missing)?;
                tx.execute("UPDATE external_library_directory SET observation='missing' WHERE library_id IN (SELECT value FROM json_each(?1)) AND observation<>'missing'", [&json])?;
                tx.execute("UPDATE external_resource_instance SET available=0 WHERE available<>0 AND library_id IN (SELECT value FROM json_each(?1))", [&json])?;
                affected.extend(missing);
                affected.insert(parent_id);
            }
        }
        recompute_stats(&tx, &affected)?;
        ensure!(!cancelled.is_cancelled(), "external directory observation cancelled");
        tx.commit()?;
        Ok(affected.into_iter().collect())
    }
}

#[cfg(test)]
mod tests;
