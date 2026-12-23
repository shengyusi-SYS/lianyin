//! 进度条控件
//!
//! 纯 UI 节点：track + fill，宽度按百分比。
//! 无交互行为，用于扫描进度、下载进度等。
//!
//! # 用法
//!
//! ```ignore
//! // 创建进度条（50%）
//! let bar = progress_bar(0.5, ());
//!
//! // 更新进度：修改 ProgressBarValue 组件
//! commands.entity(bar_entity).insert(ProgressBarValue(0.8));
//! ```

use bevy::{
    app::{App, Plugin, PreUpdate},
    ecs::{
        bundle::Bundle,
        component::Component,
        hierarchy::Children,
        name::Name,
        query::{Changed, With},
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        spawn::{Spawn, SpawnRelated},
        system::Query,
    },
    picking::PickingSystems,
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{BorderRadius, Node, Val},
};

use crate::{theme::ThemeBackgroundColor, tokens};

/// 进度条当前值（0.0 ~ 1.0）
#[derive(Component, Clone, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct ProgressBarValue(pub f32);

impl Default for ProgressBarValue {
    fn default() -> Self {
        Self(0.0)
    }
}

/// 进度条填充部分标记
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Clone, Default)]
struct ProgressBarFill;

/// 创建进度条。
///
/// # 参数
/// * `value` - 初始进度 (0.0 ~ 1.0)
/// * `overrides` - 额外的 Bundle 组件
pub fn progress_bar<B: Bundle>(value: f32, overrides: B) -> impl Bundle {
    let clamped = value.clamp(0.0, 1.0);
    (
        Node {
            width: Val::Percent(100.0),
            height: Val::Px(4.0),
            border_radius: BorderRadius::all(Val::Px(2.0)),
            ..Default::default()
        },
        Name::new("ProgressBar"),
        ThemeBackgroundColor(tokens::PROGRESS_TRACK),
        ProgressBarValue(clamped),
        overrides,
        Children::spawn(Spawn((
            Node {
                width: Val::Percent(clamped * 100.0),
                height: Val::Percent(100.0),
                border_radius: BorderRadius::all(Val::Px(2.0)),
                ..Default::default()
            },
            ProgressBarFill,
            ThemeBackgroundColor(tokens::PROGRESS_FILL),
        ))),
    )
}

/// 当 ProgressBarValue 变化时更新填充宽度。
fn update_progress_bar(
    q_bars: Query<(&ProgressBarValue, &Children), Changed<ProgressBarValue>>,
    mut q_fill: Query<&mut Node, With<ProgressBarFill>>,
) {
    for (value, children) in q_bars.iter() {
        for child in children.iter() {
            if let Ok(mut node) = q_fill.get_mut(*child) {
                node.width = Val::Percent(value.0.clamp(0.0, 1.0) * 100.0);
            }
        }
    }
}

/// 进度条插件
pub struct ProgressBarPlugin;

impl Plugin for ProgressBarPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreUpdate, update_progress_bar.in_set(PickingSystems::Last));
    }
}
