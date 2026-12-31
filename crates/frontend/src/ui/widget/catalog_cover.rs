//! Non-pooled catalog slots consume the shared cover loader. Layout and
//! placeholder styling belong to the card/page; only image binding lives here.

use super::missing_covers::{CoverRetry, CoverWindow, MissingCovers, retry_hash};
use bevy::{
    prelude::*,
    ui::widget::{ImageNode, NodeImageMode},
};
use crossbeam_channel::{Receiver, Sender, unbounded};

use super::cover_images::{CoverImages, CoverLoadResult};
use crate::{ResourceClientCtx, ui::ui_event::RemoteCoversDownloaded};

#[derive(Component)]
#[require(ImageNode)]
pub(crate) struct CatalogCover {
    hash: String,
    endpoint: Option<String>,
    pending: Option<u64>,
    settled: bool,
    retry: CoverRetry,
}

impl CatalogCover {
    pub(crate) fn new(hash: String, endpoint: Option<String>) -> Self {
        Self {
            hash,
            endpoint,
            pending: None,
            settled: false,
            retry: default(),
        }
    }

    pub(crate) fn matches(&self, hash: &str, endpoint: Option<&str>) -> bool {
        self.hash == hash && self.endpoint.as_deref() == endpoint
    }

    /// Keep the mounted image on equivalent metadata refreshes. A new binding
    /// resets the image immediately, so old asynchronous results cannot land here.
    pub(crate) fn bind(world: &mut World, entity: Entity, hash: String, endpoint: Option<String>) {
        if world
            .get::<Self>(entity)
            .is_some_and(|cover| cover.matches(&hash, endpoint.as_deref()))
        {
            return;
        }
        world
            .entity_mut(entity)
            .insert((Self::new(hash, endpoint), ImageNode::default()));
        let children: Vec<_> = world
            .get::<Children>(entity)
            .map(|c| c.iter().collect())
            .unwrap_or_default();
        for child in children {
            if world.get::<CatalogCoverFallback>(child).is_some() {
                world.entity_mut(child).insert(Visibility::Inherited);
            }
        }
    }
}

#[derive(Component)]
pub(crate) struct CatalogCoverFallback;

/// Center-crop the loaded source to fill the cover node's own rounded box.
#[derive(Component, Default)]
pub(crate) struct CatalogCoverCrop(Option<Rect>);

#[derive(Resource)]
pub(crate) struct CatalogCoverLoads {
    sender: Sender<CoverLoadResult>,
    receiver: Receiver<CoverLoadResult>,
}
impl Default for CatalogCoverLoads {
    fn default() -> Self {
        let (sender, receiver) = unbounded();
        Self { sender, receiver }
    }
}

pub(super) fn request_covers(
    mut slots: Query<(Entity, &mut CatalogCover, &InheritedVisibility, &ComputedNode)>,
    channel: Res<CatalogCoverLoads>,
    mut window: CoverWindow,
    mut images: ResMut<CoverImages>,
    ctx: Res<ResourceClientCtx>,
) {
    let mut requested = 0;
    for (entity, mut cover, visibility, node) in &mut slots {
        if (cover.settled && !window.due(&cover.retry, entity, visibility))
            || cover.pending.is_some()
            || cover.hash.is_empty()
            || !visibility.get()
            || node.size().min_element() <= 0.0
        {
            continue;
        }
        if requested == 5 {
            break;
        }
        if cover.settled {
            cover.retry.resume();
            cover.settled = false;
        }
        let id = images.request(&cover.hash, entity, &channel.sender, &ctx.rt);
        cover.pending = Some(id);
        requested += 1;
    }
}

pub(crate) fn apply_covers(
    mut slots: Query<(
        &mut CatalogCover,
        &mut ImageNode,
        &Children,
        Option<&mut CatalogCoverCrop>,
    )>,
    mut fallbacks: Query<&mut Visibility, With<CatalogCoverFallback>>,
    channel: Res<CatalogCoverLoads>,
    ctx: Res<ResourceClientCtx>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let mut missing = MissingCovers::default();
    for result in channel.receiver.try_iter().take(10) {
        let Ok((mut cover, mut image, children, crop)) = slots.get_mut(result.entity) else {
            continue;
        };
        if cover.pending != Some(result.request_id) || cover.hash != result.cover_hash {
            continue;
        }
        cover.pending = None;
        cover.settled = true;
        if let Some(loaded) = result.image {
            cover.retry = default();
            image.image = loaded.image;
            image.rect = loaded.rect;
            if let Some(mut crop) = crop {
                crop.0 = Some(
                    loaded
                        .rect
                        .unwrap_or(Rect::from_corners(Vec2::ZERO, loaded.size.as_vec2())),
                );
                image.image_mode = NodeImageMode::Stretch;
            }
            for child in children.iter() {
                if let Ok(mut visibility) = fallbacks.get_mut(child) {
                    if *visibility != Visibility::Hidden {
                        *visibility = Visibility::Hidden;
                    }
                }
            }
        } else {
            // A retained playback image must not survive a missing replacement.
            *image = ImageNode::default();
            if let Some(mut crop) = crop {
                crop.0 = None;
            }
            for child in children.iter() {
                if let Ok(mut visibility) = fallbacks.get_mut(child) {
                    visibility.set_if_neq(Visibility::Inherited);
                }
            }
            missing.hash(result.cover_hash, cover.endpoint.as_deref());
        }
    }
    if !channel.receiver.is_empty() {
        redraw.write(bevy::window::RequestRedraw);
    }
    missing.dispatch(&ctx);
}

pub(crate) fn crop_covers_to_layout(
    mut slots: Query<
        (&CatalogCoverCrop, &ComputedNode, &mut ImageNode),
        Or<(Changed<CatalogCoverCrop>, Changed<ComputedNode>)>,
    >,
) {
    for (crop, node, image) in &mut slots {
        let size = node.size();
        let Some(source) = crop.0.filter(|_| size.min_element() > 0.0) else {
            continue;
        };
        let scale = (source.size() / size).min_element();
        let rect = Rect::from_center_size(source.center(), size * scale);
        image.map_unchanged(|image| &mut image.rect).set_if_neq(Some(rect));
    }
}

pub(crate) fn on_downloaded(
    event: On<RemoteCoversDownloaded>,
    mut slots: Query<(&mut CatalogCover, &ImageNode)>,
    mut images: ResMut<CoverImages>,
    ctx: Res<ResourceClientCtx>,
) {
    for hash in &event.0.cover_hashes {
        images.invalidate_disk(hash, &ctx.rt);
    }
    for (mut cover, image) in &mut slots {
        if event.0.cover_hashes.contains(&cover.hash) {
            cover.pending = None;
            cover.settled = false;
            cover.retry = default();
        } else if cover.settled
            && !image.image.is_strong()
            && retry_hash(&event.0.retryable, &cover.hash, cover.endpoint.as_deref())
        {
            cover.retry.schedule();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::cover_images::LoadedCover;
    use super::*;
    use crate::invoke_sender::InvokeSender;

    #[tokio::test]
    async fn catalog_cover_rebind_rejects_old_results_and_preserves_matching_image() {
        // T2: visible slot -> real request scheduler -> binding/result consumer ->
        // downloaded observer. Only loader delivery is substituted. Invalid disk
        // keys short-circuit before filesystem access; no network or renderer.
        let mut app = App::new();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        app.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        app.init_resource::<CatalogCoverLoads>()
            .add_message::<bevy::window::RequestRedraw>()
            .init_resource::<Assets<Image>>()
            .init_resource::<CoverImages>()
            .add_observer(on_downloaded)
            .add_systems(Update, apply_covers);
        let entity = app
            .world_mut()
            .spawn((
                CatalogCover::new("old".into(), None),
                InheritedVisibility::VISIBLE,
                ComputedNode {
                    size: Vec2::splat(128.0),
                    ..default()
                },
            ))
            .with_children(|c| {
                c.spawn((CatalogCoverFallback, Visibility::Inherited));
            })
            .id();
        let fallback = app.world().get::<Children>(entity).unwrap()[0];
        let hidden = app
            .world_mut()
            .spawn((
                CatalogCover::new("hidden".into(), None),
                InheritedVisibility::HIDDEN,
                ComputedNode {
                    size: Vec2::splat(128.0),
                    ..default()
                },
            ))
            .id();
        let zero = app
            .world_mut()
            .spawn((CatalogCover::new("zero".into(), None), InheritedVisibility::VISIBLE))
            .id();
        app.world_mut().run_system_cached(request_covers).unwrap();
        let first_request = app
            .world()
            .get::<CatalogCover>(entity)
            .unwrap()
            .pending
            .expect("visible mounted cover is requested");
        assert!(app.world().get::<CatalogCover>(hidden).unwrap().pending.is_none());
        assert!(app.world().get::<CatalogCover>(zero).unwrap().pending.is_none());
        let old_image = LoadedCover::add(Image::default(), &mut app.world_mut().resource_mut::<Assets<Image>>());
        app.world()
            .resource::<CatalogCoverLoads>()
            .sender
            .send(CoverLoadResult {
                entity,
                request_id: first_request,
                cover_hash: "old".into(),
                image: Some(old_image),
            })
            .unwrap();
        CatalogCover::bind(app.world_mut(), entity, "new".into(), Some("peer".into()));
        app.update();
        assert_eq!(
            app.world().get::<ImageNode>(entity).unwrap().image,
            ImageNode::default().image
        );
        assert_eq!(*app.world().get::<Visibility>(fallback).unwrap(), Visibility::Inherited);
        let fresh = LoadedCover::add(Image::default(), &mut app.world_mut().resource_mut::<Assets<Image>>());
        app.world_mut().run_system_cached(request_covers).unwrap();
        let next_request = app
            .world()
            .get::<CatalogCover>(entity)
            .unwrap()
            .pending
            .expect("new cover requested");
        // A publication supersedes even a same-hash miss already in the result queue.
        app.world()
            .resource::<CatalogCoverLoads>()
            .sender
            .send(CoverLoadResult {
                entity,
                request_id: next_request,
                cover_hash: "new".into(),
                image: None,
            })
            .unwrap();
        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                cover_hashes: vec!["new".into()],
                ..default()
            },
        ));
        app.update();
        app.world_mut().run_system_cached(request_covers).unwrap();
        let refreshed = app.world().get::<CatalogCover>(entity).unwrap().pending.unwrap();
        assert_ne!(refreshed, next_request);
        app.world()
            .resource::<CatalogCoverLoads>()
            .sender
            .send(CoverLoadResult {
                entity,
                request_id: refreshed,
                cover_hash: "new".into(),
                image: Some(fresh.clone()),
            })
            .unwrap();
        app.update();
        assert_eq!(app.world().get::<ImageNode>(entity).unwrap().image, fresh.image);
        assert_eq!(*app.world().get::<Visibility>(fallback).unwrap(), Visibility::Hidden);
        CatalogCover::bind(app.world_mut(), entity, "new".into(), Some("peer".into()));
        assert_eq!(app.world().get::<ImageNode>(entity).unwrap().image, fresh.image);
        app.world_mut().trigger(RemoteCoversDownloaded(
            lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                cover_hashes: vec!["new".into()],
                ..Default::default()
            },
        ));
        let cover = app.world().get::<CatalogCover>(entity).unwrap();
        assert!(!cover.settled && cover.pending.is_none());
        assert_eq!(
            app.world().get::<ImageNode>(entity).unwrap().image,
            fresh.image,
            "keep image during same-hash refresh"
        );
    }
}
