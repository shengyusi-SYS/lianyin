//! 卡片只创建一次。文本、封面和操作资格由同一个投影系统填入。

use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};
use bevy::{
    input_focus::tab_navigation::TabNavigationDisabled,
    picking::{Pickable, hover::Hovered},
    prelude::*,
    text::{FontWeight, LineHeight},
    ui::widget::ImageNode,
    ui_widgets::Button,
};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBackgroundColor, ThemeHoverBackgroundColor, ThemeTextColor, tokens};

use super::{
    CardItem, CardText, PooledCardCover, PooledCardCoverFallback, PooledCardData, PooledCardItem,
    PooledLibraryFolderChildrenStats, RetiredCardCover,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CardShape {
    #[default]
    Album,
    CompactAlbum,
    Artist,
    WideArtist,
    Folder,
}

impl CardShape {
    pub(super) fn height(self, width: f32) -> f32 {
        match self {
            // 两行标题、行间距、封面间距和底部留白。
            Self::Album => width + 20.0 + 12.0 * 20.0 / 14.0 + 2.0 + 8.0 + 4.0,
            Self::CompactAlbum | Self::Artist => 56.0,
            Self::WideArtist => 72.0,
            Self::Folder => 64.0,
        }
    }

    pub(super) fn root(self) -> Node {
        let (padding, gap) = match self {
            Self::Album => (UiRect::ZERO, 0.0),
            Self::CompactAlbum | Self::Artist => (UiRect::axes(px(8), px(6)), 10.0),
            Self::WideArtist => (UiRect::all(px(8)), 12.0),
            // 64px 行容纳 44px 详情按钮，保持与行池步长一致。
            Self::Folder => (UiRect::axes(px(12), px(10)), 12.0),
        };
        Node {
            min_width: Val::ZERO,
            height: percent(100),
            flex_direction: if self == Self::Album {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            },
            align_items: if self == Self::Album {
                AlignItems::Stretch
            } else {
                AlignItems::Center
            },
            padding,
            column_gap: px(gap),
            border_radius: BorderRadius::all(px(12)),
            ..default()
        }
    }

    pub(super) fn art(self) -> Node {
        let (size, radius) = match self {
            Self::Album => (percent(100), px(12)),
            Self::CompactAlbum => (px(44), px(8)),
            Self::Artist => (px(44), percent(50)),
            Self::WideArtist => (px(56), percent(50)),
            Self::Folder => (px(40), px(14)),
        };
        Node {
            width: size,
            height: if self == Self::Album { Val::Auto } else { size },
            aspect_ratio: Some(1.0),
            flex_shrink: 0.0,
            border_radius: BorderRadius::all(radius),
            overflow: Overflow::clip(),
            margin: if self == Self::Album {
                UiRect::bottom(px(8))
            } else {
                UiRect::ZERO
            },
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..default()
        }
    }
}

pub(super) fn spawn_card(
    parent: &mut ChildSpawnerCommands,
    data_index: usize,
    item: &CardItem,
    shape: CardShape,
    icons: &SvgIconsArc,
    i18n: &I18n,
) {
    let (base, hover) = if shape == CardShape::Folder {
        (tokens::BG_CARD, tokens::BG_CARD_HOVER)
    } else {
        (tokens::TRANSPARENT, tokens::SURFACE_HOVER)
    };
    let mut card = parent.spawn((
        Name::new("pooled_card"),
        PooledCardData(item.clone()),
        Button,
        Hovered::default(),
        shape.root(),
        ThemeBackgroundColor(base.clone()),
        ThemeHoverBackgroundColor::new(base, hover),
    ));
    let cover = match item {
        CardItem::Album(_) => icons.disc_3(),
        CardItem::Artist(_) => icons.user_round(),
        CardItem::LibraryFolder(_) => icons.folder(),
    };
    let mut art = Entity::PLACEHOLDER;
    card.with_children(|children| {
        art = children
            .spawn((
                PooledCardCover::default(),
                RetiredCardCover::default(),
                ImageNode::default(),
                shape.art(),
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                Pickable::IGNORE,
                children![(
                    PooledCardCoverFallback,
                    cover,
                    Node {
                        width: percent(28),
                        height: percent(28),
                        min_width: px(18),
                        min_height: px(18),
                        max_width: px(36),
                        max_height: px(36),
                        ..default()
                    },
                    Pickable::IGNORE,
                    ThemeTextColor(tokens::TEXT_MUTED),
                )],
            ))
            .id();
        if let CardItem::LibraryFolder(folder) = item {
            children.spawn(library_folder_info_bundle(
                i18n.t("library-card-songs"),
                i18n.t("library-card-folders"),
            ));
            let remote = folder.remote_context.is_some();
            children.spawn((
                super::LocalFolderChevron,
                icons.chevron_right(),
                Node {
                    display: if remote { Display::None } else { Display::Flex },
                    width: px(14),
                    height: px(14),
                    flex_shrink: 0.0,
                    ..default()
                },
                Pickable::IGNORE,
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
            children.spawn((
                Name::new("remote_folder_details"),
                super::RemoteFolderDetails,
                TabNavigationDisabled(!remote),
                ds::icon_button_bundle(i18n.t("library-detail-info"), icons.info(), ButtonKind::Ghost),
                Node {
                    display: if remote { Display::Flex } else { Display::None },
                    ..default()
                },
                bevy::ui_widgets::observe(crate::ui::widget::catalog_update_dialog::open_folder_library_actions),
            ));
        } else {
            children.spawn(catalog_caption());
        }
    });
    card.insert(PooledCardItem { data_index, shape, art });
}

fn catalog_caption() -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            min_width: Val::ZERO,
            flex_shrink: 1.0,
            row_gap: px(2),
            padding: UiRect::horizontal(px(2)),
            overflow: Overflow::clip(),
            ..default()
        },
        Pickable::IGNORE,
        children![
            (
                CardText::Name,
                Text::default(),
                TextLayout::no_wrap(),
                Node {
                    overflow: Overflow::clip(),
                    ..default()
                },
                ui_widget::ui_text_font(14.0).with_font_weight(FontWeight::SEMIBOLD),
                LineHeight::RelativeToFont(20.0 / 14.0),
                ThemeTextColor(tokens::TEXT_PRIMARY),
                Pickable::IGNORE,
            ),
            (
                CardText::Subtitle,
                Text::default(),
                TextLayout::no_wrap(),
                Node {
                    overflow: Overflow::clip(),
                    ..default()
                },
                ui_widget::ui_text_font(12.0),
                LineHeight::RelativeToFont(20.0 / 14.0),
                ThemeTextColor(tokens::TEXT_MUTED),
                Pickable::IGNORE,
            ),
        ],
    )
}

fn folder_caption(text: String) -> impl Bundle {
    (
        Text::new(text),
        TextLayout::no_wrap(),
        ui_widget::ui_text_font(12.0),
        LineHeight::Px(18.0),
        ThemeTextColor(tokens::TEXT_MUTED),
        Pickable::IGNORE,
    )
}

fn library_folder_info_bundle(songs: String, folders: String) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::ZERO,
            min_width: Val::ZERO,
            row_gap: Val::Px(3.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        children![
            (
                CardText::Name,
                Text::default(),
                TextLayout::no_wrap(),
                Node {
                    overflow: Overflow::clip(),
                    ..default()
                },
                ui_widget::ui_text_font(14.0).with_font_weight(FontWeight::SEMIBOLD),
                LineHeight::Px(21.0),
                ThemeTextColor(tokens::TEXT_PRIMARY),
                Pickable::IGNORE,
            ),
            (
                Node {
                    align_items: AlignItems::Center,
                    column_gap: Val::Px(4.0),
                    ..default()
                },
                children![
                    (CardText::MusicCount, folder_caption(String::new())),
                    folder_caption(songs),
                    (
                        PooledLibraryFolderChildrenStats,
                        Node {
                            align_items: AlignItems::Center,
                            column_gap: Val::Px(4.0),
                            ..default()
                        },
                        children![
                            folder_caption("·".into()),
                            (CardText::ChildrenCount, folder_caption(String::new())),
                            folder_caption(folders),
                        ],
                    ),
                ],
            ),
        ],
    )
}
