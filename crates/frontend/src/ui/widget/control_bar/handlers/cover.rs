use super::*;
use crate::ui::widget::playback_cover::{cancel_pending_cover, refresh_cover_images, sync_cover_images};
use bevy::ecs::system::InRef;
use image::DynamicImage;

fn targets(world: &mut World, zone_id: &str) -> Vec<Entity> {
    fn collect(
        InRef(zone_id): InRef<str>,
        covers: Query<(Entity, &UiZoneId), Or<(With<UiControlBarCover>, With<ZonePopupCover>)>>,
    ) -> Vec<Entity> {
        covers
            .iter()
            .filter_map(|(entity, id)| (id.0 == zone_id).then_some(entity))
            .collect()
    }
    world
        .run_system_cached_with(collect, zone_id)
        .expect("cover targets are read-only")
}

// The download event has already invalidated the shared disk read. Rejoin
// that worker instead of decoding a second copy on the async runtime.
pub(super) fn download_available(world: &mut World, zone: &str, hash: String) {
    let entities = targets(world, zone);
    for &entity in &entities {
        cancel_pending_cover(world, entity);
    }
    let disk_hash = hash.clone();
    sync_cover_images(world, &entities, zone, &hash, move || {
        lianyin_share::load_decoded_cover_from_disk(&disk_hash)
    });
}

pub(super) fn update_covers(
    world: &mut World,
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) -> bool {
    let entities = targets(world, zone_id);
    sync_cover_images(world, &entities, zone_id, hash, load)
}

pub(super) fn refresh_covers(
    world: &mut World,
    zone_id: &str,
    hash: &str,
    load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
) {
    let entities = targets(world, zone_id);
    refresh_cover_images(world, &entities, zone_id, hash, load);
}
