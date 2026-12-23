use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex as StdMutex},
};

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    music_list::{MusicList, MusicListId},
    player_state::ZoneId,
    playlist_order::{
        PersistedZoneWorkspaceItem, PersistedZoneWorkspaceState, QueueWorkingOrderMeta, QueueWorkingOrderSummary,
        ResolvedPlaylistTrackOrderView, WorkingOrderAuthorityState, WorkingOrderBuildTarget, ZoneWorkspaceSnapshot,
    },
};
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Clone, Default)]
pub struct QueueWorkingOrderRuntime {
    inner: Arc<Mutex<QueueWorkingOrderRuntimeInner>>,
    publication_permits: Arc<StdMutex<HashMap<MusicListId, Arc<Mutex<u64>>>>>,
}

pub(crate) struct QueueOrderPublicationPermit {
    revision: OwnedMutexGuard<u64>,
}

impl QueueOrderPublicationPermit {
    pub(crate) fn next_revision(&mut self) -> u64 {
        *self.revision = self.revision.saturating_add(1);
        *self.revision
    }
}

#[derive(Default)]
struct QueueWorkingOrderRuntimeInner {
    workspaces: HashMap<ZoneId, PersistedZoneWorkspaceState>,
    pending_builds: HashMap<MusicListId, PendingWorkingOrderBuild>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingWorkingOrderBuild {
    build_generation: u64,
    target: WorkingOrderBuildTarget,
    pending_base_epoch: u64,
    baseline_revision: u64,
}

impl QueueWorkingOrderRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_persisted_workspaces(workspaces: impl IntoIterator<Item = PersistedZoneWorkspaceState>) -> Self {
        let workspaces = workspaces
            .into_iter()
            .map(|workspace| (workspace.zone_id.clone(), workspace))
            .collect();
        Self {
            inner: Arc::new(Mutex::new(QueueWorkingOrderRuntimeInner {
                workspaces,
                ..Default::default()
            })),
            publication_permits: Arc::default(),
        }
    }

    pub(crate) async fn acquire_publication_permit(&self, queue_id: &str) -> QueueOrderPublicationPermit {
        let permit = {
            let mut permits = self
                .publication_permits
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            permits
                .entry(queue_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(0)))
                .clone()
        };
        QueueOrderPublicationPermit {
            revision: permit.lock_owned().await,
        }
    }

    pub async fn add_workspace_queue(&self, zone_id: ZoneId, queue_id: String, make_current: bool) {
        let mut inner = self.inner.lock().await;
        let workspace = inner
            .workspaces
            .entry(zone_id.clone())
            .or_insert_with(|| PersistedZoneWorkspaceState {
                zone_id,
                ..Default::default()
            });
        if !workspace.items.iter().any(|item| item.queue_id == queue_id) {
            workspace.items.push(PersistedZoneWorkspaceItem {
                queue_id: queue_id.clone(),
            });
        }
        workspace.last_active_queue_id = Some(queue_id.clone());
        if make_current {
            workspace.current_queue_id = Some(queue_id);
        }
    }

    pub async fn set_workspace_current_queue(&self, zone_id: ZoneId, queue_id: String) {
        self.set_workspace_current_queue_for_selection(zone_id, queue_id, None)
            .await
            .expect("unscoped workspace update cannot be cancelled");
    }

    pub(crate) async fn set_workspace_current_queue_for_selection(
        &self,
        zone_id: ZoneId,
        queue_id: String,
        selection: Option<&crate::music_player::selection::SelectionGuard>,
    ) -> Result<()> {
        let mut inner = self.inner.lock().await;
        let apply = || {
            let workspace = inner
                .workspaces
                .entry(zone_id.clone())
                .or_insert_with(|| PersistedZoneWorkspaceState {
                    zone_id,
                    ..Default::default()
                });
            if !workspace.items.iter().any(|item| item.queue_id == queue_id) {
                workspace.items.push(PersistedZoneWorkspaceItem {
                    queue_id: queue_id.clone(),
                });
            }
            workspace.current_queue_id = Some(queue_id.clone());
            workspace.last_active_queue_id = Some(queue_id);
            Ok(())
        };
        match selection {
            Some(selection) => selection.commit(apply),
            None => apply(),
        }
    }

    pub async fn workspace_contains_queue(&self, zone_id: &str, queue_id: &str) -> bool {
        let inner = self.inner.lock().await;
        inner
            .workspaces
            .get(zone_id)
            .map(|workspace| workspace.items.iter().any(|item| item.queue_id == queue_id))
            .unwrap_or(false)
    }

    pub async fn remove_queue(&self, queue_id: &str) {
        let mut inner = self.inner.lock().await;
        inner.pending_builds.remove(queue_id);
        for workspace in inner.workspaces.values_mut() {
            workspace.items.retain(|item| item.queue_id != queue_id);
            if workspace.current_queue_id.as_deref() == Some(queue_id) {
                workspace.current_queue_id = workspace.items.last().map(|item| item.queue_id.clone());
            }
            if workspace.last_active_queue_id.as_deref() == Some(queue_id) {
                workspace.last_active_queue_id = workspace.current_queue_id.clone();
            }
        }
    }

    pub async fn build_persisted_workspace_state(&self, zone_id: &str) -> PersistedZoneWorkspaceState {
        let inner = self.inner.lock().await;
        inner
            .workspaces
            .get(zone_id)
            .cloned()
            .unwrap_or_else(|| PersistedZoneWorkspaceState {
                zone_id: zone_id.to_string(),
                ..Default::default()
            })
    }

    /// Persist a legacy local producer through the shared membership owner.
    /// Holding the original runtime lock prevents another local producer from
    /// replacing the draft between capture and installation of its SQL version.
    pub(crate) async fn persist_workspace(&self, db: &crate::db::AppDb, zone_id: &str) -> Result<()> {
        let mut inner = self.inner.lock().await;
        let desired = inner
            .workspaces
            .get(zone_id)
            .cloned()
            .unwrap_or_else(|| PersistedZoneWorkspaceState {
                zone_id: zone_id.to_owned(),
                ..Default::default()
            });
        match db.commit_zone_workspace_state(&desired) {
            Ok(committed) => {
                inner.workspaces.insert(zone_id.to_owned(), committed);
                Ok(())
            }
            Err(error) => {
                // SQL may have committed before saving playback restore choices
                // failed. Re-read the actual membership; never roll it back.
                if let Ok(Some(config)) = db.get_zone_config(zone_id.to_owned()) {
                    let committed = config.workspace_state.unwrap_or_else(|| PersistedZoneWorkspaceState {
                        zone_id: zone_id.to_owned(),
                        ..Default::default()
                    });
                    inner.workspaces.insert(zone_id.to_owned(), committed);
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn reload_workspace(&self, db: &crate::db::AppDb, zone_id: &str) -> Result<()> {
        let mut inner = self.inner.lock().await;
        let config = db
            .get_zone_config(zone_id.to_owned())?
            .ok_or(lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone)?;
        inner.workspaces.insert(
            zone_id.to_owned(),
            config.workspace_state.unwrap_or_else(|| PersistedZoneWorkspaceState {
                zone_id: zone_id.to_owned(),
                ..Default::default()
            }),
        );
        Ok(())
    }

    pub async fn build_zone_workspace_snapshot(
        &self,
        zone_id: &str,
        queues: &[MusicList],
        current_queue_id: Option<&str>,
        working_order: Option<QueueWorkingOrderSummary>,
    ) -> ZoneWorkspaceSnapshot {
        let workspace = self.build_persisted_workspace_state(zone_id).await;
        let exists = |id: &String| queues.iter().any(|queue| &queue.id == id);
        let selected_queue_id = workspace
            .current_queue_id
            .clone()
            .filter(exists)
            .or_else(|| current_queue_id.map(str::to_string).filter(exists))
            .or_else(|| workspace.last_active_queue_id.clone().filter(exists))
            .or_else(|| workspace.items.iter().map(|item| item.queue_id.clone()).find(exists));
        let mut queue_ids = workspace
            .items
            .iter()
            .map(|item| item.queue_id.clone())
            .collect::<Vec<_>>();
        if let Some(queue_id) = selected_queue_id.as_ref()
            && !queue_ids.iter().any(|candidate| candidate == queue_id)
        {
            queue_ids.push(queue_id.clone());
        }
        let queue_id_set = queue_ids.iter().cloned().collect::<HashSet<_>>();
        let queues_by_id = queues
            .iter()
            .map(|queue| (queue.id.as_str(), queue))
            .collect::<HashMap<_, _>>();
        let mut ordered_queues = queue_ids
            .iter()
            .filter_map(|queue_id| queues_by_id.get(queue_id.as_str()).map(|queue| (*queue).clone()))
            .collect::<Vec<_>>();
        ordered_queues.extend(
            queues
                .iter()
                .filter(|queue| {
                    selected_queue_id.as_deref() == Some(queue.id.as_str()) && !queue_id_set.contains(&queue.id)
                })
                .cloned(),
        );
        ZoneWorkspaceSnapshot {
            revision: workspace.revision,
            zone_id: zone_id.to_string(),
            queues: ordered_queues,
            current_queue_id: selected_queue_id,
            working_order,
            queue_playback_state: None,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
        }
    }

    pub async fn begin_build(
        &self,
        queue_id: MusicListId,
        target: WorkingOrderBuildTarget,
        pending_base_epoch: u64,
        baseline_revision: u64,
    ) -> QueueWorkingOrderSummary {
        let mut inner = self.inner.lock().await;
        let build_generation = inner
            .pending_builds
            .get(&queue_id)
            .map(|pending| pending.build_generation.saturating_add(1))
            .unwrap_or(1);
        let pending = PendingWorkingOrderBuild {
            build_generation,
            target: target.clone(),
            pending_base_epoch,
            baseline_revision,
        };
        inner.pending_builds.insert(queue_id.clone(), pending);
        QueueWorkingOrderSummary {
            queue_id,
            state: WorkingOrderAuthorityState::ShufflePending,
            current_epoch: None,
            origin: None,
            baseline_revision,
            build_generation: Some(build_generation),
            pending_build_target: Some(target),
            pending_base_epoch: Some(pending_base_epoch),
        }
    }

    pub async fn pending_summary(&self, queue_id: &str) -> Option<QueueWorkingOrderSummary> {
        let inner = self.inner.lock().await;
        inner
            .pending_builds
            .get(queue_id)
            .map(|pending| QueueWorkingOrderSummary {
                queue_id: queue_id.to_string(),
                state: WorkingOrderAuthorityState::ShufflePending,
                current_epoch: None,
                origin: None,
                baseline_revision: pending.baseline_revision,
                build_generation: Some(pending.build_generation),
                pending_build_target: Some(pending.target.clone()),
                pending_base_epoch: Some(pending.pending_base_epoch),
            })
    }

    pub async fn ready_or_pending_summary(
        &self,
        queue_id: &str,
        ready_meta: Option<QueueWorkingOrderMeta>,
    ) -> Result<QueueWorkingOrderSummary> {
        if let Some(summary) = self.pending_summary(queue_id).await {
            return Ok(summary);
        }
        ready_summary_from_optional_meta(ready_meta, queue_id)
    }

    pub async fn cancel_pending_build(&self, queue_id: &str) {
        let mut inner = self.inner.lock().await;
        inner.pending_builds.remove(queue_id);
    }

    pub async fn promote_if_current<F>(
        &self,
        queue_id: &str,
        build_generation: u64,
        target: &WorkingOrderBuildTarget,
        pending_base_epoch: u64,
        promote: F,
    ) -> Result<bool>
    where
        F: FnOnce() -> Result<bool>,
    {
        let mut inner = self.inner.lock().await;
        let Some(pending) = inner.pending_builds.get(queue_id) else {
            return Ok(false);
        };
        if pending.build_generation != build_generation
            || pending.target != *target
            || pending.pending_base_epoch != pending_base_epoch
        {
            return Ok(false);
        }
        let promoted = promote()?;
        if promoted {
            inner.pending_builds.remove(queue_id);
        }
        Ok(promoted)
    }
}

pub fn summary_from_meta(meta: QueueWorkingOrderMeta) -> QueueWorkingOrderSummary {
    QueueWorkingOrderSummary {
        queue_id: meta.queue_id,
        state: WorkingOrderAuthorityState::Ready,
        current_epoch: Some(meta.current_epoch),
        origin: Some(meta.origin),
        baseline_revision: meta.baseline_revision,
        build_generation: None,
        pending_build_target: None,
        pending_base_epoch: None,
    }
}

pub fn ready_summary_from_optional_meta(
    meta: Option<QueueWorkingOrderMeta>,
    queue_id: &str,
) -> Result<QueueWorkingOrderSummary> {
    meta.map(summary_from_meta)
        .ok_or_else(|| anyhow!("queue working order not initialized: {queue_id}"))
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use lianyin_share::structs::{
        music_list::{SortField, SortOrder},
        playlist_order::{ShuffleBuildDescriptor, TextSortDescriptor, TextSortTieBreaker},
    };

    use super::*;

    fn text_target(rule_version: u64) -> WorkingOrderBuildTarget {
        WorkingOrderBuildTarget::TextSorted(TextSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
            stable_tie_breaker: TextSortTieBreaker::EntryId,
            rule_key: "default-title".to_string(),
            rule_version,
            locale: None,
            script_rule: None,
        })
    }

    #[tokio::test]
    async fn restored_workspace_keeps_existing_queue_when_new_queue_becomes_current() {
        let runtime = QueueWorkingOrderRuntime::from_persisted_workspaces([PersistedZoneWorkspaceState {
            revision: 0,
            zone_id: "zone-a".to_string(),
            items: vec![PersistedZoneWorkspaceItem {
                queue_id: "queue-a".to_string(),
            }],
            current_queue_id: Some("queue-a".to_string()),
            last_active_queue_id: Some("queue-a".to_string()),
        }]);

        runtime
            .set_workspace_current_queue("zone-a".to_string(), "queue-b".to_string())
            .await;

        assert_eq!(
            runtime.build_persisted_workspace_state("zone-a").await,
            PersistedZoneWorkspaceState {
                revision: 0,
                zone_id: "zone-a".to_string(),
                items: vec![
                    PersistedZoneWorkspaceItem {
                        queue_id: "queue-a".to_string(),
                    },
                    PersistedZoneWorkspaceItem {
                        queue_id: "queue-b".to_string(),
                    },
                ],
                current_queue_id: Some("queue-b".to_string()),
                last_active_queue_id: Some("queue-b".to_string()),
            }
        );
    }

    #[tokio::test]
    async fn low_frequency_rebuild_uses_build_generation_and_target_descriptor() {
        let runtime = QueueWorkingOrderRuntime::new();
        let first = runtime.begin_build("queue-a".to_string(), text_target(1), 7, 11).await;
        let second = runtime.begin_build("queue-a".to_string(), text_target(2), 7, 11).await;

        assert_eq!(first.build_generation, Some(1));
        assert_eq!(second.build_generation, Some(2));
        assert_eq!(second.pending_build_target, Some(text_target(2)));
    }

    #[tokio::test]
    async fn stale_text_sort_build_does_not_override_newer_sort_request() {
        let runtime = QueueWorkingOrderRuntime::new();
        runtime.begin_build("queue-a".to_string(), text_target(1), 0, 0).await;
        runtime.begin_build("queue-a".to_string(), text_target(2), 0, 0).await;
        let called = Arc::new(AtomicUsize::new(0));
        let called_for_promote = called.clone();

        let promoted = runtime
            .promote_if_current("queue-a", 1, &text_target(1), 0, move || {
                called_for_promote.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            })
            .await
            .unwrap();

        assert!(!promoted);
        assert_eq!(called.load(Ordering::SeqCst), 0);
        assert_eq!(
            runtime.pending_summary("queue-a").await.unwrap().build_generation,
            Some(2)
        );
    }

    #[tokio::test]
    async fn text_sort_descriptor_rule_change_stales_old_build() {
        let runtime = QueueWorkingOrderRuntime::new();
        runtime.begin_build("queue-a".to_string(), text_target(1), 0, 0).await;
        runtime.begin_build("queue-a".to_string(), text_target(2), 0, 0).await;

        let promoted = runtime
            .promote_if_current("queue-a", 2, &text_target(1), 0, || Ok(true))
            .await
            .unwrap();

        assert!(!promoted);
        assert!(runtime.pending_summary("queue-a").await.is_some());
    }

    #[tokio::test]
    async fn low_frequency_rebuild_stales_when_base_ready_epoch_changes() {
        let runtime = QueueWorkingOrderRuntime::new();
        runtime.begin_build("queue-a".to_string(), text_target(1), 3, 0).await;

        let promoted = runtime
            .promote_if_current("queue-a", 1, &text_target(1), 4, || Ok(true))
            .await
            .unwrap();

        assert!(!promoted);
        assert!(runtime.pending_summary("queue-a").await.is_some());
    }

    #[tokio::test]
    async fn shuffle_ready_promotes_only_when_epoch_and_baseline_match() {
        let runtime = QueueWorkingOrderRuntime::new();
        let target = WorkingOrderBuildTarget::ShuffleGenerated(ShuffleBuildDescriptor {
            seed: 42,
            baseline_revision: 5,
            baseline_len: 10,
        });
        runtime.begin_build("queue-a".to_string(), target.clone(), 2, 5).await;

        let promoted = runtime
            .promote_if_current("queue-a", 1, &target, 2, || Ok(true))
            .await
            .unwrap();

        assert!(promoted);
        assert!(runtime.pending_summary("queue-a").await.is_none());
    }
}
