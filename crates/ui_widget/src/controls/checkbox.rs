//! 原生复选框。调用方按业务状态设置 Checked 和 CheckboxIndeterminate，
//! 这里同步勾选标记、无障碍状态和主题。普通开关使用独立的 Flair 样式。

use bevy::{
    a11y::AccessibilityNode,
    app::{Plugin, PostUpdate},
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
    picking::{Pickable, hover::Hovered},
    prelude::Visibility,
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{
        AlignItems, BorderRadius, Checked, Display, FlexDirection, InteractionDisabled, JustifyContent, Node, UiRect,
        UiTransform, Val,
    },
    ui_widgets::Checkbox,
};

use crate::{
    constants::size,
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
/// * `overrides` - 额外的 Bundle 组件。
/// * `label` - 标签子节点（支持 SpawnableList 异构）
pub fn checkbox<C: SpawnableList<ChildOf> + Send + Sync + 'static, B: Bundle>(overrides: B, label: C) -> impl Bundle {
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Center,
            column_gap: Val::Px(8.0),
            ..Default::default()
        },
        Checkbox,
        CheckboxFrame,
        Name::new("Checkbox"),
        Hovered::default(),
        TabIndex(0),
        ThemeFontColor(tokens::TEXT_PRIMARY),
        InheritableFont::new(14.0),
        overrides,
        Children::spawn((
            Spawn((
                Node {
                    flex_shrink: 0.0,
                    width: size::CHECKBOX_SIZE,
                    height: size::CHECKBOX_SIZE,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    border: UiRect::all(Val::Px(1.0)),
                    border_radius: BorderRadius::all(Val::Px(4.0)),
                    ..Default::default()
                },
                CheckboxOutline,
                Pickable::IGNORE,
                ThemeBackgroundColor(tokens::WINDOW_BG),
                ThemeBorderColor(tokens::TEXT_MUTED),
                children![(
                    CheckboxMark,
                    Pickable::IGNORE,
                    Visibility::Hidden,
                    Node::default(),
                    ThemeBorderColor(tokens::TEXT_ON_ACCENT),
                )],
            )),
            label,
        )),
    )
}

// Insertions and removals read the same final state. Only the frame's direct
// indicator belongs to this checkbox; the caller's label may have its own UI.
fn update_checkbox_styles(
    changed: Query<
        Entity,
        (
            With<CheckboxFrame>,
            Or<(
                Changed<Hovered>,
                Added<Checked>,
                Added<CheckboxIndeterminate>,
                Added<InteractionDisabled>,
            )>,
        ),
    >,
    mut removed_disabled: RemovedComponents<InteractionDisabled>,
    mut removed_checked: RemovedComponents<Checked>,
    mut removed_indeterminate: RemovedComponents<CheckboxIndeterminate>,
    frames: Query<
        (
            &Children,
            Has<InteractionDisabled>,
            Has<Checked>,
            Has<CheckboxIndeterminate>,
            &Hovered,
            &ThemeFontColor,
        ),
        With<CheckboxFrame>,
    >,
    outlines: Query<(&Children, &ThemeBackgroundColor, &ThemeBorderColor), With<CheckboxOutline>>,
    mut marks: Query<(&mut Node, &mut UiTransform, &mut Visibility), With<CheckboxMark>>,
    mut accessibility: Query<&mut AccessibilityNode>,
    mut commands: Commands,
) {
    for root in changed
        .iter()
        .chain(removed_disabled.read())
        .chain(removed_checked.read())
        .chain(removed_indeterminate.read())
    {
        let Ok((children, disabled, checked, mixed, hover, text)) = frames.get(root) else {
            continue;
        };
        let Some((outline, (parts, bg, border))) = children
            .iter()
            .copied()
            .find_map(|e| outlines.get(e).ok().map(|v| (e, v)))
        else {
            continue;
        };
        let [mark] = &parts[..] else { continue };
        let Ok((node, transform, visibility)) = marks.get_mut(*mark) else {
            continue;
        };
        set_checkbox_mark(mixed, checked, node, transform, visibility);
        set_checkbox_accessibility(&mut accessibility, root, checked, mixed);

        use tokens::*;
        let (surface, stroke, fill, label) = if disabled {
            (
                BUTTON_DISABLED_BG,
                BUTTON_DISABLED_TEXT,
                BUTTON_DISABLED_TEXT,
                BUTTON_DISABLED_TEXT,
            )
        } else {
            (WINDOW_BG, TEXT_MUTED, ACCENT, TEXT_PRIMARY)
        };
        let selected = checked || mixed;
        let outline_bg = if selected { fill.clone() } else { surface };
        let outline_border = if selected || (hover.0 && !disabled) {
            fill
        } else {
            stroke
        };
        if bg.0 != outline_bg {
            commands.entity(outline).insert(ThemeBackgroundColor(outline_bg));
        }
        if border.0 != outline_border {
            commands.entity(outline).insert(ThemeBorderColor(outline_border));
        }
        if text.0 != label {
            commands.entity(root).insert(ThemeFontColor(label));
        }
    }
}

fn set_checkbox_mark(
    indeterminate: bool,
    checked: bool,
    mut node: Mut<Node>,
    mut transform: Mut<UiTransform>,
    mut visibility: Mut<Visibility>,
) {
    // Centre the glyph in the frame independently of the outline thickness.
    // The rotated L has more ink below its centre than above it.
    let (width, height, border, rotation, offset_y) = if indeterminate {
        (
            Val::Px(8.0),
            Val::ZERO,
            UiRect::bottom(Val::Px(2.0)),
            Rot2::IDENTITY,
            Val::ZERO,
        )
    } else {
        (
            Val::Px(6.0),
            Val::Px(11.0),
            UiRect {
                bottom: Val::Px(2.0),
                right: Val::Px(2.0),
                ..Default::default()
            },
            Rot2::FRAC_PI_4,
            Val::Px(-1.5),
        )
    };
    if (node.width, node.height, node.border) != (width, height, border) {
        node.width = width;
        node.height = height;
        node.border = border;
    }
    if transform.rotation != rotation || transform.translation.y != offset_y {
        transform.rotation = rotation;
        transform.translation.y = offset_y;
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
        // Read the final state of controls created or updated by page systems this frame.
        app.add_systems(
            PostUpdate,
            update_checkbox_styles
                .before(bevy::ui::UiSystems::Prepare)
                .before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
        );
    }
}
