//! 折叠面板控件
//!
//! 提供可折叠/展开的容器组件，标题栏点击切换。
//! 通过 ThemeToken 驱动标题、图标、计数颜色。
//!
//! # 使用
//!
//! ```rust,ignore
//! commands.spawn((
//!     CollapsiblePanel { expanded: true },
//!     children![
//!         collapsible_header("曲目列表", Some(42), svgs.chevron_down()),
//!         (CollapsibleContent, children![
//!             // ... 内容
//!         ]),
//!     ],
//! ));
//! ```
//!
//! # 结构
//!
//! ```text
//! CollapsiblePanel { expanded }   ← 外层容器
//!   ├─ CollapsibleHeader            ← 标题行（按钮）
//!   │   ├─ CollapsibleChevron        ← V 形图标，展开时旋转 180°
//!   │   ├─ Title (14px)              ← 标题文字
//!   │   └─ Count? (12px)             ← 可选计数
//!   └─ CollapsibleContent            ← 内容区（折叠时 Display::None）
//! ```
//!
//! # 事件
//!
//! * [`CollapsibleChanged`] — 折叠状态变更时触发，携带 `entity` 和 `expanded`

use bevy::{
    app::{App, Plugin, Update},
    ecs::{
        bundle::Bundle,
        children,
        component::Component,
        entity::Entity,
        event::Event,
        hierarchy::{ChildOf, ChildSpawner, Children},
        name::Name,
        observer::On,
        query::{Changed, With},
        spawn::{SpawnRelated, SpawnWith},
        system::{Commands, Query},
    },
    math::Rot2,
    prelude::Text,
    text::FontSize,
    ui::{AlignItems, Display, FlexDirection, Node, UiRect, UiTransform, Val},
    ui_widgets::{Activate, Button},
};
use bevy_flair::prelude::ClassList;

use crate::{
    font_styles::ui_text_font,
    theme::{ThemeFontColor, ThemedText},
    tokens,
};

/// 折叠面板标记
#[derive(Component)]
pub struct CollapsiblePanel {
    pub expanded: bool,
}

/// 面板标题栏标记
#[derive(Component)]
pub struct CollapsibleHeader;

/// 面板内容区标记
#[derive(Component)]
pub struct CollapsibleContent;

/// 面板 V 形图标标记
#[derive(Component)]
pub struct CollapsibleChevron;

/// Rotation for a collapsed header whose icon uses a different direction.
#[derive(Component)]
pub struct CollapsibleChevronWhenClosed(pub Rot2);

/// 折叠状态变更事件
#[derive(Event)]
pub struct CollapsibleChanged {
    pub entity: Entity,
    pub expanded: bool,
}

// ─── Bundle 构建函数 ─────────────────────────────────────

/// 构建 V 形图标包装 Bundle
///
/// 主题色驱动的图标容器，16×16px。
fn chevron_bundle(chevron_icon: impl Bundle) -> impl Bundle {
    (
        Node::default(),
        ThemeFontColor(tokens::COLLAPSIBLE_ICON),
        children![(
            CollapsibleChevron,
            chevron_icon,
            Node {
                width: Val::Px(16.0),
                height: Val::Px(16.0),
                ..Default::default()
            },
            ThemedText,
        )],
    )
}

/// 构建标题文字 Bundle
///
/// 14px 主题色文字。
fn title_bundle(title: String) -> impl Bundle {
    (
        Node::default(),
        ThemeFontColor(tokens::COLLAPSIBLE_TITLE),
        children![(Text::new(title), ui_text_font(FontSize::Px(14.0)), ThemedText,)],
    )
}

/// 构建计数文字 Bundle
///
/// 12px 次要文字色。
fn count_bundle(count: usize) -> impl Bundle {
    (
        Node::default(),
        ThemeFontColor(tokens::COLLAPSIBLE_COUNT),
        children![(
            Text::new(format!("{count}")),
            ui_text_font(FontSize::Px(12.0)),
            ThemedText,
        )],
    )
}

// ─── 公开 API ────────────────────────────────────────────

/// 构建折叠面板标题行 Bundle
///
/// # 结构层级
/// ```text
/// CollapsibleHeader  ← 水平布局按钮
///   ├─ chevron_icon  ← V 形图标（可旋转表示展开/折叠）
///   ├─ title         ← 标题文字
///   └─ count?        ← 可选计数（仅在传入 Some 时创建）
/// ```
///
/// `chevron_icon` 为调用方提供的 SVG 图标 Bundle（ui_widget 不依赖具体图标资源）。
/// 颜色通过 ThemeToken 驱动，无需传入 `&UiTheme`。
pub fn collapsible_header(
    title: impl Into<String>,
    count: Option<usize>,
    chevron_icon: impl Bundle + Send + Sync + 'static,
) -> impl Bundle {
    let title_text = title.into();

    (
        CollapsibleHeader,
        Button,
        Name::new("CollapsibleHeader"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::Center,
            column_gap: Val::Px(6.0),
            padding: UiRect::axes(Val::ZERO, Val::Px(8.0)),
            ..Default::default()
        },
        // 使用 SpawnWith 处理可选计数子节点
        Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            spawner.spawn(chevron_bundle(chevron_icon));
            spawner.spawn(title_bundle(title_text));
            if let Some(n) = count {
                spawner.spawn(count_bundle(n));
            }
        })),
    )
}

/// 处理标题栏点击，切换展开/折叠
fn collapsible_on_click(
    ev: On<Activate>,
    mut commands: Commands,
    headers: Query<&ChildOf, With<CollapsibleHeader>>,
    ancestors: Query<&ChildOf>,
    mut panels: Query<(Entity, &mut CollapsiblePanel)>,
) {
    let Ok(child_of) = headers.get(ev.entity) else {
        return;
    };
    // 向上遍历祖先查找最近的 CollapsiblePanel
    let panel_entity = if panels.contains(child_of.parent()) {
        Some(child_of.parent())
    } else {
        ancestors
            .iter_ancestors(child_of.parent())
            .find(|&ancestor| panels.contains(ancestor))
    };
    let Some(panel_entity) = panel_entity else {
        return;
    };
    let Ok((entity, mut panel)) = panels.get_mut(panel_entity) else {
        return;
    };

    panel.expanded = !panel.expanded;
    commands.trigger(CollapsibleChanged {
        entity,
        expanded: panel.expanded,
    });
}

/// 折叠前的原始 Display 值，用于展开时恢复
#[derive(Component)]
struct CollapsibleOriginalDisplay(Display);

/// 同步内容区显隐和箭头旋转
fn update_collapsible_visuals(
    panels: Query<(&CollapsiblePanel, &Children), Changed<CollapsiblePanel>>,
    contents: Query<(&Node, Option<&CollapsibleOriginalDisplay>), With<CollapsibleContent>>,
    mut headers: Query<Option<&mut ClassList>, With<CollapsibleHeader>>,
    mut chevrons: Query<(&mut UiTransform, Option<&CollapsibleChevronWhenClosed>), With<CollapsibleChevron>>,
    all_children: Query<&Children>,
    mut commands: Commands,
) {
    for (panel, panel_children) in &panels {
        let header = panel_children.iter().find_map(|child| {
            std::iter::once(*child)
                .chain(all_children.iter_descendants(*child))
                .find(|entity| headers.contains(*entity))
        });
        for child in panel_children.iter() {
            // 切换内容区 display
            if let Ok((node, original)) = contents.get(*child) {
                let display = if panel.expanded {
                    original.map_or(node.display, |original| original.0)
                } else {
                    if original.is_none() {
                        commands.entity(*child).insert(CollapsibleOriginalDisplay(node.display));
                    }
                    Display::None
                };
                let root = *child;
                let destination = header.unwrap_or(root);
                commands.queue(move |world: &mut bevy::prelude::World| {
                    crate::focus::set_display(world, root, display, destination);
                });
            }
        }

        // Only this header owns its chevrons. Nested panels manage their own.
        fn rotate_chevrons(
            entity: Entity,
            expanded: bool,
            all_children: &Query<&Children>,
            chevrons: &mut Query<(&mut UiTransform, Option<&CollapsibleChevronWhenClosed>), With<CollapsibleChevron>>,
        ) {
            if let Ok((mut ui_transform, custom)) = chevrons.get_mut(entity) {
                let rotation = if expanded {
                    Rot2::IDENTITY
                } else {
                    custom.map_or(Rot2::radians(-std::f32::consts::FRAC_PI_2), |angle| angle.0)
                };
                if ui_transform.rotation != rotation {
                    ui_transform.rotation = rotation;
                }
            }
            if let Ok(children) = all_children.get(entity) {
                for &child in children.iter() {
                    rotate_chevrons(child, expanded, all_children, chevrons);
                }
            }
        }
        if let Some(header) = header {
            if let Ok(Some(mut classes)) = headers.get_mut(header)
                && classes.contains("is-expanded") != panel.expanded
            {
                if panel.expanded {
                    classes.add("is-expanded");
                } else {
                    classes.remove("is-expanded");
                }
            }
            rotate_chevrons(header, panel.expanded, &all_children, &mut chevrons);
        }
    }
}

pub struct CollapsiblePlugin;
impl Plugin for CollapsiblePlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(collapsible_on_click)
            .add_systems(Update, update_collapsible_visuals);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        ecs::system::SystemState,
        input_focus::{
            FocusCause, InputFocus,
            tab_navigation::{NavAction, TabGroup, TabIndex, TabNavigation},
        },
        prelude::*,
    };

    // T1: actual collapsible update and native sequential navigation; no renderer.
    #[test]
    fn collapsed_content_leaves_tab_order_and_returns_its_focus_to_header() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(CollapsiblePlugin)
            .init_resource::<InputFocus>();
        let group = app.world_mut().spawn((Node::default(), TabGroup::default())).id();
        let panel = app
            .world_mut()
            .spawn((CollapsiblePanel { expanded: true }, ChildOf(group)))
            .id();
        let header = app
            .world_mut()
            .spawn((
                Node::default(),
                CollapsibleHeader,
                ClassList::new("catalog-disclosure"),
                TabIndex(0),
                InheritedVisibility::VISIBLE,
                ChildOf(panel),
            ))
            .id();
        let body = app
            .world_mut()
            .spawn((
                Node::default(),
                CollapsibleContent,
                InheritedVisibility::VISIBLE,
                ChildOf(panel),
            ))
            .id();
        let field = app
            .world_mut()
            .spawn((
                Node::default(),
                TabIndex(0),
                InheritedVisibility::VISIBLE,
                ChildOf(body),
            ))
            .id();
        let next = app
            .world_mut()
            .spawn((
                Node::default(),
                TabIndex(0),
                InheritedVisibility::VISIBLE,
                ChildOf(group),
            ))
            .id();
        app.update();
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(field, FocusCause::Navigated);
        app.world_mut().get_mut::<CollapsiblePanel>(panel).unwrap().expanded = false;
        app.update();
        assert!(!app.world().get::<ClassList>(header).unwrap().contains("is-expanded"));
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(header));
        let mut navigation = SystemState::<TabNavigation>::new(app.world_mut());
        assert_eq!(
            navigation
                .get(app.world())
                .unwrap()
                .navigate(app.world().resource::<InputFocus>(), NavAction::Next),
            Ok(next)
        );

        app.world_mut().get_mut::<CollapsiblePanel>(panel).unwrap().expanded = true;
        app.update();
        assert!(app.world().get::<ClassList>(header).unwrap().contains("is-expanded"));
        assert_eq!(
            navigation
                .get(app.world())
                .unwrap()
                .navigate(app.world().resource::<InputFocus>(), NavAction::Next),
            Ok(field)
        );
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(next, FocusCause::Navigated);
        app.world_mut().get_mut::<CollapsiblePanel>(panel).unwrap().expanded = false;
        app.update();
        assert_eq!(
            app.world().resource::<InputFocus>().get(),
            Some(next),
            "outside focus is preserved"
        );
    }
}
