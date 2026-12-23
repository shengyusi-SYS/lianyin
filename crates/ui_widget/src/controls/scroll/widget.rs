//! 滚动条和水平滚动列表构建器。

use bevy::{
    ecs::{bundle::Bundle, children, component::Component, entity::Entity, name::Name},
    math::Vec2,
    picking::{Pickable, hover::Hovered},
    ui::{
        BorderColor, BorderRadius, Display, FlexDirection, Node, Overflow, PositionType, ScrollPosition, UiRect, Val,
    },
    ui_widgets::{ControlOrientation, Scrollbar, ScrollbarThumb},
};

use crate::{theme::ThemeBackgroundColor, tokens};

/// 垂直滚动视口容器，作为滚动目标和滚动条的共同父节点。
#[derive(Component)]
pub struct ScrollViewportFrame;

#[derive(Component)]
pub(super) struct OverflowScrollbar;

/// 构建垂直滚动视口容器。
pub fn scroll_viewport_frame() -> impl Bundle {
    (
        ScrollViewportFrame,
        Name::new("ScrollViewportFrame"),
        Node {
            position_type: PositionType::Relative,
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            min_height: Val::Px(0.0),
            width: Val::Percent(100.0),
            overflow: Overflow::hidden(),
            ..Default::default()
        },
    )
}

/// 构建垂直滚动条 Bundle
///
/// 颜色通过 `ThemeBackgroundColor` token 驱动，无需传入 `&UiTheme`。
pub fn scrollbar(target: Entity) -> impl Bundle {
    let scrollbar = Scrollbar {
        orientation: ControlOrientation::Vertical,
        target,
        min_thumb_length: 40.0,
    };
    (
        Name::new("Scrollbar"),
        OverflowScrollbar,
        bevy::prelude::Visibility::Hidden,
        Node {
            position_type: PositionType::Absolute,
            right: Val::Px(3.0),
            top: Val::Px(0.0),
            height: Val::Percent(100.0),
            width: Val::Px(24.0),
            ..Default::default()
        },
        scrollbar.clone(),
        // Only the thumb occupies the wider hit area, not the full-height track.
        Pickable::IGNORE,
        children![
            (
                Node {
                    position_type: PositionType::Absolute,
                    right: Val::Px(0.0),
                    top: Val::Px(0.0),
                    width: Val::Px(7.0),
                    height: Val::Percent(100.0),
                    ..Default::default()
                },
                // A separate narrow track preserves upstream click-to-page behavior.
                scrollbar,
            ),
            (
                ScrollbarThumb {
                    // The renderer insets the background by the border; picking uses
                    // the full box. Keep the visible 7px bar and its 2px corner radius.
                    border: UiRect::left(Val::Px(17.0)),
                    border_radius: BorderRadius {
                        top_left: (Val::Px(19.0)).into(),
                        bottom_left: (Val::Px(19.0)).into(),
                        top_right: (Val::Px(2.0)).into(),
                        bottom_right: (Val::Px(2.0)).into(),
                    },
                },
                BorderColor::all(bevy::color::Color::NONE),
                ThemeBackgroundColor(tokens::SCROLLBAR_THUMB),
                Hovered::default(),
                super::ScrollGestureCapture,
            ),
        ],
    )
}

#[cfg(test)]
mod tests;

/// 水平滚动列表容器标记
#[derive(Component)]
pub struct HorizontalScrollList;

/// 水平滚动列表项标记
#[derive(Component)]
pub struct HorizontalScrollItem;

/// 构建水平滚动列表容器
pub fn horizontal_scroll_container() -> impl Bundle {
    (
        HorizontalScrollList,
        Name::new("HorizontalScrollList"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            overflow: Overflow::scroll_x(),
            column_gap: Val::Px(14.0),
            padding: UiRect::bottom(Val::Px(8.0)),
            ..Default::default()
        },
        crate::controls::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
    )
}

/// 构建水平滚动列表项外壳
pub fn horizontal_scroll_item(width: f32) -> impl Bundle {
    (
        HorizontalScrollItem,
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            width: Val::Px(width),
            padding: UiRect::all(Val::Px(8.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..Default::default()
        },
    )
}
