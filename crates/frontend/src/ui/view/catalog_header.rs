//! 曲库共用页头。页面提供返回策略和播放来源，按钮外观与响应式尺寸在这里统一。
use super::super::viewport::ViewportWidthLayout;
use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc, router_setup::PageLink};
use bevy::prelude::*;
use bevy::{
    picking::Pickable,
    text::{FontWeight, LineHeight},
};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeTextColor, tokens};

pub(super) fn toolbar() -> (Node, ViewportWidthLayout) {
    (
        Node {
            width: Val::Percent(100.0),
            min_height: Val::Px(72.0),
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            padding: UiRect::axes(Val::Px(16.0), Val::Px(12.0)),
            flex_shrink: 0.0,
            ..default()
        },
        crate::ui::layout::ordinary_page_padding(),
    )
}

pub(super) fn heading() -> Node {
    Node {
        flex_grow: 1.0,
        min_width: Val::ZERO,
        flex_basis: Val::ZERO,
        overflow: Overflow::clip_x(),
        flex_direction: FlexDirection::Column,
        row_gap: Val::Px(3.0),
        ..default()
    }
}

pub(super) fn toolbar_title(title: String) -> impl Bundle {
    (
        Text::new(title),
        TextLayout::no_wrap(),
        ClassList::new("ordinary-catalog-title"),
        ui_widget::ui_text_font(20.0).with_font_weight(FontWeight::SEMIBOLD),
        LineHeight::RelativeToFont(1.22),
        Node {
            overflow: Overflow::clip(),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

pub(super) fn back(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    (Name::new("catalog-back"), PageLink::back(), back_button(i18n, icons))
}

pub(super) fn back_button(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    toolbar_action(i18n.t("library-detail-back"), icons.chevron_left())
}

pub(super) fn sort(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    toolbar_action(i18n.t("sort-dialog-title"), icons.arrow_down_wide_narrow())
}

fn toolbar_action(label: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ds::icon_button_root(label, ButtonKind::Ghost),
        children![(
            icon,
            Node {
                width: px(20),
                height: px(20),
                ..default()
            },
            TextColor::default(),
            Pickable::IGNORE,
        )],
    )
}

pub(super) fn play_all(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let title = i18n.t("play-all");
    let (button, hover, tab, mut classes, access) = ds::icon_button_root(title.clone(), ButtonKind::Primary);
    classes.add("catalog-play");
    (
        button,
        hover,
        tab,
        classes,
        access,
        children![ds::button_icon(icons.play_filled()), ds::button_label(title)],
    )
}

pub(super) fn build(back: impl Bundle, artwork: impl Bundle, copy: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Start,
            width: Val::Percent(100.0),
            flex_shrink: 0.0,
            padding: UiRect::top(Val::Px(4.0)),
            row_gap: Val::Px(8.0),
            ..default()
        },
        children![
            back,
            (
                Name::new("catalog-hero"),
                Node {
                    width: Val::Percent(100.0),
                    ..default()
                },
                ClassList::new("ordinary-catalog-hero"),
                children![
                    artwork,
                    (Node::default(), ClassList::new("ordinary-catalog-hero-copy"), copy)
                ],
            ),
        ],
    )
}

pub(super) fn actions(buttons: impl Bundle) -> impl Bundle {
    (
        Node::default(),
        ClassList::new("ordinary-catalog-hero-actions"),
        buttons,
    )
}

pub(super) fn play(page: Entity, label: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        Name::new("catalog-hero-play"),
        super::music::CatalogPlayAll(page),
        ds::labelled_button(label, ButtonKind::Primary, Some(icon)),
    )
}

pub(super) fn title(title: String) -> impl Bundle {
    (Text(title), ClassList::new("ordinary-catalog-hero-title"))
}

pub(super) fn cover(
    hash: String,
    endpoint: Option<String>,
    radius: BorderRadius,
    icon: bevy_resvg::prelude::UiSvg,
) -> impl Bundle {
    use crate::ui::widget::catalog_cover::{CatalogCover, CatalogCoverFallback};
    use ui_widget::ThemeBackgroundColor;
    (
        CatalogCover::new(hash, endpoint),
        Node {
            border_radius: radius,
            ..default()
        },
        ClassList::new("ordinary-catalog-hero-cover"),
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            CatalogCoverFallback,
            icon,
            Node {
                width: Val::Px(36.0),
                height: Val::Px(36.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    )
}
