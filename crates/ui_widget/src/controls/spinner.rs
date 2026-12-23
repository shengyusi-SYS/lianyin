//! 加载指示器控件
//!
//! 旋转动画 Spinner，用于加载状态展示。
//! 通过 Transform rotation 实现持续旋转。
//!
//! # 用法
//!
//! ```ignore
//! // 默认尺寸 (24px)
//! spinner(())
//!
//! // 自定义尺寸
//! spinner_sized(32.0, ())
//! ```

use bevy::{
    app::{App, Plugin, Update},
    ecs::{bundle::Bundle, component::Component, query::With, reflect::ReflectComponent, system::Query},
    math::Rot2,
    prelude::{InheritedVisibility, MessageWriter, Visibility},
    reflect::{Reflect, prelude::ReflectDefault},
    time::Time,
    ui::{BorderRadius, ComputedNode, Node, UiRect, UiTransform, Val},
    window::RequestRedraw,
};

use crate::{
    theme::{ThemeBackgroundColor, ThemeBorderColor},
    tokens,
};

/// Spinner 标记组件
#[derive(Component, Default, Clone, Debug, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct Spinner;

/// 旋转速度（弧度/秒），默认 2π（每秒一圈）
#[derive(Component, Clone, Debug, Reflect)]
#[reflect(Component, Clone)]
pub struct SpinnerSpeed(pub f32);

impl Default for SpinnerSpeed {
    fn default() -> Self {
        Self(std::f32::consts::TAU) // 2π rad/s = 1 圈/秒
    }
}

/// 创建加载指示器（默认 24px）。
///
/// # 参数
/// * `overrides` - 额外的 Bundle 组件
pub fn spinner<B: Bundle>(overrides: B) -> impl Bundle {
    spinner_sized(24.0, overrides)
}

/// 创建指定尺寸的加载指示器。
///
/// # 参数
/// * `size` - 尺寸（像素）
/// * `overrides` - 额外的 Bundle 组件
pub fn spinner_sized<B: Bundle>(size: f32, overrides: B) -> impl Bundle {
    let half = size / 2.0;
    let border_width = (size / 8.0).max(2.0);
    (
        Node {
            width: Val::Px(size),
            height: Val::Px(size),
            border: UiRect::all(Val::Px(border_width)),
            border_radius: BorderRadius::all(Val::Px(half)),
            ..Default::default()
        },
        Spinner,
        SpinnerSpeed::default(),
        UiTransform::default(),
        // 圆环效果：三边用 track 颜色（浅），一边用 accent 颜色（通过 border_color 实现）
        // Bevy 的 BorderColor 不支持分边颜色，因此用 border 做整体 track，
        // 通过视觉旋转产生动感效果。
        ThemeBorderColor(tokens::SPINNER_COLOR),
        ThemeBackgroundColor(tokens::SPINNER_TRACK),
        overrides,
    )
}

/// 每帧旋转 Spinner
fn rotate_spinners(
    mut q_spinners: Query<
        (
            &mut UiTransform,
            &SpinnerSpeed,
            Option<&Visibility>,
            Option<&InheritedVisibility>,
            Option<&ComputedNode>,
        ),
        With<Spinner>,
    >,
    time: bevy::ecs::system::Res<Time>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let dt = time.delta_secs();
    let mut active = false;
    for (mut transform, speed, visibility, inherited, computed) in q_spinners.iter_mut() {
        if visibility.is_some_and(|visibility| *visibility == Visibility::Hidden)
            || inherited.is_some_and(|visibility| !visibility.get())
            || computed.is_some_and(|node| node.size().min_element() <= 0.0)
        {
            continue;
        }
        if speed.0 == 0.0 {
            continue;
        }
        active = true;
        let current = transform.rotation;
        let delta = Rot2::radians(speed.0 * dt);
        if dt != 0.0 {
            transform.rotation = current * delta;
        }
    }
    if active {
        redraw.write(RequestRedraw);
    }
}

/// Spinner 插件
pub struct SpinnerPlugin;

impl Plugin for SpinnerPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<RequestRedraw>().add_systems(Update, rotate_spinners);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{ecs::system::RunSystemOnce, prelude::*};

    #[test]
    fn visible_spinner_requests_redraw_and_stops_when_hidden() {
        use bevy::window::RequestRedraw;
        let mut world = World::new();
        world.insert_resource(Time::<()>::default());
        world.init_resource::<Messages<RequestRedraw>>();
        let spinner = world
            .spawn((
                Spinner,
                SpinnerSpeed::default(),
                UiTransform::default(),
                Visibility::Visible,
                InheritedVisibility::VISIBLE,
            ))
            .id();
        world.run_system_once(rotate_spinners).unwrap();
        assert!(!world.resource::<Messages<RequestRedraw>>().is_empty());
        world.resource_mut::<Messages<RequestRedraw>>().clear();
        *world.get_mut::<Visibility>(spinner).unwrap() = Visibility::Hidden;
        world.run_system_once(rotate_spinners).unwrap();
        assert!(world.resource::<Messages<RequestRedraw>>().is_empty());
    }

    #[test]
    fn hidden_spinners_do_not_dirty_transforms_and_visible_spinners_still_rotate() {
        let mut world = World::new();
        let mut time = Time::<()>::default();
        world.init_resource::<Messages<RequestRedraw>>();
        time.advance_by(std::time::Duration::from_secs_f32(0.25));
        world.insert_resource(time);
        let visible = world
            .spawn((
                Spinner,
                SpinnerSpeed::default(),
                UiTransform::default(),
                Visibility::Visible,
                InheritedVisibility::VISIBLE,
            ))
            .id();
        let hidden = world
            .spawn((
                Spinner,
                SpinnerSpeed::default(),
                UiTransform::default(),
                Visibility::Hidden,
                InheritedVisibility::VISIBLE,
            ))
            .id();
        let parent_hidden = world
            .spawn((
                Spinner,
                SpinnerSpeed::default(),
                UiTransform::default(),
                Visibility::Inherited,
                InheritedVisibility::HIDDEN,
            ))
            .id();
        let collapsed = world
            .spawn((
                Spinner,
                SpinnerSpeed::default(),
                UiTransform::default(),
                Visibility::Visible,
                InheritedVisibility::VISIBLE,
                ComputedNode::default(),
            ))
            .id();
        world.clear_trackers();
        world.run_system_once(rotate_spinners).unwrap();
        assert_ne!(world.get::<UiTransform>(visible).unwrap().rotation, Rot2::IDENTITY);
        for entity in [hidden, parent_hidden, collapsed] {
            assert_eq!(world.get::<UiTransform>(entity).unwrap().rotation, Rot2::IDENTITY);
            assert!(!world.entity(entity).get_ref::<UiTransform>().unwrap().is_changed());
        }
    }
}
