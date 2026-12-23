//! A pending-request read belongs to one page instance. A notification invalidates
//! older reads, including the pending part of a larger device-list response.
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::invoke::{InvokeSenderTrait, PendingRequestInfo};

use crate::plugin::AsyncTask;

#[derive(Component, Default)]
pub(super) struct PendingReads {
    revision: u64,
    pub(super) queued_area: Option<Entity>,
}

pub(super) struct PendingRead {
    owner: Entity,
    revision: u64,
}

impl PendingReads {
    pub(super) fn current(&self, owner: Entity) -> PendingRead {
        PendingRead {
            owner,
            revision: self.revision,
        }
    }

    pub(super) fn advance(&mut self, owner: Entity) -> PendingRead {
        self.revision = self.revision.wrapping_add(1);
        self.current(owner)
    }
}

impl PendingRead {
    pub(super) fn is_current(&self, world: &World) -> bool {
        world
            .get::<PendingReads>(self.owner)
            .is_some_and(|reads| reads.revision == self.revision)
    }

    /// None means the read failed. Only a successful empty snapshot clears requests.
    pub(super) fn task(
        self,
        apply: impl FnOnce(&mut World, Option<Vec<PendingRequestInfo>>) + Send + Sync + 'static,
    ) -> AsyncTask {
        AsyncTask::spawn(async move |sender| {
            let result = sender
                .get_pending_requests()
                .await
                .inspect_err(|error| warn!(%error, "Pending request refresh failed"))
                .ok()
                .map(|response| response.requests);
            let mut commands = CommandQueue::default();
            commands.push(move |world: &mut World| {
                if self.is_current(world) {
                    apply(world, result);
                }
            });
            Ok(commands)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_refresh_invalidates_older_reads_only_on_its_own_page() {
        let mut world = World::new();
        let mut page = world.spawn(PendingReads::default());
        let owner = page.id();
        let mut reads = page.get_mut::<PendingReads>().unwrap();
        let initial = reads.current(owner);
        let refresh = reads.advance(owner);
        let latest = reads.advance(owner);
        let other = world.spawn(PendingReads::default()).id();
        let independent = world.get::<PendingReads>(other).unwrap().current(other);

        assert!(!initial.is_current(&world));
        assert!(!refresh.is_current(&world));
        assert!(latest.is_current(&world));
        world.despawn(owner);
        assert!(!latest.is_current(&world));
        assert!(independent.is_current(&world));
    }
}
