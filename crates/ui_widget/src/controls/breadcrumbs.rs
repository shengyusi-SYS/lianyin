//! 面包屑导航控件
//!
//! 通过 ThemeToken 驱动颜色，最后一个高亮不可点击。
//!
//! # 使用
//!
//! ```rust,ignore
//! let crumbs = vec!["Root".into(), "Folder".into(), "Current".into()];
//! commands.spawn((
//!     breadcrumbs(&crumbs, &theme),
//!     On::<BreadcrumbClicked>::run(|ev: Res<ListenerInput<BreadcrumbClicked>>| {
//!         info!("navigate to index {}", ev.index);
//!     }),
//! ));
//! ```
//!
//! # 结构
//!
//! ```text
//! Breadcrumbs                     ← 水平布局容器
//!   ├─ BreadcrumbItem { 0 }       ← 可点击，Hover 变色
//!   ├─ ">"                        ← 分隔符
//!   ├─ BreadcrumbItem { 1 }       ← 可点击
//!   ├─ ">"
//!   └─ BreadcrumbItem { 2 }       ← 最后一项：高亮、不可点击
//! ```
//!
//! # 事件
//!
//! * [`BreadcrumbClicked`] — 点击非最后一项时触发，携带 `index`

use bevy::{
    app::{App, Plugin},
    ecs::{
        bundle::Bundle, children, component::Component, event::Event, hierarchy::ChildSpawner, name::Name,
        observer::On, spawn::SpawnWith,
    },
    prelude::{SpawnRelated, Text},
    text::{FontSize, TextColor},
    ui::{AlignItems, BorderRadius, Display, FlexDirection, Node, UiRect, Val},
    ui_widgets::Button,
};

use crate::{
    TapActivate,
    font_styles::ui_text_font,
    theme::{ThemeHoverBackgroundColor, UiTheme},
    tokens,
};

/// 面包屑容器标记
#[derive(Component)]
pub struct Breadcrumbs;

/// 单个面包屑项标记
#[derive(Component)]
pub struct BreadcrumbItem {
    pub index: usize,
}

/// 面包屑点击事件
#[derive(Event)]
pub struct BreadcrumbClicked {
    pub index: usize,
}

/// 构建面包屑导航 Bundle
pub fn breadcrumbs(crumbs: &[String], theme: &UiTheme) -> impl Bundle {
    let crumbs_owned: Vec<String> = crumbs.to_vec();
    let last = crumbs_owned.len().saturating_sub(1);
    let text_normal = theme.color(&tokens::BREADCRUMB_TEXT);
    let text_active = theme.color(&tokens::BREADCRUMB_TEXT_ACTIVE);
    let separator_color = theme.color(&tokens::BREADCRUMB_SEPARATOR);

    (
        Breadcrumbs,
        Name::new("Breadcrumbs"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            ..Default::default()
        },
        bevy::ecs::hierarchy::Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            for (i, crumb) in crumbs_owned.iter().enumerate() {
                let is_last = i == last;

                // 分隔符
                if i > 0 {
                    spawner.spawn((
                        Text::new(">"),
                        ui_text_font(FontSize::Px(14.0)),
                        TextColor(separator_color),
                    ));
                }

                let color = if is_last { text_active } else { text_normal };

                if is_last {
                    spawner.spawn((
                        BreadcrumbItem { index: i },
                        Text::new(crumb.clone()),
                        ui_text_font(FontSize::Px(14.0)),
                        TextColor(color),
                    ));
                } else {
                    let index = i;
                    spawner.spawn((
                        BreadcrumbItem { index: i },
                        Button,
                        Node {
                            display: Display::Flex,
                            align_items: AlignItems::Center,
                            padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
                            border_radius: BorderRadius::all(Val::Px(6.0)),
                            ..Default::default()
                        },
                        ThemeHoverBackgroundColor::new(tokens::TRANSPARENT, tokens::ACCENT_DIM),
                        bevy::ui_widgets::observe(
                            move |_ev: On<TapActivate>, mut commands: bevy::ecs::system::Commands| {
                                commands.trigger(BreadcrumbClicked { index });
                            },
                        ),
                        children![(
                            Text::new(crumb.clone()),
                            ui_text_font(FontSize::Px(14.0)),
                            TextColor(color),
                        )],
                    ));
                }
            }
        })),
    )
}

pub struct BreadcrumbsPlugin;
impl Plugin for BreadcrumbsPlugin {
    fn build(&self, _app: &mut App) {
        // 预留
    }
}
