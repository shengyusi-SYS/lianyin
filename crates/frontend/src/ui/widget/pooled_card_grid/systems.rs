//! 池化卡片网格 — 数据重绑、池扩展和点击处理

use crate::router_setup::*;
use bevy::{prelude::*, window::RequestRedraw};
use lianyin_share::structs::library::LibraryMeta;

use ui_widget::TapActivate;

use crate::plugin::ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now};
use crate::router_setup::ResLibraryDetailContext;
use crate::ui::view::library_detail::{LibraryDetailPageInstanceId, pending_play::RemoteLibraryAllSubtreePending};

use super::{
    CardItem, LocalCardItems, NeedCardRebind, PoolDeficit, PooledCardClickPolicy, PooledCardCover,
    PooledCardCoverFallback, PooledCardData, PooledCardGrid, PooledCardGridInner, PooledCardName, PooledCardSubtitle,
    PooledLibraryFolderChildrenCount, PooledLibraryFolderChildrenStats, PooledLibraryFolderMusicCount,
    RetiredCardCover,
};

// ============================================================================
// 池扩展系统
// ============================================================================

pub(super) fn expand_pool_system(
    mut commands: Commands,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    q_deficit: Query<(
        Entity,
        &PoolDeficit,
        &PooledCardGrid,
        &LocalCardItems,
        Option<&PooledCardClickPolicy>,
    )>,
    q_inner: Query<Entity, With<PooledCardGridInner>>,
    q_children: Query<&Children>,
) {
    for (grid_entity, deficit, config, local_items, click_policy) in &q_deficit {
        // 找到内容容器（PooledCardGridInner）
        let Some(inner_entity) = q_children.iter_descendants(grid_entity).find(|e| q_inner.contains(*e)) else {
            continue;
        };

        for &idx in &deficit.0 {
            // A refresh may have shortened the grid since the deficit was recorded.
            let Some(item) = local_items.get(idx) else {
                continue;
            };
            let card = super::card_builder::create_card(
                idx,
                item,
                config.columns,
                &config.dims,
                &icons.icons,
                &i18n,
                config.layout_kind,
            );
            if let Some(policy) = click_policy {
                let policy = PooledCardClickPolicy {
                    disabled: policy.disabled || item.remote_detail_unavailable(),
                };
                commands.entity(inner_entity).with_child((card, policy));
            } else {
                commands.entity(inner_entity).with_child(card);
            }
        }

        commands.entity(grid_entity).remove::<PoolDeficit>();
    }
}

// ============================================================================
// 数据重绑定系统
// ============================================================================

pub(super) fn card_rebind_system(
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
    q_grid: Query<&LocalCardItems, With<PooledCardGrid>>,
    q_parent: Query<&ChildOf>,
    mut q_cards: Query<(
        Entity,
        &NeedCardRebind,
        &mut PooledCardData,
        Option<&PooledCardClickPolicy>,
    )>,
    mut q_name: Query<
        &mut Text,
        (
            With<PooledCardName>,
            Without<PooledCardSubtitle>,
            Without<PooledLibraryFolderMusicCount>,
            Without<PooledLibraryFolderChildrenCount>,
        ),
    >,
    mut q_subtitle: Query<
        &mut Text,
        (
            With<PooledCardSubtitle>,
            Without<PooledCardName>,
            Without<PooledLibraryFolderMusicCount>,
            Without<PooledLibraryFolderChildrenCount>,
        ),
    >,
    mut q_library_music_count: Query<
        &mut Text,
        (
            With<PooledLibraryFolderMusicCount>,
            Without<PooledLibraryFolderChildrenCount>,
            Without<PooledCardName>,
            Without<PooledCardSubtitle>,
        ),
    >,
    mut q_library_children_count: Query<
        &mut Text,
        (
            With<PooledLibraryFolderChildrenCount>,
            Without<PooledLibraryFolderMusicCount>,
            Without<PooledCardName>,
            Without<PooledCardSubtitle>,
        ),
    >,
    mut q_library_children_stats: Query<&mut Node, With<PooledLibraryFolderChildrenStats>>,
    mut q_cover: Query<(&mut ImageNode, &mut PooledCardCover, Option<&mut RetiredCardCover>)>,
    mut q_fallback: Query<&mut Visibility, With<PooledCardCoverFallback>>,
    q_children_query: Query<&Children>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let mut needs_redraw = false;
    for (entity, rebind, mut card_data, policy) in q_cards.iter_mut() {
        let Some(item) = q_parent
            .iter_ancestors(entity)
            .find_map(|ancestor| q_grid.get(ancestor).ok())
            .and_then(|items| items.get(rebind.target_index))
        else {
            commands.entity(entity).remove::<NeedCardRebind>();
            continue;
        };
        needs_redraw = true;

        // 更新数据
        let cover_changed = card_data.0.cover_hash() != item.cover_hash();
        card_data.0 = item.clone();
        let disabled = item.remote_detail_unavailable();
        if policy.is_none_or(|policy| policy.disabled != disabled) {
            commands.entity(entity).insert(PooledCardClickPolicy { disabled });
        }
        let library_stats = match item {
            CardItem::LibraryFolder(folder) => Some((
                folder.music_count.to_string(),
                folder.children_count.to_string(),
                if folder.children_count > 0 {
                    Display::Flex
                } else {
                    Display::None
                },
            )),
            _ => None,
        };

        // 更新子节点文本
        for descendant in q_children_query.iter_descendants(entity) {
            if let Ok(mut text) = q_name.get_mut(descendant)
                && text.as_str() != item.name()
            {
                **text = item.name().to_string();
            }
            if let Ok(mut text) = q_subtitle.get_mut(descendant) {
                let subtitle = item.subtitle(&i18n);
                if text.as_str() != subtitle {
                    **text = subtitle;
                }
            }
            if let Some((music_count, children_count, children_display)) = &library_stats {
                if let Ok(mut text) = q_library_music_count.get_mut(descendant)
                    && text.as_str() != music_count
                {
                    **text = music_count.clone();
                }
                if let Ok(mut text) = q_library_children_count.get_mut(descendant)
                    && text.as_str() != children_count
                {
                    **text = children_count.clone();
                }
                if let Ok(mut node) = q_library_children_stats.get_mut(descendant)
                    && node.display != *children_display
                {
                    node.display = *children_display;
                }
            }
            // 更新封面
            if let Ok((mut image_node, mut cover, retired)) = q_cover.get_mut(descendant) {
                if cover.entity != descendant {
                    cover.entity = descendant;
                }
                if cover.remote_context.as_ref() != item.remote_cover_context() {
                    cover.remote_context = item.remote_cover_context().cloned();
                }
                if cover.cover_hash != item.cover_hash() {
                    if let Some(mut retired) = retired {
                        if item.cover_hash().is_empty() {
                            retired.0 = None;
                        } else if super::cover_tasks::reuse_card_cover_textures()
                            && let Some(previous) = super::super::cover_images::RetiredCover::take_from(
                                &cover.cover_hash,
                                &mut image_node.image,
                            )
                        {
                            retired.0 = Some(previous);
                        }
                    }
                    cover.cover_hash = item.cover_hash().to_owned();
                    if image_node.rect.is_some() {
                        image_node.rect = None;
                    }
                    if image_node.image != Handle::default() {
                        image_node.image = Handle::default();
                    }
                    cover.loaded = cover.cover_hash.is_empty();
                } else if cover.cover_hash.is_empty() && !cover.loaded {
                    cover.loaded = true;
                }
            }
            if cover_changed
                && let Ok(mut visibility) = q_fallback.get_mut(descendant)
                && *visibility != Visibility::Inherited
            {
                *visibility = Visibility::Inherited;
            }
        }

        commands.entity(entity).remove::<NeedCardRebind>();
    }

    if needs_redraw {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "pooled-card-rebind");
    }
}

pub(super) fn on_card_click(
    ev: On<TapActivate>,
    mut router: PageNavigator,
    mut commands: Commands,
    mut lib_ctx: ResMut<ResLibraryDetailContext>,
    pending: Res<RemoteLibraryAllSubtreePending>,
    page_ids: Query<&LibraryDetailPageInstanceId>,
    query: Query<(Entity, &PooledCardData, Option<&PooledCardClickPolicy>)>,
) {
    if let Ok((_, data, click_policy)) = query.get(ev.event_target()) {
        if click_policy.is_some_and(|policy| policy.disabled) || data.0.remote_detail_unavailable() {
            return;
        }
        if let Some(frame) = router.current()
            && let Some(instance) = frame.instance()
            && let Ok(page_id) = page_ids.get(instance)
            && pending.is_active_for_page(&page_id.0)
        {
            info!(page_instance_id = %page_id.0, "remote allsubtree pending active; folder navigation blocked");
            return;
        }
        info!("Card clicked: {}", data.0.name());
        // LibraryFolder 卡片需要先写桥接资源，library_detail builder 才能读取 meta/endpoint。
        if let CardItem::LibraryFolder(folder) = &data.0 {
            lib_ctx.meta = Some(LibraryMeta {
                id: folder.library_id.clone(),
                path: folder.path.clone(),
                name: folder.name.clone(),
                cover_hash: folder.cover_hash.clone(),
            });
            lib_ctx.endpoint_id = folder.remote_context.as_ref().map(|c| c.endpoint_id.clone());
        }
        let (route_id, params) = data.0.route();
        if let Err(err) = router.push(page_location(route_id, params)) {
            error!(?err, "card click navigate failed");
        } else if matches!(route_id, R_ALBUM_DETAIL | R_ARTIST_DETAIL) {
            let card = ev.event_target();
            commands
                .queue(move |world: &mut World| crate::ui::view::home::search_dialog::retain_for_detail(world, card));
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::{app::Update, asset::AssetPlugin, prelude::Messages, window::RequestRedraw};
    use bevy_resvg::prelude::SvgAsset;

    use super::*;
    use crate::{
        plugin::svg_icon::Icons,
        ui::widget::pooled_card_grid::{
            AlbumCardItem, CARD_DIMS_LIBRARY_FOLDER, LibraryFolderCardItem, PooledCardGridBundle,
            PooledLibraryFolderChildrenCount, PooledLibraryFolderChildrenStats, PooledLibraryFolderMusicCount,
            create_pooled_card,
        },
    };

    fn spawn_grid(world: &mut World, item: CardItem) -> Entity {
        world
            .spawn((
                PooledCardGridBundle::new(1, 1, Default::default()),
                LocalCardItems::new(vec![item]),
            ))
            .id()
    }

    fn library_folder(name: &str, music_count: usize, children_count: usize) -> CardItem {
        CardItem::LibraryFolder(LibraryFolderCardItem {
            library_id: "library-id".to_string(),
            name: name.to_string(),
            path: name.to_string(),
            cover_hash: String::new(),
            music_count,
            children_count,
            remote_context: None,
        })
    }

    fn marked_text<M: Component>(app: &mut App) -> String {
        let mut query = app.world_mut().query_filtered::<&Text, With<M>>();
        query
            .single(app.world())
            .expect("single marked text")
            .as_str()
            .to_string()
    }

    fn children_stats_display(app: &mut App) -> Display {
        let mut query = app
            .world_mut()
            .query_filtered::<&Node, With<PooledLibraryFolderChildrenStats>>();
        query.single(app.world()).expect("single folder stats node").display
    }

    #[test]
    fn card_rebind_requests_redraw_after_binding() {
        let mut app = App::new();
        app.add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_systems(Update, card_rebind_system);
        let grid = spawn_grid(
            app.world_mut(),
            CardItem::Album(AlbumCardItem {
                catalog: None,
                name: "rebinding-album".to_string(),
                artist: "artist".to_string(),
                album_name: "rebinding-album".to_string(),
                album_artist: "artist".to_string(),
                song_count: 1,
                cover_hash: String::new(),
            }),
        );

        app.world_mut().spawn((
            ChildOf(grid),
            PooledCardData(CardItem::Album(AlbumCardItem {
                catalog: None,
                name: "old-album".to_string(),
                artist: "old-artist".to_string(),
                album_name: "old-album".to_string(),
                album_artist: "old-artist".to_string(),
                song_count: 0,
                cover_hash: String::new(),
            })),
            NeedCardRebind { target_index: 0 },
        ));
        app.update();

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();
        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        assert_eq!(redraw_count, 1);
    }

    #[test]
    fn ui_perf_card_policy_rebind_writes_only_a_changed_policy() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.init_resource::<Messages<RequestRedraw>>();
        world.init_resource::<UiRedrawBurst>();
        world.insert_resource(crate::i18n::build_i18n("en"));
        let grid = spawn_grid(&mut world, library_folder("local", 1, 0));
        let card = world
            .spawn((
                ChildOf(grid),
                PooledCardData(library_folder("old", 0, 0)),
                PooledCardClickPolicy { disabled: false },
                NeedCardRebind { target_index: 0 },
            ))
            .id();
        world.clear_trackers();
        world.run_system_once(card_rebind_system).unwrap();
        assert!(
            !world
                .entity(card)
                .get_ref::<PooledCardClickPolicy>()
                .unwrap()
                .is_changed()
        );

        world.get_mut::<PooledCardClickPolicy>(card).unwrap().disabled = true;
        world.entity_mut(card).insert(NeedCardRebind { target_index: 0 });
        world.clear_trackers();
        world.run_system_once(card_rebind_system).unwrap();
        assert!(!world.get::<PooledCardClickPolicy>(card).unwrap().disabled);
        assert!(
            world
                .entity(card)
                .get_ref::<PooledCardClickPolicy>()
                .unwrap()
                .is_changed()
        );
    }

    #[test]
    fn artist_card_rebinds_release_caption_and_track_count_fallback() {
        // T2: real pooled builder and rebind system; only DTO input is synthetic.
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<SvgAsset>()
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_systems(Update, card_rebind_system);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let item = |album: Option<&str>| {
            CardItem::Artist(super::super::ArtistCardItem {
                catalog: None,
                name: "Performer".into(),
                artist_name: "Performer".into(),
                song_count: 3,
                preview_album: album.map(str::to_owned),
                avatar_cover_hash: String::new(),
            })
        };
        let i18n = crate::i18n::build_i18n("en");
        let card = app
            .world_mut()
            .spawn(create_pooled_card(
                0,
                &item(Some("Debut")),
                1,
                &super::super::CARD_DIMS_MOBILE,
                &icons,
                &i18n,
            ))
            .id();
        assert_eq!(marked_text::<PooledCardSubtitle>(&mut app), "Debut");
        let grid = spawn_grid(app.world_mut(), item(None));
        app.world_mut().entity_mut(card).insert(ChildOf(grid));
        app.update();
        assert_eq!(marked_text::<PooledCardSubtitle>(&mut app), "3 tracks");
        app.world_mut().get_mut::<LocalCardItems>(grid).unwrap().0[0] = item(Some("Live"));
        app.world_mut()
            .entity_mut(card)
            .insert(NeedCardRebind { target_index: 0 });
        app.update();
        assert_eq!(marked_text::<PooledCardSubtitle>(&mut app), "Live");
    }

    #[test]
    fn library_folder_card_rebind_updates_counts_and_optional_folder_stat() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<SvgAsset>()
            .add_message::<RequestRedraw>()
            .init_resource::<UiRedrawBurst>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_systems(Update, card_rebind_system);

        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = Icons::new(asset_server);
        let old = library_folder("old", 1, 0);
        let card = app
            .world_mut()
            .spawn(create_pooled_card(
                0,
                &old,
                1,
                &CARD_DIMS_LIBRARY_FOLDER,
                &icons,
                &crate::i18n::build_i18n("en"),
            ))
            .id();
        let grid = spawn_grid(app.world_mut(), library_folder("new", 12, 3));
        app.world_mut().entity_mut(card).insert(ChildOf(grid));

        app.update();

        assert_eq!(marked_text::<PooledCardName>(&mut app), "new");
        assert_eq!(marked_text::<PooledLibraryFolderMusicCount>(&mut app), "12");
        assert_eq!(marked_text::<PooledLibraryFolderChildrenCount>(&mut app), "3");
        assert_eq!(children_stats_display(&mut app), Display::Flex);

        app.world_mut().get_mut::<LocalCardItems>(grid).unwrap().0[0] = library_folder("third", 7, 0);
        app.world_mut()
            .entity_mut(card)
            .insert(NeedCardRebind { target_index: 0 });
        app.update();

        assert_eq!(marked_text::<PooledCardName>(&mut app), "third");
        assert_eq!(marked_text::<PooledLibraryFolderMusicCount>(&mut app), "7");
        assert_eq!(marked_text::<PooledLibraryFolderChildrenCount>(&mut app), "0");
        assert_eq!(children_stats_display(&mut app), Display::None);
    }
}

// Placeholder cards acquire their current remote action when the pool binds data.
pub(super) fn refresh_folder_details_visibility(
    cards: Query<(Entity, &PooledCardData), Changed<PooledCardData>>,
    children: Query<&Children>,
    mut trailing: Query<
        (&mut Node, Has<super::RemoteFolderDetails>),
        Or<(With<super::RemoteFolderDetails>, With<super::LocalFolderChevron>)>,
    >,
    mut commands: Commands,
) {
    for (entity, data) in &cards {
        let CardItem::LibraryFolder(folder) = &data.0 else {
            continue;
        };
        let remote = folder.remote_context.is_some();
        for child in children.iter_descendants(entity) {
            if let Ok((mut node, details)) = trailing.get_mut(child) {
                let display = if remote == details {
                    Display::Flex
                } else {
                    Display::None
                };
                if node.display != display {
                    if details {
                        commands.queue(move |world: &mut World| {
                            ui_widget::focus::set_display(world, child, display, entity)
                        });
                    } else {
                        node.display = display;
                    }
                }
            }
        }
    }
}
