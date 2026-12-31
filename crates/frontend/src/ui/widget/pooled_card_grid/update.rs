//! 只把卡片索引映射到行和列。可见范围、滚动位置和回收由共用虚拟列表统一处理。

use bevy::{prelude::*, ui::ComputedUiRenderTargetInfo, window::RequestRedraw};
use ui_widget::{NeedBuild, NeedRebind, PooledList, PooledListInvalidated, PooledListItem, PooledListOwner};

use super::{
    CardItem, LocalCardItems, PooledCardData, PooledCardGrid, PooledCardItem,
    card_builder::{CardShape, spawn_card},
};

/// 窗口决定样式，容器的实际可用宽度决定列数。搜索弹窗和目录页可以有不同宽度。
fn layout(items: &LocalCardItems, viewport: Vec2, width: f32) -> (PooledCardGrid, f32, f32) {
    use CardShape::*;
    let (shape, min_width, column_gap, row_gap) = match items.0.first() {
        Some(CardItem::LibraryFolder(_)) => (Folder, 240., 8., 8.),
        Some(CardItem::Artist(_)) => (if viewport.x >= 768. { WideArtist } else { Artist }, 232., 16., 4.),
        _ if viewport.y < 540. => (CompactAlbum, 208., 16., 4.),
        _ if viewport.x >= 640. => (Album, 144., 16., 24.),
        _ => (Album, 134_f32.min(width * 0.48), 12., 20.),
    };
    let mut columns = ((width + column_gap) / (min_width + column_gap)).floor().max(1.) as usize;
    if shape == Folder {
        columns = columns.min(items.len().max(1));
    }
    let card_width = (width - column_gap * (columns - 1) as f32) / columns as f32;
    (
        PooledCardGrid {
            columns,
            column_gap,
            shape,
        },
        shape.height(card_width),
        row_gap,
    )
}

/// 以真正的布局结果唤醒下一次行池更新，外部滚动的文件夹初始高度可以为零。
pub(crate) fn sync_grid_layout(
    mut grids: Query<
        (
            Entity,
            &ComputedNode,
            &ComputedUiRenderTargetInfo,
            &LocalCardItems,
            &mut PooledCardGrid,
            &mut PooledList,
        ),
        Or<(
            Changed<ComputedNode>,
            Changed<ComputedUiRenderTargetInfo>,
            Changed<LocalCardItems>,
        )>,
    >,
    mut commands: Commands,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    for (entity, computed, target, items, mut grid, mut list) in &mut grids {
        let insets = computed.content_inset();
        let width = (computed.size().x - insets.min_inset.x - insets.max_inset.x) * computed.inverse_scale_factor();
        if width <= 0.0 {
            continue;
        }
        let (next, height, gap) = layout(items, target.logical_size(), width);
        let rows = items.len().div_ceil(next.columns);
        if list.total_count == rows && *grid == next && list.item_height == height && list.gap == gap {
            continue;
        }
        if grid.columns != 0 && grid.columns != next.columns {
            commands.entity(entity).insert(PooledListInvalidated);
        }
        grid.set_if_neq(next);
        list.total_count = rows;
        list.item_height = height;
        list.gap = gap;
        redraw.write(RequestRedraw);
    }
}

pub(super) fn bind_grid_rows(
    mut commands: Commands,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    grids: Query<(&PooledCardGrid, &LocalCardItems)>,
    rows: Query<(Entity, &PooledListOwner, &NeedRebind, Option<&Children>), With<PooledListItem>>,
    mut cards: Query<(&mut PooledCardItem, &mut PooledCardData)>,
    mut nodes: Query<&mut Node>,
) {
    for (row, owner, binding, children) in &rows {
        let Ok((grid, items)) = grids.get(owner.0) else {
            continue;
        };
        let Ok(mut node) = nodes.get_mut(row) else { continue };
        node.display = Display::Grid;
        node.grid_template_columns.clear();
        node.grid_template_columns
            .push(RepeatedGridTrack::flex(grid.columns as u16, 1.0));
        node.column_gap = px(grid.column_gap);
        let start = binding.target_index * grid.columns;
        let mut slots = children.into_iter().flat_map(|children| children.iter());
        for (offset, item) in items.0.iter().skip(start).take(grid.columns).enumerate() {
            let index = start + offset;
            if let Some(id) = slots.next()
                && let Ok((mut slot, mut data)) = cards.get_mut(id)
            {
                if slot.shape != grid.shape {
                    commands.entity(id).insert(grid.shape.root());
                    commands.entity(slot.art).insert(grid.shape.art());
                    slot.shape = grid.shape;
                }
                if slot.data_index != index {
                    slot.data_index = index;
                }
                if data.0 != *item {
                    data.0.clone_from(item);
                }
            } else {
                commands.entity(row).with_children(|parent| {
                    spawn_card(parent, index, item, grid.shape, &icons.icons, &i18n);
                });
            }
        }
        for extra in slots {
            commands.entity(extra).despawn();
        }
        commands.entity(row).remove::<(NeedBuild, NeedRebind)>();
    }
}
