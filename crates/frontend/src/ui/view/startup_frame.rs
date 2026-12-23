//! Presentation shared by the lifecycle hosts. Input, requests and teardown stay with each host.
use bevy::{ecs::spawn::SpawnWith, prelude::*};
use bevy_resvg::prelude::UiSvg;
use ui_widget::{ThemeTextColor, ThemedText, tokens};

use crate::ui::viewport::{ViewportSize, WidthFont, WidthLayout};

pub(crate) fn column() -> impl Bundle {
    (
        Node {
            width: percent(100),
            max_width: px(624),
            flex_grow: 1.,
            flex_shrink: 0.,
            flex_direction: FlexDirection::Column,
            ..default()
        },
        WidthLayout(|node, viewport| {
            node.padding = if viewport >= ViewportSize::Medium {
                UiRect::axes(px(40), px(28))
            } else {
                UiRect::axes(px(22), px(20))
            };
            node.padding.top = vh(6);
        }),
    )
}

pub(crate) fn brand(name: String, logo: Option<UiSvg>) -> impl Bundle {
    (
        Node {
            min_height: px(32),
            align_items: AlignItems::Center,
            column_gap: px(8),
            flex_shrink: 0.,
            ..default()
        },
        Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
            if let Some(logo) = logo {
                row.spawn((
                    logo,
                    Node {
                        width: px(24),
                        height: px(24),
                        ..default()
                    },
                ));
            }
            row.spawn((
                Text::new(name),
                ThemedText,
                TextFont {
                    font_size: bevy::text::FontSize::Px(15.),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ));
        })),
    )
}

pub(crate) fn heading(text: String) -> impl Bundle {
    (
        title(text),
        WidthLayout(|node, viewport| node.margin.top = px(if viewport >= ViewportSize::Medium { 40 } else { 28 })),
    )
}

pub(crate) fn title(title: String) -> impl Bundle {
    (
        Text::new(title),
        ThemedText,
        Node {
            flex_shrink: 0.,
            ..default()
        },
        TextFont {
            font_size: bevy::text::FontSize::Px(26.),
            weight: bevy::text::FontWeight::SEMIBOLD,
            ..default()
        },
        WidthFont(|font, viewport| {
            font.font_size = bevy::text::FontSize::Px(if viewport >= ViewportSize::Medium { 30. } else { 26. });
        }),
        bevy::text::LineHeight::RelativeToFont(1.2),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

pub(crate) fn status(loader: Option<UiSvg>, label: impl Bundle) -> impl Bundle {
    (
        Node {
            align_items: AlignItems::Center,
            column_gap: px(8),
            margin: UiRect::top(px(16)),
            ..default()
        },
        Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
            if let Some(loader) = loader {
                row.spawn((
                    loader,
                    Node {
                        width: px(16),
                        height: px(16),
                        flex_shrink: 0.,
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                    ui_widget::Spinner,
                    ui_widget::SpinnerSpeed::default(),
                    UiTransform::default(),
                ));
            }
            row.spawn((
                label,
                ThemedText,
                ui_widget::ui_text_font(14.),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));
        })),
    )
}
