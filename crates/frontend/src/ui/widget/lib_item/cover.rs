use std::collections::HashSet;

use bevy::{prelude::*, ui::widget::ImageNode};
use crossbeam_channel::{Receiver, Sender, unbounded};

use crate::{ResourceClientCtx, plugin::svg_icon::SvgIconsArc, ui::widget::cover_images::CoverImages};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

#[derive(Component)]
pub(super) struct LibItemCover {
    pub cover_hash: String,
    pub loaded: bool,
    generation: u64,
}

#[derive(Component)]
pub(super) struct LibItemCoverFallback;

use super::super::cover_images::CoverLoadResult as LibItemCoverResult;

#[derive(Resource)]
pub(super) struct LibItemCoverChannel {
    sender: Sender<LibItemCoverResult>,
    receiver: Receiver<LibItemCoverResult>,
    loading: HashSet<Entity>,
}

impl Default for LibItemCoverChannel {
    fn default() -> Self {
        let (sender, receiver) = unbounded();
        Self {
            sender,
            receiver,
            loading: HashSet::new(),
        }
    }
}

pub(crate) fn library_cover_bundle(icons: SvgIconsArc, cover_hash: String, size_px: f32) -> impl Bundle {
    let icon_size = (size_px * 0.5).max(16.0);
    (
        LibItemCover {
            loaded: cover_hash.is_empty(),
            cover_hash,
            generation: 0,
        },
        ImageNode::default(),
        Node {
            width: Val::Px(size_px),
            height: Val::Px(size_px),
            flex_shrink: 0.0,
            display: Display::Flex,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            overflow: Overflow::clip(),
            border_radius: BorderRadius::all(Val::Px((size_px * 0.2).clamp(8.0, 16.0))),
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            LibItemCoverFallback,
            icons.folder_open(),
            Node {
                width: Val::Px(icon_size),
                height: Val::Px(icon_size),
                ..Default::default()
            },
            ThemeTextColor(tokens::TEXT_SECONDARY),
        )],
    )
}

pub(super) fn spawn_cover_load_tasks(
    mut q_cover: Query<(Entity, &mut LibItemCover), (With<ImageNode>, With<Visibility>)>,
    mut channel: ResMut<LibItemCoverChannel>,
    mut covers: ResMut<CoverImages>,
    ctx: Res<ResourceClientCtx>,
) {
    const MAX_SPAWNS_PER_FRAME: usize = 8;
    let mut spawns = 0;

    for (entity, mut cover) in q_cover.iter_mut() {
        if cover.loaded || cover.cover_hash.is_empty() {
            continue;
        }
        if channel.loading.contains(&entity) {
            continue;
        }
        if spawns >= MAX_SPAWNS_PER_FRAME {
            break;
        }

        let cover_hash = cover.cover_hash.clone();
        channel.loading.insert(entity);
        cover.generation = covers.request(&cover_hash, entity, &channel.sender, &ctx.rt);

        spawns += 1;
    }
}

pub(super) fn handle_cover_load_results(
    mut q_cover: Query<(&mut ImageNode, &mut LibItemCover, &Children)>,
    mut q_fallback_visibility: Query<&mut Visibility, With<LibItemCoverFallback>>,
    mut channel: ResMut<LibItemCoverChannel>,
    ctx: Res<ResourceClientCtx>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    const MAX_RESULTS_PER_FRAME: usize = 12;
    for _ in 0..MAX_RESULTS_PER_FRAME {
        let Ok(result) = channel.receiver.try_recv() else {
            break;
        };

        channel.loading.remove(&result.entity);

        if let Ok((mut image_node, mut cover, children)) = q_cover.get_mut(result.entity) {
            if cover.cover_hash != result.cover_hash || cover.loaded || cover.generation != result.request_id {
                continue;
            }

            if let Some(image) = result.image {
                image_node.image = image.image;
                image_node.rect = image.rect;
                cover.loaded = true;
                for child in children.iter() {
                    if let Ok(mut fallback_visibility) = q_fallback_visibility.get_mut(child) {
                        *fallback_visibility = Visibility::Hidden;
                    }
                }
            } else {
                cover.loaded = true;
                let cover_hash = result.cover_hash.clone();
                let sender = ctx.invoke_sender.clone();
                ctx.rt.spawn(async move {
                    use lianyin_share::structs::invoke::InvokeSenderTrait;
                    let _ = sender
                        .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                            cover_hashes: vec![cover_hash],
                            ..Default::default()
                        })
                        .await;
                });
                for child in children.iter() {
                    if let Ok(mut fallback_visibility) = q_fallback_visibility.get_mut(child) {
                        *fallback_visibility = Visibility::Inherited;
                    }
                }
            }
        }
    }
    if !channel.receiver.is_empty() {
        redraw.write(bevy::window::RequestRedraw);
    }
}

/// A downloaded file can arrive after the disk miss. Invalidate that exact
/// hash; an earlier in-flight miss cannot mark the new generation as loaded.
pub(super) fn on_covers_downloaded(
    event: On<crate::ui::ui_event::RemoteCoversDownloaded>,
    mut covers: Query<&mut LibItemCover>,
) {
    for mut cover in &mut covers {
        if event.0.cover_hashes.contains(&cover.cover_hash) {
            cover.generation = cover.generation.wrapping_add(1);
            cover.loaded = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ui_event::RemoteCoversDownloaded;
    use lianyin_share::structs::emit::RemoteCoversDownloadedMsg;

    #[tokio::test]
    async fn catalog_update_cover_download_after_disk_miss_installs_the_fresh_image() {
        // T2: the real downloaded observer and disk-result consumer cooperate;
        // an in-flight older miss must not suppress the newly available image.
        let mut app = App::new();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        app.insert_resource(ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        app.init_resource::<LibItemCoverChannel>()
            .add_message::<bevy::window::RequestRedraw>()
            .init_resource::<Assets<Image>>()
            .add_observer(on_covers_downloaded)
            .add_systems(Update, handle_cover_load_results);
        let entity = app
            .world_mut()
            .spawn((
                LibItemCover {
                    cover_hash: "cover".into(),
                    loaded: false,
                    generation: 0,
                },
                ImageNode::default(),
            ))
            .with_children(|parent| {
                parent.spawn((LibItemCoverFallback, Visibility::Inherited));
            })
            .id();
        let fallback = app.world().get::<Children>(entity).unwrap()[0];
        app.world()
            .resource::<LibItemCoverChannel>()
            .sender
            .send(LibItemCoverResult {
                entity,
                cover_hash: "cover".into(),
                image: None,
                request_id: 0,
            })
            .unwrap();
        app.world_mut()
            .trigger(RemoteCoversDownloaded(RemoteCoversDownloadedMsg {
                cover_hashes: vec!["cover".into()],
                ..Default::default()
            }));
        app.update();
        assert!(!app.world().get::<LibItemCover>(entity).unwrap().loaded);
        let loaded = crate::ui::widget::cover_images::LoadedCover::add(
            Image::default(),
            &mut app.world_mut().resource_mut::<Assets<Image>>(),
        );
        app.world()
            .resource::<LibItemCoverChannel>()
            .sender
            .send(LibItemCoverResult {
                entity,
                cover_hash: "cover".into(),
                image: Some(loaded),
                request_id: 1,
            })
            .unwrap();
        app.update();
        assert!(app.world().get::<LibItemCover>(entity).unwrap().loaded);
        assert_ne!(app.world().get::<ImageNode>(entity).unwrap().image, Handle::default());
        assert_eq!(*app.world().get::<Visibility>(fallback).unwrap(), Visibility::Hidden);
    }
}
