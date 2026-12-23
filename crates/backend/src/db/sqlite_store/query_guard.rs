//! Query timing at the actual single-connection boundary, without query data.
use super::SqliteStore;
use anyhow::{Result, anyhow};
use rusqlite::Connection;
use std::{
    ops::{Deref, DerefMut},
    sync::MutexGuard,
    time::{Duration, Instant},
};

pub(super) struct QueryGuard<'a> {
    connection: MutexGuard<'a, Connection>,
    operation: &'static str,
    waited: Duration,
    acquired: Instant,
}
impl Deref for QueryGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}
impl DerefMut for QueryGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}
impl Drop for QueryGuard<'_> {
    fn drop(&mut self) {
        tracing::debug!(
            operation = self.operation,
            db_wait_ms = self.waited.as_secs_f64() * 1000.0,
            db_hold_ms = self.acquired.elapsed().as_secs_f64() * 1000.0,
            "catalog database query completed"
        );
    }
}
impl SqliteStore {
    pub(super) fn query_connection(&self, operation: &'static str) -> Result<QueryGuard<'_>> {
        let start = Instant::now();
        let connection = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        tracing::trace!(operation, "catalog database query acquired");
        Ok(QueryGuard {
            connection,
            operation,
            waited: start.elapsed(),
            acquired: Instant::now(),
        })
    }
}
