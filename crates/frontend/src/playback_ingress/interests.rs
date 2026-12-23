//! One latest-demand channel and one serialized Invoke publisher. UI visibility
//! changes the same input as mounted owners; it never sends a competing setter.
use std::sync::atomic::{AtomicU64, Ordering};

use bevy::prelude::Resource;
use lianyin_share::structs::{
    invoke::InvokeSenderTrait,
    music::MusicListEntryId,
    zone_control::{ZoneQueueRef, ZoneTarget, ZoneViewInterests},
};
use tokio::{runtime::Handle, sync::watch};

use crate::invoke_sender::InvokeSender;

// GUI reconstruction in the same process cannot restart below accepted demand.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct Demand {
    views: ZoneViewInterests,
    visible: bool,
    generation: u64,
}

#[derive(Resource, Clone)]
pub(crate) struct ZoneInterestPublisher(watch::Sender<Demand>);

impl ZoneInterestPublisher {
    pub(crate) fn displays(&self, target: &lianyin_share::structs::zone_control::ZoneTarget) -> bool {
        let demand = self.0.borrow();
        demand.visible
            && (demand.views.targets.contains(target)
                || demand.views.queue.as_ref().is_some_and(|queue| &queue.target == target))
    }

    pub(crate) fn has_displayed_views(&self) -> bool {
        let demand = self.0.borrow();
        demand.visible && (!demand.views.targets.is_empty() || demand.views.queue.is_some())
    }
    pub(crate) fn publish_observed(
        &self,
        queue: Option<&ZoneQueueRef>,
        entries: &[MusicListEntryId],
        mut targets: Vec<&ZoneTarget>,
    ) {
        ZoneViewInterests::normalize_targets(&mut targets);
        {
            let current = self.0.borrow();
            if current.views.targets.iter().eq(targets.iter().copied())
                && current.views.queue.as_ref() == queue
                && current.views.queue_entries == entries
            {
                return;
            }
        }
        self.publish_normalized(ZoneViewInterests {
            targets: targets.into_iter().cloned().collect(),
            queue: queue.cloned(),
            queue_entries: entries.to_vec(),
            ..Default::default()
        });
    }

    #[cfg(test)]
    pub(crate) fn publish(&self, mut views: ZoneViewInterests) {
        views.generation = 0;
        views.normalize();
        self.publish_normalized(views);
    }

    fn publish_normalized(&self, views: ZoneViewInterests) {
        self.0.send_if_modified(|demand| {
            if demand.views == views {
                return false;
            }
            demand.views = views;
            demand.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            true
        });
    }

    /// T3's application visibility input preserves mounted owners for resuming.
    pub(crate) fn set_visible(&self, visible: bool) {
        self.0.send_if_modified(|demand| {
            let changed = demand.visible != visible;
            demand.visible = visible;
            if changed {
                demand.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            }
            changed
        });
    }

    /// Actual GUI exit, not a mobile pause. Cleanup uses the same publisher.
    pub(crate) fn clear(&self) {
        self.0.send_if_modified(|demand| {
            if !demand.visible && demand.views == ZoneViewInterests::default() {
                return false;
            }
            demand.views = ZoneViewInterests::default();
            demand.visible = false;
            demand.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            true
        });
    }
}

impl Drop for ZoneInterestPublisher {
    fn drop(&mut self) {
        if self.0.sender_count() == 1 {
            self.clear();
        }
    }
}

pub(crate) fn spawn(runtime: &Handle, sender: &InvokeSender) -> ZoneInterestPublisher {
    let (owner, mut latest) = watch::channel(Demand {
        views: ZoneViewInterests::default(),
        visible: true,
        generation: 0,
    });
    // Idle demand processing owns neither the backend intake nor a demand
    // sender. Only an actual Invoke temporarily upgrades the backend sender.
    let weak = sender.ivk_tx.downgrade();
    runtime.spawn(async move {
        let mut previous = ZoneViewInterests::default();
        while latest.changed().await.is_ok() {
            let (mut next, generation) = {
                let demand = latest.borrow_and_update();
                let views = if demand.visible {
                    demand.views.clone()
                } else {
                    ZoneViewInterests::default()
                };
                (views, demand.generation)
            };
            if next != previous {
                previous = next.clone();
                // Assigned when demand changes, so delayed cleanup from an old
                // GUI cannot overtake a newer GUI's demand at the manager.
                next.generation = generation;
                let Some(ivk_tx) = weak.upgrade() else { break };
                let sender = InvokeSender { ivk_tx };
                if let Err(error) = sender.set_zone_view_interests(next).await {
                    tracing::debug!(%error, "Zone view demand publication ended with backend shutdown");
                }
            }
        }
    });
    ZoneInterestPublisher(owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{invoke::Ivk, zone_control::ZoneTarget};
    use tokio::sync::mpsc;

    async fn receive(receiver: &mut mpsc::Receiver<Ivk>) -> ZoneViewInterests {
        let Ivk::SetZoneViewInterests(reply, interests) =
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("only the typed interest Invoke is published")
        };
        reply.send(Ok(())).unwrap();
        interests
    }

    fn views(targets: Vec<ZoneTarget>) -> ZoneViewInterests {
        ZoneViewInterests {
            targets,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn multizone_observation_interest_publisher_coalesces_and_shares_visibility_input() {
        let (ivk_tx, mut receiver) = mpsc::channel(8);
        let backend_owner = InvokeSender { ivk_tx };
        let publisher = spawn(&Handle::current(), &backend_owner);
        let a = crate::zone_test_support::target("a");
        let b = crate::zone_test_support::target("b");
        publisher.publish(views(vec![b.clone(), a.clone(), b.clone()]));
        let first = receive(&mut receiver).await;
        assert_eq!(first.targets, vec![a.clone(), b.clone()]);

        // Hold the actual Invoke response while multiple owners change demand.
        publisher.publish(views(vec![a.clone()]));
        let Ivk::SetZoneViewInterests(reply, second) =
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!()
        };
        publisher.publish(views(vec![b.clone()]));
        publisher.publish(views(vec![a.clone(), b.clone()]));
        publisher.set_visible(false);
        reply.send(Ok(())).unwrap();
        let hidden = receive(&mut receiver).await;
        assert!(hidden.targets.is_empty());
        assert!(hidden.generation > second.generation);
        publisher.set_visible(true);
        assert_eq!(receive(&mut receiver).await.targets, vec![a, b]);
        publisher.clear();
        assert!(receive(&mut receiver).await.targets.is_empty());
        drop(publisher);
        drop(backend_owner);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .is_none(),
            "the task owns no strong publisher"
        );
    }

    #[tokio::test]
    async fn multizone_observation_interest_owner_drop_withdraws_demand() {
        let (ivk_tx, mut receiver) = mpsc::channel(8);
        let backend_owner = InvokeSender { ivk_tx };
        let publisher = spawn(&Handle::current(), &backend_owner);
        publisher.publish(views(vec![crate::zone_test_support::target("a")]));
        assert_eq!(receive(&mut receiver).await.targets.len(), 1);
        drop(publisher);
        assert!(receive(&mut receiver).await.targets.is_empty());
        drop(backend_owner);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn multizone_observation_idle_publisher_does_not_keep_backend_alive() {
        let (ivk_tx, mut receiver) = mpsc::channel(8);
        let backend_owner = InvokeSender { ivk_tx };
        let publisher = spawn(&Handle::current(), &backend_owner);
        drop(backend_owner);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .is_none(),
            "the idle task owns only a WeakSender"
        );
        publisher.publish(views(vec![crate::zone_test_support::target("a")]));
        drop(publisher);
    }

    #[tokio::test]
    async fn multizone_observation_delayed_gui_cleanup_cannot_overtake_new_gui() {
        let (ivk_tx, mut receiver) = mpsc::channel(8);
        let backend_owner = InvokeSender { ivk_tx };
        let old = spawn(&Handle::current(), &backend_owner);
        old.publish(views(vec![crate::zone_test_support::target("a")]));
        let Ivk::SetZoneViewInterests(old_reply, _) =
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!()
        };
        old.clear();
        let new = spawn(&Handle::current(), &backend_owner);
        new.publish(views(vec![crate::zone_test_support::target("b")]));
        let new_views = receive(&mut receiver).await;
        old_reply.send(Ok(())).unwrap();
        let cleanup = receive(&mut receiver).await;
        assert!(cleanup.targets.is_empty());
        assert!(
            cleanup.generation < new_views.generation,
            "manager rejects the delayed old cleanup"
        );
    }
}
