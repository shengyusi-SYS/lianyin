use bevy::{ecs::system::SystemParam, prelude::*, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, ThemeToken, tokens};

use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};

use super::{Choice, Mode, ThemeId, ThemeOption, select_theme_option, theme_for, toggle_custom_editor};

const SWATCHES: [(Option<[u8; 3]>, &str); 8] = [
    (None, "settings-theme-accent-default"),
    (Some([40, 117, 214]), "settings-theme-accent-blue"),
    (Some([121, 87, 179]), "settings-theme-accent-purple"),
    (Some([196, 72, 117]), "settings-theme-accent-rose"),
    (Some([204, 75, 73]), "settings-theme-accent-red"),
    (Some([215, 119, 54]), "settings-theme-accent-orange"),
    (Some([216, 160, 38]), "settings-theme-accent-amber"),
    (Some([72, 134, 62]), "settings-theme-accent-green"),
];

#[derive(Component)]
struct PreviewPaint(ThemeId, ThemeToken);

#[derive(Component)]
struct PreviewBorder(ThemeId);

#[derive(Component)]
struct Selection(ThemeOption);

#[derive(Component)]
struct CustomSwatch;
#[derive(Component)]
struct CustomLabel(String);

fn custom_accent(choice: Choice) -> Option<[u8; 3]> {
    choice
        .accent
        .filter(|value| !SWATCHES.iter().any(|(preset, _)| *preset == Some(*value)))
}

fn accent_label(color: Option<[u8; 3]>, unset: &str) -> String {
    color.map_or_else(|| unset.to_owned(), |[r, g, b]| format!("#{r:02X}{g:02X}{b:02X}"))
}

#[derive(SystemParam)]
pub(super) struct PreviewUpdates<'w, 's> {
    paint: Query<'w, 's, (&'static PreviewPaint, &'static mut BackgroundColor), Without<CustomSwatch>>,
    borders: Query<'w, 's, (&'static PreviewBorder, &'static mut BorderColor)>,
    checks: Query<'w, 's, (&'static Selection, &'static mut Visibility), Without<CustomSwatch>>,
    swatches: Query<'w, 's, (&'static mut BackgroundColor, &'static mut Visibility), With<CustomSwatch>>,
    labels: Query<'w, 's, (&'static CustomLabel, &'static mut Text)>,
    choices: Query<'w, 's, (&'static ThemeOption, &'static mut ClassList)>,
}

impl PreviewUpdates<'_, '_> {
    pub(super) fn apply(&mut self, choice: Choice) {
        let light = theme_for(ThemeId::LightFlat, choice.accent);
        let dark = theme_for(ThemeId::DarkFlat, choice.accent);
        for (paint, mut background) in &mut self.paint {
            let palette = if paint.0 == ThemeId::DarkFlat { &dark } else { &light };
            background.set_if_neq(BackgroundColor(palette.color(&paint.1)));
        }
        for (border, mut color) in &mut self.borders {
            let palette = if border.0 == ThemeId::DarkFlat { &dark } else { &light };
            color.set_if_neq(BorderColor::all(palette.color(&tokens::BORDER)));
        }
        for (mark, mut visibility) in &mut self.checks {
            visibility.set_if_neq(if mark.0.selected(choice) {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
        let custom = custom_accent(choice);
        for (mut color, mut visibility) in &mut self.swatches {
            if let Some([r, g, b]) = custom {
                color.set_if_neq(BackgroundColor(Color::srgb_u8(r, g, b)));
                visibility.set_if_neq(Visibility::Inherited);
            } else {
                visibility.set_if_neq(Visibility::Hidden);
            }
        }
        for (label, mut text) in &mut self.labels {
            let next = accent_label(custom, &label.0);
            if text.0 != next {
                text.0 = next;
            }
        }
        for (option, mut classes) in &mut self.choices {
            let selected = option.selected(choice);
            if selected && !classes.contains("selected") {
                classes.add("selected");
            } else if !selected && classes.contains("selected") {
                classes.remove("selected");
            }
        }
    }
}

fn theme_button(class: &'static str, selected: bool) -> impl Bundle {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add(class);
    if selected {
        classes.add("selected");
    }
    (button, hovered, tab, classes)
}

pub(super) fn modes(i18n: I18n, icons: &SvgIconsArc, active: Choice) -> impl Bundle + use<> {
    let icons = icons.clone();
    (
        Node {
            width: Val::Percent(100.0),
            column_gap: Val::Px(10.0),
            ..default()
        },
        crate::ui::viewport::WidthLayout(|node, viewport| {
            node.column_gap = Val::Px(if viewport < crate::ui::viewport::ViewportSize::Medium {
                6.0
            } else {
                10.0
            });
        }),
        Children::spawn(SpawnWith(move |modes: &mut ChildSpawner| {
            for (mode, key) in [
                (Mode::System, "settings-theme-system"),
                (Mode::Light, "settings-theme-light-flat-name"),
                (Mode::Dark, "settings-theme-dark-flat-name"),
            ] {
                let option = ThemeOption::Mode(mode);
                let card = (
                    Name::new(key),
                    ClassList::new("ordinary-theme-mode-preview"),
                    Node {
                        height: Val::Vw(19.0),
                        min_height: Val::Px(76.0),
                        max_height: Val::Px(128.0),
                        width: Val::Percent(100.0),
                        justify_content: JustifyContent::Center,
                        align_items: AlignItems::Center,
                        border_radius: BorderRadius::all(Val::Px(8.0)),
                        overflow: Overflow::clip(),
                        ..default()
                    },
                    children![
                        (
                            Children::spawn(SpawnWith(move |windows: &mut ChildSpawner| {
                                if mode == Mode::System {
                                    windows.spawn(window(
                                        ThemeId::LightFlat,
                                        active,
                                        Node {
                                            position_type: PositionType::Absolute,
                                            width: Val::Percent(74.0),
                                            max_width: Val::Auto,
                                            top: Val::ZERO,
                                            left: Val::ZERO,
                                            ..window_node()
                                        },
                                    ));
                                    windows.spawn(window(
                                        ThemeId::DarkFlat,
                                        active,
                                        Node {
                                            position_type: PositionType::Absolute,
                                            width: Val::Percent(74.0),
                                            max_width: Val::Auto,
                                            bottom: Val::ZERO,
                                            right: Val::ZERO,
                                            ..window_node()
                                        },
                                    ));
                                } else {
                                    windows.spawn(window(
                                        if mode == Mode::Dark {
                                            ThemeId::DarkFlat
                                        } else {
                                            ThemeId::LightFlat
                                        },
                                        active,
                                        Node {
                                            width: Val::Percent(100.0),
                                            ..window_node()
                                        },
                                    ));
                                }
                            })),
                            Node {
                                width: Val::Percent(if mode == Mode::System { 84.0 } else { 77.0 }),
                                max_width: Val::Px(if mode == Mode::System { 176.0 } else { 152.0 }),
                                aspect_ratio: Some(if mode == Mode::System { 1.94 } else { 1.65 }),
                                align_items: AlignItems::Center,
                                justify_content: JustifyContent::Center,
                                ..default()
                            },
                        ),
                        selected_mark(option, active, icons.check(), true),
                        outline(option, active, false),
                    ],
                );
                modes.spawn((
                    theme_button("ordinary-theme-mode", option.selected(active)),
                    option,
                    observe(select_theme_option),
                    Node {
                        min_width: Val::ZERO,
                        flex_basis: Val::ZERO,
                        flex_grow: 1.0,
                        row_gap: Val::Px(6.0),
                        flex_direction: FlexDirection::Column,
                        ..default()
                    },
                    children![card, ds::button_label(i18n.t(key))],
                ));
            }
        })),
    )
}

fn window_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        aspect_ratio: Some(1.65),
        display: Display::Grid,
        grid_template_columns: vec![GridTrack::percent(24.0), GridTrack::flex(1.0)],
        border: UiRect::all(Val::Px(1.0)),
        border_radius: BorderRadius::all(Val::Px(6.0)),
        overflow: Overflow::clip(),
        ..default()
    }
}

fn paint(id: ThemeId, theme: &ui_widget::UiTheme, token: ThemeToken) -> impl Bundle + use<> {
    (BackgroundColor(theme.color(&token)), PreviewPaint(id, token))
}

fn preview_line(width: f32) -> Node {
    Node {
        width: Val::Percent(width),
        border_radius: BorderRadius::all(Val::Px(2.0)),
        ..default()
    }
}

fn window(id: ThemeId, active: Choice, node: Node) -> impl Bundle {
    let theme = theme_for(id, active.accent);
    (
        node,
        ClassList::new("ordinary-theme-preview-window"),
        BorderColor::all(theme.color(&tokens::BORDER)),
        PreviewBorder(id),
        paint(id, &theme, tokens::BG_CARD),
        children![
            (
                Node {
                    border: UiRect::right(Val::Px(1.0)),
                    ..default()
                },
                paint(id, &theme, tokens::WINDOW_BG),
                BorderColor::all(theme.color(&tokens::BORDER)),
                PreviewBorder(id),
            ),
            (
                Node {
                    display: Display::Grid,
                    grid_template_rows: vec![
                        GridTrack::percent(10.0),
                        GridTrack::percent(17.0),
                        GridTrack::percent(17.0),
                        GridTrack::percent(10.0)
                    ],
                    align_content: AlignContent::Center,
                    row_gap: Val::Percent(7.0),
                    padding: UiRect::horizontal(Val::Percent(12.0)),
                    ..default()
                },
                children![
                    (preview_line(44.0), paint(id, &theme, tokens::TEXT_MUTED)),
                    (preview_line(100.0), paint(id, &theme, tokens::BG_TERTIARY)),
                    (preview_line(100.0), paint(id, &theme, tokens::BG_TERTIARY)),
                    (preview_line(34.0), paint(id, &theme, tokens::ACCENT)),
                ],
            ),
        ],
    )
}

pub(super) fn swatches(i18n: I18n, icons: &SvgIconsArc, active: Choice) -> impl Bundle + use<> {
    let icons = icons.clone();
    (
        Node {
            display: Display::Grid,
            grid_template_columns: RepeatedGridTrack::flex(9, 1.0),
            width: Val::Percent(100.0),
            max_width: Val::Px(532.0),
            column_gap: Val::Px(4.0),
            row_gap: Val::Px(4.0),
            ..default()
        },
        crate::ui::viewport::WidthLayout(|node, viewport| {
            let mobile = viewport < crate::ui::viewport::ViewportSize::Medium;
            node.max_width = Val::Px(if mobile { 320.0 } else { 532.0 });
            node.grid_template_columns = RepeatedGridTrack::flex(if mobile { 5 } else { 9 }, 1.0);
        }),
        Children::spawn(SpawnWith(move |swatches: &mut ChildSpawner| {
            for (value, key) in SWATCHES {
                let option = ThemeOption::Accent(value);
                let [r, g, b] = value.unwrap_or([51, 51, 56]);
                swatches.spawn((
                    theme_button("ordinary-theme-swatch", option.selected(active)),
                    option,
                    observe(select_theme_option),
                    swatch_button_node(),
                    children![
                        (
                            swatch_node(),
                            BackgroundColor(Color::srgb_u8(r, g, b)),
                            children![
                                selected_mark(option, active, icons.check(), false),
                                outline(option, active, true)
                            ],
                        ),
                        ds::button_label(i18n.t(key)),
                    ],
                ));
            }
            let custom = custom_accent(active);
            let unset = i18n.t("settings-theme-accent-custom");
            let label = accent_label(custom, &unset);
            swatches.spawn((
                theme_button("ordinary-theme-swatch", false),
                observe(toggle_custom_editor),
                swatch_button_node(),
                children![
                    (
                        swatch_node(),
                        ThemeBackgroundColor(tokens::BG_TERTIARY),
                        children![
                            (
                                icons.pipette(),
                                Node {
                                    width: Val::Px(16.0),
                                    height: Val::Px(16.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_PRIMARY),
                            ),
                            (
                                CustomSwatch,
                                Pickable::IGNORE,
                                Node {
                                    position_type: PositionType::Absolute,
                                    ..swatch_node()
                                },
                                BackgroundColor(custom.map_or(Color::NONE, |[r, g, b]| Color::srgb_u8(r, g, b))),
                                if custom.is_some() {
                                    Visibility::Inherited
                                } else {
                                    Visibility::Hidden
                                },
                                children![(
                                    Node {
                                        width: Val::Px(16.0),
                                        height: Val::Px(16.0),
                                        border_radius: BorderRadius::MAX,
                                        align_items: AlignItems::Center,
                                        justify_content: JustifyContent::Center,
                                        ..default()
                                    },
                                    ThemeBackgroundColor(tokens::BG_CARD),
                                    children![(
                                        icons.check(),
                                        Node {
                                            width: Val::Px(12.0),
                                            height: Val::Px(12.0),
                                            ..default()
                                        },
                                        ThemeTextColor(tokens::TEXT_PRIMARY)
                                    )],
                                )],
                            ),
                        ],
                    ),
                    (CustomLabel(unset), ds::button_label(label)),
                ],
            ));
        })),
    )
}

fn swatch_node() -> Node {
    Node {
        width: Val::Px(32.0),
        height: Val::Px(32.0),
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        border_radius: BorderRadius::MAX,
        ..default()
    }
}

fn swatch_button_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        min_height: Val::Px(58.0),
        row_gap: Val::Px(6.0),
        flex_direction: FlexDirection::Column,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        border_radius: BorderRadius::all(Val::Px(8.0)),
        ..default()
    }
}

fn outline(option: ThemeOption, choice: Choice, circular: bool) -> impl Bundle {
    let offset = if circular { Val::Px(-3.0) } else { Val::ZERO };
    (
        Selection(option),
        if option.selected(choice) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        },
        Pickable::IGNORE,
        Node {
            position_type: PositionType::Absolute,
            left: offset,
            right: offset,
            top: offset,
            bottom: offset,
            border: UiRect::all(Val::Px(if circular { 1.0 } else { 2.0 })),
            border_radius: BorderRadius::all(Val::Px(if circular { 100.0 } else { 8.0 })),
            ..default()
        },
        ThemeBorderColor(tokens::TEXT_PRIMARY),
    )
}

fn selected_mark(option: ThemeOption, choice: Choice, icon: bevy_resvg::prelude::UiSvg, corner: bool) -> impl Bundle {
    (
        Selection(option),
        if option.selected(choice) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        },
        Node {
            position_type: if corner {
                PositionType::Absolute
            } else {
                PositionType::Relative
            },
            bottom: if corner { Val::Px(6.0) } else { Val::Auto },
            right: if corner { Val::Px(6.0) } else { Val::Auto },
            width: Val::Px(if corner { 18.0 } else { 16.0 }),
            height: Val::Px(if corner { 18.0 } else { 16.0 }),
            border_radius: BorderRadius::MAX,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        ThemeBackgroundColor(if corner { tokens::ACCENT } else { tokens::BG_CARD }),
        children![(
            icon,
            ClassList::new(if corner {
                "ordinary-theme-mode-check"
            } else {
                "ordinary-theme-swatch-check"
            }),
            Node {
                width: Val::Px(12.0),
                height: Val::Px(12.0),
                ..default()
            },
            TextColor::default(),
            Pickable::IGNORE,
        )],
    )
}
