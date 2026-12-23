use super::*;
use image::DynamicImage;

pub(super) fn sync_remote_cover(
    world: &mut World,
    entity: Entity,
    card: &super::super::RemoteQuickCard,
    expanded: bool,
    available: bool,
) {
    use crate::ui::widget::playback_cover::{self, RemotePlaybackCover};
    let hash = card
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.player.cover_hash.as_deref())
        .unwrap_or("");
    let source = card
        .snapshot
        .as_ref()
        .map_or(crate::playback_media::PlaybackMediaSource::Unavailable, |snapshot| {
            crate::playback_media::PlaybackMediaSource::from_shared_snapshot(snapshot)
        });
    let active = expanded && playback_cover::target_is_displayed(world, entity);
    let current = world.get::<RemotePlaybackCover>(entity);
    let hash_changed = current.is_some_and(|current| current.hash != hash);
    let changed = current.is_none_or(|current| {
        current.hash != hash
            || current.source != source
            || current.observation_generation != card.observation_generation
            || current.active != active
            || current.available != available
    });
    if changed {
        if hash_changed {
            playback_cover::clear_cover(world, entity);
        } else {
            playback_cover::cancel_pending_cover(world, entity);
        }
        world.entity_mut(entity).insert(RemotePlaybackCover {
            source,
            hash: hash.to_owned(),
            observation_generation: card.observation_generation,
            active,
            available,
            attempted: false,
        });
    }
    if !active {
        return;
    }
    if hash.is_empty() {
        playback_cover::request_remote_cover(world, entity);
    } else if changed
        || world
            .get::<RemotePlaybackCover>(entity)
            .is_some_and(|cover| !cover.attempted)
    {
        let zone = format!("remote:{}:{}", card.target.host_endpoint_id, card.target.zone_id);
        let disk_hash = hash.to_owned();
        playback_cover::sync_cover_images(world, &[entity], &zone, hash, move || {
            lianyin_share::load_decoded_cover_from_disk(&disk_hash)
        });
    }
}

pub(crate) fn update_zone_popup_cover(
    world: &mut World,
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) {
    let mut q = world.query_filtered::<(Entity, &UiZoneId), With<ZonePopupCover>>();
    let entities: Vec<Entity> = q
        .iter(world)
        .filter(|(_, id)| id.0 == zone_id)
        .map(|(entity, _)| entity)
        .collect();
    crate::ui::widget::playback_cover::sync_cover_images(world, &entities, zone_id, hash, load);
}
