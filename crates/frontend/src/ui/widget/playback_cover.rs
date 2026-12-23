//! Entity-local cover identity shared by the playback bar and Zone popup.
use bevy::{asset::AssetId, prelude::*};
use image::DynamicImage;

use super::control_bar::{UiControlBarCover, UiZoneId};
use super::cover_images::{CoverImages, CoverLoadResult};
use crate::playback_media::PlaybackMediaSource;
use crate::ui::view::player::{CoverPalette, cached_cover_palette, cover_palette, load_cover_palette};
use crate::{ResourceClientCtx, plugin::AsyncTask};

#[derive(Component, Default, Clone)]
pub(crate) struct PlaybackCoverPlaceholder;

#[derive(Component)]
pub(super) struct PendingPlaybackCover {
    request_id: u64,
    zone_id: String,
    hash: String,
}

impl PendingPlaybackCover {
    pub(super) fn matches(&self, zone_id: &str, hash: &str) -> bool {
        self.zone_id == zone_id && self.hash == hash
    }
}

#[derive(Resource)]
pub(crate) struct PlaybackCoverLoads {
    sender: crossbeam_channel::Sender<CoverLoadResult>,
    receiver: crossbeam_channel::Receiver<CoverLoadResult>,
}
impl Default for PlaybackCoverLoads {
    fn default() -> Self {
        let (sender, receiver) = crossbeam_channel::unbounded();
        Self { sender, receiver }
    }
}

#[derive(Component)]
pub(crate) struct PlaybackCoverBinding {
    zone_id: String,
    hash: String,
    image: AssetId<Image>,
    pub(super) palette: Option<CoverPalette>,
}

impl PlaybackCoverBinding {
    pub(super) fn matches(&self, zone_id: &str, hash: &str) -> bool {
        self.zone_id == zone_id && self.hash == hash
    }
}

#[derive(Component, Clone, PartialEq)]
pub(crate) struct RemotePlaybackCover {
    pub observation_generation: u64,
    pub active: bool,
    pub available: bool,
    pub source: PlaybackMediaSource,
    pub hash: String,
    pub attempted: bool,
}

pub(crate) fn cover_is_bound(world: &World, entity: Entity, zone_id: &str, hash: &str) -> bool {
    world.get::<PlaybackCoverBinding>(entity).is_some_and(|binding| {
        binding.matches(zone_id, hash)
            && world
                .get::<ImageNode>(entity)
                .is_some_and(|node| node.image.id() == binding.image)
    })
}

// A bar and a Zone card may bind the same artwork at different times.
// Only the image installed on this parent controls its own placeholder.
fn sync_placeholder(world: &mut World, entity: Entity) {
    let Some(placeholder) = world.get::<Children>(entity).and_then(|children| {
        children
            .iter()
            .find(|&child| world.get::<PlaybackCoverPlaceholder>(child).is_some())
    }) else {
        return;
    };
    let next = if world.get::<ImageNode>(entity).is_some() {
        Visibility::Hidden
    } else {
        Visibility::Visible
    };
    if let Some(mut visibility) = world.get_mut::<Visibility>(placeholder) {
        visibility.set_if_neq(next);
    }
}

pub(crate) fn clear_cover(world: &mut World, entity: Entity) {
    if let Ok(mut target) = world.get_entity_mut(entity) {
        target.remove::<(ImageNode, PlaybackCoverBinding, PendingPlaybackCover)>();
        sync_placeholder(world, entity);
    }
}

/// Check actual targets before joining the shared disk/decode task. A failed
/// completion releases the pending marker so the existing retry paths remain usable.
pub(crate) fn sync_cover_images(
    world: &mut World,
    entities: &[Entity],
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) -> bool {
    request_cover_images(world, entities, zone_id, hash, load, false)
}

pub(crate) fn refresh_cover_images(
    world: &mut World,
    entities: &[Entity],
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) -> bool {
    request_cover_images(world, entities, zone_id, hash, load, true)
}

fn request_cover_images(
    world: &mut World,
    entities: &[Entity],
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
    refresh: bool,
) -> bool {
    if hash.is_empty() {
        for &entity in entities {
            clear_cover(world, entity);
        }
        return !entities.is_empty();
    }
    let mut missing = false;
    let mut pending = Vec::new();
    for &entity in entities {
        if cover_is_bound(world, entity, zone_id, hash) {
            continue;
        }
        missing = true;
        if refresh
            || !world
                .get::<PendingPlaybackCover>(entity)
                .is_some_and(|request| request.matches(zone_id, hash))
        {
            pending.push(entity);
        }
    }
    if pending.is_empty() {
        return missing;
    }
    let Some(runtime) = world.get_resource::<ResourceClientCtx>().map(|ctx| ctx.rt.clone()) else {
        return missing;
    };
    world.init_resource::<CoverImages>();
    world.init_resource::<PlaybackCoverLoads>();
    let sender = world.resource::<PlaybackCoverLoads>().sender.clone();
    let palette_hash = pending
        .iter()
        .any(|entity| world.get::<UiControlBarCover>(*entity).is_some())
        .then(|| hash.to_owned());
    // Score the already decoded cover when this request owns the disk load.
    let mut load = Some(move || {
        let image = load()?;
        if let Some(hash) = palette_hash {
            cover_palette(&hash, &image);
        }
        Some(image)
    });
    for entity in pending {
        if let Ok(mut target) = world.get_entity_mut(entity) {
            target.remove::<(ImageNode, PlaybackCoverBinding)>();
        } else {
            continue;
        }
        sync_placeholder(world, entity);
        let request_id = {
            let mut covers = world.resource_mut::<CoverImages>();
            if let Some(load) = load.take() {
                if refresh {
                    covers.refresh_with_load(hash, entity, &sender, &runtime, load)
                } else {
                    covers.request_with_load(hash, entity, &sender, &runtime, load)
                }
            } else {
                covers.request(hash, entity, &sender, &runtime)
            }
        };
        if let Ok(mut target) = world.get_entity_mut(entity) {
            target.insert(PendingPlaybackCover {
                request_id,
                zone_id: zone_id.into(),
                hash: hash.into(),
            });
        }
    }
    missing
}

pub(super) fn has_cover_loads(loads: Res<PlaybackCoverLoads>) -> bool {
    !loads.receiver.is_empty()
}

pub(crate) fn apply_cover_loads(world: &mut World) {
    // Budget before draining; outstanding results remain queued for the next frame.
    let results: Vec<_> = world
        .resource::<PlaybackCoverLoads>()
        .receiver
        .try_iter()
        .take(32)
        .collect();
    if !world.resource::<PlaybackCoverLoads>().receiver.is_empty() {
        world.write_message(bevy::window::RequestRedraw);
    }
    let mut missing = std::collections::HashSet::new();
    for result in results {
        let Some(request) = world.get::<PendingPlaybackCover>(result.entity) else {
            continue;
        };
        if request.request_id != result.request_id
            || request.hash != result.cover_hash
            || !world
                .get::<UiZoneId>(result.entity)
                .is_some_and(|id| id.0 == request.zone_id)
        {
            continue;
        }
        let zone_id = request.zone_id.clone();
        if let Some(image) = result.image {
            let is_control_bar = world.get::<UiControlBarCover>(result.entity).is_some();
            let palette = is_control_bar
                .then(|| cached_cover_palette(&result.cover_hash))
                .flatten();
            let pending_palette = (is_control_bar && palette.is_none()).then(|| result.cover_hash.clone());
            let image_id = image.image.id();
            world.entity_mut(result.entity).insert((
                ImageNode {
                    image: image.image.clone(),
                    rect: image.rect,
                    ..default()
                },
                PlaybackCoverBinding {
                    zone_id,
                    hash: result.cover_hash,
                    image: image_id,
                    palette,
                },
            ));
            if let Some(hash) = pending_palette {
                // A cover already decoded by a library or queue may have no palette.
                request_palette_for_binding(world, result.entity, hash, image_id);
            }
        } else if world.get::<UiControlBarCover>(result.entity).is_some() {
            missing.insert(result.cover_hash);
        } else if world.get::<RemotePlaybackCover>(result.entity).is_some() {
            request_remote_cover(world, result.entity);
        }
        world.entity_mut(result.entity).remove::<PendingPlaybackCover>();
        sync_placeholder(world, result.entity);
    }
    if !missing.is_empty() {
        let source = PlaybackMediaSource::from_world(world);
        world.commands().trigger(AsyncTask::spawn(async move |ivk| {
            for hash in missing {
                let _ = source.ensure_cover(&ivk, hash, None).await;
            }
            Ok(bevy::ecs::world::CommandQueue::default())
        }));
    }
}

fn request_palette_for_binding(world: &mut World, entity: Entity, hash: String, image: AssetId<Image>) {
    world.commands().trigger(AsyncTask::spawn(async move |_| {
        let disk_hash = hash.clone();
        let palette = tokio::task::spawn_blocking(move || load_cover_palette(&disk_hash)).await?;
        let mut queue = bevy::ecs::world::CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(mut binding) = world.get_mut::<PlaybackCoverBinding>(entity)
                && binding.hash == hash
                && binding.image == image
            {
                binding.palette = Some(palette.unwrap_or_default());
            }
        });
        Ok(queue)
    }));
}

pub(crate) fn on_remote_covers_downloaded(
    event: On<crate::ui::ui_event::RemoteCoversDownloaded>,
    targets: Query<(Entity, &RemotePlaybackCover, &UiZoneId)>,
    mut commands: Commands,
) {
    let targets: Vec<_> = targets
        .iter()
        .filter(|(_, cover, _)| cover.active && event.0.cover_hashes.contains(&cover.hash))
        .map(|(entity, cover, zone)| (entity, cover.hash.clone(), zone.0.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    commands.queue(move |world: &mut World| {
        for (entity, hash, zone) in targets {
            if !target_is_displayed(world, entity)
                || !world
                    .get::<RemotePlaybackCover>(entity)
                    .is_some_and(|cover| cover.active && cover.hash == hash)
            {
                continue;
            }
            let disk_hash = hash.clone();
            // CoverImages' original download observer invalidates this hash once.
            // Retire only the consumer's queued miss, then join that fresh worker.
            cancel_pending_cover(world, entity);
            sync_cover_images(world, &[entity], &zone, &hash, move || {
                lianyin_share::load_decoded_cover_from_disk(&disk_hash)
            });
        }
    });
}

/// Preserve an already installed image while retiring only this consumer's old read.
pub(crate) fn cancel_pending_cover(world: &mut World, entity: Entity) {
    if let Ok(mut target) = world.get_entity_mut(entity) {
        target.remove::<PendingPlaybackCover>();
    }
}

pub(crate) fn target_is_displayed(world: &World, entity: Entity) -> bool {
    std::iter::successors(Some(entity), |entity| {
        world.get::<ChildOf>(*entity).map(|parent| parent.0)
    })
    .all(|entity| {
        world
            .get::<Node>(entity)
            .is_none_or(|node| node.display != Display::None)
            && world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
    })
}

pub(crate) fn request_remote_cover(world: &mut World, entity: Entity) {
    if !target_is_displayed(world, entity) {
        return;
    }
    let Some(mut cover) = world.get_mut::<RemotePlaybackCover>(entity) else {
        return;
    };
    if !cover.active || cover.attempted {
        return;
    }
    cover.attempted = true;
    if !cover.available || cover.source == PlaybackMediaSource::Unavailable {
        return;
    }
    let source = cover.source.clone();
    let hash = cover.hash.clone();
    // The original Handler publishes bytes and RemoteCoversDownloaded before returning.
    // Unknown hashes are followed through the adopted metadata publication instead.
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let _ = source.ensure_cover(&ivk, hash, None).await;
        Ok(bevy::ecs::world::CommandQueue::default())
    }));
}

#[cfg(test)]
pub(crate) mod tests;
