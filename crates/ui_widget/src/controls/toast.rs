//! Toast / Notification 控件
//!
//! 固定位置容器 + 定时器自动消失的消息提示。
//! 支持多条 Toast 堆叠显示。
//!
//! # 用法
//!
//! ```ignore
//! // 发送 Toast 事件
//! commands.trigger(ShowToast::info("操作成功"));
//! commands.trigger(ShowToast::success("已添加到歌单"));
//! commands.trigger(ShowToast::danger("播放失败"));
//!
//! // 自定义持续时间
//! commands.trigger(ShowToast::info("正在扫描...").duration_ms(5000));
//! ```

use bevy::platform::time::Instant;
use bevy::{
    app::{App, Plugin, Startup, Update},
    ecs::{
        component::Component,
        entity::Entity,
        event::EntityEvent,
        name::Name,
        observer::On,
        query::With,
        reflect::ReflectComponent,
        system::{Commands, Query},
    },
    picking::Pickable,
    prelude::{Bundle, ChildSpawner, Children, SpawnRelated, SpawnWith},
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{AlignItems, BorderRadius, Display, FlexDirection, GlobalZIndex, Node, Overflow, PositionType, UiRect, Val},
    ui_widgets::observe,
};
use std::time::Duration;

use crate::{
    font_styles::InheritableFont,
    theme::{Elevation, ThemeBackgroundColor, ThemeBoxShadow, ThemeFontColor},
    tokens,
};

/// Toast 与窗口边缘之间的默认间距。
pub const TOAST_VIEWPORT_MARGIN: f32 = 16.0;

/// Toast 严重级别
#[derive(Clone, Debug, Default, PartialEq, Eq, Reflect)]
pub enum ToastLevel {
    /// 普通信息
    #[default]
    Info,
    /// 成功
    Success,
    /// 警告
    Warning,
    /// 错误
    Danger,
}

/// 显示 Toast 的触发事件
#[derive(EntityEvent, Clone, Debug)]
pub struct ShowToast {
    #[event_target]
    pub target: Entity,
    /// 提示文本
    pub message: String,
    /// 严重级别
    pub level: ToastLevel,
    /// 持续时间（毫秒），默认 3000
    pub duration_ms: u64,
}

impl ShowToast {
    fn new(level: ToastLevel, message: impl Into<String>) -> Self {
        Self {
            target: Entity::PLACEHOLDER,
            message: message.into(),
            level,
            duration_ms: 3000,
        }
    }

    /// 创建信息级 Toast
    pub fn info(message: impl Into<String>) -> Self {
        Self::new(ToastLevel::Info, message)
    }

    /// 创建成功级 Toast
    pub fn success(message: impl Into<String>) -> Self {
        Self::new(ToastLevel::Success, message)
    }

    /// 创建警告级 Toast
    pub fn warning(message: impl Into<String>) -> Self {
        Self::new(ToastLevel::Warning, message)
    }

    /// 创建错误级 Toast
    pub fn danger(message: impl Into<String>) -> Self {
        Self::new(ToastLevel::Danger, message)
    }

    /// 设置持续时间（毫秒）
    pub fn duration_ms(mut self, ms: u64) -> Self {
        self.duration_ms = ms;
        self
    }
}

/// Toast 容器标记
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct ToastContainer;

/// Toast 状态图标标记。
///
/// `ui_widget` 只描述状态和主题，具体 SVG 由 frontend 的 `SvgIconPlugin`
/// 根据该标记接入，避免通用控件依赖前端图标资源。
#[derive(Component, Clone, Debug)]
pub struct ToastStatusIcon {
    /// 图标对应的 Toast 严重级别。
    pub level: ToastLevel,
}

/// 单个 Toast 项
#[derive(Component)]
pub struct ToastItem {
    deadline: Option<Instant>,
}

/// 在 Startup 时生成 Toast 容器
fn spawn_toast_container(mut commands: Commands) {
    commands.spawn(toast_container_bundle());
}

fn toast_container_bundle() -> impl bevy::ecs::bundle::Bundle {
    (
        Node {
            position_type: PositionType::Absolute,
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::FlexEnd,
            row_gap: Val::Px(8.0),
            bottom: Val::Px(TOAST_VIEWPORT_MARGIN),
            left: Val::Px(TOAST_VIEWPORT_MARGIN),
            right: Val::Px(TOAST_VIEWPORT_MARGIN),
            width: Val::Auto,
            ..Default::default()
        },
        Name::new("ToastContainer"),
        GlobalZIndex(300),
        Pickable::IGNORE,
        ToastContainer,
    )
}

/// 处理 ShowToast 事件
fn on_show_toast(ev: On<ShowToast>, q_container: Query<Entity, With<ToastContainer>>, mut commands: Commands) {
    let Ok(container) = q_container.single() else {
        return;
    };

    let event = ev.event();
    commands
        .entity(container)
        .with_child(toast_item_bundle(&event.message, &event.level, event.duration_ms));
}

// ─── Toast 项 Bundle 构建 ────────────────────────────────

/// 关闭按钮的本地化名称和 SVG 由宿主提供。
#[derive(Component)]
pub struct ToastCloseButton;

/// 仅关闭触发操作所属的提示。允许操作和到期同帧发生。
pub fn dismiss_on_activate(toast: Entity) -> impl Bundle {
    observe(move |_: On<crate::TapActivate>, mut commands: Commands| {
        commands.entity(toast).try_despawn();
    })
}

/// 零时长保持可见。多项操作可直接作为下一行追加到根节点。
pub fn toast_item_bundle(message: &str, level: &ToastLevel, duration_ms: u64) -> impl Bundle {
    toast_with_action(message, level, duration_ms, |_, _| {})
}

/// 短操作插在消息与关闭按钮之间，回调拿到该条提示的实体。
pub fn toast_with_action(
    message: &str,
    level: &ToastLevel,
    duration_ms: u64,
    action: impl FnOnce(&mut ChildSpawner, Entity) + Send + Sync + 'static,
) -> impl Bundle {
    let level = level.clone();
    let text = message.to_owned();
    (
        Node {
            flex_direction: FlexDirection::Column,
            max_width: Val::Percent(100.0),
            max_height: Val::Vh(30.0),
            flex_shrink: 0.0,
            row_gap: Val::Px(8.0),
            padding: UiRect::new(Val::Px(16.0), Val::Px(8.0), Val::Px(8.0), Val::Px(8.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            overflow: Overflow::scroll_y(),
            ..Default::default()
        },
        Name::new("ToastItem"),
        bevy_flair::prelude::ClassList::new("ly-toast"),
        crate::EnhancedScroll,
        crate::OverscrollBehavior::Contain,
        ThemeBackgroundColor(tokens::BG_CARD),
        ThemeBoxShadow(Elevation::E2),
        ThemeFontColor(tokens::TEXT_PRIMARY),
        InheritableFont::new(14.0),
        ToastItem {
            deadline: (duration_ms > 0).then(|| Instant::now() + Duration::from_millis(duration_ms)),
        },
        Children::spawn(SpawnWith(move |item: &mut ChildSpawner| {
            let owner = item.target_entity();
            item.spawn(Node {
                align_items: AlignItems::Center,
                column_gap: Val::Px(8.0),
                min_width: Val::ZERO,
                max_width: Val::Px(336.0),
                flex_shrink: 0.0,
                ..Default::default()
            })
            .with_children(|row| {
                if level != ToastLevel::Info {
                    row.spawn((
                        Node {
                            flex_shrink: 0.0,
                            ..Default::default()
                        },
                        ToastStatusIcon { level },
                    ));
                }
                row.spawn(crate::design_system::wrapping_label(text, "ly-toast-text"));
                action(row, owner);
                row.spawn((ToastCloseButton, dismiss_on_activate(owner)));
            });
        })),
    )
}

/// 计时器到期后移除 Toast
fn toast_tick(
    q_toasts: Query<(Entity, &ToastItem)>,
    mut commands: Commands,
    mut demand: bevy::prelude::ResMut<crate::UiUpdateDemand>,
    mut redraw: bevy::prelude::MessageWriter<bevy::window::RequestRedraw>,
) {
    let now = Instant::now();
    for (entity, toast) in &q_toasts {
        let Some(deadline) = toast.deadline else { continue };
        if now >= deadline {
            commands.entity(entity).try_despawn();
            redraw.write(bevy::window::RequestRedraw);
        } else {
            demand.wake_at(deadline);
        }
    }
}

/// Toast 插件
pub struct ToastPlugin;

impl Plugin for ToastPlugin {
    fn build(&self, app: &mut App) {
        crate::update_demand::install(app);
        app.add_systems(Startup, spawn_toast_container)
            .add_systems(Update, toast_tick)
            .add_observer(on_show_toast);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::{Children, World};

    // T1: lifetime belongs to each toast, not the renderer's frame clock.
    #[test]
    fn persistent_toast_survives_while_timed_toast_expires() {
        let mut world = World::new();
        world.init_resource::<crate::UiUpdateDemand>();
        world.init_resource::<bevy::prelude::Messages<bevy::window::RequestRedraw>>();
        let persistent = world
            .spawn(toast_item_bundle("Update available", &ToastLevel::Info, 0))
            .id();
        let before = Instant::now();
        let timed = world.spawn(toast_item_bundle("Saved", &ToastLevel::Success, 3000)).id();
        let after = Instant::now();
        let deadline = world.get::<ToastItem>(timed).unwrap().deadline.unwrap();
        assert!(deadline >= before + Duration::from_secs(3));
        assert!(deadline <= after + Duration::from_secs(3));
        world.entity_mut(timed).insert(ToastItem {
            deadline: Some(Instant::now() + Duration::from_secs(60)),
        });
        world.run_system_cached(toast_tick).unwrap();
        assert!(world.get_entity(persistent).is_ok());
        assert!(world.get_entity(timed).is_ok());
        world.entity_mut(timed).insert(ToastItem {
            deadline: Some(Instant::now() - Duration::from_secs(1)),
        });
        world.insert_resource(crate::UiUpdateDemand::default());
        world.run_system_cached(toast_tick).unwrap();
        assert!(world.get_entity(persistent).is_ok());
        assert!(world.get_entity(timed).is_err());
        assert_eq!(world.resource::<crate::UiUpdateDemand>().deadline(), None);
    }

    #[test]
    fn closing_an_actionable_toast_keeps_the_other_message_and_deadline() {
        let mut world = World::new();
        let timed = world.spawn(toast_item_bundle("Saved", &ToastLevel::Success, 3000)).id();
        let deadline = world.get::<ToastItem>(timed).unwrap().deadline;
        let persistent = world
            .spawn(toast_item_bundle("Update available", &ToastLevel::Info, 0))
            .id();
        let row = world.get::<Children>(persistent).unwrap()[0];
        let close = world
            .get::<Children>(row)
            .unwrap()
            .iter()
            .copied()
            .find(|entity| world.get::<ToastCloseButton>(*entity).is_some())
            .unwrap();
        world.trigger(crate::TapActivate { entity: close });
        world.flush();
        assert!(world.get_entity(persistent).is_err());
        assert_eq!(world.get::<ToastItem>(timed).unwrap().deadline, deadline);
    }

    #[test]
    fn toast_container_keeps_responsive_window_insets_and_right_alignment() {
        let mut world = World::new();
        let entity = world.spawn(toast_container_bundle()).id();
        let node = world.get::<Node>(entity).expect("toast container node");

        assert_eq!(node.left, Val::Px(16.0));
        assert_eq!(node.right, Val::Px(16.0));
        assert_eq!(node.width, Val::Auto);
        assert_eq!(node.align_items, AlignItems::FlexEnd);
    }

    #[test]
    fn long_toast_allows_scrolling_to_remaining_message() {
        use bevy::prelude::{App, ComputedNode, ScrollPosition, Vec2};

        // T2: exercise the production toast owner with the shared scroll observer;
        // layout-only assertions cannot catch an unreachable message tail.
        let mut app = App::new();
        app.add_plugins(crate::ScrollPlugin);
        let owner = app
            .world_mut()
            .spawn(toast_item_bundle("Long message", &ToastLevel::Warning, 5000))
            .id();
        let mut computed = ComputedNode::default();
        computed.size = Vec2::new(358.0, 160.0);
        computed.unrounded_size = computed.size;
        computed.content_size = Vec2::new(358.0, 420.0);
        computed.inverse_scale_factor = 1.0;
        app.world_mut().entity_mut(owner).insert(computed);
        app.world_mut().trigger(crate::Scroll {
            entity: owner,
            delta: Vec2::new(0.0, 120.0),
            original_delta: Vec2::new(0.0, 120.0),
            unit: bevy::input::mouse::MouseScrollUnit::Pixel,
            source: crate::ScrollSource::Wheel,
        });
        assert_eq!(app.world().get::<ScrollPosition>(owner).unwrap().y, 120.0);
    }
}
