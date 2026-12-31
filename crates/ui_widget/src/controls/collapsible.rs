//! 标题由调用方用普通按钮构造，附加 [`CollapsibleHeader`]。面板以
//! [`CollapsiblePanel::expanded`] 同步标题状态、箭头和直属内容区。
//! 收起时焦点退回标题，重新展开保留内容及原有布局方式。

use bevy::{
    a11y::AccessibilityNode,
    app::{App, Plugin, Update},
    ecs::{
        component::Component,
        entity::Entity,
        event::Event,
        hierarchy::{ChildOf, Children},
        observer::On,
        query::{Changed, With},
        system::{Commands, Query},
    },
    math::Rot2,
    ui::{Display, Node, UiTransform},
    ui_widgets::Activate,
};
use bevy_flair::prelude::ClassList;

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

/// 处理标题栏点击，切换展开/折叠
fn collapsible_on_click(
    ev: On<Activate>,
    mut commands: Commands,
    headers: Query<(), With<CollapsibleHeader>>,
    ancestors: Query<&ChildOf>,
    mut panels: Query<&mut CollapsiblePanel>,
) {
    if !headers.contains(ev.entity) {
        return;
    }
    let Some(entity) = ancestors
        .iter_ancestors(ev.entity)
        .find(|&ancestor| panels.contains(ancestor))
    else {
        return;
    };
    let Ok(mut panel) = panels.get_mut(entity) else { return };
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
    mut headers: Query<(Option<&mut ClassList>, Option<&mut AccessibilityNode>), With<CollapsibleHeader>>,
    mut chevrons: Query<(&mut UiTransform, Option<&CollapsibleChevronWhenClosed>), With<CollapsibleChevron>>,
    all_children: Query<&Children>,
    mut commands: Commands,
) {
    for (panel, panel_children) in &panels {
        // A nested disclosure in the body owns its own header and chevrons.
        let header = panel_children
            .iter()
            .filter(|child| !contents.contains(**child))
            .find_map(|child| {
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

        let Some(header) = header else { continue };
        if let Ok((classes, accessibility)) = headers.get_mut(header) {
            if let Some(mut classes) = classes {
                crate::design_system::set_class(&mut classes, "is-expanded", panel.expanded);
            }
            if let Some(mut node) = accessibility
                && node.is_expanded() != Some(panel.expanded)
            {
                node.set_expanded(panel.expanded);
            }
        }
        for entity in std::iter::once(header).chain(all_children.iter_descendants(header)) {
            let Ok((mut transform, custom)) = chevrons.get_mut(entity) else {
                continue;
            };
            let rotation = if panel.expanded {
                Rot2::IDENTITY
            } else {
                custom.map_or(Rot2::radians(-std::f32::consts::FRAC_PI_2), |angle| angle.0)
            };
            if transform.rotation != rotation {
                transform.rotation = rotation;
            }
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
                bevy::ui_widgets::Button,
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
        assert_eq!(
            app.world().get::<AccessibilityNode>(header).unwrap().is_expanded(),
            Some(false)
        );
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
            app.world().get::<AccessibilityNode>(header).unwrap().is_expanded(),
            Some(true)
        );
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
