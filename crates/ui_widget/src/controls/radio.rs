//! 单选按钮控件
//!
//! 基于 bevy_ui_widgets::RadioButton 的主题化单选按钮。
//! 支持选中/未选中/禁用状态，通过 ThemeToken 驱动颜色切换。
//!
//! # 使用
//!
//! ```rust,ignore
//! // RadioGroup 中的多个单选按钮
//! let group = commands.spawn(RadioGroup::default()).id();
//! commands.spawn((radio("选项 A", RadioProps::default()), RadioButton(group)));
//! commands.spawn((radio("选项 B", RadioProps::default()), RadioButton(group)));
//! ```
//!
//! # 结构
//!
//! ```text
//! RadioFrame                 ← 水平布局容器
//!   ├─ RadioOutline (18×18px) ← 圆形外框
//!   │   └─ RadioDot           ← 选中时显示的实心圆点
//!   └─ Label?                 ← 可选标签文字
//! ```
//!
//! # 事件
//!
//! * `bevy::ui_widgets::ValueChange<bool>` — 被选中时触发
//! * `bevy::ui_widgets::ValueChange<Entity>` — RadioGroup 中选中实体变更时触发
//! * 可通过 `Checked` 预设选中状态
//! * 可通过 `InteractionDisabled` 禁用交互

use bevy::{
    app::{Plugin, PreUpdate},
    ecs::{
        bundle::Bundle,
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
    picking::{PickingSystems, hover::Hovered},
    prelude::Visibility,
    reflect::{Reflect, prelude::ReflectDefault},
    ui::{
        AlignItems, BorderRadius, Checked, Display, FlexDirection, InteractionDisabled, JustifyContent, Node, UiRect,
        Val,
    },
    ui_widgets::RadioButton,
    window::SystemCursorIcon,
};

use bevy_flair::prelude::ClassList;

use crate::{
    constants::size,
    cursor::EntityCursor,
    font_styles::InheritableFont,
    theme::{ThemeBackgroundColor, ThemeBorderColor, ThemeFontColor},
    tokens,
};

/// 单选框外框标记
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct RadioOutline;

/// 单选框选中圆点标记
#[derive(Component, Default, Clone, Reflect)]
#[reflect(Component, Clone, Default)]
struct RadioMark;

/// 创建单选按钮模板。
///
/// # 参数
/// * `overrides` - 额外的 Bundle 组件
/// * `label` - 标签子节点（支持 SpawnableList 异构）
pub fn radio<C: SpawnableList<ChildOf> + Send + Sync + 'static, B: Bundle>(overrides: B, label: C) -> impl Bundle {
    (
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Row,
            justify_content: JustifyContent::Start,
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            ..Default::default()
        },
        RadioButton,
        Name::new("Radio"),
        Hovered::default(),
        EntityCursor::System(SystemCursorIcon::Pointer),
        TabIndex(0),
        ThemeFontColor(tokens::RADIO_TEXT),
        InheritableFont::new(14.0),
        overrides,
        Children::spawn((
            Spawn((
                Node {
                    display: Display::Flex,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    width: size::RADIO_SIZE,
                    height: size::RADIO_SIZE,
                    border: UiRect::all(Val::Px(2.0)),
                    border_radius: BorderRadius::MAX,
                    ..Default::default()
                },
                RadioOutline,
                ClassList::new("radio-outline"),
                ThemeBorderColor(tokens::RADIO_BORDER),
                children![(
                    Node {
                        width: Val::Px(8.),
                        height: Val::Px(8.),
                        border_radius: BorderRadius::MAX,
                        ..Default::default()
                    },
                    RadioMark,
                    ClassList::new("radio-mark"),
                    ThemeBackgroundColor(tokens::RADIO_MARK),
                )],
            )),
            label,
        )),
    )
}

fn update_radio_styles(
    q_radioes: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            &Hovered,
            &ThemeFontColor,
        ),
        (
            With<RadioButton>,
            Or<(Changed<Hovered>, Added<Checked>, Added<InteractionDisabled>)>,
        ),
    >,
    q_children: Query<&Children>,
    mut q_outline: Query<&ThemeBorderColor, With<RadioOutline>>,
    mut q_mark: Query<&ThemeBackgroundColor, With<RadioMark>>,
    mut commands: Commands,
) {
    for (radio_ent, disabled, checked, hovered, font_color) in q_radioes.iter() {
        let Some(outline_ent) = q_children
            .iter_descendants(radio_ent)
            .find(|en| q_outline.contains(*en))
        else {
            continue;
        };
        let Some(mark_ent) = q_children.iter_descendants(radio_ent).find(|en| q_mark.contains(*en)) else {
            continue;
        };
        let outline_border = q_outline.get_mut(outline_ent).unwrap();
        let mark_color = q_mark.get_mut(mark_ent).unwrap();
        set_radio_styles(
            radio_ent,
            outline_ent,
            mark_ent,
            disabled,
            checked,
            hovered.0,
            outline_border,
            mark_color,
            font_color,
            &mut commands,
        );
    }
}

fn update_radio_styles_remove(
    q_radioes: Query<
        (
            Entity,
            Has<InteractionDisabled>,
            Has<Checked>,
            &Hovered,
            &ThemeFontColor,
        ),
        With<RadioButton>,
    >,
    q_children: Query<&Children>,
    mut q_outline: Query<&ThemeBorderColor, With<RadioOutline>>,
    mut q_mark: Query<&ThemeBackgroundColor, With<RadioMark>>,
    mut removed_disabled: RemovedComponents<InteractionDisabled>,
    mut removed_checked: RemovedComponents<Checked>,
    mut commands: Commands,
) {
    removed_disabled.read().chain(removed_checked.read()).for_each(|ent| {
        if let Ok((radio_ent, disabled, checked, hovered, font_color)) = q_radioes.get(ent) {
            let Some(outline_ent) = q_children
                .iter_descendants(radio_ent)
                .find(|en| q_outline.contains(*en))
            else {
                return;
            };
            let Some(mark_ent) = q_children.iter_descendants(radio_ent).find(|en| q_mark.contains(*en)) else {
                return;
            };
            let outline_border = q_outline.get_mut(outline_ent).unwrap();
            let mark_color = q_mark.get_mut(mark_ent).unwrap();
            set_radio_styles(
                radio_ent,
                outline_ent,
                mark_ent,
                disabled,
                checked,
                hovered.0,
                outline_border,
                mark_color,
                font_color,
                &mut commands,
            );
        }
    });
}

fn set_radio_styles(
    radio_ent: Entity,
    outline_ent: Entity,
    mark_ent: Entity,
    disabled: bool,
    checked: bool,
    hovered: bool,
    outline_border: &ThemeBorderColor,
    mark_color: &ThemeBackgroundColor,
    font_color: &ThemeFontColor,
    commands: &mut Commands,
) {
    let outline_border_token = match (disabled, hovered) {
        (true, _) => tokens::RADIO_BORDER_DISABLED,
        (false, true) => tokens::RADIO_BORDER_HOVER,
        _ => tokens::RADIO_BORDER,
    };

    let mark_token = match disabled {
        true => tokens::RADIO_MARK_DISABLED,
        false => tokens::RADIO_MARK,
    };

    let font_color_token = match disabled {
        true => tokens::RADIO_TEXT_DISABLED,
        false => tokens::RADIO_TEXT,
    };

    let cursor_shape = match disabled {
        true => SystemCursorIcon::NotAllowed,
        false => SystemCursorIcon::Pointer,
    };

    if outline_border.0 != outline_border_token {
        commands
            .entity(outline_ent)
            .insert(ThemeBorderColor(outline_border_token));
    }
    if mark_color.0 != mark_token {
        commands.entity(mark_ent).insert(ThemeBackgroundColor(mark_token));
    }
    commands.entity(mark_ent).insert(match checked {
        true => Visibility::Inherited,
        false => Visibility::Hidden,
    });
    if font_color.0 != font_color_token {
        commands.entity(radio_ent).insert(ThemeFontColor(font_color_token));
    }
    commands.entity(radio_ent).insert(EntityCursor::System(cursor_shape));
}

pub struct RadioPlugin;

impl Plugin for RadioPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        app.add_systems(
            PreUpdate,
            (update_radio_styles, update_radio_styles_remove).in_set(PickingSystems::Last),
        );
    }
}
