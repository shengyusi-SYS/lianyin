//! 可交互 Tag 选择器
//!
//! 用于权限弹窗中 DeviceRole × UserRelation 的 Tag 组合选择等场景。
//! 点击时触发 `Activate` 事件，由外部 observer 更新选中状态。
//!
//! # 用法
//!
//! ```ignore
//! selectable_tag("朋友", FriendTag, true)
//! selectable_tag_with_icon("完整节点", FullNodeTag, false, icons.monitor())
//! ```

use bevy::{
    ecs::{
        bundle::Bundle,
        children,
        component::Component,
        hierarchy::{ChildSpawner, Children},
        spawn::{SpawnRelated, SpawnWith},
    },
    input_focus::tab_navigation::TabIndex,
    ui::{AlignItems, BorderRadius, Display, FlexDirection, JustifyContent, Node, UiRect, Val, widget::Text},
    ui_widgets::Button,
};
use bevy_resvg::prelude::UiSvg;

use crate::{
    font_styles::InheritableFont,
    theme::{ThemeBackgroundColor, ThemeFontColor, ThemeToken, ThemedText},
    tokens,
};

/// 可选中 Tag 组件标记
#[derive(Component)]
pub struct SelectableTag;

/// Tag 选中状态组件
#[derive(Component, Clone, Debug)]
pub struct TagSelected(pub bool);

/// 创建可交互 Tag。
///
/// # 参数
/// * `label` - 显示文本
/// * `marker` - 区分不同 Tag 的标记组件
/// * `selected` - 初始选中状态
pub fn selectable_tag<M: Component>(label: impl Into<String>, marker: M, selected: bool) -> impl Bundle {
    let (bg, text) = tag_tokens(selected);
    (
        SelectableTag,
        TagSelected(selected),
        marker,
        Button,
        TabIndex(0),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            min_height: Val::Px(28.0),
            padding: UiRect::axes(Val::Px(12.0), Val::Px(6.0)),
            border_radius: BorderRadius::all(Val::Percent(50.0)),
            column_gap: Val::Px(4.0),
            ..Default::default()
        },
        ThemeBackgroundColor(bg),
        ThemeFontColor(text),
        InheritableFont::new(12.0),
        children![(Text::new(label), ThemedText)],
    )
}

/// 创建带图标的可交互 Tag。
pub fn selectable_tag_with_icon<M: Component>(
    label: impl Into<String> + Send + Sync + 'static,
    marker: M,
    selected: bool,
    icon: UiSvg,
) -> impl Bundle {
    let (bg, text) = tag_tokens(selected);
    (
        SelectableTag,
        TagSelected(selected),
        marker,
        Button,
        TabIndex(0),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            min_height: Val::Px(28.0),
            padding: UiRect::axes(Val::Px(12.0), Val::Px(6.0)),
            border_radius: BorderRadius::all(Val::Percent(50.0)),
            column_gap: Val::Px(4.0),
            ..Default::default()
        },
        ThemeBackgroundColor(bg),
        ThemeFontColor(text),
        InheritableFont::new(12.0),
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

fn tag_tokens(selected: bool) -> (ThemeToken, ThemeToken) {
    if selected {
        (tokens::ACCENT, tokens::TEXT_ON_ACCENT)
    } else {
        (tokens::BG_TERTIARY, tokens::TEXT_SECONDARY)
    }
}
