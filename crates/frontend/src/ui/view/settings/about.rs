use crate::plugin::svg_icon::SvgIconsArc;
use bevy::{prelude::*, ui_widgets::observe};
use bevy_resvg::prelude::UiSvg;
use bevy_ui_router::prelude::RouteScroll;
use lianyin_share::license;
use tracing::warn;
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};

use crate::ui::ui_event::WarningEvent;
use crate::ui::view::privacy_policy::{LEGAL_URL, WEBSITE_URL, open_public_page};

pub(crate) fn about_tab_content(icons: SvgIconsArc, i18n: crate::i18n::I18n, local_preview: bool) -> impl Bundle {
    (
        Name::new("settings_about"),
        super::settings_preferences_body(24.0),
        RouteScroll::new("body"),
        children![about_content(icons, i18n, local_preview)],
    )
}

fn about_content(icons: SvgIconsArc, i18n: crate::i18n::I18n, local_preview: bool) -> impl Bundle {
    let (license_value, terms_link) = if local_preview {
        let value = match license::SOURCE_LICENSE {
            "" => i18n.t("settings-about-license-pending"),
            id => id.to_owned(),
        };
        (value, i18n.t("settings-about-full-terms-privacy"))
    } else {
        (
            i18n.t("settings-about-license-value"),
            i18n.t("settings-about-terms-privacy"),
        )
    };
    let update_switch = (!local_preview).then(|| {
        super::settings_row_with_switch(
            i18n.t("settings-about-check-update"),
            i18n.t("settings-about-check-update-desc"),
            crate::plugin::update_check::switch_behavior(),
            true,
        )
    });
    (
        bevy_flair::prelude::ClassList::new("ordinary-about"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(24.0),
            width: Val::Percent(100.0),
            flex_shrink: 0.0,
            ..default()
        },
        Children::spawn((
            Spawn((
                Node {
                    align_items: AlignItems::Center,
                    column_gap: Val::Px(16.0),
                    padding: UiRect::vertical(Val::Px(16.0)),
                    ..default()
                },
                children![
                    (
                        icons.lianyin_icon(),
                        Node {
                            width: Val::Px(56.0),
                            height: Val::Px(56.0),
                            flex_shrink: 0.0,
                            ..default()
                        },
                    ),
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            min_width: Val::ZERO,
                            row_gap: Val::Px(4.0),
                            ..default()
                        },
                        children![
                            (
                                Text::new(i18n.t("settings-about-product-name")),
                                ui_widget::ui_text_font(22.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                                bevy::text::LineHeight::Px(33.0),
                                ThemeTextColor(tokens::TEXT_PRIMARY),
                            ),
                            about_version_bundle(i18n.clone(), local_preview),
                        ],
                    ),
                ],
            )),
            SpawnIter(update_switch.into_iter()),
            Spawn((
                Node {
                    align_items: AlignItems::Center,
                    flex_wrap: FlexWrap::Wrap,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    ..default()
                },
                children![
                    about_website_button(icons.clone(), i18n.clone()),
                    about_legal_button(icons.shield_check(), terms_link, LEGAL_URL),
                ],
            )),
            Spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    width: Val::Percent(100.0),
                    padding: UiRect::axes(Val::Px(18.0), Val::Px(4.0)),
                    border_radius: BorderRadius::all(Val::Px(12.0)),
                    flex_shrink: 0.0,
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_CARD),
                children![
                    about_info_row(i18n.t("settings-about-license-type"), license_value, true),
                    about_info_row(
                        i18n.t("settings-about-tech-stack"),
                        i18n.t("settings-about-tech-stack-value"),
                        true
                    ),
                    about_info_row(
                        i18n.t("settings-about-audio-engine"),
                        i18n.t("settings-about-audio-engine-value"),
                        false
                    ),
                ],
            )),
        )),
    )
}

/// 版本标签行
fn about_version_bundle(i18n: crate::i18n::I18n, local_preview: bool) -> impl Bundle {
    let build_key = if cfg!(debug_assertions) {
        "settings-about-build-debug"
    } else {
        "settings-about-build-release"
    };
    (
        Node {
            align_items: AlignItems::Center,
            row_gap: Val::Px(6.0),
            column_gap: Val::Px(6.0),
            flex_wrap: FlexWrap::Wrap,
            ..default()
        },
        children![
            (
                Text::new(i18n.t(if local_preview {
                    "settings-about-local-preview"
                } else {
                    "settings-about-version"
                })),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    ..default()
                },
                bevy::text::LineHeight::Px(18.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            (
                Node {
                    padding: UiRect::axes(Val::Px(9.0), Val::Px(2.0)),
                    border_radius: BorderRadius::all(Val::Px(12.0)),
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                children![(
                    Text::new(format!("{} · {}", lianyin_app_version::APP_VERSION, i18n.t(build_key))),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(11.0),
                        weight: bevy::text::FontWeight::MEDIUM,
                        ..default()
                    },
                    bevy::text::LineHeight::Px(16.5),
                    ThemeTextColor(tokens::TEXT_MUTED),
                )],
            )
        ],
    )
}

fn about_website_button(icons: SvgIconsArc, i18n: crate::i18n::I18n) -> impl Bundle {
    about_website_button_bundle(icons.link(), i18n.t("settings-about-open-website"))
}

fn about_website_button_bundle(icon: UiSvg, label: String) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button(label, ui_widget::design_system::ButtonKind::Secondary, Some(icon)),
        observe(move |_ev: On<TapActivate>, mut commands: Commands| {
            if let Err(error) = open_public_page(WEBSITE_URL) {
                warn!(%error, "Failed to open the public website");
                commands.trigger(WarningEvent {
                    i18n_key: "settings-about-legal-open-failed".into(),
                    args: Default::default(),
                });
            }
        }),
    )
}

fn about_legal_button(icon: UiSvg, label: String, url: &'static str) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button(label, ui_widget::design_system::ButtonKind::Ghost, Some(icon)),
        observe(move |_ev: On<TapActivate>, mut commands: Commands| {
            if let Err(error) = open_public_page(url) {
                warn!(%error, "Failed to open the public legal page");
                commands.trigger(WarningEvent {
                    i18n_key: "settings-about-legal-open-failed".into(),
                    args: Default::default(),
                });
            }
        }),
    )
}

/// 信息行（label: value）
fn about_info_row(label: String, value: String, separator: bool) -> impl Bundle {
    (
        bevy_flair::prelude::ClassList::new("ordinary-about-fact"),
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            width: Val::Percent(100.0),
            column_gap: Val::Px(12.0),
            padding: UiRect::vertical(Val::Px(12.0)),
            border: UiRect::bottom(if separator { Val::Px(1.0) } else { Val::ZERO }),
            ..default()
        },
        ThemeBorderColor(tokens::BORDER),
        children![
            (
                Text::new(label),
                Node {
                    flex_shrink: 0.0,
                    ..default()
                },
                TextFont {
                    font_size: bevy::text::FontSize::Px(13.0),
                    ..default()
                },
                bevy::text::LineHeight::Px(19.5),
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            (
                Text::new(value),
                Node {
                    min_width: Val::ZERO,
                    flex_grow: 1.0,
                    flex_basis: Val::ZERO,
                    ..default()
                },
                TextLayout::new(Justify::Right, bevy::text::LineBreak::WordOrCharacter),
                TextFont {
                    font_size: bevy::text::FontSize::Px(13.0),
                    ..default()
                },
                bevy::text::LineHeight::Px(19.5),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            )
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_resvg::prelude::SvgAsset;

    #[test]
    fn about_website_button_spawns_without_duplicate_components() {
        let mut world = World::default();

        world.spawn(about_website_button_bundle(
            UiSvg(Handle::<SvgAsset>::default()),
            "LianYin Website".to_string(),
        ));
    }
}
