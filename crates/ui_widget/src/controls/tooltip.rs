//! 工具提示控件
//!
//! 基于 bevy_ui_widgets::Popover 定位 + 延时显示逻辑。
//! 鼠标悬停一段时间后显示提示文本，离开后自动消失。
//!
//! # 用法
//!
//! ```ignore
//! // 给按钮添加 Tooltip
//! commands.spawn((
//!     button,
//!     Tooltip::new("播放"),
//! ));
//!
//! // 自定义方向和延迟
//! commands.spawn((
//!     button,
//!     Tooltip::new("暂停")
//!         .side(TooltipSide::Top)
//!         .delay_ms(500),
//! ));
//! ```

use bevy::platform::time::Instant;
use bevy::{
    app::{App, Plugin, Update},
    ecs::{
        component::Component,
        entity::Entity,
        name::Name,
        query::{Changed, With},
        reflect::ReflectComponent,
        system::{Commands, Query},
    },
    picking::hover::Hovered,
    prelude::{IntoScheduleConfigs, MessageWriter, Visibility},
    reflect::Reflect,
    ui::{
        AlignItems, BorderRadius, GlobalZIndex, JustifyContent, Node, OverrideClip, PositionType, UiRect, Val,
        widget::Text,
    },
    ui_widgets::popover::{Popover, PopoverAlign, PopoverPlacement, PopoverSide},
};
use std::time::Duration;

use crate::{
    font_styles::InheritableFont,
    theme::{ThemeBackgroundColor, ThemeFontColor, ThemedText},
    tokens,
};

/// 工具提示显示方向
#[derive(Clone, Debug, Default, PartialEq, Eq, Reflect)]
pub enum TooltipSide {
    Top,
    #[default]
    Bottom,
    Left,
    Right,
}

impl TooltipSide {
    fn to_popover_side(&self) -> PopoverSide {
        match self {
            TooltipSide::Top => PopoverSide::Top,
            TooltipSide::Bottom => PopoverSide::Bottom,
            TooltipSide::Left => PopoverSide::Left,
            TooltipSide::Right => PopoverSide::Right,
        }
    }

    fn fallback_side(&self) -> PopoverSide {
        match self {
            TooltipSide::Top => PopoverSide::Bottom,
            TooltipSide::Bottom => PopoverSide::Top,
            TooltipSide::Left => PopoverSide::Right,
            TooltipSide::Right => PopoverSide::Left,
        }
    }
}

/// 工具提示组件。
///
/// 附加到需要显示提示的实体上。
#[derive(Component, Clone, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct Tooltip {
    /// 提示文本
    pub text: String,
    /// 显示方向
    pub side: TooltipSide,
    /// 悬停延迟（毫秒）
    pub delay_ms: u64,
}

impl Tooltip {
    /// 创建新的工具提示。
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            side: TooltipSide::Bottom,
            delay_ms: 600,
        }
    }

    /// 设置显示方向。
    pub fn side(mut self, side: TooltipSide) -> Self {
        self.side = side;
        self
    }

    /// 设置悬停延迟（毫秒）。
    pub fn delay_ms(mut self, ms: u64) -> Self {
        self.delay_ms = ms;
        self
    }
}

/// 内部状态：跟踪延迟计时器
#[derive(Component)]
struct TooltipTimer {
    deadline: Instant,
}

/// 内部标记：已生成的 Tooltip 弹出实体
#[derive(Component)]
struct TooltipPopup {
    owner: Entity,
}

/// 当 Hovered 状态变化时开始/取消延迟计时器
fn tooltip_hover_changed(q_tooltips: Query<(Entity, &Tooltip, &Hovered), Changed<Hovered>>, mut commands: Commands) {
    for (entity, tooltip, hovered) in q_tooltips.iter() {
        if hovered.0 {
            // 开始延迟计时
            commands.entity(entity).insert(TooltipTimer {
                deadline: Instant::now() + Duration::from_millis(tooltip.delay_ms),
            });
        } else {
            // 取消计时，移除弹出
            commands.entity(entity).remove::<TooltipTimer>();
        }
    }
}

/// 计时器到期后生成 Tooltip 弹出节点
fn tooltip_timer_tick(
    q_timers: Query<(Entity, &Tooltip, &TooltipTimer)>,
    q_existing: Query<&TooltipPopup>,
    mut commands: Commands,
    mut demand: bevy::prelude::ResMut<crate::UiUpdateDemand>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let now = Instant::now();
    for (entity, tooltip, timer_comp) in &q_timers {
        if now >= timer_comp.deadline {
            // 检查是否已存在弹出
            let already_exists = q_existing.iter().any(|p| p.owner == entity);
            if !already_exists {
                let primary_side = tooltip.side.to_popover_side();
                let fallback_side = tooltip.side.fallback_side();
                commands.entity(entity).with_children(|parent| {
                    parent.spawn((
                        Node {
                            position_type: PositionType::Absolute,
                            padding: UiRect::axes(Val::Px(8.0), Val::Px(4.0)),
                            align_items: AlignItems::Center,
                            justify_content: JustifyContent::Center,
                            border_radius: BorderRadius::all(Val::Px(4.0)),
                            ..Default::default()
                        },
                        Name::new("Tooltip"),
                        Visibility::Hidden, // Popover 定位后显示
                        ThemeBackgroundColor(tokens::TOOLTIP_BG),
                        ThemeFontColor(tokens::TOOLTIP_TEXT),
                        InheritableFont::new(12.0),
                        TooltipPopup { owner: entity },
                        GlobalZIndex(200),
                        OverrideClip,
                        Popover {
                            positions: vec![
                                PopoverPlacement {
                                    side: primary_side,
                                    align: PopoverAlign::Center,
                                    gap: 4.0,
                                },
                                PopoverPlacement {
                                    side: fallback_side,
                                    align: PopoverAlign::Center,
                                    gap: 4.0,
                                },
                            ],
                            window_margin: 8.0,
                        },
                        bevy::ecs::children![(Text::new(&tooltip.text), ThemedText)],
                    ));
                });
            }
            commands.entity(entity).remove::<TooltipTimer>();
            redraw.write(bevy::window::RequestRedraw);
        } else {
            demand.wake_at(timer_comp.deadline);
        }
    }
}

/// 清理不再悬停的 Tooltip 弹出
fn tooltip_cleanup(
    q_owners: Query<&Hovered, With<Tooltip>>,
    q_popups: Query<(Entity, &TooltipPopup)>,
    mut commands: Commands,
) {
    for (popup_entity, popup) in q_popups.iter() {
        if let Ok(hovered) = q_owners.get(popup.owner) {
            if !hovered.0 {
                commands.entity(popup_entity).despawn();
            }
        } else {
            // 宿主已不存在
            commands.entity(popup_entity).despawn();
        }
    }
}

/// 工具提示插件
pub struct TooltipPlugin;

impl Plugin for TooltipPlugin {
    fn build(&self, app: &mut App) {
        crate::update_demand::install(app);
        app.add_systems(
            Update,
            (tooltip_hover_changed, tooltip_timer_tick, tooltip_cleanup).chain(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::*;

    // T1: the real hover producer and popup consumer use a deadline independent
    // of frame delta. Explicit deadlines avoid a real wait or a custom clock.
    #[test]
    fn tooltip_hover_owns_a_real_deadline_independent_of_frame_delta() {
        let mut world = World::new();
        let mut stale_time = Time::<Real>::default();
        stale_time.advance_by(Duration::from_secs(30));
        world.insert_resource(stale_time);
        world.init_resource::<crate::UiUpdateDemand>();
        world.init_resource::<Messages<bevy::window::RequestRedraw>>();
        let owner = world
            .spawn((Node::default(), Tooltip::new("Preview"), Hovered(true)))
            .id();
        let before = Instant::now();
        world.run_system_cached(tooltip_hover_changed).unwrap();
        let after = Instant::now();
        let deadline = world.get::<TooltipTimer>(owner).unwrap().deadline;
        assert!(deadline >= before + Duration::from_millis(600));
        assert!(deadline <= after + Duration::from_millis(600));
        let future = Instant::now() + Duration::from_secs(60);
        world.entity_mut(owner).insert(TooltipTimer { deadline: future });
        world.run_system_cached(tooltip_timer_tick).unwrap();
        assert!(world.get::<Children>(owner).is_none());
        assert_eq!(world.resource::<crate::UiUpdateDemand>().deadline(), Some(future));
        world.entity_mut(owner).insert(TooltipTimer {
            deadline: Instant::now() - Duration::from_secs(1),
        });
        world.insert_resource(crate::UiUpdateDemand::default());
        world.run_system_cached(tooltip_timer_tick).unwrap();
        assert!(world.get::<TooltipTimer>(owner).is_none());
        assert_eq!(world.get::<Children>(owner).unwrap().len(), 1);
        assert_eq!(world.resource::<crate::UiUpdateDemand>().deadline(), None);
    }
}
