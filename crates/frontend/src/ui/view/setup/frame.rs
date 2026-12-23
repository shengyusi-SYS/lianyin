use bevy::prelude::*;
use ui_widget::{ThemeBackgroundColor, ThemeFontColor, ThemeTextColor, ThemedText, tokens};

use crate::{
    i18n::I18n,
    plugin::safe_area::ToastAnchor,
    plugin::svg_icon::ResSvgIcons,
    ui::viewport::{ViewportSize, ViewportWidthLayout, WidthFont, WidthLayout},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::view) enum SetupStep {
    Identity,
    Music,
    Devices,
}

impl SetupStep {
    const ORDER: [Self; 3] = [Self::Identity, Self::Music, Self::Devices];

    fn title(self) -> &'static str {
        match self {
            Self::Identity => "setup-identity-title",
            Self::Music => "post-guide-local-music-title",
            Self::Devices => "post-guide-devices-title",
        }
    }
}

pub(in crate::ui::view) struct SetupFrame {
    pub root: Entity,
    pub actions: Entity,
    pub page: Entity,
}

pub(in crate::ui::view) fn footer(justify_content: JustifyContent) -> impl Bundle {
    (
        ToastAnchor::SetupFooter,
        Node {
            flex_shrink: 0.0,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            justify_content,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            ..default()
        },
        WidthLayout(|node, viewport| {
            node.padding.top = Val::Px(if viewport >= ViewportSize::Medium { 8.0 } else { 4.0 });
        }),
    )
}

pub(in crate::ui::view) fn spawn(world: &mut World, parent: Entity, i18n: &I18n, step: SetupStep) -> SetupFrame {
    let icons = &world.resource::<ResSvgIcons>().icons;
    let logo = icons.lianyin_icon();
    let check = icons.check();
    let root = world
        .spawn((
            ChildOf(parent),
            crate::ui::layout::OrdinarySkinScope,
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                min_height: Val::Px(0.0),
                justify_content: JustifyContent::Center,
                overflow: Overflow::hidden(),
                ..default()
            },
            ThemeBackgroundColor(tokens::WINDOW_BG),
            ThemeFontColor(tokens::TEXT_PRIMARY),
        ))
        .id();
    let frame = world
        .spawn((
            ChildOf(root),
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                min_height: Val::Px(0.0),
                flex_direction: FlexDirection::Column,
                ..default()
            },
            WidthLayout(|node, viewport| {
                let wide = viewport >= ViewportSize::Medium;
                node.max_width = Val::Px(if wide { 888.0 } else { 570.0 });
                node.row_gap = Val::Px(if wide { 40.0 } else { 20.0 });
                node.padding = if wide {
                    UiRect {
                        top: Val::Vh(6.0),
                        ..UiRect::all(Val::Px(32.0))
                    }
                } else {
                    UiRect {
                        top: Val::Px(18.0),
                        bottom: Val::Px(24.0),
                        ..UiRect::horizontal(Val::Px(20.0))
                    }
                };
            }),
        ))
        .id();
    let header = world
        .spawn((
            ChildOf(frame),
            Node {
                flex_shrink: 0.0,
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                ..default()
            },
            children![crate::ui::view::startup_frame::brand(
                i18n.t("startup-app-name"),
                Some(logo)
            )],
        ))
        .id();
    let actions = world
        .spawn((
            ChildOf(header),
            Node {
                justify_content: JustifyContent::FlexEnd,
                align_items: AlignItems::Center,
                row_gap: Val::Px(4.0),
                column_gap: Val::Px(4.0),
                min_width: Val::Px(0.0),
                ..default()
            },
        ))
        .id();
    let columns = world
        .spawn((
            ChildOf(frame),
            (
                Node {
                    min_height: Val::Px(0.0),
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(16.0),
                    column_gap: Val::Px(16.0),
                    ..default()
                },
                ViewportWidthLayout(|node, width, viewport| {
                    let wide = viewport >= ViewportSize::Medium;
                    node.flex_direction = if wide {
                        FlexDirection::Row
                    } else {
                        FlexDirection::Column
                    };
                    node.row_gap = Val::Px(20.0);
                    node.column_gap = Val::Px((width * 0.05).clamp(32.0, 64.0));
                }),
            ),
        ))
        .id();
    spawn_progress(world, columns, i18n, step, check);

    let page = world
        .spawn((
            ChildOf(columns),
            Node {
                min_height: Val::Px(0.0),
                min_width: Val::Px(0.0),
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(20.0),
                ..default()
            },
            WidthLayout(|node, viewport| {
                node.row_gap = Val::Px(if viewport >= ViewportSize::Medium { 24.0 } else { 20.0 });
            }),
            Name::new("setup_workflow_page"),
        ))
        .id();
    let mut heading = world.spawn((
        ChildOf(page),
        Node {
            flex_shrink: 0.,
            flex_direction: FlexDirection::Column,
            row_gap: px(8.),
            ..default()
        },
    ));
    heading.with_child(crate::ui::view::startup_frame::title(i18n.t(step.title())));
    if step == SetupStep::Identity {
        heading.with_child((
            Text::new(i18n.t("setup-identity-desc")),
            ThemedText,
            ui_widget::ui_text_font(15.),
            ThemeTextColor(tokens::TEXT_SECONDARY),
        ));
    }
    SetupFrame { root, actions, page }
}

fn spawn_progress(world: &mut World, parent: Entity, i18n: &I18n, step: SetupStep, check: bevy_resvg::prelude::UiSvg) {
    let progress = world
        .spawn((
            ChildOf(parent),
            Node {
                flex_shrink: 0.0,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(8.0),
                ..default()
            },
            WidthLayout(|node, viewport| {
                node.width = if viewport >= ViewportSize::Medium {
                    Val::Px(176.0)
                } else {
                    Val::Auto
                };
            }),
        ))
        .id();
    let position = step as usize;
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("step", position as i64 + 1);
    let label = world
        .spawn((
            ChildOf(progress),
            Node {
                align_items: AlignItems::Baseline,
                justify_content: JustifyContent::SpaceBetween,
                column_gap: Val::Px(8.0),
                ..default()
            },
        ))
        .id();
    world.spawn((
        ChildOf(label),
        Text::new(i18n.t("setup-workflow-label")),
        ThemedText,
        ThemeTextColor(tokens::TEXT_MUTED),
        TextFont {
            weight: bevy::text::FontWeight::MEDIUM,
            ..default()
        },
        WidthFont(|font, viewport| {
            font.font_size = bevy::text::FontSize::Px(if viewport >= ViewportSize::Medium { 13.0 } else { 12.0 });
        }),
    ));
    world.spawn((
        ChildOf(label),
        Text::new(i18n.t_args("setup-progress", &args)),
        ThemedText,
        ThemeTextColor(tokens::TEXT_MUTED),
        TextFont {
            font_size: bevy::text::FontSize::Px(12.0),
            ..default()
        },
        WidthLayout(|node, viewport| {
            node.display = if viewport >= ViewportSize::Medium {
                Display::None
            } else {
                Display::Flex
            };
        }),
    ));

    let steps = world
        .spawn((
            ChildOf(progress),
            Node {
                row_gap: Val::Px(4.0),
                column_gap: Val::Px(4.0),
                ..default()
            },
            WidthLayout(|node, viewport| {
                node.flex_direction = if viewport >= ViewportSize::Medium {
                    FlexDirection::Column
                } else {
                    FlexDirection::Row
                };
            }),
        ))
        .id();
    for (index, entry) in SetupStep::ORDER.into_iter().enumerate() {
        let current = step == entry;
        let complete = index < position;
        let track_color = if current {
            tokens::ACCENT
        } else if complete {
            tokens::ACCENT_DIM
        } else {
            tokens::SURFACE_SOFT
        };
        let row = world
            .spawn((
                ChildOf(steps),
                Node {
                    align_items: AlignItems::Center,
                    min_width: Val::Px(0.0),
                    column_gap: Val::Px(8.0),
                    ..default()
                },
                WidthLayout(|node, viewport| {
                    let wide = viewport >= ViewportSize::Medium;
                    node.min_height = Val::Px(if wide { 36.0 } else { 4.0 });
                    node.flex_grow = if wide { 0.0 } else { 1.0 };
                    node.flex_basis = if wide { Val::Auto } else { Val::Px(0.0) };
                    node.padding = if wide {
                        UiRect::axes(Val::Px(8.0), Val::Px(6.0))
                    } else {
                        UiRect::ZERO
                    };
                    node.border_radius = BorderRadius::all(Val::Px(if wide { 8.0 } else { 999.0 }));
                }),
                ThemeBackgroundColor(if current {
                    tokens::ACCENT_DIM
                } else {
                    tokens::TRANSPARENT
                }),
            ))
            .id();
        world.spawn((
            ChildOf(row),
            Node {
                width: Val::Percent(100.0),
                height: Val::Px(4.0),
                border_radius: BorderRadius::all(Val::Px(999.0)),
                ..default()
            },
            ThemeBackgroundColor(track_color),
            WidthLayout(|node, viewport| {
                node.display = if viewport >= ViewportSize::Medium {
                    Display::None
                } else {
                    Display::Flex
                };
            }),
        ));
        let mark = world
            .spawn((
                ChildOf(row),
                Node {
                    width: Val::Px(22.0),
                    height: Val::Px(22.0),
                    flex_shrink: 0.0,
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(Val::Px(11.0)),
                    ..default()
                },
                ThemeBackgroundColor(if current { tokens::ACCENT } else { tokens::TRANSPARENT }),
                WidthLayout(desktop_only),
            ))
            .id();
        if complete {
            world.spawn((
                ChildOf(mark),
                check.clone(),
                ThemeTextColor(tokens::ACCENT),
                Node {
                    width: Val::Px(13.0),
                    height: Val::Px(13.0),
                    ..default()
                },
            ));
        } else {
            world.spawn((
                ChildOf(mark),
                Text::new((index + 1).to_string()),
                bevy_flair::prelude::ClassList::new(if current {
                    "ordinary-setup-active-step-number"
                } else {
                    ""
                }),
                ThemeTextColor(if current {
                    tokens::TEXT_ON_ACCENT
                } else {
                    tokens::TEXT_MUTED
                }),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    ..default()
                },
            ));
        }
        world.spawn((
            ChildOf(row),
            Text::new(i18n.t(match entry {
                SetupStep::Identity | SetupStep::Music => entry.title(),
                SetupStep::Devices => "setup-step-devices",
            })),
            ThemeTextColor(if current {
                tokens::TEXT_PRIMARY
            } else {
                tokens::TEXT_MUTED
            }),
            Node {
                min_width: Val::ZERO,
                flex_grow: 1.0,
                flex_basis: Val::ZERO,
                ..default()
            },
            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                weight: if current {
                    bevy::text::FontWeight::SEMIBOLD
                } else {
                    bevy::text::FontWeight::NORMAL
                },
                ..default()
            },
            WidthLayout(desktop_only),
        ));
    }
}

fn desktop_only(node: &mut Node, viewport: ViewportSize) {
    node.display = if viewport >= ViewportSize::Medium {
        Display::Flex
    } else {
        Display::None
    };
}
