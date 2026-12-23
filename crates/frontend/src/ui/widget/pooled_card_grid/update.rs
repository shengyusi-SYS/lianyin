use bevy::prelude::*;

use super::{
    CARD_DIMS_MOBILE, CardDimensions, GridMetrics, MobileLockState, NeedCardRebind, PoolDeficit, PooledCardGrid,
    PooledCardGridBinding, PooledCardGridInner, PooledCardGridState, PooledCardGridWidthStrategy, PooledCardItem,
    PooledCardLayoutKind, ResolvedCardLayout, calculate_columns, card_dimensions, card_grid_content_height,
    card_position, catalog_card_layout, fluid_desktop_card_geometry, library_folder_layout,
    locked_mobile_two_column_geometry, resolve_grid_metrics, visible_card_range,
};

fn apply_card_size(node: &mut Node, dims: &CardDimensions, columns: usize, layout_kind: PooledCardLayoutKind) {
    node.width = if matches!(layout_kind, PooledCardLayoutKind::LibraryFolder) && columns == 1 {
        Val::Percent(100.0)
    } else {
        Val::Px(dims.width)
    };
    node.height = Val::Px(dims.height);
}

type GridQueryItem = (
    Entity,
    &'static mut PooledCardGrid,
    &'static mut PooledCardGridState,
    &'static PooledCardGridBinding,
    Option<&'static ScrollPosition>,
    Option<&'static ComputedNode>,
    Option<&'static UiGlobalTransform>,
);

fn layout_for_width(
    breakpoint: &crate::ui::viewport::ViewportSize,
    container_width: f32,
    layout_kind: PooledCardLayoutKind,
    total_count: usize,
) -> ResolvedCardLayout {
    match layout_kind {
        PooledCardLayoutKind::CatalogAlbum | PooledCardLayoutKind::CatalogArtist => catalog_card_layout(
            breakpoint,
            container_width,
            layout_kind == PooledCardLayoutKind::CatalogArtist,
        ),
        PooledCardLayoutKind::LibraryFolder => library_folder_layout(container_width, total_count),
        PooledCardLayoutKind::Standard => {
            let minimum_dims = card_dimensions(breakpoint);
            // Column count uses the minimum width, before sharing any leftover space.
            let columns = calculate_columns(container_width, &minimum_dims);
            let dims = if *breakpoint >= crate::ui::viewport::ViewportSize::Medium {
                fluid_desktop_card_geometry(container_width)
            } else {
                minimum_dims
            };
            ResolvedCardLayout { columns, dims }
        }
    }
}

pub(super) fn pooled_card_grid_breakpoint_system(
    breakpoint: Res<crate::ui::viewport::ViewportSize>,
    mut q_grid: Query<GridQueryItem>,
    q_scroll: Query<&ScrollPosition>,
    q_computed: Query<&ComputedNode>,
    q_gt: Query<&UiGlobalTransform>,
    q_children: Query<&Children>,
    mut q_card: Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind), Without<PooledCardGridInner>>,
    mut q_inner: Query<&mut Node, With<PooledCardGridInner>>,
    mut commands: Commands,
) {
    for (grid_entity, mut config, mut state, binding, own_scroll, own_computed, own_gt) in q_grid.iter_mut() {
        let breakpoint_dims = match config.layout_kind {
            PooledCardLayoutKind::Standard => card_dimensions(&breakpoint),
            _ => config.dims,
        };

        let Some(metrics) =
            resolve_grid_metrics(binding, own_scroll, own_computed, own_gt, &q_scroll, &q_computed, &q_gt)
        else {
            if config.dims != breakpoint_dims {
                config.dims = breakpoint_dims;
            }
            continue;
        };
        if metrics.container_width <= 0.0 {
            continue;
        }

        if config.width_strategy == PooledCardGridWidthStrategy::MobileLockedTwoColumn
            && handle_mobile_locked_layout(
                &breakpoint,
                &metrics,
                &mut config,
                &mut state,
                grid_entity,
                &q_children,
                &mut q_inner,
                &mut q_card,
                &mut commands,
            )
        {
            continue;
        }

        if config.width_strategy == PooledCardGridWidthStrategy::MobileLockedTwoColumn
            && matches!(state.mobile_lock_state, MobileLockState::Suppressed)
            && *breakpoint < crate::ui::viewport::ViewportSize::Medium
        {
            continue;
        }

        let layout = layout_for_width(
            &breakpoint,
            metrics.container_width,
            config.layout_kind,
            config.total_count,
        );
        apply_resolved_layout(
            &mut config,
            &mut state,
            grid_entity,
            &metrics,
            layout,
            false,
            &q_children,
            &mut q_inner,
            &mut q_card,
            &mut commands,
        );

        debug!(
            "PooledCardGrid breakpoint change: dims={}x{}, columns={}",
            layout.dims.width, layout.dims.height, layout.columns,
        );
    }
}

pub(super) fn pooled_card_grid_resize_system(
    breakpoint: Res<crate::ui::viewport::ViewportSize>,
    mut q_grid: Query<GridQueryItem>,
    q_scroll: Query<&ScrollPosition>,
    q_computed: Query<&ComputedNode>,
    q_gt: Query<&UiGlobalTransform>,
    q_children: Query<&Children>,
    mut q_card: Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind), Without<PooledCardGridInner>>,
    mut q_inner: Query<&mut Node, With<PooledCardGridInner>>,
    mut commands: Commands,
) {
    for (grid_entity, mut config, mut state, binding, own_scroll, own_computed, own_gt) in q_grid.iter_mut() {
        let Some(metrics) =
            resolve_grid_metrics(binding, own_scroll, own_computed, own_gt, &q_scroll, &q_computed, &q_gt)
        else {
            continue;
        };
        if metrics.container_width <= 0.0 {
            continue;
        }

        if config.width_strategy == PooledCardGridWidthStrategy::MobileLockedTwoColumn
            && handle_mobile_locked_layout(
                &breakpoint,
                &metrics,
                &mut config,
                &mut state,
                grid_entity,
                &q_children,
                &mut q_inner,
                &mut q_card,
                &mut commands,
            )
        {
            continue;
        }

        if (metrics.container_width - config.last_width).abs() < 2.0 {
            continue;
        }
        let layout = layout_for_width(
            &breakpoint,
            metrics.container_width,
            config.layout_kind,
            config.total_count,
        );
        let old_columns = config.columns;
        debug!(
            "PooledCardGrid resize: {}px → {} columns (was {})",
            metrics.container_width, layout.columns, old_columns
        );
        apply_resolved_layout(
            &mut config,
            &mut state,
            grid_entity,
            &metrics,
            layout,
            false,
            &q_children,
            &mut q_inner,
            &mut q_card,
            &mut commands,
        );
    }
}

fn handle_mobile_locked_layout(
    breakpoint: &crate::ui::viewport::ViewportSize,
    metrics: &GridMetrics,
    config: &mut Mut<PooledCardGrid>,
    state: &mut Mut<PooledCardGridState>,
    grid_entity: Entity,
    q_children: &Query<&Children>,
    q_inner: &mut Query<&mut Node, With<PooledCardGridInner>>,
    q_card: &mut Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind), Without<PooledCardGridInner>>,
    commands: &mut Commands,
) -> bool {
    let is_mobile = *breakpoint < crate::ui::viewport::ViewportSize::Medium;
    match state.mobile_lock_state {
        MobileLockState::Pending if is_mobile => {
            let Some(dims) = locked_mobile_two_column_geometry(metrics.container_width, CARD_DIMS_MOBILE.gap) else {
                return true;
            };
            let layout = ResolvedCardLayout { columns: 2, dims };
            state.mobile_lock_state = MobileLockState::Locked(layout);
            apply_resolved_layout(
                config,
                state,
                grid_entity,
                metrics,
                layout,
                true,
                q_children,
                q_inner,
                q_card,
                commands,
            );
            true
        }
        MobileLockState::Pending => {
            state.mobile_lock_state = MobileLockState::Suppressed;
            false
        }
        MobileLockState::Locked(layout) => {
            apply_resolved_layout(
                config,
                state,
                grid_entity,
                metrics,
                layout,
                false,
                q_children,
                q_inner,
                q_card,
                commands,
            );
            true
        }
        MobileLockState::Suppressed => false,
    }
}

fn apply_resolved_layout(
    config: &mut Mut<PooledCardGrid>,
    state: &mut Mut<PooledCardGridState>,
    grid_entity: Entity,
    metrics: &GridMetrics,
    layout: ResolvedCardLayout,
    force_reflow: bool,
    q_children: &Query<&Children>,
    q_inner: &mut Query<&mut Node, With<PooledCardGridInner>>,
    q_card: &mut Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind), Without<PooledCardGridInner>>,
    commands: &mut Commands,
) {
    let layout_changed = config.columns != layout.columns || config.dims != layout.dims;
    if layout_changed {
        config.columns = layout.columns;
        config.dims = layout.dims;
    }
    if config.last_width != metrics.container_width {
        config.last_width = metrics.container_width;
    }

    let content_height = Val::Px(card_grid_content_height(
        config.total_count,
        layout.columns,
        &layout.dims,
    ));
    // Each grid has one content container; stop before walking its card subtrees.
    if let Some(inner_entity) = q_children
        .iter_descendants(grid_entity)
        .find(|entity| q_inner.contains(*entity))
    {
        if let Ok(mut inner_node) = q_inner.get_mut(inner_entity) {
            if inner_node.height != content_height || inner_node.min_height != content_height {
                inner_node.height = content_height;
                inner_node.min_height = content_height;
            }
        }
    }

    if state.container_height != metrics.container_height {
        state.container_height = metrics.container_height;
    }
    if !force_reflow && !layout_changed {
        return;
    }

    let new_range = visible_card_range(
        metrics.scroll_top,
        metrics.container_height,
        layout.columns,
        config.total_count,
        config.buffer_rows,
        &layout.dims,
    );
    state.visible_range = new_range.clone();
    reflow_cards(
        commands,
        grid_entity,
        q_children,
        q_card,
        new_range,
        layout.columns,
        &layout.dims,
    );
}

/// 每帧重算可见范围，按增量更新卡片。
///
/// 不再依赖 `Changed<ScrollPosition>` filter：
/// - External 绑定下 grid 自身可能不持 `ScrollPosition`；
/// - 外部 viewport 尺寸或位置变化（并非由 ScrollPosition 驱动）也可能改变可见区；
/// - 开销上仍低于 rebind 成本（range 与高度均未变则 early-return）。
pub(super) fn pooled_card_grid_system(
    mut q_grid: Query<GridQueryItem>,
    q_scroll: Query<&ScrollPosition>,
    q_computed: Query<&ComputedNode>,
    q_gt: Query<&UiGlobalTransform>,
    q_children: Query<&Children>,
    mut q_card: Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind)>,
    mut commands: Commands,
) {
    for (grid_entity, config, mut state, binding, own_scroll, own_computed, own_gt) in q_grid.iter_mut() {
        let Some(metrics) =
            resolve_grid_metrics(binding, own_scroll, own_computed, own_gt, &q_scroll, &q_computed, &q_gt)
        else {
            continue;
        };

        let new_range = visible_card_range(
            metrics.scroll_top,
            metrics.container_height,
            config.columns,
            config.total_count,
            config.buffer_rows,
            &config.dims,
        );

        let geometry_changed = (state.container_height - metrics.container_height).abs() > f32::EPSILON;
        if geometry_changed {
            state.container_height = metrics.container_height;
        }

        if !geometry_changed && new_range == state.visible_range {
            continue;
        }

        let old_range = state.visible_range.clone();
        state.visible_range = new_range.clone();

        let needed_indices: Vec<usize> = new_range.clone().filter(|i| !old_range.contains(i)).collect();
        let mut needed_iter = needed_indices.iter().copied().peekable();

        let card_entities: Vec<Entity> = q_children
            .iter_descendants(grid_entity)
            .filter(|en| q_card.contains(*en))
            .collect();

        for card_entity in card_entities {
            let Ok((mut card_item, mut node, layout_kind)) = q_card.get_mut(card_entity) else {
                continue;
            };

            if let Some(current_index) = card_item.data_index {
                if !new_range.contains(&current_index) {
                    if let Some(&new_index) = needed_iter.peek() {
                        needed_iter.next();
                        card_item.data_index = Some(new_index);
                        let (top, left) = card_position(new_index, config.columns, &config.dims);
                        node.top = Val::Px(top);
                        node.left = Val::Px(left);
                        apply_card_size(&mut node, &config.dims, config.columns, *layout_kind);
                        commands
                            .entity(card_entity)
                            .insert(NeedCardRebind {
                                target_index: new_index,
                            })
                            .insert(Visibility::Inherited);
                    } else {
                        card_item.data_index = None;
                        node.top = Val::Px(0.0);
                        node.left = Val::Px(0.0);
                        commands.entity(card_entity).insert(Visibility::Hidden);
                    }
                }
            } else if let Some(new_index) = needed_iter.next() {
                card_item.data_index = Some(new_index);
                let (top, left) = card_position(new_index, config.columns, &config.dims);
                node.top = Val::Px(top);
                node.left = Val::Px(left);
                apply_card_size(&mut node, &config.dims, config.columns, *layout_kind);
                commands
                    .entity(card_entity)
                    .insert(NeedCardRebind {
                        target_index: new_index,
                    })
                    .insert(Visibility::Inherited);
            }
        }

        let remaining: Vec<usize> = needed_iter.collect();
        if !remaining.is_empty() {
            debug!("PoolDeficit detected (scroll): {} cards needed", remaining.len());
            commands.entity(grid_entity).insert(PoolDeficit(remaining));
        }
    }
}

fn reflow_cards(
    commands: &mut Commands,
    grid_entity: Entity,
    q_children: &Query<&Children>,
    q_card: &mut Query<(&mut PooledCardItem, &mut Node, &PooledCardLayoutKind), Without<PooledCardGridInner>>,
    new_range: std::ops::Range<usize>,
    new_columns: usize,
    dims: &CardDimensions,
) {
    let card_entities: Vec<Entity> = q_children
        .iter_descendants(grid_entity)
        .filter(|en| q_card.contains(*en))
        .collect();

    let indices_to_assign: Vec<usize> = new_range.collect();
    let mut assign_iter = indices_to_assign.iter().copied();
    for card_entity in &card_entities {
        if let Ok((mut card_item, mut node, layout_kind)) = q_card.get_mut(*card_entity) {
            if let Some(idx) = assign_iter.next() {
                let binding_changed = card_item.data_index != Some(idx);
                card_item.data_index = Some(idx);
                let (top, left) = card_position(idx, new_columns, dims);
                node.top = Val::Px(top);
                node.left = Val::Px(left);
                apply_card_size(&mut node, dims, new_columns, *layout_kind);
                let mut entity_commands = commands.entity(*card_entity);
                if binding_changed {
                    entity_commands.insert(NeedCardRebind { target_index: idx });
                }
                entity_commands.insert(Visibility::Inherited);
            } else {
                card_item.data_index = None;
                node.top = Val::Px(0.0);
                node.left = Val::Px(0.0);
                commands.entity(*card_entity).insert(Visibility::Hidden);
            }
        }
    }

    let remaining: Vec<usize> = assign_iter.collect();
    if !remaining.is_empty() {
        debug!("PoolDeficit detected (reflow): {} cards needed", remaining.len());
        commands.entity(grid_entity).insert(PoolDeficit(remaining));
    }
}

#[cfg(test)]
mod tests {
    // T2（hermetic）：运行实际断点/reflow/scroll schedule，核验锁定尺寸与增量
    // rebind；纯几何函数不能覆盖系统顺序和已有实体的复用。
    use crate::ui::viewport::ViewportSize;
    use bevy::prelude::*;

    use super::pooled_card_grid_breakpoint_system;
    use crate::ui::widget::pooled_card_grid::{
        CARD_DIMS_DESKTOP, CARD_DIMS_MOBILE, MobileLockState, NeedCardRebind, PooledCardGrid, PooledCardGridBinding,
        PooledCardGridInner, PooledCardGridState, PooledCardGridWidthStrategy, PooledCardItem, PooledCardLayoutKind,
        card_grid_content_height,
    };

    #[test]
    fn pooled_grid_layout_shrink_keeps_tail_cards_for_self_and_external_scroll() {
        // T1: actual layout and range/rebind consumer, including an external detail viewport.
        for external in [false, true] {
            let mut world = World::new();
            world.init_resource::<bevy::ui::UiRoots>();
            world.init_resource::<bevy::transform::StaticTransformOptimizations>();
            world.init_resource::<bevy::text::FontCx>();
            world.init_resource::<bevy::text::RemSize>();
            let dims = CARD_DIMS_MOBILE;
            let stride = dims.height + dims.gap;
            let full_height = card_grid_content_height(20, 2, &dims);
            let root = world
                .spawn((
                    Node {
                        width: Val::Px(400.0),
                        height: Val::Px(stride),
                        overflow: Overflow::scroll_y(),
                        flex_direction: FlexDirection::Column,
                        ..default()
                    },
                    ScrollPosition(Vec2::new(0.0, full_height - stride)),
                ))
                .id();
            let grid = if external {
                world
                    .spawn((
                        Node {
                            width: Val::Px(400.0),
                            height: Val::Px(full_height),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        ChildOf(root),
                    ))
                    .id()
            } else {
                root
            };
            world.entity_mut(grid).insert((
                PooledCardGrid {
                    total_count: 20,
                    columns: 2,
                    buffer_rows: 0,
                    last_width: 400.0,
                    dims,
                    width_strategy: PooledCardGridWidthStrategy::Default,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState::default(),
                if external {
                    PooledCardGridBinding::External {
                        scroll_owner: root,
                        viewport_owner: root,
                    }
                } else {
                    PooledCardGridBinding::SelfOwned
                },
            ));
            let inner = world
                .spawn((
                    Node {
                        height: Val::Px(full_height),
                        min_height: Val::Px(full_height),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    PooledCardGridInner,
                    ChildOf(grid),
                ))
                .id();
            for _ in 0..6 {
                world.spawn((
                    PooledCardItem { data_index: None },
                    PooledCardLayoutKind::Standard,
                    Node {
                        position_type: PositionType::Absolute,
                        ..default()
                    },
                    ChildOf(inner),
                ));
            }
            let mut schedule = Schedule::default();
            schedule.add_systems(
                (
                    bevy::ui::clear_transient_dirty_flags,
                    bevy::ui::update_ui_roots,
                    bevy::ui::sync_taffy_styles_with_nodes,
                    bevy::ui::mark_dirty_ui_trees,
                    bevy::ui::ui_layout_system,
                    bevy::ui::update_computed_nodes,
                    bevy::ui::update_border_radius,
                    super::pooled_card_grid_system,
                )
                    .chain(),
            );
            schedule.run(&mut world);
            assert!(
                world
                    .get::<PooledCardGridState>(grid)
                    .unwrap()
                    .visible_range
                    .contains(&19)
            );
            let items = (0..6)
                .map(|index| {
                    crate::ui::widget::pooled_card_grid::CardItem::Album(
                        crate::ui::widget::pooled_card_grid::AlbumCardItem {
                            catalog: None,
                            name: format!("Album {index}"),
                            artist: String::new(),
                            album_name: format!("Album {index}"),
                            album_artist: String::new(),
                            song_count: 1,
                            cover_hash: String::new(),
                        },
                    )
                })
                .collect();
            crate::ui::widget::pooled_card_grid::replace_card_items(&mut world, grid, items);
            if external {
                world.get_mut::<Node>(grid).unwrap().height = Val::Px(card_grid_content_height(6, 2, &dims));
            }
            world.flush();
            schedule.run(&mut world);
            schedule.run(&mut world);
            let range = &world.get::<PooledCardGridState>(grid).unwrap().visible_range;
            assert!(range.contains(&5));
            assert_eq!(range.end, 6);
            assert_eq!(world.get::<ScrollPosition>(root).unwrap().y, full_height - stride);
            let bound: Vec<_> = world
                .query::<&PooledCardItem>()
                .iter(&world)
                .filter_map(|card| card.data_index)
                .collect();
            assert!(bound.contains(&5));
            assert!(bound.iter().all(|index| *index < 6));
        }
    }

    #[test]
    fn standard_pooled_cards_follow_shared_breakpoint_contract() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(ViewportSize::Medium)
            .add_systems(Update, pooled_card_grid_breakpoint_system);

        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 1,
                    columns: 2,
                    buffer_rows: 2,
                    last_width: 500.0,
                    dims: CARD_DIMS_DESKTOP,
                    width_strategy: PooledCardGridWidthStrategy::Default,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..1,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(500.0, 800.0),
                    ..Default::default()
                },
            ))
            .id();

        let inner = app
            .world_mut()
            .spawn((
                ChildOf(grid),
                PooledCardGridInner,
                Node {
                    height: Val::Px(card_grid_content_height(1, 2, &CARD_DIMS_DESKTOP)),
                    min_height: Val::Px(card_grid_content_height(1, 2, &CARD_DIMS_DESKTOP)),
                    ..Default::default()
                },
            ))
            .id();

        let card = app
            .world_mut()
            .spawn((
                ChildOf(inner),
                PooledCardItem { data_index: Some(0) },
                PooledCardLayoutKind::Standard,
                Node {
                    width: Val::Px(CARD_DIMS_DESKTOP.width),
                    height: Val::Px(CARD_DIMS_DESKTOP.height),
                    ..Default::default()
                },
                Visibility::Inherited,
            ))
            .id();

        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Compact;
        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.dims.width, CARD_DIMS_MOBILE.width);
        assert_eq!(config.dims.height, CARD_DIMS_MOBILE.height);
        assert_eq!(config.dims.gap, CARD_DIMS_MOBILE.gap);
        assert_eq!(config.columns, 3);

        let inner_node = app.world().entity(inner).get::<Node>().expect("inner node");
        assert_eq!(
            inner_node.height,
            Val::Px(card_grid_content_height(1, 3, &CARD_DIMS_MOBILE))
        );
        assert_eq!(
            inner_node.min_height,
            Val::Px(card_grid_content_height(1, 3, &CARD_DIMS_MOBILE))
        );

        let card_node = app.world().entity(card).get::<Node>().expect("card node");
        assert_eq!(card_node.width, Val::Px(CARD_DIMS_MOBILE.width));
        assert_eq!(card_node.height, Val::Px(CARD_DIMS_MOBILE.height));
    }

    #[test]
    fn default_pooled_cards_update_dims_even_when_geometry_is_unavailable_on_breakpoint_change() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(ViewportSize::Medium)
            .add_systems(Update, pooled_card_grid_breakpoint_system);

        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 1,
                    columns: 2,
                    buffer_rows: 2,
                    last_width: 500.0,
                    dims: CARD_DIMS_DESKTOP,
                    width_strategy: PooledCardGridWidthStrategy::Default,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..1,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ComputedNode {
                    size: Vec2::new(500.0, 800.0),
                    ..Default::default()
                },
            ))
            .id();

        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Compact;
        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.dims.width, CARD_DIMS_MOBILE.width);
        assert_eq!(config.dims.height, CARD_DIMS_MOBILE.height);
        assert_eq!(config.dims.gap, CARD_DIMS_MOBILE.gap);
    }

    fn test_app_with_breakpoint(breakpoint: ViewportSize) -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(breakpoint)
            .add_systems(Update, super::pooled_card_grid_resize_system);
        app
    }

    #[test]
    fn fractional_desktop_width_preserves_columns_after_distribution() {
        for (width, expected_columns) in [(744.125, 3), (960.125, 4), (1200.125, 6)] {
            let layout = super::layout_for_width(&ViewportSize::Medium, width, PooledCardLayoutKind::Standard, 1);
            assert_eq!(layout.columns, expected_columns);
            let occupied =
                layout.dims.width * expected_columns as f32 + layout.dims.gap * (expected_columns - 1) as f32;
            assert!((occupied - width).abs() < 0.001);
        }
    }

    #[test]
    fn library_folder_grid_refits_occupied_columns_at_the_same_width() {
        use crate::ui::widget::pooled_card_grid::{
            CardItem, LibraryFolderCardItem, PooledCardGridBundle, replace_card_items,
        };

        let mut app = test_app_with_breakpoint(ViewportSize::Medium);
        let width = 1014.0;
        let viewport = app
            .world_mut()
            .spawn((
                ScrollPosition::default(),
                ComputedNode {
                    size: Vec2::new(width, 700.0),
                    ..default()
                },
                UiGlobalTransform::default(),
            ))
            .id();
        let layout = super::library_folder_layout(width, 2);
        let grid = app
            .world_mut()
            .spawn((
                PooledCardGridBundle::external(2, layout.columns, layout.dims, viewport, viewport),
                ComputedNode {
                    size: Vec2::new(width, 60.0),
                    ..default()
                },
                UiGlobalTransform::default(),
            ))
            .id();
        app.update();
        let before = app.world().get::<PooledCardGrid>(grid).unwrap();
        assert_eq!(
            (before.last_width, before.columns, before.dims.width),
            (width, 2, 503.0)
        );

        let folders = (0..4)
            .map(|index| {
                CardItem::LibraryFolder(LibraryFolderCardItem {
                    library_id: index.to_string(),
                    name: format!("Folder {index}"),
                    path: String::new(),
                    music_count: 1,
                    children_count: 0,
                    cover_hash: String::new(),
                    remote_context: None,
                })
            })
            .collect();
        replace_card_items(app.world_mut(), grid, folders);
        app.update();
        let after = app.world().get::<PooledCardGrid>(grid).unwrap();
        assert_eq!((after.last_width, after.columns, after.dims.width), (width, 4, 247.5));
    }

    #[test]
    fn desktop_standard_cards_fill_row_and_resize_without_rebinding_stable_items() {
        let mut app = test_app_with_breakpoint(ViewportSize::Medium);
        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 4,
                    columns: 4,
                    buffer_rows: 2,
                    last_width: 0.0,
                    dims: CARD_DIMS_DESKTOP,
                    width_strategy: PooledCardGridWidthStrategy::Default,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..4,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(960.0, 800.0),
                    ..Default::default()
                },
            ))
            .id();
        let inner = app
            .world_mut()
            .spawn((ChildOf(grid), PooledCardGridInner, Node::default()))
            .id();
        let cards: Vec<Entity> = (0..4)
            .map(|index| {
                app.world_mut()
                    .spawn((
                        ChildOf(inner),
                        PooledCardItem {
                            data_index: Some(index),
                        },
                        PooledCardLayoutKind::Standard,
                        Node::default(),
                        Visibility::Inherited,
                    ))
                    .id()
            })
            .collect();

        app.update();
        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.columns, 4);
        assert_eq!(config.dims.width, 222.0);
        assert_eq!(config.dims.height, 270.0);
        assert_eq!(
            app.world().entity(cards[3]).get::<Node>().expect("fourth card").left,
            Val::Px(738.0)
        );

        clear_rebind_markers(&mut app);
        mutate_grid_width_for_test(&mut app, grid, 900.0);
        app.update();

        let config = app
            .world()
            .entity(grid)
            .get::<PooledCardGrid>()
            .expect("resized grid config");
        assert_eq!(config.columns, 4);
        assert_eq!(config.dims.width, 207.0);
        let resized_card = app.world().entity(cards[3]).get::<Node>().expect("resized fourth card");
        assert_eq!(resized_card.width, Val::Px(207.0));
        assert_eq!(resized_card.left, Val::Px(693.0));
        assert_eq!(rebind_marker_count(&mut app), 0);
    }

    fn test_app_with_locked_scroll_chain() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(ViewportSize::Compact)
            .add_systems(
                Update,
                (super::pooled_card_grid_resize_system, super::pooled_card_grid_system).chain(),
            );
        app
    }

    fn spawn_locked_mobile_grid(app: &mut App, width: f32) -> Entity {
        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 12,
                    columns: 4,
                    buffer_rows: 2,
                    last_width: 0.0,
                    dims: CARD_DIMS_MOBILE,
                    width_strategy: PooledCardGridWidthStrategy::MobileLockedTwoColumn,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..0,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(width, 800.0),
                    ..Default::default()
                },
            ))
            .id();

        let inner = app
            .world_mut()
            .spawn((
                ChildOf(grid),
                PooledCardGridInner,
                Node {
                    height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                    min_height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                    ..Default::default()
                },
            ))
            .id();

        for index in 0..4 {
            app.world_mut().spawn((
                ChildOf(inner),
                PooledCardItem {
                    data_index: Some(index),
                },
                PooledCardLayoutKind::Standard,
                Node {
                    width: Val::Px(CARD_DIMS_MOBILE.width),
                    height: Val::Px(CARD_DIMS_MOBILE.height),
                    ..Default::default()
                },
                Visibility::Inherited,
            ));
        }

        grid
    }

    fn spawn_locked_mobile_scroll_grid(app: &mut App) -> Entity {
        // viewport 与单次滚动均为一行：168px 封面 + 48px 文字区 + 12px gap。
        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 20,
                    columns: 4,
                    buffer_rows: 0,
                    last_width: 0.0,
                    dims: CARD_DIMS_MOBILE,
                    width_strategy: PooledCardGridWidthStrategy::MobileLockedTwoColumn,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..0,
                    container_height: 228.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(348.0, 228.0),
                    content_size: Vec2::new(348.0, 2280.0),
                    ..Default::default()
                },
            ))
            .id();

        let inner = app
            .world_mut()
            .spawn((
                ChildOf(grid),
                PooledCardGridInner,
                Node {
                    height: Val::Px(card_grid_content_height(20, 4, &CARD_DIMS_MOBILE)),
                    min_height: Val::Px(card_grid_content_height(20, 4, &CARD_DIMS_MOBILE)),
                    ..Default::default()
                },
            ))
            .id();

        for index in 0..6 {
            app.world_mut().spawn((
                ChildOf(inner),
                PooledCardItem {
                    data_index: Some(index),
                },
                PooledCardLayoutKind::Standard,
                Node {
                    width: Val::Px(CARD_DIMS_MOBILE.width),
                    height: Val::Px(CARD_DIMS_MOBILE.height),
                    ..Default::default()
                },
                Visibility::Inherited,
            ));
        }

        grid
    }

    fn spawn_locked_mobile_grid_with_padding(app: &mut App, outer_width: f32, left: f32, right: f32) -> Entity {
        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 12,
                    columns: 4,
                    buffer_rows: 2,
                    last_width: 0.0,
                    dims: CARD_DIMS_MOBILE,
                    width_strategy: PooledCardGridWidthStrategy::MobileLockedTwoColumn,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..0,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::SelfOwned,
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(outer_width, 800.0),
                    padding: bevy::sprite::BorderRect::from([left, right, 0.0, 0.0]),
                    ..Default::default()
                },
            ))
            .id();

        app.world_mut().spawn((
            ChildOf(grid),
            PooledCardGridInner,
            Node {
                height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                min_height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                ..Default::default()
            },
        ));

        grid
    }

    fn mutate_grid_width_for_test(app: &mut App, grid: Entity, width: f32) {
        let mut entity = app.world_mut().entity_mut(grid);
        let mut computed = entity.get_mut::<ComputedNode>().expect("computed node");
        computed.size = Vec2::new(width, 800.0);
    }

    fn clear_rebind_markers(app: &mut App) {
        let entities: Vec<Entity> = app
            .world_mut()
            .query_filtered::<Entity, With<NeedCardRebind>>()
            .iter(app.world())
            .collect();
        for entity in entities {
            app.world_mut().entity_mut(entity).remove::<NeedCardRebind>();
        }
    }

    fn rebind_marker_count(app: &mut App) -> usize {
        app.world_mut()
            .query_filtered::<Entity, With<NeedCardRebind>>()
            .iter(app.world())
            .count()
    }

    fn spawn_locked_mobile_external_grid(app: &mut App, viewport_width: f32, grid_width: f32) -> Entity {
        let viewport = app
            .world_mut()
            .spawn((
                ScrollPosition(Vec2::ZERO),
                ComputedNode {
                    size: Vec2::new(viewport_width, 800.0),
                    ..Default::default()
                },
                UiGlobalTransform::default(),
            ))
            .id();

        let grid = app
            .world_mut()
            .spawn((
                PooledCardGrid {
                    total_count: 12,
                    columns: 4,
                    buffer_rows: 2,
                    last_width: 0.0,
                    dims: CARD_DIMS_MOBILE,
                    width_strategy: PooledCardGridWidthStrategy::MobileLockedTwoColumn,
                    layout_kind: PooledCardLayoutKind::Standard,
                },
                PooledCardGridState {
                    visible_range: 0..0,
                    container_height: 800.0,
                    mobile_lock_state: MobileLockState::Pending,
                },
                PooledCardGridBinding::External {
                    scroll_owner: viewport,
                    viewport_owner: viewport,
                },
                ComputedNode {
                    size: Vec2::new(grid_width, 800.0),
                    ..Default::default()
                },
                UiGlobalTransform::default(),
            ))
            .id();

        app.world_mut().spawn((
            ChildOf(grid),
            PooledCardGridInner,
            Node {
                height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                min_height: Val::Px(card_grid_content_height(12, 4, &CARD_DIMS_MOBILE)),
                ..Default::default()
            },
        ));

        grid
    }

    #[test]
    fn locked_mobile_two_column_waits_for_first_valid_width() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let grid = spawn_locked_mobile_grid(&mut app, 0.0);

        app.update();

        let state = app
            .world()
            .entity(grid)
            .get::<PooledCardGridState>()
            .expect("grid state");
        assert_eq!(state.mobile_lock_state, MobileLockState::Pending);
    }

    #[test]
    fn locked_mobile_two_column_locks_once_and_ignores_later_resize() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let grid = spawn_locked_mobile_grid(&mut app, 348.0);

        app.update();
        mutate_grid_width_for_test(&mut app, grid, 392.0);
        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.columns, 2);
        assert_eq!(config.dims.width, 168.0);
        assert_eq!(config.dims.height, 216.0);
    }

    #[test]
    fn stable_grid_frame_preserves_layout_and_state_change_ticks() {
        for strategy in [
            PooledCardGridWidthStrategy::Default,
            PooledCardGridWidthStrategy::MobileLockedTwoColumn,
        ] {
            let mut app = test_app_with_locked_scroll_chain();
            let grid = spawn_locked_mobile_grid(&mut app, 348.0);
            app.world_mut().get_mut::<PooledCardGrid>(grid).unwrap().width_strategy = strategy;
            app.update();
            app.world_mut().clear_trackers();

            app.world_mut().run_schedule(Update);

            let inner = app.world().get::<Children>(grid).unwrap()[0];
            assert!(
                !app.world().entity(inner).get_ref::<Node>().unwrap().is_changed(),
                "stable {strategy:?} grid must not dirty its content layout"
            );
            assert!(
                !app.world()
                    .entity(grid)
                    .get_ref::<PooledCardGrid>()
                    .unwrap()
                    .is_changed(),
                "stable {strategy:?} grid must not dirty its layout configuration"
            );
            assert!(
                !app.world()
                    .entity(grid)
                    .get_ref::<PooledCardGridState>()
                    .unwrap()
                    .is_changed(),
                "stable {strategy:?} grid must not dirty its visible range or geometry"
            );
        }
    }

    #[test]
    fn locked_grid_content_height_updates_for_count_changes_and_replacement_inner() {
        let mut app = test_app_with_locked_scroll_chain();
        let grid = spawn_locked_mobile_grid(&mut app, 348.0);
        app.update();
        let inner = app.world().get::<Children>(grid).unwrap()[0];

        app.world_mut().get_mut::<PooledCardGrid>(grid).unwrap().total_count = 24;
        app.update();
        let node = app.world().get::<Node>(inner).unwrap();
        // 24 cards in two columns: 12 rows at 216px, separated by eleven 12px gaps.
        assert_eq!(node.height, Val::Px(2724.0));
        assert_eq!(node.min_height, Val::Px(2724.0));

        app.world_mut().entity_mut(inner).despawn();
        let replacement = app
            .world_mut()
            .spawn((ChildOf(grid), PooledCardGridInner, Node::default()))
            .id();
        app.update();

        let node = app.world().get::<Node>(replacement).unwrap();
        assert_eq!(node.height, Val::Px(2724.0));
        assert_eq!(node.min_height, Val::Px(2724.0));
    }

    #[test]
    fn locked_mobile_two_column_uses_grid_content_width_not_viewport_width() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let grid = spawn_locked_mobile_external_grid(&mut app, 380.0, 348.0);

        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.columns, 2);
        assert_eq!(config.dims.width, 168.0);
        assert_eq!(config.dims.height, 216.0);
    }

    #[test]
    fn locked_mobile_two_column_uses_content_width_after_grid_padding() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let grid = spawn_locked_mobile_grid_with_padding(&mut app, 360.0, 16.0, 8.0);

        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.columns, 2);
        assert_eq!(config.dims.width, 162.0);
        assert_eq!(config.dims.height, 210.0);
    }

    #[test]
    fn locked_mobile_two_column_stays_suppressed_if_page_entered_on_desktop() {
        let mut app = test_app_with_breakpoint(ViewportSize::Medium);
        let grid = spawn_locked_mobile_grid(&mut app, 640.0);

        app.update();
        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Compact;
        mutate_grid_width_for_test(&mut app, grid, 348.0);
        app.update();

        let state = app
            .world()
            .entity(grid)
            .get::<PooledCardGridState>()
            .expect("grid state");
        assert_eq!(state.mobile_lock_state, MobileLockState::Suppressed);
    }

    #[test]
    fn locked_mobile_two_column_keeps_square_cover_and_text_height_after_pool_reflow() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let _grid = spawn_locked_mobile_grid(&mut app, 348.0);

        app.update();

        let mut query = app.world_mut().query_filtered::<&Node, With<PooledCardItem>>();
        let mut count = 0;
        for node in query.iter(app.world()) {
            count += 1;
            assert_eq!(node.width, Val::Px(168.0));
            assert_eq!(node.height, Val::Px(216.0));
        }
        assert!(count > 0);
    }

    #[test]
    fn locked_mobile_two_column_does_not_relock_after_breakpoint_resize() {
        let mut app = test_app_with_breakpoint(ViewportSize::Compact);
        let grid = spawn_locked_mobile_grid(&mut app, 348.0);

        app.update();
        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Medium;
        mutate_grid_width_for_test(&mut app, grid, 640.0);
        app.update();
        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Compact;
        mutate_grid_width_for_test(&mut app, grid, 392.0);
        app.update();

        let config = app.world().entity(grid).get::<PooledCardGrid>().expect("grid config");
        assert_eq!(config.columns, 2);
        assert_eq!(config.dims.width, 168.0);
        assert_eq!(config.dims.height, 216.0);
    }

    #[test]
    fn locked_mobile_two_column_scroll_uses_incremental_rebind_not_full_reflow() {
        let mut app = test_app_with_locked_scroll_chain();
        let grid = spawn_locked_mobile_scroll_grid(&mut app);

        app.update();
        clear_rebind_markers(&mut app);

        {
            let mut entity = app.world_mut().entity_mut(grid);
            let mut scroll = entity.get_mut::<ScrollPosition>().expect("scroll position");
            scroll.y = 228.0;
        }
        app.update();

        let state = app
            .world()
            .entity(grid)
            .get::<PooledCardGridState>()
            .expect("grid state");
        assert_eq!(state.visible_range, 2..8);
        assert_eq!(rebind_marker_count(&mut app), 2);
    }
}
