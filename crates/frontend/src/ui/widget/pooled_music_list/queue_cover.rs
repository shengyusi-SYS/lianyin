//! Queue artwork is optional. A fast fling should leave work proportional to
//! the visible slots, not to every song that passed through them.
use super::*;
use lianyin_share::structs::{invoke::EnsureZoneEntryCoverInvoke, zone_control::ZoneEntryRef};

// Keep the wait on the bound slot. Scrolling the slot away discards the wait
// without a timer, a pending entry list or a task to cancel.
pub(super) fn ready(
    cover: &mut Mut<PooledMusicCover>,
    visible: bool,
    now: Instant,
    demand: Option<&mut UiUpdateDemand>,
) -> bool {
    let CoverLoad::ZoneMiss(since) = cover.load else {
        return false;
    };
    if !visible {
        if since.is_some() {
            cover.load = CoverLoad::ZoneMiss(None);
        }
        return false;
    }
    if since.is_none() {
        cover.load = CoverLoad::ZoneMiss(Some(now));
    }
    let deadline = since.unwrap_or(now) + Duration::from_millis(120);
    if now >= deadline {
        return true;
    }
    if let Some(demand) = demand {
        demand.wake_at(deadline);
    }
    false
}

fn entry_for_slot(sources: &MusicListSources, scope: Entity) -> Option<ZoneEntryRef> {
    let queue = sources.get(scope)?.zone_queue.as_ref()?;
    // Duplicate songs in one queue can have different entries.
    let track = sources.rows.bound(scope)?.0.playlist_track.as_ref()?;
    if track.playlist_id != queue.queue_id {
        return None;
    }
    Some(ZoneEntryRef {
        target: queue.target.clone(),
        queue_id: queue.queue_id.clone(),
        entry_id: track.entry_id.clone(),
    })
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Hash(String),
    Discover(ZoneEntryRef),
}

#[derive(Default)]
pub(super) struct Requests(HashSet<Key>);

impl Requests {
    pub(super) fn full(&self) -> bool {
        self.0.len() >= 4
    }

    pub(super) fn start(
        &mut self,
        commands: &mut Commands,
        sources: &MusicListSources,
        entity: Entity,
        hash: &str,
    ) -> bool {
        let Some(entry) = entry_for_slot(sources, entity) else {
            return false;
        };
        let key = if hash.is_empty() {
            Key::Discover(entry.clone())
        } else {
            Key::Hash(hash.to_owned())
        };
        if !self.0.insert(key.clone()) {
            return false;
        }
        let request = EnsureZoneEntryCoverInvoke {
            entry,
            expected_cover_hash: hash.to_owned(),
        };
        commands.trigger(AsyncTask::spawn(async move |sender| {
            // The existing download/metadata events publish successful covers.
            // On failure keep the placeholder until a new binding or update.
            let _ = sender.ensure_zone_entry_cover(request).await;
            let mut commands = CommandQueue::default();
            commands.push(move |world: &mut World| {
                world.resource_mut::<CoverLoadChannel>().queue_requests.0.remove(&key);
            });
            Ok(commands)
        }));
        true
    }
}
