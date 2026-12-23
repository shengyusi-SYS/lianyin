//! 开关控件 (Toggle Switch)
//!
//! 基于 bevy_ui_widgets::Checkbox 的主题化包装。
//! 支持开/关两态，通过 ThemeToken 驱动样式。
//!
//! # 使用
//!
//! ```rust,ignore
//! commands.spawn((
//!     switch(Node { flex_shrink: 0.0, ..default() }),
//!     On::<ValueChange<bool>>::run(|ev: Res<ListenerInput<ValueChange<bool>>>| {
//!         info!("checked = {}", ev.value);
//!     }),
//! ));
//! // 预设为选中
//! commands.spawn((switch(()), Checked));
//! // 禁用
//! commands.spawn((switch(()), InteractionDisabled));
//! ```
//!
//! # 结构
//!
//! ```text
//! Switch (Checkbox + SwitchOutline)   ← 外框，32×18.5px 全圆角
//!   └─ SwitchSlide                    ← 滑块圆点，12×12px
//! ```
//!
//! # 事件
//!
//! * `bevy::ui_widgets::ValueChange<bool>` — 状态变化时触发
//! * 可通过 `InteractionDisabled` 禁用交互

use bevy::{
    a11y::AccessibilityNode,
    app::{Plugin, PreUpdate},
    ecs::{
        bundle::Bundle,
        children,
        component::Component,
        entity::Entity,
        hierarchy::Children,
        lifecycle::RemovedComponents,
        name::Name,
        query::{Added, Changed, Has, Or, With, Without},
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        system::{Commands, Query},
        world::Mut,
    },
    input_focus::tab_navigation::TabIndex,
    picking::{PickingSystems, hover::Hovered},
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{
        AlignItems, BorderRadius, Checked, Display, FlexDirection, InteractionDisabled, JustifyContent, LayoutConfig,
        Node, PositionType, UiRect, Val,
    },
    ui_widgets::Checkbox,
    window::SystemCursorIcon,
};

use accesskit::Role;

use crate::{
    constants::size,
    cursor::EntityCursor,
    theme::{ThemeBackgroundColor, ThemeBorderColor},
    tokens,
};

/// 开关外框标记。
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub(crate) struct SwitchOutline;

/// 开关滑块标记。
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
pub(crate) struct SwitchSlide;

/// 创建开关控件。
///
/// 在 overrides 传入 `tokens::ControlPalette::Zone` 使用区域与输出局部配色。
/// 运行时替换为 `ControlPalette::Default` 可恢复默认配色，勿移除组件。
///
/// # 事件
/// * `bevy::ui_widgets::ValueChange<bool>` — 状态变化时触发
/// * 可通过 `InteractionDisabled` 禁用
pub fn switch<B: Bundle>(overrides: B) -> impl Bundle {
    (
        Name::new("Toggle Switch"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            width: size::TOGGLE_WIDTH,
            height: size::TOGGLE_HEIGHT,
            border: UiRect::all(Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Percent(100.0)),
            ..Default::default()
        },
        // Keep the track and thumb centered together at fractional scales.
        LayoutConfig { use_rounding: false },
        Checkbox,
        SwitchOutline,
        ThemeBackgroundColor(tokens::SWITCH_BG),
        ThemeBorderColor(tokens::SWITCH_BORDER),
        AccessibilityNode(accesskit::Node::new(Role::Switch)),
        Hovered::default(),
        EntityCursor::System(SystemCursorIcon::Pointer),
        TabIndex(0),
        overrides,
        children![(
            Name::new("Toggle Switch Slide"),
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(0.),
                // top: Val::Px(0.),
                // bottom: Val::Px(0.),
                width: Val::Px(12.0),
                height: Val::Px(12.0),
                border_radius: BorderRadius::all(Val::Percent(100.0)),
                ..Default::default()
            },
            SwitchSlide,
            ThemeBackgroundColor(tokens::SWITCH_SLIDE),
        )],
    )
}

/// 系统：状态变化时更新开关样式。
fn update_switch_styles(
    mut q_switches: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            &Hovered,
            &ThemeBackgroundColor,
            &ThemeBorderColor,
            &mut Node,
        ),
        (
            With<SwitchOutline>,
            Without<SwitchSlide>,
            Or<(
                Changed<Hovered>,
                Added<Checked>,
                Added<InteractionDisabled>,
                Changed<tokens::ControlPalette>,
            )>,
        ),
    >,
    q_children: Query<&Children>,
    mut q_slide: Query<(&mut Node, &ThemeBackgroundColor), (With<SwitchSlide>, Without<SwitchOutline>)>,
    q_palettes: Query<&tokens::ControlPalette>,
    mut commands: Commands,
) {
    for (ent, disabled, checked, hovered, bg, border, mut outline_node) in &mut q_switches {
        let Some(slide_ent) = q_children.iter_descendants(ent).find(|e| q_slide.contains(*e)) else {
            continue;
        };
        let (ref mut slide_node, slide_bg) = q_slide.get_mut(slide_ent).unwrap();
        set_switch_styles(
            ent,
            slide_ent,
            disabled,
            checked,
            hovered.0,
            bg,
            border,
            &mut outline_node,
            slide_node,
            slide_bg,
            q_palettes.get(ent).copied().unwrap_or_default(),
            &mut commands,
        );
    }
}

fn update_switch_styles_remove(
    mut q_switches: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            &Hovered,
            &ThemeBackgroundColor,
            &ThemeBorderColor,
            &mut Node,
        ),
        (With<SwitchOutline>, Without<SwitchSlide>),
    >,
    q_children: Query<&Children>,
    mut q_slide: Query<(&mut Node, &ThemeBackgroundColor), (With<SwitchSlide>, Without<SwitchOutline>)>,
    mut removed_disabled: RemovedComponents<InteractionDisabled>,
    mut removed_checked: RemovedComponents<Checked>,
    q_palettes: Query<&tokens::ControlPalette>,
    mut commands: Commands,
) {
    removed_disabled.read().chain(removed_checked.read()).for_each(|ent| {
        if let Ok((switch_ent, disabled, checked, hovered, bg, border, mut outline_node)) = q_switches.get_mut(ent) {
            let Some(slide_ent) = q_children.iter_descendants(switch_ent).find(|e| q_slide.contains(*e)) else {
                return;
            };
            let (ref mut slide_node, slide_bg) = q_slide.get_mut(slide_ent).unwrap();
            set_switch_styles(
                switch_ent,
                slide_ent,
                disabled,
                checked,
                hovered.0,
                bg,
                border,
                &mut outline_node,
                slide_node,
                slide_bg,
                q_palettes.get(switch_ent).copied().unwrap_or_default(),
                &mut commands,
            );
        }
    });
}

fn set_switch_styles(
    switch_ent: Entity,
    slide_ent: Entity,
    disabled: bool,
    checked: bool,
    hovered: bool,
    outline_bg: &ThemeBackgroundColor,
    outline_border: &ThemeBorderColor,
    outline_node: &mut Mut<Node>,
    slide_node: &mut Mut<Node>,
    slide_bg: &ThemeBackgroundColor,
    palette: tokens::ControlPalette,
    commands: &mut Commands,
) {
    let bg_token = match (disabled, checked) {
        (true, true) => tokens::SWITCH_BG_CHECKED_DISABLED,
        (true, false) => tokens::SWITCH_BG_DISABLED,
        (false, true) => tokens::SWITCH_BG_CHECKED,
        (false, false) => tokens::SWITCH_BG,
    };

    let border_token = match (disabled, hovered) {
        (true, _) => tokens::SWITCH_BORDER_DISABLED,
        (false, true) => tokens::SWITCH_BORDER_HOVER,
        _ => tokens::SWITCH_BORDER,
    };

    let slide_token = match disabled {
        true => tokens::SWITCH_SLIDE_DISABLED,
        false => tokens::SWITCH_SLIDE,
    };

    let (bg_token, border_token, slide_token) = if palette == tokens::ControlPalette::Zone {
        let track = match (disabled, checked) {
            (true, true) => tokens::ZONE_ACCENT_DISABLED,
            (true, false) => tokens::ZONE_SOFT,
            (false, true) => tokens::ZONE_ACCENT,
            (false, false) => tokens::ZONE_BORDER,
        };
        // The Zone track is a single solid shape; a separate border can
        // leave a visible antialias seam even when both colors match.
        let border = track.clone();
        let slide = tokens::ZONE_SURFACE;
        (track, border, slide)
    } else {
        (bg_token, border_token, slide_token)
    };

    let zone = palette == tokens::ControlPalette::Zone;
    let desired_border = UiRect::all(Val::Px(if zone { 0.0 } else { 2.0 }));
    if outline_node.border != desired_border {
        outline_node.border = desired_border;
    }
    let slide_pos = match (zone, checked) {
        (true, true) => Val::Px(18.0),
        (true, false) => Val::Px(2.0),
        (false, true) => Val::Percent(50.0),
        (false, false) => Val::Percent(0.0),
    };

    let cursor = match disabled {
        true => SystemCursorIcon::NotAllowed,
        false => SystemCursorIcon::Pointer,
    };

    if outline_bg.0 != bg_token {
        commands.entity(switch_ent).insert(ThemeBackgroundColor(bg_token));
    }
    if outline_border.0 != border_token {
        commands.entity(switch_ent).insert(ThemeBorderColor(border_token));
    }
    if slide_bg.0 != slide_token {
        commands.entity(slide_ent).insert(ThemeBackgroundColor(slide_token));
    }
    if slide_pos != slide_node.left {
        slide_node.left = slide_pos;
    }
    commands.entity(switch_ent).insert(EntityCursor::System(cursor));
}

/// 开关插件。
pub struct SwitchPlugin;

impl Plugin for SwitchPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        app.add_systems(
            PreUpdate,
            (update_switch_styles, update_switch_styles_remove).in_set(PickingSystems::Last),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::*;

    #[test]
    fn zone_switch_uses_solid_track_and_restores_default_border() {
        let mut app = App::new();
        app.add_plugins(SwitchPlugin);
        let root = app
            .world_mut()
            .spawn((switch((tokens::ControlPalette::Zone,)), Checked))
            .id();
        app.update();
        let slide = app.world().get::<Children>(root).unwrap()[0];
        assert_eq!(app.world().get::<Node>(root).unwrap().border, UiRect::all(Val::Px(0.0)));
        assert_eq!(app.world().get::<Node>(slide).unwrap().left, Val::Px(18.0));
        app.world_mut().entity_mut(root).remove::<Checked>();
        app.update();
        assert_eq!(app.world().get::<Node>(slide).unwrap().left, Val::Px(2.0));
        app.world_mut().entity_mut(root).insert(tokens::ControlPalette::Default);
        app.update();
        assert_eq!(app.world().get::<Node>(root).unwrap().border, UiRect::all(Val::Px(2.0)));
        assert_eq!(app.world().get::<Node>(slide).unwrap().left, Val::Percent(0.0));
    }
}
