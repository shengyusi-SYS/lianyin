//! One-shot navigation to the playing Queue and its explicit browse choice.
use super::*;
use crate::ui::widget::pooled_music_list::{MusicListFilter, MusicListProjection};
use bevy::ecs::system::SystemParam;
use bevy_ui_router::prelude::NavigationRequestId;
use lianyin_share::structs::zone_control::ZoneQueueRef;

#[derive(Component)]
pub(super) struct LocatePlayingQueue(pub(super) ZoneQueueRef);

#[derive(Resource)]
pub(super) struct RoutedLocate {
    request: NavigationRequestId,
    queue: ZoneQueueRef,
}

pub(super) fn playing_queue(projection: &CurrentZonePlaybackProjection) -> Option<ZoneQueueRef> {
    Some(ZoneQueueRef {
        target: projection.target()?.clone(),
        queue_id: projection.snapshot()?.music_list_id.clone()?,
    })
}

/// Resolve at command application, when both the active page and click may
/// have changed. Manual location supersedes any automatic request.
pub(super) fn take_playing_queue(world: &mut World, owner: Entity, request: Option<u64>) -> Option<ZoneQueueRef> {
    if !surface::is_active(world, owner) {
        return None;
    }
    let playback = world.get_resource::<CurrentZonePlaybackProjection>()?;
    if request.is_some() && playback.ready_queue_entry() != request {
        return None;
    }
    let queue = playing_queue(playback)?;
    CurrentZonePlaybackProjection::dismiss_queue_entry(world);
    Some(queue)
}

pub(super) fn on_click(ev: On<ui_widget::TapActivate>, buttons: Query<&PlaylistLocateButton>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.event_target()) else {
        return;
    };
    let owner = button.container_id;
    commands.queue(move |world: &mut World| {
        let Some(queue) = take_playing_queue(world, owner, None) else {
            return;
        };
        let choice = queue.clone();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            selector::save_browse_queue(ivk, choice, None).await
        }));
        if world
            .get::<MusicListDataSource>(owner)
            .is_some_and(|data| data.zone_queue.as_ref() == Some(&queue))
        {
            world.entity_mut(owner).insert(LocatePlayingQueue(queue));
        } else if world.get::<native::NativeQueue>(owner).is_some() {
            surface::show_playing_queue(world, owner, queue);
        } else {
            let location = page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", queue.queue_id.clone())]));
            if let Some(Ok(request)) = with_page_navigation(world, |nav| nav.replace(location)) {
                world.insert_resource(RoutedLocate { request, queue });
            }
        }
    });
}

pub(super) fn deliver_routed_locate(
    pending: Res<RoutedLocate>,
    navigation: Res<PageNavigationState>,
    surfaces: surface::QueueSurfaces,
    mut commands: Commands,
) {
    let latest = navigation.is_latest_request(pending.request);
    if latest && navigation.has_pending() {
        return;
    }
    commands.remove_resource::<RoutedLocate>();
    if latest
        && navigation.current().is_some_and(|page| {
            page.route_id == R_PLAYLIST_DETAIL && page.params.raw("id") == Some(pending.queue.queue_id.as_str())
        })
        && let Some(owner) = surfaces.active_container()
    {
        commands.entity(owner).insert(LocatePlayingQueue(pending.queue.clone()));
    }
}

#[derive(SystemParam)]
pub(super) struct PendingLocate<'w, 's> {
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    surfaces: surface::QueueSurfaces<'w, 's>,
    pages: Query<
        'w,
        's,
        (
            &'static LocatePlayingQueue,
            &'static MusicListDataSource,
            Option<&'static MusicListFilter>,
            Option<&'static MusicListProjection>,
        ),
    >,
}

impl PendingLocate<'_, '_> {
    /// Consume the request against the installed window and its visible order.
    /// A song change in the same Queue settles on the latest explicit entry.
    pub(super) fn apply(
        &self,
        owner: Entity,
        list_entity: Entity,
        list: &PooledList,
        visible_height: f32,
        scroll: Vec2,
        commands: &mut Commands,
    ) -> bool {
        let Ok((request, data, filter, visible)) = self.pages.get(owner) else {
            return false;
        };
        if self.surfaces.active_owner(owner).is_none() {
            commands.entity(owner).remove::<LocatePlayingQueue>();
            return false;
        }
        let cursor = self.projection.as_deref().and_then(|projection| {
            (data.zone_queue.as_ref() == Some(&request.0) && playing_queue(projection).as_ref() == Some(&request.0))
                .then(|| projection.snapshot()?.play_cursor.as_ref())
                .flatten()
        });
        if let Some(PlayCursor::ExplicitEntry { entry_id }) = cursor
            && let Some(canonical) = data.items.iter().position(|item| {
                item.playlist_track
                    .as_ref()
                    .is_some_and(|track| &track.entry_id == entry_id)
            })
        {
            let index = if filter.is_some_and(|filter| !filter.query.trim().is_empty()) {
                let Some(visible) = visible else { return true };
                let Some(index) = visible.visible_index(canonical) else {
                    commands.queue(move |world: &mut World| clear_search(world, owner));
                    return true;
                };
                index
            } else {
                if list.total_count != data.items.len() {
                    return true;
                }
                canonical
            };
            let top = calculate_item_top(index, list.item_height, list.gap);
            if top < scroll.y || top + list.item_height > scroll.y + visible_height {
                scroll_to_row(commands, list_entity, scroll.x, top);
            }
            commands.entity(owner).remove::<LocatePlayingQueue>();
            return true;
        }
        commands.entity(owner).remove::<LocatePlayingQueue>();
        false
    }
}

pub(super) fn scroll_to_row(commands: &mut Commands, entity: Entity, x: f32, top: f32) {
    // Use the viewport's scroll range, including the space reserved after the last row.
    commands.trigger(ui_widget::ScrollToOffset {
        entity,
        offset: Vec2::new(x, top),
        behavior: ui_widget::ScrollBehavior::Instant,
    });
}

pub(super) fn clear_search(world: &mut World, owner: Entity) {
    native::clear_search(world, owner);
    if let Some(mut filter) = world.get_mut::<MusicListFilter>(owner)
        && !filter.query.is_empty()
    {
        filter.query.clear();
    }
}
