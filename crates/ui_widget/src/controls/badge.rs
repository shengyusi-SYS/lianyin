//! 徽章控件
//!
//! 小型圆角标签，用于显示音质标签、信任徽章等。
//! 纯 UI 节点，无交互行为。
//!
//! # 用法
//!
//! ```ignore
//! badge(BadgeVariant::Info, "FLAC")
//! badge(BadgeVariant::Success, "已信任")
//! badge(BadgeVariant::Danger, "离线")
//! ```

use bevy::{
    ecs::{
        bundle::Bundle,
        children,
        component::Component,
        hierarchy::{ChildSpawner, Children},
        name::Name,
        spawn::{SpawnRelated, SpawnWith},
    },
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{AlignItems, BorderRadius, Display, FlexDirection, JustifyContent, Node, UiRect, Val, widget::Text},
};
use bevy_resvg::prelude::UiSvg;

use crate::{
    font_styles::InheritableFont,
    theme::{ThemeBackgroundColor, ThemeFontColor, ThemeTextColor, ThemeToken, ThemedText},
    tokens,
};

/// 徽章颜色变体
#[derive(Component, Default, Clone, Debug, PartialEq, Eq, Reflect)]
#[reflect(Clone, Default)]
pub enum BadgeVariant {
    /// 默认（次级背景 + 次级文本）
    #[default]
    Default,
    /// 主要（强调色底 + 对比文本）
    Primary,
    /// 信息（信息色底 + 对比文本）
    Info,
    /// 成功（成功色底 + 对比文本）
    Success,
    /// 警告（警告色底 + 深色字）
    Warning,
    /// 危险（危险色底 + 对比文本）
    Danger,
}

impl BadgeVariant {
    fn bg_token(&self) -> ThemeToken {
        match self {
            BadgeVariant::Default => tokens::BADGE_BG_DEFAULT,
            BadgeVariant::Primary => tokens::BADGE_BG_PRIMARY,
            BadgeVariant::Info => tokens::BADGE_BG_INFO,
            BadgeVariant::Success => tokens::BADGE_BG_SUCCESS,
            BadgeVariant::Warning => tokens::BADGE_BG_WARNING,
            BadgeVariant::Danger => tokens::BADGE_BG_DANGER,
        }
    }

    fn text_token(&self) -> ThemeToken {
        match self {
            BadgeVariant::Default => tokens::BADGE_TEXT_DEFAULT,
            BadgeVariant::Warning => tokens::BADGE_TEXT_WARNING,
            _ => tokens::BADGE_TEXT_ON_COLOR,
        }
    }
}

/// 创建徽章。
///
/// # 参数
/// * `variant` - 颜色变体
/// * `label` - 显示文本
pub fn badge(variant: BadgeVariant, label: impl Into<String>) -> impl Bundle {
    let bg = variant.bg_token();
    let text = variant.text_token();
    (
        Node {
            display: Display::Flex,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Px(4.0)),
            ..Default::default()
        },
        Name::new("Badge"),
        ThemeBackgroundColor(bg),
        ThemeFontColor(text),
        InheritableFont::new(11.0),
        children![(Text::new(label), ThemedText)],
    )
}

/// 创建带额外组件的徽章。
pub fn badge_with<B: Bundle>(variant: BadgeVariant, label: impl Into<String>, overrides: B) -> impl Bundle {
    (badge(variant, label), overrides)
}

/// 创建带图标的徽章。
///
/// 图标显示在文本左侧，尺寸 12px，颜色跟随变体的文本色。
///
/// # 用法
///
/// ```ignore
/// badge_with_icon(BadgeVariant::Primary, "完整节点", icons.monitor())
/// ```
pub fn badge_with_icon(
    variant: BadgeVariant,
    label: impl Into<String> + Send + Sync + 'static,
    icon: UiSvg,
) -> impl Bundle {
    let bg = variant.bg_token();
    let text = variant.text_token();
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Px(4.0)),
            column_gap: Val::Px(3.0),
            ..Default::default()
        },
        Name::new("Badge"),
        ThemeBackgroundColor(bg),
        ThemeFontColor(text),
        InheritableFont::new(11.0),
        Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            spawner.spawn((
                icon,
                Node {
                    width: Val::Px(12.0),
                    height: Val::Px(12.0),
                    ..Default::default()
                },
            ));
            spawner.spawn((Text::new(label), ThemedText));
        })),
    )
}

/// 信息项（图标 + 文字），用于展示卡片详情行中的单条信息。
///
/// 10px 图标 + 10px 文字，TEXT_SECONDARY 颜色。
/// 多个 info_chip 应放在 `flex-row flex-wrap gap-x-2 gap-y-1` 容器中组合使用。
///
/// # 用法
///
/// ```ignore
/// info_chip(icons.signal(), "32ms")
/// info_chip(icons.hard_drive(), "3 库")
/// ```
pub fn info_chip(icon: UiSvg, text: impl Into<String>) -> impl Bundle {
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            column_gap: Val::Px(3.0),
            ..Default::default()
        },
        Name::new("InfoChip"),
        InheritableFont::new(10.0),
        ThemeFontColor(tokens::TEXT_SECONDARY),
        children![
            (
                icon,
                Node {
                    width: Val::Px(10.0),
                    height: Val::Px(10.0),
                    ..Default::default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (Text::new(text), ThemedText),
        ],
    )
}
