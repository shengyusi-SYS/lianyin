//! Mounted UI owners contribute current viewing demands. Playback's selected
//! target remains independently owned by the backend. All shown cards, details
//! and Queue owners contribute to one complete demand.
use bevy::{
    ecs::{change_detection::Tick, system::SystemParam},
    prelude::*,
};
use lianyin_share::structs::{
    music::MusicListEntryId,
    zone_control::{ZoneQueueRef, ZoneTarget},
};

use crate::{
    playback_ingress::interests::ZoneInterestPublisher,
    router_setup::PageNavigationState,
    ui::{
        view::playlist::{
            PlaylistAuthorityIdentity, PlaylistCurrentSort, PlaylistPageSourceContext, surface::QueueSurfaces,
        },
        widget::{
            pooled_music_list::{MusicListDataSource, MusicListProjection, MusicListSources, PooledMusicData},
            zone_members::ZoneClientDialogBody,
            zone_popup::native::NativeExpandedTarget,
        },
    },
};

/// Mount on every card whose complete Target is displayed. Hidden ancestors
/// withdraw it without destroying retained card entities or expanded content.
#[derive(Component, Clone)]
pub(crate) struct ZoneViewTarget(pub(crate) ZoneTarget);

pub(super) fn install(app: &mut App) {
    app.add_systems(PostUpdate, publish_views);
}

struct ObservedQueue {
    owner: Entity,
    authority_revision: u64,
    queue: ZoneQueueRef,
    source: Option<(Tick, Option<Tick>)>,
    entries: Vec<MusicListEntryId>,
}

#[derive(SystemParam)]
struct QueueEntryWindows<'w, 's> {
    rows: Query<'w, 's, (Entity, &'static ui_widget::PooledListItem, &'static PooledMusicData)>,
    changed_rows: Query<
        'w,
        's,
        (),
        (
            With<ui_widget::PooledListItem>,
            With<PooledMusicData>,
            Or<(
                Changed<ui_widget::PooledListItem>,
                Changed<PooledMusicData>,
                Changed<ChildOf>,
            )>,
        ),
    >,
    removed_slots: RemovedComponents<'w, 's, ui_widget::PooledListItem>,
    removed_data: RemovedComponents<'w, 's, PooledMusicData>,
    source_changes: Query<
        'w,
        's,
        (
            Ref<'static, MusicListDataSource>,
            Option<Ref<'static, MusicListProjection>>,
        ),
    >,
    sources: MusicListSources<'w, 's>,
    cached: Local<'s, Option<ObservedQueue>>,
}

impl QueueEntryWindows<'_, '_> {
    fn update(&mut self, active: Option<(Entity, u64, &ZoneTarget, &str)>) -> Option<&ObservedQueue> {
        let slots_removed = self.removed_slots.read().count() != 0;
        let data_removed = self.removed_data.read().count() != 0;
        let Some((owner, authority_revision, target, queue_id)) = active else {
            *self.cached = None;
            return None;
        };
        let source = self.source_changes.get(owner).ok().map(|(source, projection)| {
            (
                source.last_changed(),
                projection.map(|projection| projection.last_changed()),
            )
        });
        if self.cached.as_ref().is_none_or(|cached| {
            cached.owner != owner
                || cached.authority_revision != authority_revision
                || cached.queue.target != *target
                || cached.queue.queue_id != queue_id
                || cached.source != source
        }) || slots_removed
            || data_removed
            || !self.changed_rows.is_empty()
        {
            *self.cached = Some(ObservedQueue {
                owner,
                authority_revision,
                queue: ZoneQueueRef {
                    target: target.clone(),
                    queue_id: queue_id.to_owned(),
                },
                source,
                entries: queue_entry_window(owner, &self.rows, &self.sources),
            });
        }
        self.cached.as_ref()
    }
}

fn queue_entry_window(
    owner: Entity,
    rows: &Query<(
        Entity,
        &ui_widget::PooledListItem,
        &crate::ui::widget::pooled_music_list::PooledMusicData,
    )>,
    sources: &crate::ui::widget::pooled_music_list::MusicListSources,
) -> Vec<MusicListEntryId> {
    // The existing observation contract permits 256 entries. Half-window
    // alignment lets neighboring row rebindings share one metadata demand.
    const LIMIT: usize = 256;
    let mut first = usize::MAX;
    let mut last = 0;
    let mut entries = Vec::new();
    for (row, binding, data) in rows {
        if let Some(index) = binding.data_index
            && sources.owner(row) == Some(owner)
            && let Some(track) = &data.0.playlist_track
        {
            first = first.min(index);
            last = last.max(index);
            entries.push(track.entry_id.clone());
        }
    }
    entries.sort();
    entries.dedup();
    entries.truncate(LIMIT);
    if entries.is_empty() || last - first >= LIMIT {
        return entries;
    }
    let start = (first / (LIMIT / 2) * (LIMIT / 2)).max(last.saturating_sub(LIMIT - 1));
    let mut surrounding = (start..start.saturating_add(LIMIT))
        .filter_map(|slot| sources.display_item(owner, slot)?.playlist_track.as_ref())
        .map(|track| &track.entry_id)
        .filter(|entry| entries.binary_search(entry).is_err())
        .take(LIMIT - entries.len())
        .cloned()
        .collect::<Vec<_>>();
    // Bound rows take priority while a reordered source is being rebound.
    // No catalog ID substitutes for their retained Queue entry identities.
    entries.append(&mut surrounding);
    entries.sort();
    entries.dedup();
    entries
}

fn publish_views(
    navigation: Option<Res<PageNavigationState>>,
    surfaces: QueueSurfaces,
    pages: Query<(
        &PlaylistAuthorityIdentity,
        &PlaylistCurrentSort,
        &PlaylistPageSourceContext,
    )>,
    dialogs: Query<(Entity, &ZoneClientDialogBody)>,
    expanded: Query<(Entity, &NativeExpandedTarget)>,
    cards: Query<(Entity, &ZoneViewTarget)>,
    parents: Query<&ChildOf>,
    nodes: Query<&Node>,
    visibility: Query<&Visibility>,
    mut windows: QueueEntryWindows,
    publisher: Option<Res<ZoneInterestPublisher>>,
) {
    let Some(publisher) = publisher else { return };
    if navigation.as_ref().is_some_and(|navigation| navigation.has_pending()) {
        windows.update(None);
        return;
    }
    let shown = |entity| {
        std::iter::once(entity)
            .chain(parents.iter_ancestors(entity))
            .all(|ancestor| {
                nodes.get(ancestor).map_or(true, |node| node.display != Display::None)
                    && visibility
                        .get(ancestor)
                        .map_or(true, |visible| *visible != Visibility::Hidden)
            })
    };
    let owner = surfaces.active_container().filter(|owner| shown(*owner));
    let queue = owner.and_then(|owner| {
        let (authority, current, source) = pages.get(owner).ok()?;
        let target = authority.authority.target()?;
        // A retained old list may still be displayed while a new page load
        // runs. Do not attach its Queue ID to the new target.
        (source.source_target == *target
            && source.authority_revision == authority.control_authority_revision
            && source.queue_id == current.playlist_id)
            .then_some((
                owner,
                authority.control_authority_revision,
                target,
                current.playlist_id.as_str(),
            ))
    });
    let observed = windows.update(queue);
    let targets = dialogs
        .iter()
        .filter(|(entity, _)| shown(*entity))
        .filter_map(|(_, dialog)| dialog.details_target())
        .chain(
            expanded
                .iter()
                .filter(|(entity, demand)| nodes.contains(demand.owner) && shown(*entity) && shown(demand.owner))
                .map(|(_, demand)| &demand.target),
        )
        .chain(
            cards
                .iter()
                .filter(|(entity, _)| shown(*entity))
                .map(|(_, demand)| &demand.0),
        )
        .collect();
    publisher.publish_observed(
        observed.map(|view| &view.queue),
        observed.map_or(&[], |view| &view.entries),
        targets,
    );
}

#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{invoke_sender::InvokeSender, playback_ingress::interests};
    use lianyin_share::structs::{invoke::Ivk, zone_control::ZoneViewInterests};

    async fn receive(receiver: &mut tokio::sync::mpsc::Receiver<Ivk>) -> ZoneViewInterests {
        let Ivk::SetZoneViewInterests(reply, interests) =
            tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("production aggregation publishes the typed Invoke")
        };
        reply.send(Ok(())).unwrap();
        interests
    }

    // T1: actual Bevy schedule/owner hierarchy -> watch -> typed Invoke. No UI
    // page or network fixture is needed to verify demand lifetime and union.
    #[tokio::test]
    async fn multizone_observation_visible_owners_union_and_release_independently() {
        let (ivk_tx, mut receiver) = tokio::sync::mpsc::channel(8);
        let mut app = App::new();
        let backend_owner = InvokeSender { ivk_tx };
        app.insert_resource(interests::spawn(&tokio::runtime::Handle::current(), &backend_owner));
        install(&mut app);
        let a = crate::zone_test_support::target("a");
        let b = crate::zone_test_support::target("b");
        let first = app.world_mut().spawn(Node::default()).id();
        let second = app.world_mut().spawn(Node::default()).id();
        app.world_mut().spawn((ChildOf(first), ZoneViewTarget(a.clone())));
        app.world_mut().spawn((ChildOf(second), ZoneViewTarget(a.clone())));
        let expanded = app.world_mut().spawn((ChildOf(first), Node::default())).id();
        app.world_mut().entity_mut(expanded).insert(NativeExpandedTarget {
            owner: expanded,
            target: b.clone(),
        });
        app.update();
        assert_eq!(receive(&mut receiver).await.targets, vec![a.clone(), b.clone()]);
        app.world_mut().get_mut::<Node>(first).unwrap().display = Display::None;
        app.update();
        assert_eq!(receive(&mut receiver).await.targets, vec![a.clone()]);
        app.world_mut().get_mut::<Node>(first).unwrap().display = Display::Flex;
        app.update();
        assert_eq!(receive(&mut receiver).await.targets, vec![a.clone(), b]);
        app.world_mut().despawn(first);
        app.update();
        assert_eq!(receive(&mut receiver).await.targets, vec![a]);
        app.world_mut().despawn(second);
        app.update();
        assert!(receive(&mut receiver).await.targets.is_empty());
    }
}
