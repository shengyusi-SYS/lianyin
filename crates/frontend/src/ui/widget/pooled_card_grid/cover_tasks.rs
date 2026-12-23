use std::collections::HashMap;
use std::time::Instant;

use bevy::{prelude::*, ui::widget::ImageNode};
use lianyin_share::structs::invoke::{EnsureCoversInvoke, FetchRemoteCoversInvoke, InvokeSenderTrait};

use crate::{ResourceClientCtx, invoke_sender::InvokeSender};

use super::super::cover_images::CoverImages;
use super::{
    CachedCardCoverOnly, CardCoverChannel, PooledCardCover, PooledCardCoverFallback, RemoteCoverContext,
    RetiredCardCover,
};

const REMOTE_RETRY_SECS: u64 = 3;

pub(super) fn reuse_card_cover_textures() -> bool {
    #[cfg(feature = "perf-probe")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var("LIANYIN_PERF_CARD_COVER_REUSE").as_deref() != Ok("0"))
    }
    #[cfg(not(feature = "perf-probe"))]
    true
}

fn centered_square_rect(width: u32, height: u32) -> Option<Rect> {
    let side = width.min(height);
    if side == 0 {
        return None;
    }
    let x = (width - side) as f32 / 2.0;
    let y = (height - side) as f32 / 2.0;
    Some(Rect::new(x, y, x + side as f32, y + side as f32))
}

pub(super) fn spawn_card_cover_tasks(
    mut icon_query: Query<(
        &PooledCardCover,
        &InheritedVisibility,
        &ComputedNode,
        Option<&mut RetiredCardCover>,
    )>,
    mut channel: ResMut<CardCoverChannel>,
    mut covers: ResMut<CoverImages>,
    ctx: Res<ResourceClientCtx>,
    mut demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
) {
    const MAX_SPAWNS: usize = 5;
    let mut spawns = 0;

    // 清理超时 remote_pending，允许重试
    let now = Instant::now();
    channel
        .remote_pending
        .retain(|_, requested_at| now.duration_since(*requested_at).as_secs() < REMOTE_RETRY_SECS);

    for (cover, visibility, computed, retired) in &mut icon_query {
        if cover.loaded || cover.cover_hash.is_empty() {
            continue;
        }
        if !visibility.get() || computed.size().min_element() <= 0.0 {
            continue;
        }
        if channel.loading.contains(&cover.entity) {
            continue;
        }
        if let Some(requested_at) = channel.remote_pending.get(&cover.cover_hash) {
            if let Some(demand) = demand.as_deref_mut() {
                demand.wake_at(*requested_at + std::time::Duration::from_secs(REMOTE_RETRY_SECS));
            }
            continue;
        }
        if spawns >= MAX_SPAWNS {
            break;
        }

        let entity = cover.entity;
        let cover_hash = cover.cover_hash.clone();
        channel.loading.insert(entity);

        if let Some(mut retired) = retired
            && retired.0.is_some()
        {
            covers.request_reusing(&cover_hash, entity, &channel.sender, &ctx.rt, retired.0.take());
        } else {
            covers.request(&cover_hash, entity, &channel.sender, &ctx.rt);
        }
        spawns += 1;
    }
}

pub(super) fn handle_card_cover_results(
    mut icon_query: Query<(
        &mut ImageNode,
        &mut PooledCardCover,
        &Children,
        Option<&CachedCardCoverOnly>,
    )>,
    mut fallback_query: Query<&mut Visibility, With<PooledCardCoverFallback>>,
    mut channel: ResMut<CardCoverChannel>,
    ctx: Res<ResourceClientCtx>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    const MAX_RESULTS: usize = 10;
    // 按 endpoint_id 分组的远端待拉 hash；无 remote_context 的走 ensure_covers。
    let mut remote_batches: HashMap<String, Vec<String>> = HashMap::new();
    let mut ensure_hashes: Vec<String> = Vec::new();

    for _ in 0..MAX_RESULTS {
        let Ok(result) = channel.receiver.try_recv() else {
            break;
        };
        channel.loading.remove(&result.entity);
        if let Ok((mut image_node, mut cover, children, cache_only)) = icon_query.get_mut(result.entity) {
            if cover.cover_hash == result.cover_hash && !cover.loaded {
                if let Some(img) = result.image {
                    image_node.rect = centered_square_rect(img.size.x, img.size.y);
                    image_node.image = img.image;
                    cover.loaded = true;
                    channel.remote_pending.remove(&result.cover_hash);
                    for child in children.iter() {
                        if let Ok(mut visibility) = fallback_query.get_mut(child) {
                            *visibility = Visibility::Hidden;
                        }
                    }
                } else if cache_only.is_some() {
                    // 只读详情的缓存 miss 为本次加载终态，不触发补刮削。
                    cover.loaded = true;
                    for child in children.iter() {
                        if let Ok(mut visibility) = fallback_query.get_mut(child) {
                            *visibility = Visibility::Inherited;
                        }
                    }
                } else if let Some(remote) = cover.remote_context.as_ref() {
                    // 本地 miss + 有来源 → 按 endpoint 分组发起拉取
                    for child in children.iter() {
                        if let Ok(mut visibility) = fallback_query.get_mut(child) {
                            *visibility = Visibility::Inherited;
                        }
                    }
                    if !channel.remote_pending.contains_key(&result.cover_hash) {
                        channel.remote_pending.insert(result.cover_hash.clone(), Instant::now());
                        remote_batches
                            .entry(remote.endpoint_id.clone())
                            .or_default()
                            .push(result.cover_hash.clone());
                    }
                } else {
                    // 无来源 → 走本地 ensure_covers（可能触发本地扫描路径）
                    for child in children.iter() {
                        if let Ok(mut visibility) = fallback_query.get_mut(child) {
                            *visibility = Visibility::Inherited;
                        }
                    }
                    if !channel.remote_pending.contains_key(&result.cover_hash) {
                        channel.remote_pending.insert(result.cover_hash.clone(), Instant::now());
                        ensure_hashes.push(result.cover_hash.clone());
                    }
                }
            }
        }
    }

    if !channel.receiver.is_empty() {
        redraw.write(bevy::window::RequestRedraw);
    }
    for (endpoint_id, cover_hashes) in remote_batches {
        dispatch_fetch_remote(&ctx.invoke_sender, &ctx.rt, endpoint_id, cover_hashes);
    }
    if !ensure_hashes.is_empty() {
        dispatch_ensure_covers(&ctx.invoke_sender, &ctx.rt, ensure_hashes);
    }
}

fn dispatch_fetch_remote(
    invoke_sender: &InvokeSender,
    rt: &tokio::runtime::Handle,
    endpoint_id: String,
    cover_hashes: Vec<String>,
) {
    let sender = invoke_sender.clone();
    rt.spawn(async move {
        let _ = sender
            .fetch_remote_covers(FetchRemoteCoversInvoke {
                endpoint_id,
                cover_hashes,
            })
            .await;
    });
}

fn dispatch_ensure_covers(invoke_sender: &InvokeSender, rt: &tokio::runtime::Handle, cover_hashes: Vec<String>) {
    let sender = invoke_sender.clone();
    rt.spawn(async move {
        let _ = sender
            .ensure_covers(EnsureCoversInvoke {
                cover_hashes,
                ..Default::default()
            })
            .await;
    });
}

/// 判定一个 `cover_hash` 是否值得发起加载任务（空字符串必须短路）。
///
/// 导出为 `pub` 仅用于测试与 UI 层保持一致性；运行时调用应直接参考
/// `spawn_card_cover_tasks` 的内部条件。
pub fn should_attempt_cover_load(cover_hash: &str) -> bool {
    !cover_hash.is_empty()
}

/// 判断某个库目录卡片项是否会向远端发起封面补拉。
///
/// 仅当 `cover_hash` 非空且存在 `remote_context` 时返回 true。
pub fn card_item_requests_remote_cover(cover_hash: &str, remote_context: Option<&RemoteCoverContext>) -> bool {
    should_attempt_cover_load(cover_hash) && remote_context.is_some()
}

#[cfg(test)]
mod tests {
    use bevy::prelude::Rect;

    use super::centered_square_rect;

    #[test]
    fn cover_crop_centers_landscape_and_portrait_images() {
        assert_eq!(
            centered_square_rect(1200, 800),
            Some(Rect::new(200.0, 0.0, 1000.0, 800.0))
        );
        assert_eq!(
            centered_square_rect(800, 1200),
            Some(Rect::new(0.0, 200.0, 800.0, 1000.0))
        );
        assert_eq!(centered_square_rect(800, 800), Some(Rect::new(0.0, 0.0, 800.0, 800.0)));
        assert_eq!(centered_square_rect(0, 800), None);
    }
    #[tokio::test]
    async fn e10_auxiliary_card_budget_keeps_results_and_rejects_rebound_targets() {
        use super::super::{CardCoverChannel, CardCoverResult, PooledCardCover};
        use bevy::prelude::*;
        let mut app = App::new();
        app.init_resource::<Assets<Image>>()
            .init_resource::<CardCoverChannel>()
            .add_message::<bevy::window::RequestRedraw>();
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        app.insert_resource(crate::ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        app.add_systems(Update, super::handle_card_cover_results);
        app.add_observer(super::on_cover_settled);
        let mut entities = Vec::new();
        let mut initial_images = Vec::new();
        for index in 0..12 {
            let hash = format!("synthetic-{index}");
            let entity = app
                .world_mut()
                .spawn((
                    ImageNode::default(),
                    PooledCardCover {
                        cover_hash: hash.clone(),
                        entity: Entity::PLACEHOLDER,
                        loaded: false,
                        remote_context: None,
                    },
                ))
                .with_children(|parent| {
                    parent.spawn((super::super::PooledCardCoverFallback, Visibility::Inherited));
                })
                .id();
            app.world_mut().get_mut::<PooledCardCover>(entity).unwrap().entity = entity;
            entities.push(entity);
            initial_images.push(app.world().get::<ImageNode>(entity).unwrap().image.clone());
            app.world_mut()
                .resource_mut::<CardCoverChannel>()
                .remote_pending
                .insert(hash.clone(), std::time::Instant::now());
            app.world_mut().trigger(crate::ui::ui_event::RemoteCoversDownloaded(
                lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                    cover_hashes: vec![hash.clone()],
                    ..Default::default()
                },
            ));
            app.world_mut().trigger(crate::ui::ui_event::RemoteCoversDownloaded(
                lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
                    settled_hashes: vec![hash.clone()],
                    ..Default::default()
                },
            ));
            assert!(!app.world().get::<PooledCardCover>(entity).unwrap().loaded);
            let loaded = crate::ui::widget::cover_images::LoadedCover::add(
                Image::default(),
                &mut app.world_mut().resource_mut::<Assets<Image>>(),
            );
            app.world()
                .resource::<CardCoverChannel>()
                .sender
                .send(CardCoverResult {
                    entity,
                    cover_hash: hash,
                    image: Some(loaded),
                    request_id: 0,
                })
                .unwrap();
        }
        app.update();
        assert_eq!(app.world().resource::<CardCoverChannel>().receiver.len(), 2);
        for (index, entity) in entities[..10].iter().enumerate() {
            assert!(app.world().get::<PooledCardCover>(*entity).unwrap().loaded);
            assert_ne!(
                app.world().get::<ImageNode>(*entity).unwrap().image,
                initial_images[index]
            );
        }
        app.world_mut()
            .get_mut::<PooledCardCover>(entities[10])
            .unwrap()
            .cover_hash = "new-target".into();
        app.world_mut().despawn(entities[11]);
        app.update();
        assert_eq!(app.world().resource::<CardCoverChannel>().receiver.len(), 0);
        assert!(!app.world().get::<PooledCardCover>(entities[10]).unwrap().loaded);
        assert_eq!(
            app.world().get::<ImageNode>(entities[10]).unwrap().image,
            initial_images[10]
        );
    }

    #[tokio::test]
    async fn music_detail_cover_cache_miss_does_not_request_scrape() {
        use super::super::{CachedCardCoverOnly, CardCoverChannel, CardCoverResult, PooledCardCover};
        use crate::{
            ResourceClientCtx,
            invoke_sender::InvokeSender,
            plugin::svg_icon::{Icons, ResSvgIcons},
            ui::{
                popup::PopupLayer,
                widget::music_detail_dialog::{MusicDetailDialogPlugin, OpenMusicDetailDialog},
            },
        };
        use bevy::prelude::*;
        use lianyin_share::structs::{
            invoke::Ivk,
            music::{MusicId, MusicMeta},
        };
        for cache_only in [true, false] {
            let mut app = App::new();
            app.add_plugins((
                MinimalPlugins,
                AssetPlugin::default(),
                bevy::scene::ScenePlugin,
                bevy_resvg::prelude::SvgPlugin,
                MusicDetailDialogPlugin,
                ui_widget::design_system::OverlayPlugin,
            ));
            app.init_resource::<Assets<Image>>()
                .init_resource::<CardCoverChannel>()
                .init_resource::<bevy::input_focus::InputFocus>()
                .add_message::<bevy::window::RequestRedraw>();
            app.insert_resource(crate::i18n::build_i18n("en"));
            let asset_server = app.world().resource::<AssetServer>().clone();
            app.insert_resource(ResSvgIcons {
                icons: Icons::new(asset_server),
            });
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(4);
            let (_emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
            app.insert_resource(ResourceClientCtx {
                invoke_sender: InvokeSender { ivk_tx },
                emt_rx,
                rt: tokio::runtime::Handle::current(),
            });
            app.add_systems(Update, super::handle_card_cover_results);
            app.world_mut().spawn(PopupLayer);
            let meta = MusicMeta {
                id: MusicId::new(),
                cover_hash: "controlled-cache-miss".into(),
                ..default()
            };
            app.world_mut().trigger(OpenMusicDetailDialog {
                opener: Entity::PLACEHOLDER,
                music_id: meta.id.clone(),
                fallback_meta: meta,
                unmaterialized_remote: true,
                origin: crate::ui::widget::music_detail_dialog::DetailOrigin::Catalog(None),
            });
            app.world_mut().flush();
            let entity = app
                .world_mut()
                .query::<&PooledCardCover>()
                .single(app.world())
                .unwrap()
                .entity;
            assert!(app.world().get::<CachedCardCoverOnly>(entity).is_some());
            if !cache_only {
                app.world_mut().entity_mut(entity).remove::<CachedCardCoverOnly>();
            }
            // Feed a controlled disk miss to the actual production result handler, without reading user caches.
            app.world()
                .resource::<CardCoverChannel>()
                .sender
                .try_send(CardCoverResult {
                    entity,
                    request_id: 0,
                    cover_hash: "controlled-cache-miss".into(),
                    image: None,
                })
                .unwrap();
            app.update();
            if cache_only {
                assert!(
                    app.world().resource::<CardCoverChannel>().remote_pending.is_empty(),
                    "opening details must not schedule cover repair"
                );
                assert!(app.world().get::<PooledCardCover>(entity).unwrap().loaded);
                tokio::task::yield_now().await;
                assert!(ivk_rx.try_recv().is_err());
            } else {
                let request = tokio::time::timeout(std::time::Duration::from_secs(1), ivk_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let Ivk::EnsureCovers(reply, params) = request else {
                    panic!("ordinary cards keep ensure behavior")
                };
                assert_eq!(params.cover_hashes, vec!["controlled-cache-miss"]);
                reply.send(Ok(())).unwrap();
            }
        }
    }
}

pub(super) fn on_cover_settled(
    event: On<crate::ui::ui_event::RemoteCoversDownloaded>,
    mut channel: ResMut<CardCoverChannel>,
    mut covers: Query<&mut PooledCardCover>,
) {
    for mut cover in &mut covers {
        if event.0.cover_hashes.contains(&cover.cover_hash) {
            cover.loaded = false;
        } else if event.0.settled_hashes.contains(&cover.cover_hash)
            && channel.remote_pending.contains_key(&cover.cover_hash)
            && !channel.loading.contains(&cover.entity)
        {
            cover.loaded = true;
        }
    }
    for hash in event.0.cover_hashes.iter().chain(&event.0.settled_hashes) {
        channel.remote_pending.remove(hash);
    }
}

/// Demand follows the bounded visible pool, not the full catalog page.
pub(super) fn request_catalog_covers(
    cards: Query<(Entity, &super::PooledCardData, &Node)>,
    mut requested: Local<HashMap<Entity, lianyin_share::structs::query::CatalogObjectRef>>,
    ctx: Res<ResourceClientCtx>,
) {
    requested.retain(|entity, _| cards.contains(*entity));
    let mut objects = Vec::new();
    for (entity, data, node) in &cards {
        if node.display == Display::None {
            requested.remove(&entity);
            continue;
        }
        if !data.0.cover_hash().is_empty() {
            requested.remove(&entity);
            continue;
        }
        let object = match &data.0 {
            super::CardItem::Album(item) => item.catalog.as_ref(),
            super::CardItem::Artist(item) => item.catalog.as_ref(),
            super::CardItem::LibraryFolder(_) => None,
        };
        let Some(object) = object else {
            continue;
        };
        if requested.get(&entity) == Some(object) {
            continue;
        }
        requested.insert(entity, object.clone());
        objects.push(object.clone());
    }
    if objects.is_empty() {
        return;
    }
    let sender = ctx.invoke_sender.clone();
    ctx.rt.spawn(async move {
        let _ = sender
            .ensure_covers(EnsureCoversInvoke {
                catalog_objects: objects,
                ..Default::default()
            })
            .await;
    });
}
