//! Shared label, description, and control layout for ordinary preferences.

mod saved;
pub(crate) use saved::{
    apply_select_snapshot, apply_switch_snapshot, save_select_on_change, save_select_with_result,
    save_switch_on_change, save_switch_with_result,
};

use bevy::{
    ecs::spawn::{Spawn, SpawnableList, WithOneRelated},
    prelude::*,
};
use bevy_flair::prelude::ClassList;
use ui_widget::{ThemeBorderColor, ThemeTextColor, tokens};

/// 设置行（右侧为真实 Select 下拉控件）
pub(crate) fn settings_row_with_real_select<B: Bundle>(
    label: impl Into<String>,
    desc: impl Into<String>,
    props: ui_widget::SelectProps,
    overrides: B,
    is_last: bool,
) -> impl Bundle {
    settings_row(label, desc, ui_widget::select(props, overrides), is_last)
}

/// 设置行（右侧为 Switch 开关控件）
pub(crate) fn settings_row_with_switch<B: Bundle>(
    label: impl Into<String>,
    desc: impl Into<String>,
    overrides: B,
    is_last: bool,
) -> impl Bundle {
    let label = label.into();
    let switch = ui_widget::design_system::switch_control(label.clone(), overrides);
    settings_row(label, desc, switch, is_last)
}

pub(crate) fn settings_row_with_initial_switch(
    label: String,
    description: String,
    checked: bool,
    overrides: impl Bundle,
) -> impl Bundle {
    let description = settings_row_description(description);
    let control_label = label.clone();
    settings_row_slots(
        settings_row_copy(settings_row_title(label), description),
        SpawnWith(move |row: &mut ChildSpawner| {
            let mut switch = row.spawn(ui_widget::design_system::switch_control(control_label, overrides));
            if checked {
                switch.insert(bevy::ui::Checked);
            }
        }),
        false,
    )
}

/// 同行偏好设置共用标签、说明和行分隔；控件继续拥有值与交互状态。
pub(crate) fn settings_row(
    label: impl Into<String>,
    desc: impl Into<String>,
    control: impl Bundle,
    is_last: bool,
) -> impl Bundle {
    settings_row_with_copy(
        settings_row_copy(settings_row_title(label), settings_row_description(desc)),
        control,
        is_last,
    )
}

pub(crate) fn settings_row_with_copy(copy: impl Bundle, control: impl Bundle, is_last: bool) -> impl Bundle {
    settings_row_slots(copy, Spawn(control), is_last)
}

/// 挂载需要后续回填的控件，调用方保留它的实体，不必从行结构反查。
pub(crate) fn mount_settings_row(
    world: &mut World,
    parent: Entity,
    label: String,
    description: impl Into<String>,
    control: impl Bundle,
) -> Entity {
    mount_settings_row_with_copy(
        world,
        parent,
        settings_row_copy(settings_row_title(label), settings_row_description(description)),
        control,
    )
}

pub(crate) fn mount_settings_row_with_copy(
    world: &mut World,
    parent: Entity,
    copy: impl Bundle,
    control: impl Bundle,
) -> Entity {
    let control = world.spawn(control).id();
    world.spawn((
        ChildOf(parent),
        settings_row_slots(copy, WithOneRelated(control), false),
    ));
    control
}

fn settings_row_slots(
    copy: impl Bundle,
    control: impl SpawnableList<ChildOf> + Send + Sync + 'static,
    is_last: bool,
) -> impl Bundle {
    (
        ClassList::new("ly-setting-row"),
        Node {
            align_items: AlignItems::Center,
            column_gap: Val::Px(16.0),
            min_height: Val::Px(60.0),
            padding: UiRect::vertical(Val::Px(10.0)),
            border: UiRect::bottom(Val::Px(if is_last { 0.0 } else { 1.0 })),
            flex_shrink: 0.0,
            ..default()
        },
        ThemeBorderColor(tokens::BORDER),
        children![
            copy,
            (
                ClassList::new("ly-setting-control"),
                Node {
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::FlexEnd,
                    flex_shrink: 0.0,
                    max_width: Val::Percent(56.0),
                    ..default()
                },
                Children::spawn(control),
            ),
        ],
    )
}

pub(crate) fn settings_row_copy(title: impl Bundle, description: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(3.0),
            flex_grow: 1.0,
            flex_shrink: 1.0,
            min_width: Val::ZERO,
            ..default()
        },
        children![title, description],
    )
}

pub(crate) fn settings_row_title(title: impl Into<String>) -> impl Bundle {
    (
        Text::new(title.into()),
        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
        bevy::text::LineHeight::Px(20.0),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

pub(crate) fn settings_row_description(desc: impl Into<String>) -> impl Bundle {
    let desc = desc.into();
    (
        ClassList::new("ly-setting-description"),
        Node {
            display: if desc.is_empty() { Display::None } else { Display::Flex },
            ..default()
        },
        Text::new(desc),
        ui_widget::ui_text_font(13.0),
        bevy::text::LineHeight::RelativeToFont(1.5),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}
