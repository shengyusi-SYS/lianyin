//! Post-readiness library work. Recovery was already prepared before dispatch.

use std::sync::Arc;

use lianyin_share::structs::{catalog_metadata::CatalogUpdateTarget, invoke::ParentFilter};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::handler::Handler;

pub(super) struct LibraryStartupWork {
    handler: Arc<Handler>,
    recovery_root: Option<String>,
}

impl LibraryStartupWork {
    pub(super) fn new(handler: Arc<Handler>, recovery_root: Option<String>) -> Self {
        Self { handler, recovery_root }
    }

    pub(super) fn start(self, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        if shutdown.is_cancelled() {
            return Vec::new();
        }
        let handler = self.handler;
        let mut tasks = handler.scrape_scheduler.start_workers();
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android"
        ))]
        tasks.push(handler.start_library_watch(shutdown.clone()));

        tasks.push(tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {},
                _ = async {
                    if let Some(root) = self.recovery_root.as_deref()
                        && let Err(error) = handler.start_startup_recovery_scan(root)
                    {
                        tracing::warn!(root_library_id=root, %error, "Failed to start default library recovery scan");
                    }
                    #[cfg(not(feature = "local-preview"))]
                    match crate::handler::relationship_convergence::enqueue_startup_relationship_normalization(&handler).await {
                        Ok(enqueued) if enqueued > 0 => tracing::debug!(enqueued, "Queued startup relationship normalization"),
                        Err(error) => tracing::warn!(%error, "Startup relationship normalization failed"),
                        _ => {},
                    }
                    match handler.db.get_list_library(None, &ParentFilter::Root) {
                        Ok(roots) => for root in roots {
                            if root.private.external.is_some() {
                                handler.begin_automatic_catalog_update(CatalogUpdateTarget::Library(root.meta.id));
                            }
                        },
                        Err(error) => tracing::warn!(%error, "Failed to read startup source update policy"),
                    }
                    #[cfg(not(feature = "local-preview"))]
                    handler.run_startup_favorite_sync_check().await;
                } => {},
            }
        }));
        tasks
    }
}
