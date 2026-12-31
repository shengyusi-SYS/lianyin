use super::super::catalog_cover::{CatalogCover, CatalogCoverFallback};
use crate::plugin::svg_icon::SvgIconsArc;
use bevy::prelude::*;
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

pub(crate) fn library_cover_bundle(
    icons: SvgIconsArc,
    cover_hash: String,
    endpoint: Option<&str>,
    size_px: f32,
) -> impl Bundle {
    let icon_size = (size_px * 0.5).max(16.0);
    (
        CatalogCover::new(cover_hash, endpoint.map(str::to_owned)),
        Node {
            width: Val::Px(size_px),
            height: Val::Px(size_px),
            flex_shrink: 0.0,
            display: Display::Flex,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            overflow: Overflow::clip(),
            border_radius: BorderRadius::all(Val::Px((size_px * 0.2).clamp(8.0, 16.0))),
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            CatalogCoverFallback,
            icons.folder_open(),
            Node {
                width: Val::Px(icon_size),
                height: Val::Px(icon_size),
                ..Default::default()
            },
            ThemeTextColor(tokens::TEXT_SECONDARY),
        )],
    )
}
