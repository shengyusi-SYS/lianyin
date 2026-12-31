//! 根据卡片当前绑定的数据更新显示和操作资格。滚动与行池管理见 update。

use crate::router_setup::*;
use bevy::{prelude::*, ui::InteractionDisabled, window::RequestRedraw};
use lianyin_share::structs::library::LibraryMeta;
use ui_widget::TapActivate;

use crate::router_setup::ResLibraryDetailContext;
use crate::ui::view::library_detail::{LibraryDetailPageInstanceId, pending_play::RemoteLibraryAllSubtreePending};

use super::{
    CardItem, CardText, PooledCardCover, PooledCardCoverFallback, PooledCardData, PooledLibraryFolderChildrenStats,
    RetiredCardCover,
};

pub(super) fn project_cards(
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
    cards: Query<(Entity, &PooledCardData, Has<InteractionDisabled>), Changed<PooledCardData>>,
    children: Query<&Children>,
    mut labels: Query<(&CardText, &mut Text)>,
    mut trailing: Query<
        (
            &mut Node,
            Has<super::RemoteFolderDetails>,
            Has<super::LocalFolderChevron>,
        ),
        Or<(
            With<super::RemoteFolderDetails>,
            With<super::LocalFolderChevron>,
            With<PooledLibraryFolderChildrenStats>,
        )>,
    >,
    mut art: Query<(&mut ImageNode, &mut PooledCardCover, &mut RetiredCardCover)>,
    mut fallback: Query<&mut Visibility, With<PooledCardCoverFallback>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let mut updated = false;
    for (entity, data, disabled) in &cards {
        updated = true;
        let item = &data.0;
        let unavailable = item.remote_detail_unavailable();
        if unavailable != disabled {
            if unavailable {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
        for child in children.iter_descendants(entity) {
            if let Ok((label, mut text)) = labels.get_mut(child) {
                let next = match (label, item) {
                    (CardText::Name, _) => {
                        if text.as_str() != item.name() {
                            text.0 = item.name().to_owned();
                        }
                        continue;
                    }
                    (CardText::Subtitle, _) => item.subtitle(&i18n),
                    (CardText::MusicCount, CardItem::LibraryFolder(folder)) => folder.music_count.to_string(),
                    (CardText::ChildrenCount, CardItem::LibraryFolder(folder)) => folder.children_count.to_string(),
                    _ => continue,
                };
                if text.as_str() != next {
                    text.0 = next;
                }
            } else if let Ok((mut image, mut cover, mut retired)) = art.get_mut(child) {
                let changed = cover.cover_hash != item.cover_hash();
                if changed && item.cover_hash().is_empty() {
                    retired.0 = None;
                } else if changed
                    && super::cover_tasks::reuse_card_cover_textures()
                    && let Some(previous) =
                        super::super::cover_images::RetiredCover::take_from(&cover.cover_hash, &mut image.image)
                {
                    retired.0 = Some(previous);
                }
                if !cover.rebind(item.cover_hash(), item.remote_cover_context(), image.image.is_strong()) {
                    continue;
                }
                if image.rect.is_some() || image.image != Handle::default() {
                    image.rect = None;
                    image.image = Handle::default();
                }
                if let Ok(icons) = children.get(child) {
                    for icon in icons.iter() {
                        if let Ok(mut visibility) = fallback.get_mut(icon) {
                            visibility.set_if_neq(Visibility::Inherited);
                        }
                    }
                }
            } else if let CardItem::LibraryFolder(folder) = item
                && let Ok((mut node, details, chevron)) = trailing.get_mut(child)
            {
                let show = if details || chevron {
                    details == folder.remote_context.is_some()
                } else {
                    folder.children_count > 0
                };
                let display = if show { Display::Flex } else { Display::None };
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
    if updated {
        redraw.write(RequestRedraw);
    }
}

pub(super) fn on_card_click(
    ev: On<TapActivate>,
    mut router: PageNavigator,
    mut commands: Commands,
    mut lib_ctx: ResMut<ResLibraryDetailContext>,
    pending: Res<RemoteLibraryAllSubtreePending>,
    page_ids: Query<&LibraryDetailPageInstanceId>,
    query: Query<&PooledCardData, Without<InteractionDisabled>>,
) {
    if let Ok(data) = query.get(ev.event_target()) {
        if data.0.remote_detail_unavailable() {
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
