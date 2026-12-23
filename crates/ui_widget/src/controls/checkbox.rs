//! 复选框控件
//!
//! 基于 bevy_ui_widgets::Checkbox 的主题化复选框。
//! 支持选中/未选中/禁用状态，通过 ThemeToken 驱动颜色切换。
//!
//! # 使用
//!
//! ```rust,ignore
//! // 带标签的复选框
//! commands.spawn((
//!     checkbox("启用通知", CheckboxProps::default()),
//!     On::<ValueChange<bool>>::run(|ev: Res<ListenerInput<ValueChange<bool>>>| {
//!         info!("checked = {}", ev.value);
//!     }),
//! ));
//! ```
//!
//! # 结构
//!
//! ```text
//! CheckboxFrame              ← 水平布局容器
//!   ├─ Checkbox (18×18px)    ← 勾选框（带圆角边框）
//!   │   └─ CheckboxTick      ← 对勾图标（选中时旋转 45° 显示）
//!   └─ Label?                ← 可选标签文字
//! ```
//!
//! # 事件
//!
//! * `bevy::ui_widgets::ValueChange<bool>` — 状态变更时触发
//! * 可通过 `Checked` 预设选中状态
//! * 可通过 `InteractionDisabled` 禁用交互

use bevy::{
    a11y::AccessibilityNode,
    app::{Plugin, PreUpdate},
    ecs::{
        bundle::Bundle,
        change_detection::Mut,
        children,
        component::Component,
        entity::Entity,
        hierarchy::{ChildOf, Children},
        lifecycle::RemovedComponents,
        name::Name,
        query::{Added, Changed, Has, Or, With},
        reflect::ReflectComponent,
        schedule::IntoScheduleConfigs,
        spawn::{Spawn, SpawnRelated, SpawnableList},
        system::{Commands, Query},
    },
    input_focus::tab_navigation::TabIndex,
    math::Rot2,
    picking::{PickingSystems, hover::Hovered},
    prelude::Visibility,
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{
        AlignItems, BorderRadius, Checked, Display, FlexDirection, InteractionDisabled, JustifyContent, Node,
        PositionType, UiRect, UiTransform, Val,
    },
    ui_widgets::Checkbox,
    window::SystemCursorIcon,
};

use crate::{
    constants::size,
    cursor::EntityCursor,
    font_styles::InheritableFont,
    theme::{ThemeBackgroundColor, ThemeBorderColor, ThemeFontColor},
    tokens,
};

/// 复选框整体容器标记
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct CheckboxFrame;

/// 复选框外框标记
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct CheckboxOutline;

/// 复选框勾选标记
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct CheckboxMark;

/// 调用方从其选择状态派生的半选展示；不改变 `Checked` 或点击产生的 bool 值。
#[derive(Component, Default, Clone, Copy, Reflect)]
#[reflect(Component, Clone, Default)]
pub struct CheckboxIndeterminate;

/// 创建复选框模板。
///
/// # 参数
/// * `overrides` - 额外的 Bundle 组件；传入 `tokens::ControlPalette::Zone` 使用局部配色。
/// * `label` - 标签子节点（支持 SpawnableList 异构）
pub fn checkbox<C: SpawnableList<ChildOf> + Send + Sync + 'static, B: Bundle>(overrides: B, label: C) -> impl Bundle {
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            ..Default::default()
        },
        Checkbox,
        CheckboxFrame,
        Name::new("Checkbox"),
        Hovered::default(),
        EntityCursor::System(SystemCursorIcon::Pointer),
        TabIndex(0),
        ThemeFontColor(tokens::CHECKBOX_TEXT),
        InheritableFont::new(14.0),
        overrides,
        Children::spawn((
            Spawn((
                Node {
                    width: size::CHECKBOX_SIZE,
                    height: size::CHECKBOX_SIZE,
                    border: UiRect::all(Val::Px(2.0)),
                    border_radius: BorderRadius::all(Val::Px(4.0)),
                    ..Default::default()
                },
                CheckboxOutline,
                ThemeBackgroundColor(tokens::CHECKBOX_BG),
                ThemeBorderColor(tokens::CHECKBOX_BORDER),
                children![(
                    // L 形勾选标记（旋转 45°）
                    Node {
                        position_type: PositionType::Absolute,
                        left: Val::Px(4.0),
                        top: Val::Px(0.0),
                        width: Val::Px(6.),
                        height: Val::Px(11.),
                        border: UiRect {
                            bottom: Val::Px(2.0),
                            right: Val::Px(2.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    UiTransform::from_rotation(Rot2::FRAC_PI_4),
                    CheckboxMark,
                    ThemeBorderColor(tokens::CHECKBOX_MARK),
                )],
            )),
            label,
        )),
    )
}

fn update_checkbox_styles(
    q_checkboxes: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            Has<CheckboxIndeterminate>,
            &Hovered,
            &ThemeFontColor,
        ),
        (
            With<CheckboxFrame>,
            Or<(
                Changed<Hovered>,
                Added<Checked>,
                Added<CheckboxIndeterminate>,
                Added<InteractionDisabled>,
                Changed<tokens::ControlPalette>,
            )>,
        ),
    >,
    q_children: Query<&Children>,
    mut q_outline: Query<(&ThemeBackgroundColor, &ThemeBorderColor), With<CheckboxOutline>>,
    mut q_mark: Query<(&ThemeBorderColor, &mut Node, &mut UiTransform, &mut Visibility), With<CheckboxMark>>,
    mut q_accessibility: Query<&mut AccessibilityNode>,
    q_palettes: Query<&tokens::ControlPalette>,
    mut commands: Commands,
) {
    for (checkbox_ent, disabled, checked, indeterminate, hovered, font_color) in q_checkboxes.iter() {
        let Some(outline_ent) = q_children
            .iter_descendants(checkbox_ent)
            .find(|en| q_outline.contains(*en))
        else {
            continue;
        };
        let Some(mark_ent) = q_children
            .iter_descendants(checkbox_ent)
            .find(|en| q_mark.contains(*en))
        else {
            continue;
        };
        let (outline_bg, outline_border) = q_outline.get_mut(outline_ent).unwrap();
        let (mark_color, mark_node, mark_transform, mark_visibility) = q_mark.get_mut(mark_ent).unwrap();
        set_checkbox_mark(indeterminate, checked, mark_node, mark_transform, mark_visibility);
        set_checkbox_accessibility(&mut q_accessibility, checkbox_ent, checked, indeterminate);
        set_checkbox_styles(
            checkbox_ent,
            outline_ent,
            mark_ent,
            disabled,
            checked,
            indeterminate,
            hovered.0,
            outline_bg,
            outline_border,
            mark_color,
            font_color,
            q_palettes.get(checkbox_ent).copied().unwrap_or_default(),
            &mut commands,
        );
    }
}

fn update_checkbox_styles_remove(
    q_checkboxes: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            Has<CheckboxIndeterminate>,
            &Hovered,
            &ThemeFontColor,
        ),
        With<CheckboxFrame>,
    >,
    q_children: Query<&Children>,
    mut q_outline: Query<(&ThemeBackgroundColor, &ThemeBorderColor), With<CheckboxOutline>>,
    mut q_mark: Query<(&ThemeBorderColor, &mut Node, &mut UiTransform, &mut Visibility), With<CheckboxMark>>,
    mut q_accessibility: Query<&mut AccessibilityNode>,
    mut removed_disabled: RemovedComponents<InteractionDisabled>,
    mut removed_checked: RemovedComponents<Checked>,
    mut removed_indeterminate: RemovedComponents<CheckboxIndeterminate>,
    q_palettes: Query<&tokens::ControlPalette>,
    mut commands: Commands,
) {
    removed_disabled
        .read()
        .chain(removed_checked.read())
        .chain(removed_indeterminate.read())
        .for_each(|ent| {
            if let Ok((checkbox_ent, disabled, checked, indeterminate, hovered, font_color)) = q_checkboxes.get(ent) {
                let Some(outline_ent) = q_children
                    .iter_descendants(checkbox_ent)
                    .find(|en| q_outline.contains(*en))
                else {
                    return;
                };
                let Some(mark_ent) = q_children
                    .iter_descendants(checkbox_ent)
                    .find(|en| q_mark.contains(*en))
                else {
                    return;
                };
                let (outline_bg, outline_border) = q_outline.get_mut(outline_ent).unwrap();
                let (mark_color, mark_node, mark_transform, mark_visibility) = q_mark.get_mut(mark_ent).unwrap();
                set_checkbox_mark(indeterminate, checked, mark_node, mark_transform, mark_visibility);
                set_checkbox_accessibility(&mut q_accessibility, checkbox_ent, checked, indeterminate);
                set_checkbox_styles(
                    checkbox_ent,
                    outline_ent,
                    mark_ent,
                    disabled,
                    checked,
                    indeterminate,
                    hovered.0,
                    outline_bg,
                    outline_border,
                    mark_color,
                    font_color,
                    q_palettes.get(checkbox_ent).copied().unwrap_or_default(),
                    &mut commands,
                );
            }
        });
}

fn set_checkbox_styles(
    checkbox_ent: Entity,
    outline_ent: Entity,
    mark_ent: Entity,
    disabled: bool,
    checked: bool,
    indeterminate: bool,
    hovered: bool,
    outline_bg: &ThemeBackgroundColor,
    outline_border: &ThemeBorderColor,
    mark_color: &ThemeBorderColor,
    font_color: &ThemeFontColor,
    palette: tokens::ControlPalette,
    commands: &mut Commands,
) {
    let outline_border_token = match (disabled, hovered) {
        (true, _) => tokens::CHECKBOX_BORDER_DISABLED,
        (false, true) => tokens::CHECKBOX_BORDER_HOVER,
        _ => tokens::CHECKBOX_BORDER,
    };

    let outline_bg_token = match (disabled, checked || indeterminate) {
        (true, true) => tokens::CHECKBOX_BG_CHECKED_DISABLED,
        (true, false) => tokens::CHECKBOX_BG_DISABLED,
        (false, true) => tokens::CHECKBOX_BG_CHECKED,
        (false, false) => tokens::CHECKBOX_BG,
    };

    let mark_token = match disabled {
        true => tokens::CHECKBOX_MARK_DISABLED,
        false => tokens::CHECKBOX_MARK,
    };

    let font_color_token = match disabled {
        true => tokens::CHECKBOX_TEXT_DISABLED,
        false => tokens::CHECKBOX_TEXT,
    };

    let outline_border_token = palette.map(outline_border_token);
    let outline_bg_token = palette.map(outline_bg_token);
    let mark_token = palette.map(mark_token);
    let font_color_token = palette.map(font_color_token);

    let cursor_shape = match disabled {
        true => SystemCursorIcon::NotAllowed,
        false => SystemCursorIcon::Pointer,
    };

    if outline_bg.0 != outline_bg_token {
        commands
            .entity(outline_ent)
            .insert(ThemeBackgroundColor(outline_bg_token));
    }
    if outline_border.0 != outline_border_token {
        commands
            .entity(outline_ent)
            .insert(ThemeBorderColor(outline_border_token));
    }
    if mark_color.0 != mark_token {
        commands.entity(mark_ent).insert(ThemeBorderColor(mark_token));
    }
    if font_color.0 != font_color_token {
        commands.entity(checkbox_ent).insert(ThemeFontColor(font_color_token));
    }
    commands.entity(checkbox_ent).insert(EntityCursor::System(cursor_shape));
}

fn set_checkbox_mark(
    indeterminate: bool,
    checked: bool,
    mut node: Mut<Node>,
    mut transform: Mut<UiTransform>,
    mut visibility: Mut<Visibility>,
) {
    let (left, top, width, height, border, rotation) = if indeterminate {
        (
            Val::Px(3.0),
            Val::Px(6.0),
            Val::Px(8.0),
            Val::Px(0.0),
            UiRect {
                bottom: Val::Px(2.0),
                ..Default::default()
            },
            Rot2::IDENTITY,
        )
    } else {
        (
            Val::Px(4.0),
            Val::Px(0.0),
            Val::Px(6.0),
            Val::Px(11.0),
            UiRect {
                bottom: Val::Px(2.0),
                right: Val::Px(2.0),
                ..Default::default()
            },
            Rot2::FRAC_PI_4,
        )
    };
    if (node.left, node.top, node.width, node.height, node.border) != (left, top, width, height, border) {
        node.left = left;
        node.top = top;
        node.width = width;
        node.height = height;
        node.border = border;
    }
    if transform.rotation != rotation {
        transform.rotation = rotation;
    }
    let next = if checked || indeterminate {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    if *visibility != next {
        *visibility = next;
    }
}

fn set_checkbox_accessibility(
    query: &mut Query<&mut AccessibilityNode>,
    entity: Entity,
    checked: bool,
    indeterminate: bool,
) {
    let Ok(mut node) = query.get_mut(entity) else { return };
    let value = if indeterminate {
        accesskit::Toggled::Mixed
    } else if checked {
        accesskit::Toggled::True
    } else {
        accesskit::Toggled::False
    };
    if node.toggled() != Some(value) {
        node.set_toggled(value);
    }
}

pub struct CheckboxPlugin;

impl Plugin for CheckboxPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        app.add_systems(
            PreUpdate,
            (update_checkbox_styles, update_checkbox_styles_remove).in_set(PickingSystems::Last),
        );
    }
}
