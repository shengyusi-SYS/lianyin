//! Shared disk decoding for content-addressed UI covers. Controls keep their own
//! visibility, retry/source decisions and entity/hash checks. Bevy image handles
//! own residency; this index holds only weak references, including after extraction
//! to the render world.
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Weak},
    task::{Context, Poll, Waker},
};

use bevy::{
    asset::{RenderAssetUsages, StrongHandle},
    prelude::*,
};
use crossbeam_channel::Sender;
use image::{DynamicImage, GenericImageView};
use tokio::{runtime::Handle as RuntimeHandle, task::JoinHandle};

fn create_cover_image(decoded: DynamicImage) -> Image {
    use bevy::render::render_resource::TextureFormat;
    let mut image = Image::from_dynamic(decoded, true, RenderAssetUsages::RENDER_WORLD);
    let size = image.size();
    const SIDE: usize = 1024;
    if size == UVec2::splat(SIDE as u32)
        || size.max_element() > SIDE as u32
        || image.texture_descriptor.format != TextureFormat::Rgba8UnormSrgb
    {
        return image;
    }
    let Some(source) = image.data.take() else { return image };
    let width = size.x as usize;
    let height = size.y as usize;
    let mut canvas = vec![0; SIDE * SIDE * 4];
    for y in 0..height {
        let row = &source[y * width * 4..(y + 1) * width * 4];
        let offset = y * SIDE * 4;
        canvas[offset..offset + row.len()].copy_from_slice(row);
        // Linear sampling at the effective region's right/bottom edges must
        // see the edge pixel, not transparent padding or an older cover.
        if width < SIDE {
            canvas[offset + width * 4..offset + (width + 1) * 4].copy_from_slice(&row[row.len() - 4..]);
        }
    }
    if height < SIDE {
        let row_len = (width + usize::from(width < SIDE)) * 4;
        let (before, after) = canvas.split_at_mut(height * SIDE * 4);
        after[..row_len].copy_from_slice(&before[(height - 1) * SIDE * 4..(height - 1) * SIDE * 4 + row_len]);
    }
    image.texture_descriptor.size.width = SIDE as u32;
    image.texture_descriptor.size.height = SIDE as u32;
    image.data = Some(canvas);
    image
}

struct PreparedCover {
    image: Image,
    size: UVec2,
    tint: Option<Color>,
}

fn prepare_cover_image(decoded: DynamicImage) -> PreparedCover {
    let size = UVec2::new(decoded.width(), decoded.height());
    let [r, g, b, alpha] = decoded.get_pixel(size.x / 2, size.y / 2).0;
    let tint = (alpha > 128).then(|| Color::srgb_u8(r, g, b));
    PreparedCover {
        image: create_cover_image(decoded),
        size,
        tint,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LoadedCover {
    pub image: Handle<Image>,
    pub size: UVec2,
    pub rect: Option<Rect>,
    pub tint: Option<Color>,
}

impl LoadedCover {
    #[cfg(test)]
    pub(crate) fn add(image: Image, images: &mut Assets<Image>) -> Self {
        let size = UVec2::new(image.width(), image.height());
        Self::add_prepared(
            PreparedCover {
                image,
                size,
                tint: None,
            },
            images,
        )
    }

    fn add_prepared(prepared: PreparedCover, images: &mut Assets<Image>) -> Self {
        let rect =
            (prepared.image.size() != prepared.size).then(|| Rect::from_corners(Vec2::ZERO, prepared.size.as_vec2()));
        Self {
            image: images.add(prepared.image),
            size: prepared.size,
            rect,
            tint: prepared.tint,
        }
    }
}

/// A pooled control has stopped displaying this cover. The shared loader may
/// overwrite it only after all other strong consumers have also released it.
#[derive(Clone, Debug, FromTemplate)]
pub(crate) struct RetiredCover {
    pub hash: String,
    pub image: Handle<Image>,
}

impl RetiredCover {
    pub(crate) fn take_from(hash: &str, image: &mut Handle<Image>) -> Option<Self> {
        image.is_strong().then(|| Self {
            hash: hash.to_owned(),
            image: std::mem::take(image),
        })
    }
}

#[derive(Debug)]
pub(crate) struct CoverLoadResult {
    pub entity: Entity,
    pub request_id: u64,
    pub cover_hash: String,
    pub image: Option<LoadedCover>,
}

struct PendingCover {
    task: JoinHandle<Option<PreparedCover>>,
    targets: Vec<CoverTarget>,
}

struct CoverTarget {
    entity: Entity,
    request_id: u64,
    sender: Sender<CoverLoadResult>,
    retired: Option<RetiredCover>,
}

impl Drop for PendingCover {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ResidentCover {
    handle: Weak<StrongHandle>,
    size: UVec2,
    rect: Option<Rect>,
    tint: Option<Color>,
}

#[derive(Resource, Default)]
pub(crate) struct CoverImages {
    pending: HashMap<String, PendingCover>,
    resident: HashMap<String, ResidentCover>,
    next_request_id: u64,
    needs_update: bool,
}

impl CoverImages {
    pub(crate) fn request_reusing(
        &mut self,
        hash: &str,
        entity: Entity,
        sender: &Sender<CoverLoadResult>,
        runtime: &RuntimeHandle,
        retired: Option<RetiredCover>,
    ) -> u64 {
        let disk_hash = hash.to_owned();
        self.request_inner(
            hash,
            entity,
            sender,
            runtime,
            move || lianyin_share::load_decoded_cover_from_disk(&disk_hash),
            false,
            retired,
        )
    }

    #[cfg(feature = "perf-probe")]
    pub(crate) fn resident_image_ids(&self) -> impl Iterator<Item = AssetId<Image>> + '_ {
        self.resident.values().filter_map(|cover| {
            cover
                .handle
                .upgrade()
                .map(|handle| Handle::<Image>::Strong(handle).id())
        })
    }

    pub(crate) fn request(
        &mut self,
        hash: &str,
        entity: Entity,
        sender: &Sender<CoverLoadResult>,
        runtime: &RuntimeHandle,
    ) -> u64 {
        let disk_hash = hash.to_owned();
        self.request_with_load(hash, entity, sender, runtime, move || {
            lianyin_share::load_decoded_cover_from_disk(&disk_hash)
        })
    }

    pub(crate) fn request_with_load(
        &mut self,
        hash: &str,
        entity: Entity,
        sender: &Sender<CoverLoadResult>,
        runtime: &RuntimeHandle,
        load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
    ) -> u64 {
        self.request_inner(hash, entity, sender, runtime, load, false, None)
    }

    /// Retire stale disk bytes once per hash while preserving existing waiters.
    /// The next visible consumer can otherwise reuse the fresh worker or image.
    pub(crate) fn invalidate_disk(&mut self, hash: &str, runtime: &RuntimeHandle) {
        self.resident.remove(hash);
        if let Some(pending) = self.pending.get_mut(hash) {
            pending.task.abort();
            let hash = hash.to_owned();
            pending.task = runtime
                .spawn_blocking(move || lianyin_share::load_decoded_cover_from_disk(&hash).map(prepare_cover_image));
            self.needs_update = true;
        }
    }

    /// A download/metadata completion carries fresher bytes than an in-flight
    /// disk miss. Replace that worker, retaining the other consumers waiting on it.
    pub(crate) fn refresh_with_load(
        &mut self,
        hash: &str,
        entity: Entity,
        sender: &Sender<CoverLoadResult>,
        runtime: &RuntimeHandle,
        load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
    ) -> u64 {
        self.request_inner(hash, entity, sender, runtime, load, true, None)
    }

    fn request_inner(
        &mut self,
        hash: &str,
        entity: Entity,
        sender: &Sender<CoverLoadResult>,
        runtime: &RuntimeHandle,
        load: impl FnOnce() -> Option<DynamicImage> + Send + 'static,
        refresh: bool,
        retired: Option<RetiredCover>,
    ) -> u64 {
        // A cache hit still has a queued delivery, and a new worker needs one
        // consumer poll to register its completion Waker.
        self.needs_update = true;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let request_id = self.next_request_id;
        if refresh {
            self.resident.remove(hash);
        }
        if let Some(resident) = self.resident.get(hash) {
            if let Some(handle) = resident.handle.upgrade() {
                let _ = sender.send(CoverLoadResult {
                    entity,
                    request_id,
                    cover_hash: hash.into(),
                    image: Some(LoadedCover {
                        image: Handle::Strong(handle),
                        size: resident.size,
                        rect: resident.rect,
                        tint: resident.tint,
                    }),
                });
                return request_id;
            }
        }
        let task = || runtime.spawn_blocking(move || load().map(prepare_cover_image));
        let pending = match self.pending.entry(hash.into()) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let pending = entry.into_mut();
                if refresh {
                    // A started blocking read may finish, but its retired handle
                    // is no longer collected or delivered.
                    pending.task.abort();
                    pending.task = task();
                }
                pending
            }
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(PendingCover {
                task: task(),
                targets: Vec::new(),
            }),
        };
        pending.targets.push(CoverTarget {
            entity,
            request_id,
            sender: sender.clone(),
            retired,
        });
        request_id
    }

    fn store_image(
        &mut self,
        prepared: PreparedCover,
        targets: &mut [CoverTarget],
        images: &mut Assets<Image>,
    ) -> LoadedCover {
        // All cover handles originate in this Assets collection and are cloned
        // from one canonical StrongHandle. Extraction stores only asset IDs.
        // No other consumer can observe an overwrite when this owner is unique;
        // a live cache hit, another row or a pending result prevents reuse.
        let retired = targets.iter_mut().find_map(|target| {
            let retired = target.retired.take()?;
            match &retired.image {
                Handle::Strong(handle) if Arc::strong_count(handle) == 1 => Some(retired),
                _ => None,
            }
        });
        let Some(retired) = retired else {
            return LoadedCover::add_prepared(prepared, images);
        };
        if let Handle::Strong(handle) = &retired.image
            && self
                .resident
                .get(&retired.hash)
                .is_some_and(|resident| resident.handle.as_ptr() == Arc::as_ptr(handle))
        {
            self.resident.remove(&retired.hash);
        }
        let rect =
            (prepared.image.size() != prepared.size).then(|| Rect::from_corners(Vec2::ZERO, prepared.size.as_vec2()));
        images
            .insert(retired.image.id(), prepared.image)
            .expect("a retired cover retains the handle allocated by this Assets collection");
        LoadedCover {
            image: retired.image,
            size: prepared.size,
            rect,
            tint: prepared.tint,
        }
    }
}

pub(crate) struct CoverImagesPlugin;
impl Plugin for CoverImagesPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<bevy::window::RequestRedraw>()
            .init_resource::<CoverImages>()
            .init_resource::<super::playback_cover::PlaybackCoverLoads>()
            .init_resource::<super::catalog_cover::CatalogCoverLoads>()
            .add_observer(super::playback_cover::on_remote_covers_downloaded)
            .add_observer(super::catalog_cover::on_downloaded)
            .add_systems(Update, super::catalog_cover::apply_covers)
            .add_systems(
                PostUpdate,
                super::catalog_cover::crop_covers_to_layout.after(bevy::ui::UiSystems::Layout),
            )
            .add_systems(
                PostUpdate,
                (
                    super::catalog_cover::request_covers,
                    super::playback_cover::retry_visible,
                )
                    .after(bevy::ui::UiSystems::Clipping)
                    .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
            )
            .add_systems(First, collect_cover_loads)
            .add_systems(Last, request_cover_delivery_update)
            .add_systems(
                PreUpdate,
                super::playback_cover::apply_cover_loads.run_if(super::playback_cover::has_cover_loads),
            );
    }
}

fn request_cover_delivery_update(
    mut covers: ResMut<CoverImages>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    if covers.needs_update {
        covers.needs_update = false;
        redraw.write(bevy::window::RequestRedraw);
    }
}

pub(super) fn collect_cover_loads(
    mut covers: ResMut<CoverImages>,
    mut images: ResMut<Assets<Image>>,
    wake: Option<Res<ui_widget::UiWake>>,
) {
    if covers.pending.is_empty() {
        return;
    }
    // Only clean the weak index while loading; it never keeps a GPU image alive.
    covers.resident.retain(|_, cover| cover.handle.strong_count() > 0);
    let waker = wake.as_deref().map_or(Waker::noop(), ui_widget::UiWake::waker);
    let mut context = Context::from_waker(waker);
    let completed: Vec<_> = covers
        .pending
        .iter_mut()
        .filter_map(|(hash, pending)| match Pin::new(&mut pending.task).poll(&mut context) {
            Poll::Ready(result) => Some((hash.clone(), result.ok().flatten())),
            Poll::Pending => None,
        })
        .take(32)
        .collect();
    if !completed.is_empty() {
        // Continue after asset insertion and budgeted consumer queues. Pending
        // I/O by itself does not keep the window running.
        covers.needs_update = true;
    }
    for (hash, prepared) in completed {
        let Some(mut pending) = covers.pending.remove(&hash) else {
            continue;
        };
        let image = prepared.map(|image| covers.store_image(image, &mut pending.targets, &mut images));
        if let Some(LoadedCover {
            image: Handle::Strong(handle),
            size,
            rect,
            tint,
        }) = &image
        {
            covers.resident.insert(
                hash.clone(),
                ResidentCover {
                    handle: Arc::downgrade(handle),
                    size: *size,
                    rect: *rect,
                    tint: *tint,
                },
            );
        }
        for target in &pending.targets {
            // Receivers are unbounded delivery queues; consumers keep their frame budgets.
            // A closed receiver means that control has gone away, not a retryable disk miss.
            let _ = target.sender.send(CoverLoadResult {
                entity: target.entity,
                request_id: target.request_id,
                cover_hash: hash.clone(),
                image: image.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::unbounded;
    use std::time::{Duration, Instant};

    // T2: register the actual JoinHandle consumer, finish a real decode worker
    // without another World update, then deliver through the original queue.
    #[test]
    fn cover_completion_wakes_after_the_worker_result_is_readable() {
        use std::task::{Wake, Waker};
        struct Notify(std::sync::mpsc::Sender<()>);
        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                let _ = self.0.send(());
            }
        }
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (notify, notified) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let (sender, receiver) = unbounded();
        let mut world = World::new();
        world.init_resource::<CoverImages>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Messages<bevy::window::RequestRedraw>>();
        world.insert_resource(ui_widget::UiWake::from(Waker::from(Arc::new(Notify(notify)))));
        let owner = world.spawn_empty().id();
        world.resource_mut::<CoverImages>().request_with_load(
            "synthetic delayed cover",
            owner,
            &sender,
            runtime.handle(),
            move || {
                blocked.recv().ok()?;
                Some(DynamicImage::new_rgba8(2, 2))
            },
        );
        world.run_system_cached(request_cover_delivery_update).unwrap();
        assert!(!world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty());
        world.resource_mut::<Messages<bevy::window::RequestRedraw>>().clear();
        world.run_system_cached(collect_cover_loads).unwrap();
        world.run_system_cached(request_cover_delivery_update).unwrap();
        assert!(
            world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty(),
            "pending I/O does not continuously redraw"
        );
        assert!(receiver.is_empty());
        release.send(()).unwrap();
        assert!(
            notified.recv_timeout(Duration::from_secs(1)).is_ok(),
            "decode completion did not wake its UI consumer"
        );
        world.run_system_cached(collect_cover_loads).unwrap();
        let result = receiver.try_recv().unwrap();
        assert_eq!(result.entity, owner);
        assert!(result.image.is_some());
        assert!(world.resource::<CoverImages>().pending.is_empty());
        world.run_system_cached(request_cover_delivery_update).unwrap();
        assert!(!world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty());
        world.resource_mut::<Messages<bevy::window::RequestRedraw>>().clear();
        world
            .resource_mut::<CoverImages>()
            .request("synthetic delayed cover", owner, &sender, runtime.handle());
        assert!(
            receiver.try_recv().unwrap().image.is_some(),
            "cache hit still has a delivery to consume"
        );
        world.run_system_cached(request_cover_delivery_update).unwrap();
        assert!(!world.resource::<Messages<bevy::window::RequestRedraw>>().is_empty());
    }

    // T0: a fixed allocation must preserve the original texels, not resample them.
    #[test]
    fn cover_canvas_keeps_source_pixels_and_duplicates_the_sampling_edge() {
        let source = image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([(x * 61) as u8, (y * 97) as u8, 31, 255]));
        let image = create_cover_image(DynamicImage::ImageRgba8(source.clone()));
        assert_eq!(image.size(), UVec2::splat(1024));
        let data = image.data.as_ref().unwrap();
        let pixel = |x: usize, y: usize| &data[(y * 1024 + x) * 4..(y * 1024 + x + 1) * 4];
        for y in 0..2 {
            for x in 0..3 {
                assert_eq!(pixel(x, y), source.get_pixel(x as u32, y as u32).0);
            }
        }
        assert_eq!(pixel(3, 1), source.get_pixel(2, 1).0);
        assert_eq!(pixel(2, 2), source.get_pixel(2, 1).0);
        assert_eq!(pixel(3, 2), source.get_pixel(2, 1).0);
    }

    #[test]
    fn cover_canvas_preserves_images_above_the_canvas_limit() {
        let image = create_cover_image(DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            1025,
            2,
            image::Rgba([17, 31, 63, 255]),
        )));
        assert_eq!(image.size(), UVec2::new(1025, 2));
        assert_eq!(image.data.as_ref().unwrap().len(), 1025 * 2 * 4);
    }

    // T1: real worker, asset registration and weak-cache hit retain the source
    // region after render-only extraction has consumed the CPU asset.
    #[test]
    fn cover_canvas_keeps_the_effective_region_on_shared_cache_hits() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut world = World::new();
        world.init_resource::<CoverImages>();
        world.init_resource::<Assets<Image>>();
        let entity = world.spawn_empty().id();
        let (sender, receiver) = unbounded();
        world.resource_mut::<CoverImages>().request_with_load(
            "synthetic canvas",
            entity,
            &sender,
            runtime.handle(),
            || Some(DynamicImage::new_rgba8(3, 2)),
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while receiver.is_empty() {
            world.run_system_cached(collect_cover_loads).unwrap();
            assert!(Instant::now() < deadline, "synthetic cover did not finish");
            std::thread::yield_now();
        }
        let loaded = receiver.try_recv().unwrap().image.unwrap();
        assert_eq!(loaded.size, UVec2::new(3, 2));
        assert_eq!(loaded.rect, Some(Rect::new(0.0, 0.0, 3.0, 2.0)));
        assert_eq!(
            world.resource::<Assets<Image>>().get(&loaded.image).unwrap().size(),
            UVec2::splat(1024)
        );
        world.resource_mut::<Assets<Image>>().remove(loaded.image.id());
        world
            .resource_mut::<CoverImages>()
            .request("synthetic canvas", entity, &sender, runtime.handle());
        let cached = receiver.try_recv().unwrap().image.unwrap();
        assert_eq!(cached.image, loaded.image);
        assert_eq!((cached.size, cached.rect), (loaded.size, loaded.rect));
    }

    fn finish_image(world: &mut World, runtime: &tokio::runtime::Runtime, hash: &str, byte: u8) {
        let mut image = Image::default();
        image.data.as_mut().unwrap().fill(byte);
        let mut covers = world.resource_mut::<CoverImages>();
        let pending = covers.pending.get_mut(hash).unwrap();
        pending.task.abort();
        pending.task = runtime.spawn_blocking(move || {
            Some(PreparedCover {
                size: image.size(),
                image,
                tint: None,
            })
        });
        drop(covers);
        let deadline = Instant::now() + Duration::from_secs(1);
        while world.resource::<CoverImages>().pending.contains_key(hash) {
            world.run_system_cached(collect_cover_loads).unwrap();
            assert!(Instant::now() < deadline, "synthetic decode did not finish");
            std::thread::yield_now();
        }
    }

    // T1: actual request/fanout/asset insertion. Only decoded bytes are synthetic.
    #[test]
    fn retired_cover_reuses_unshared_asset_and_retires_the_old_hash() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut world = World::new();
        world.init_resource::<CoverImages>();
        world.init_resource::<Assets<Image>>();
        let (sender, receiver) = unbounded();
        let entity = world.spawn_empty().id();
        let old_hash = "fixture invalid old key";
        let new_hash = "fixture invalid new key";
        world
            .resource_mut::<CoverImages>()
            .request(old_hash, entity, &sender, runtime.handle());
        finish_image(&mut world, &runtime, old_hash, 17);
        let old = receiver.try_recv().unwrap().image.unwrap();
        let old_id = old.image.id();
        // Render-only extraction is allowed to remove the CPU asset. The owned
        // strong handle must still permit replacement at the original ID.
        world.resource_mut::<Assets<Image>>().remove(old_id);
        world.resource_mut::<CoverImages>().request_reusing(
            new_hash,
            entity,
            &sender,
            runtime.handle(),
            Some(RetiredCover {
                hash: old_hash.into(),
                image: old.image,
            }),
        );
        finish_image(&mut world, &runtime, new_hash, 201);
        let new = receiver.try_recv().unwrap().image.unwrap();
        assert_eq!(
            new.image.id(),
            old_id,
            "an unshared retired cover should reuse its asset ID"
        );
        assert_eq!(
            world
                .resource::<Assets<Image>>()
                .get(&new.image)
                .unwrap()
                .data
                .as_ref()
                .unwrap()[0],
            201
        );
        world
            .resource_mut::<CoverImages>()
            .request(new_hash, entity, &sender, runtime.handle());
        assert_eq!(receiver.try_recv().unwrap().image.unwrap().image.id(), old_id);
        world
            .resource_mut::<CoverImages>()
            .request(old_hash, entity, &sender, runtime.handle());
        assert!(
            receiver.is_empty(),
            "old content hash must not resolve to the overwritten image"
        );
    }

    #[test]
    fn retired_shared_cover_stays_immutable_for_other_consumers() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut world = World::new();
        world.init_resource::<CoverImages>();
        world.init_resource::<Assets<Image>>();
        let (sender, receiver) = unbounded();
        let entity = world.spawn_empty().id();
        let old_hash = "fixture invalid shared key";
        let new_hash = "fixture invalid next key";
        world
            .resource_mut::<CoverImages>()
            .request(old_hash, entity, &sender, runtime.handle());
        finish_image(&mut world, &runtime, old_hash, 17);
        let old = receiver.try_recv().unwrap().image.unwrap();
        let other_consumer = old.clone();
        world.resource_mut::<CoverImages>().request_reusing(
            new_hash,
            entity,
            &sender,
            runtime.handle(),
            Some(RetiredCover {
                hash: old_hash.into(),
                image: old.image,
            }),
        );
        finish_image(&mut world, &runtime, new_hash, 201);
        let new = receiver.try_recv().unwrap().image.unwrap();
        assert_ne!(new.image.id(), other_consumer.image.id());
        assert_eq!(
            world
                .resource::<Assets<Image>>()
                .get(&other_consumer.image)
                .unwrap()
                .data
                .as_ref()
                .unwrap()[0],
            17
        );
        world
            .resource_mut::<CoverImages>()
            .request(old_hash, entity, &sender, runtime.handle());
        assert_eq!(
            receiver.try_recv().unwrap().image.unwrap().image.id(),
            other_consumer.image.id()
        );
    }

    // T1: only the disk/decode task result is synthetic. Real requests, fanout,
    // Bevy handle ownership and the production completion system stay in use.
    #[test]
    fn duplicate_cover_requests_share_one_image_and_reuse_render_only_handles() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut world = World::new();
        world.init_resource::<CoverImages>();
        world.init_resource::<Assets<Image>>();
        let (sender, receiver) = unbounded();
        let first = world.spawn_empty().id();
        let second = world.spawn_empty().id();
        let hash = "fixture invalid disk key";
        {
            let mut covers = world.resource_mut::<CoverImages>();
            covers.request(hash, first, &sender, runtime.handle());
            covers.request(hash, second, &sender, runtime.handle());
            assert_eq!(covers.pending.len(), 1, "one decode task per content hash");
            let pending = covers.pending.get_mut(hash).unwrap();
            pending.task.abort();
            pending.task = runtime.spawn_blocking(|| {
                let image = Image::default();
                Some(PreparedCover {
                    size: image.size(),
                    image,
                    tint: None,
                })
            });
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while receiver.is_empty() {
            world.run_system_cached(collect_cover_loads).unwrap();
            assert!(Instant::now() < deadline, "cover task did not finish");
            std::thread::yield_now();
        }
        let one = receiver.try_recv().unwrap();
        let two = receiver.try_recv().unwrap();
        assert_eq!([one.entity, two.entity], [first, second]);
        let one = one.image.unwrap();
        let two = two.image.unwrap();
        assert_eq!(one.image.id(), two.image.id());
        assert_eq!(world.resource::<Assets<Image>>().len(), 1, "upload only once");
        // RENDER_WORLD images leave main-world Assets after extraction. This must
        // not turn a live image into a miss and restart decoding.
        world.resource_mut::<Assets<Image>>().remove(one.image.id());
        world
            .resource_mut::<CoverImages>()
            .request(hash, first, &sender, runtime.handle());
        let reused = receiver.try_recv().unwrap().image.unwrap();
        assert_eq!(reused.image.id(), one.image.id());
        assert_eq!(reused.size, one.size);
        assert!(world.resource::<CoverImages>().pending.is_empty());
        world
            .resource_mut::<CoverImages>()
            .refresh_with_load(hash, first, &sender, runtime.handle(), || None);
        assert!(
            receiver.is_empty(),
            "refresh must not reuse an older live resident image"
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while receiver.is_empty() {
            world.run_system_cached(collect_cover_loads).unwrap();
            assert!(Instant::now() < deadline, "refresh task did not finish");
            std::thread::yield_now();
        }
        assert!(
            receiver.try_recv().unwrap().image.is_none(),
            "deliver fresh worker output"
        );
        drop((one, two, reused));
        world
            .resource_mut::<CoverImages>()
            .request(hash, first, &sender, runtime.handle());
        assert!(
            receiver.is_empty(),
            "a released image must load again, not reuse a dead handle"
        );
        assert_eq!(world.resource::<CoverImages>().pending.len(), 1);
    }
}
