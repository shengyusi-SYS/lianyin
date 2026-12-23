//! 通用卡片网格控件
//!
//! 使用 CSS Grid (`auto-fill + minmax`) 实现自适应网格，
//! 通过 ThemeToken 驱动卡片背景和边框色。
//!
//! # 布局树
//! ```text
//! CardGrid (grid auto-fill minmax(width, 1fr) gap-5 overflow-y-scroll)
//! └── CardItem × N (flex-col bg-card border rounded-xl p-3)
//!     └── [由调用方提供的内容]
//! ```

use crate::{Elevation, ThemeBoxShadow};
use bevy::{
    ecs::{bundle::Bundle, component::Component},
    math::Vec2,
    prelude::Name,
    ui::{
        BackgroundColor, BorderColor, BorderRadius, Display, FlexDirection, GridTrackRepetition,
        MaxTrackSizingFunction, MinTrackSizingFunction, Node, Overflow, RepeatedGridTrack, ScrollPosition, UiRect, Val,
    },
};

use crate::{theme::UiTheme, tokens};

/// 卡片网格容器标记
#[derive(Component)]
pub struct CardGrid;

/// 单个卡片项标记
#[derive(Component)]
pub struct CardGridItem;

/// 构建卡片网格容器 Bundle
///
/// 使用 CSS Grid `repeat(auto-fill, minmax(card_width, 1fr))` 实现自适应列数。
pub fn card_grid_container(theme: &UiTheme, card_width: f32) -> impl Bundle {
    let _ = theme;
    (
        Name::new("CardGrid"),
        CardGrid,
        Node {
            display: Display::Grid,
            grid_template_columns: RepeatedGridTrack::minmax(
                GridTrackRepetition::AutoFill,
                MinTrackSizingFunction::Px(card_width),
                MaxTrackSizingFunction::Fraction(1.0),
            ),
            row_gap: Val::Px(20.0),
            column_gap: Val::Px(20.0),
            overflow: Overflow::scroll_y(),
            ..Default::default()
        },
        crate::controls::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
    )
}

/// 构建单个卡片项外壳 Bundle
///
/// 内含背景、边框、圆角、内边距。调用方在子节点中 spawn 具体内容。
pub fn card_item_shell(theme: &UiTheme, width: f32) -> impl Bundle {
    let bg = theme.color(&tokens::BG_CARD);
    let border = theme.color(&tokens::BORDER);

    (
        Name::new("CardGridItem"),
        CardGridItem,
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            width: Val::Px(width),
            padding: UiRect::all(Val::Px(12.0)),
            border: UiRect::all(Val::Px(1.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..Default::default()
        },
        BackgroundColor(bg),
        BorderColor::all(border),
        ThemeBoxShadow(Elevation::E1),
    )
}
