//! 通用卡片网格组件
//!
//! 对应原型 `CardGrid.tsx`。
//! 使用 Bevy 内置 CSS Grid (`auto-fill + minmax`) 实现自适应网格。
//!
//! # 使用
//!
//! ```rust,ignore
//! commands.spawn((
//!     build_card_grid(
//!         CardGridResponsiveLayout {
//!             desktop_min_width: 200.0,
//!             mobile_min_width: 160.0,
//!             desktop_gap: 20.0,
//!             mobile_gap: 12.0,
//!         },
//!         false,
//!     ),
//!     Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
//!         for item in &data {
//!             s.spawn(build_card_item(children![/* 卡片内容 */]));
//!         }
//!     })),
//! ));
//! ```
//!
//! # 布局
//!
//! ```text
//! CardGrid (grid auto-fill minmax(card_width, 1fr) gap-5 overflow-y-scroll)
//!   └─ CardItem × N (flex-col transparent)
//!       └─ [由调用方提供的内容]
//! ```
//!
//! 内容直接放在页面画布上，外壳只负责布局。

use crate::ui::viewport::ViewportSize;
use bevy::prelude::*;
use ui_widget::{ThemeBackgroundColor, tokens};

/// 卡片网格容器标记
#[derive(Component)]
pub struct CardGrid;

/// 单个卡片项标记
#[derive(Component)]
pub struct CardGridItem;

#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct CardGridResponsiveLayout {
    pub desktop_min_width: f32,
    pub mobile_min_width: f32,
    pub desktop_gap: f32,
    pub mobile_gap: f32,
}

impl CardGridResponsiveLayout {
    fn min_width(self, is_mobile: bool) -> f32 {
        if is_mobile {
            self.mobile_min_width
        } else {
            self.desktop_min_width
        }
    }

    fn gap(self, is_mobile: bool) -> f32 {
        if is_mobile { self.mobile_gap } else { self.desktop_gap }
    }
}

#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct CardItemShellResponsiveLayout {
    pub desktop_padding: f32,
    pub mobile_padding: f32,
    pub desktop_radius: f32,
    pub mobile_radius: f32,
}

impl CardItemShellResponsiveLayout {
    fn padding(self, is_mobile: bool) -> f32 {
        if is_mobile {
            self.mobile_padding
        } else {
            self.desktop_padding
        }
    }

    fn radius(self, is_mobile: bool) -> f32 {
        if is_mobile {
            self.mobile_radius
        } else {
            self.desktop_radius
        }
    }
}

fn is_mobile_breakpoint(breakpoint: &ViewportSize) -> bool {
    *breakpoint < ViewportSize::Medium
}

fn grid_template_columns(min_width: f32) -> Vec<RepeatedGridTrack> {
    vec![RepeatedGridTrack::minmax(
        GridTrackRepetition::AutoFill,
        MinTrackSizingFunction::Px(min_width),
        MaxTrackSizingFunction::Fraction(1.0),
    )]
}

fn card_grid_layout(
    layout: CardGridResponsiveLayout,
    is_mobile: bool,
    overflow: Overflow,
) -> (CardGrid, CardGridResponsiveLayout, Name, Node) {
    let gap = layout.gap(is_mobile);

    (
        CardGrid,
        layout,
        Name::new("card_grid"),
        Node {
            display: Display::Grid,
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            width: Val::Percent(100.0),
            align_content: AlignContent::Start,
            align_items: AlignItems::Start,
            grid_template_columns: grid_template_columns(layout.min_width(is_mobile)),
            row_gap: Val::Px(gap),
            column_gap: Val::Px(gap),
            overflow,
            ..Default::default()
        },
    )
}

/// 构建自身承载纵向滚动的卡片网格容器。
///
/// 使用 CSS Grid `repeat(auto-fill, minmax(min_width, 1fr))` 实现自适应列数。
/// 调用方使用 `children![]` 或 `SpawnIter` 添加子节点。
pub fn card_grid_container(layout: CardGridResponsiveLayout, is_mobile: bool) -> impl Bundle {
    (
        card_grid_layout(layout, is_mobile, Overflow::scroll_y()),
        ui_widget::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
    )
}

/// Keep the scroll viewport separate from the natural-height grid. Taffy 0.10.1
/// reports grid content extents relative to individual cells, omitting row offsets.
/// A flex viewport measures the full grid box instead.
pub fn scrollable_card_grid<B: Bundle>(layout: CardGridResponsiveLayout, is_mobile: bool, cards: B) -> impl Bundle {
    (
        Name::new("card_grid_scroll_viewport"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_basis: Val::Px(0.0),
            min_height: Val::Px(0.0),
            width: Val::Percent(100.0),
            overflow: Overflow::scroll_y(),
            ..default()
        },
        ui_widget::EnhancedScroll,
        ScrollPosition::default(),
        Children::spawn(Spawn((natural_card_grid_content(layout, is_mobile), cards))),
    )
}

/// Natural-height content for an existing flex scroll viewport. Keep both flex
/// constraints together so grid rows contribute their full extent to scrolling.
pub(crate) fn natural_card_grid_content(layout: CardGridResponsiveLayout, is_mobile: bool) -> impl Bundle {
    let (grid, responsive, name, mut content) = card_grid_layout(layout, is_mobile, Overflow::visible());
    content.flex_grow = 0.0;
    content.flex_shrink = 0.0;
    (grid, responsive, name, content)
}

/// 构建随父级滚动区域展开、但自身不承载滚动的卡片网格。
pub fn card_grid_content(layout: CardGridResponsiveLayout, is_mobile: bool) -> impl Bundle {
    card_grid_layout(layout, is_mobile, Overflow::visible())
}

/// 构建单个卡片项外壳
///
/// 透明布局外壳，保留调用方指定的圆角与内边距。
/// 调用方在其中 spawn 具体内容（AlbumCard / ArtistCard / MusiclistCard）。
pub fn card_item_shell(layout: CardItemShellResponsiveLayout, is_mobile: bool) -> impl Bundle {
    let padding = layout.padding(is_mobile);
    let radius = layout.radius(is_mobile);

    (
        CardGridItem,
        layout,
        Name::new("card_grid_item"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            padding: UiRect::all(Val::Px(padding)),
            border_radius: BorderRadius::all(Val::Px(radius)),
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::TRANSPARENT),
    )
}

fn apply_card_grid_responsive(
    breakpoint: Res<ViewportSize>,
    mut grids: Query<(&CardGridResponsiveLayout, &mut Node), With<CardGrid>>,
) {
    let is_mobile = is_mobile_breakpoint(&breakpoint);

    for (layout, mut node) in &mut grids {
        node.grid_template_columns = grid_template_columns(layout.min_width(is_mobile));
        let gap = layout.gap(is_mobile);
        node.row_gap = Val::Px(gap);
        node.column_gap = Val::Px(gap);
    }
}

fn apply_card_item_shell_responsive(
    breakpoint: Res<ViewportSize>,
    mut items: Query<(&CardItemShellResponsiveLayout, &mut Node), With<CardGridItem>>,
) {
    let is_mobile = is_mobile_breakpoint(&breakpoint);

    for (layout, mut node) in &mut items {
        node.padding = UiRect::all(Val::Px(layout.padding(is_mobile)));
        node.border_radius = BorderRadius::all(Val::Px(layout.radius(is_mobile)));
    }
}

pub struct CardGridPlugin;
impl Plugin for CardGridPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            apply_card_grid_responsive.run_if(resource_changed::<ViewportSize>),
        )
        .add_systems(
            Update,
            apply_card_item_shell_responsive.run_if(resource_changed::<ViewportSize>),
        );
        info!("CardGridPlugin initialized");
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::viewport::ViewportSize;
    use bevy::prelude::*;

    use super::{
        CardGridPlugin, CardGridResponsiveLayout, CardItemShellResponsiveLayout, card_grid_container, card_item_shell,
    };

    const TEST_GRID_LAYOUT: CardGridResponsiveLayout = CardGridResponsiveLayout {
        desktop_min_width: 180.0,
        mobile_min_width: 150.0,
        desktop_gap: 20.0,
        mobile_gap: 12.0,
    };

    const TEST_CARD_LAYOUT: CardItemShellResponsiveLayout = CardItemShellResponsiveLayout {
        desktop_padding: 12.0,
        mobile_padding: 8.0,
        desktop_radius: 12.0,
        mobile_radius: 8.0,
    };

    #[test]
    fn card_grid_container_does_not_stretch_single_row_tracks() {
        let mut world = World::default();
        let entity = world.spawn(card_grid_container(TEST_GRID_LAYOUT, false)).id();

        let node = world.entity(entity).get::<Node>().expect("card grid node");
        assert_eq!(node.align_content, AlignContent::Start);
        assert_eq!(node.align_items, AlignItems::Start);
    }

    #[test]
    fn card_grid_plugin_updates_existing_nodes_when_breakpoint_changes() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(CardGridPlugin)
            .insert_resource(ViewportSize::Medium);

        let grid = app.world_mut().spawn(card_grid_container(TEST_GRID_LAYOUT, false)).id();
        let card = app.world_mut().spawn(card_item_shell(TEST_CARD_LAYOUT, false)).id();

        app.update();

        {
            let grid_node = app.world().entity(grid).get::<Node>().expect("grid node");
            let card_node = app.world().entity(card).get::<Node>().expect("card node");
            assert_eq!(grid_node.row_gap, Val::Px(20.0));
            assert_eq!(grid_node.column_gap, Val::Px(20.0));
            assert_eq!(card_node.padding, UiRect::all(Val::Px(12.0)));
            assert_eq!(card_node.border_radius, BorderRadius::all(Val::Px(12.0)));
        }

        *app.world_mut().resource_mut::<ViewportSize>() = ViewportSize::Compact;
        app.update();

        let grid_node = app.world().entity(grid).get::<Node>().expect("grid node");
        let card_node = app.world().entity(card).get::<Node>().expect("card node");
        assert_eq!(grid_node.row_gap, Val::Px(12.0));
        assert_eq!(grid_node.column_gap, Val::Px(12.0));
        assert_eq!(
            grid_node.grid_template_columns,
            vec![RepeatedGridTrack::minmax(
                GridTrackRepetition::AutoFill,
                MinTrackSizingFunction::Px(150.0),
                MaxTrackSizingFunction::Fraction(1.0),
            )],
        );
        assert_eq!(card_node.padding, UiRect::all(Val::Px(8.0)));
        assert_eq!(card_node.border_radius, BorderRadius::all(Val::Px(8.0)));
    }
}
