//! Shared library/review window geometry. Business owners supply the three regions.

use bevy::prelude::*;
use ui_widget::{ThemeBorderColor, ThemeTextColor, design_system::DialogShell, tokens};

use crate::{
    plugin::svg_icon::SvgIconsArc,
    ui::{
        popup,
        viewport::{ViewportSize, WidthFont},
    },
};

pub(super) fn window(commands: &mut Commands, layer: Entity, class: &'static str) -> (Entity, DialogShell) {
    let (overlay, panel, slots) = ui_widget::spawn_dialog_slots(commands, layer, 600.0);
    commands.queue(move |world: &mut World| {
        popup::dialog_slot(world, panel, class).insert(Name::new("catalog_dialog_panel"));
    });
    commands.entity(slots.header).insert(Name::new("catalog_dialog_header"));
    commands.entity(slots.body).insert(Name::new("catalog_dialog_body"));
    commands.entity(slots.footer).insert(Name::new("catalog_dialog_footer"));
    (overlay, slots)
}

pub(super) fn text(value: String, size: f32, color: ui_widget::ThemeToken) -> impl Bundle {
    (
        Text::new(value),
        TextFont {
            font_size: bevy::text::FontSize::Px(size),
            weight: if size == 18.0 || size == 22.0 {
                FontWeight::SEMIBOLD
            } else if size == 24.0 {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            },
            ..default()
        },
        bevy::app::PropagateOver::<TextFont>::default(),
        ThemeTextColor(color),
    )
}

pub(super) fn header(
    parent: &mut ChildSpawner,
    title: String,
    subtitle: String,
    cover: Option<String>,
    icons: SvgIconsArc,
    close: String,
) {
    if let Some(cover) = cover {
        parent.spawn(super::super::lib_item::library_cover_bundle(
            icons.clone(),
            cover,
            None,
            42.0,
        ));
    }
    parent.spawn(ui_widget::dialog_heading_copy(
        title,
        (!subtitle.is_empty()).then_some(subtitle),
    ));
    parent.spawn(ui_widget::design_system::dialog_close_button(close, icons.x()));
}

pub(super) fn stat_row(parent: &mut ChildSpawner, values: [(String, String); 4], ended: bool) {
    parent
        .spawn((
            Node {
                display: Display::Flex,
                column_gap: Val::Px(10.0),
                padding: UiRect {
                    top: Val::Px(20.0),
                    bottom: Val::Px(if ended { 26.0 } else { 20.0 }),
                    ..default()
                },
                border: if ended {
                    UiRect::top(Val::Px(1.0))
                } else {
                    UiRect::bottom(Val::Px(1.0))
                },
                flex_shrink: 0.0,
                ..default()
            },
            ThemeBorderColor(tokens::BORDER),
        ))
        .with_children(|row| {
            for (value, label) in values {
                row.spawn(Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    min_width: Val::Px(0.0),
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    ..default()
                })
                .with_children(|tile| {
                    tile.spawn((
                        text(value, 24.0, tokens::TEXT_PRIMARY),
                        WidthFont(|font, width| {
                            font.font_size =
                                bevy::text::FontSize::Px(if width < ViewportSize::Medium { 22.0 } else { 24.0 });
                        }),
                    ));
                    tile.spawn(text(label, 10.0, tokens::TEXT_SECONDARY));
                });
            }
        });
}
