//! 池化卡片网格 — 卡片创建 UI 函数

use bevy::{
    input_focus::tab_navigation::TabNavigationDisabled,
    picking::{Pickable, hover::Hovered},
    prelude::*,
    text::{FontSize, FontWeight, LineHeight},
    ui::widget::ImageNode,
    ui_widgets::Button,
};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBackgroundColor, ThemeHoverBackgroundColor, ThemeTextColor, tokens};

use super::{
    CardDimensions, CardItem, NeedCardRebind, PooledCardCover, PooledCardCoverFallback, PooledCardData, PooledCardGrid,
    PooledCardGridBinding, PooledCardGridState, PooledCardGridWidthStrategy, PooledCardItem, PooledCardLayoutKind,
    PooledCardName, PooledCardSubtitle, PooledLibraryFolderChildrenCount, PooledLibraryFolderChildrenStats,
    PooledLibraryFolderMusicCount, RetiredCardCover, card_position, initial_card_visible_range,
};

fn card_width_value(is_library_folder: bool, columns: usize, dims: &CardDimensions) -> Val {
    if is_library_folder && columns == 1 {
        Val::Percent(100.0)
    } else {
        Val::Px(dims.width)
    }
}

#[derive(Bundle)]
struct PooledCardShellBundle {
    item: PooledCardItem,
    name: Name,
    data: PooledCardData,
    layout_kind: PooledCardLayoutKind,
    rebind: NeedCardRebind,
    button: Button,
    hovered: Hovered,
    visibility: Visibility,
    node: Node,
    background: ThemeBackgroundColor,
    hover_background: ThemeHoverBackgroundColor,
}

#[cfg(test)]
mod tests {
    use bevy::prelude::{Node, Overflow, Text, TextFont, TextLayout, Val, World, default};
    use ui_widget::{ThemeTextColor, tokens};

    use super::{PooledCardName, card_width_value};
    use crate::ui::widget::pooled_card_grid::{CardDimensions, PooledCardGridWidthStrategy};

    #[test]
    fn library_folder_card_stretches_in_single_column() {
        let dims = CardDimensions {
            width: 280.0,
            height: 64.0,
            gap: 10.0,
            row_gap: 10.0,
        };

        assert_eq!(card_width_value(true, 1, &dims), Val::Percent(100.0));
    }

    #[test]
    fn standard_card_keeps_fixed_width_under_default_strategy() {
        let dims = CardDimensions {
            width: 180.0,
            height: 264.0,
            gap: 20.0,
            row_gap: 20.0,
        };

        assert_eq!(card_width_value(false, 1, &dims), Val::Px(180.0));
        assert_eq!(card_width_value(true, 2, &dims), Val::Px(180.0));
    }

    #[test]
    fn default_bundle_uses_default_width_strategy() {
        let dims = CardDimensions {
            width: 180.0,
            height: 264.0,
            gap: 20.0,
            row_gap: 20.0,
        };

        let bundle = super::PooledCardGridBundle::new(10, 4, dims);

        assert_eq!(bundle.config.width_strategy, PooledCardGridWidthStrategy::Default);
    }

    #[test]
    fn pooled_card_name_text_bundle_has_no_duplicate_node_component() {
        let mut world = World::new();

        world.spawn((
            PooledCardName,
            Text::new("name"),
            TextLayout::no_wrap(),
            (
                Node {
                    overflow: Overflow::hidden(),
                    ..default()
                },
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
            ),
            ThemeTextColor(tokens::TEXT_PRIMARY),
        ));
    }
}

/// 创建单个池化卡片
///
/// 卡片默认 180×228，使用绝对定位由 `card_position` 计算位置。
/// 内容布局:
/// ```text
/// CardShell (absolute, w=180, h=228, transparent; cover and text on page canvas)
/// ├── CoverArea (aspect-square rounded-lg, async image / placeholder)
/// └── Info
///     ├── Name (text-[13px] font-semibold)
///     ├── Subtitle (text-xs text-secondary)  -- album only
///     └── Stats (上线前临时隐藏；统计数据字段保留)
/// ```
pub fn create_pooled_card(
    data_index: usize,
    item: &CardItem,
    columns: usize,
    dims: &CardDimensions,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> impl Bundle {
    let kind = if matches!(item, CardItem::LibraryFolder(_)) {
        PooledCardLayoutKind::LibraryFolder
    } else {
        PooledCardLayoutKind::Standard
    };
    create_card(data_index, item, columns, dims, icons, i18n, kind)
}

pub(crate) fn create_catalog_card(
    data_index: usize,
    item: &CardItem,
    columns: usize,
    dims: &CardDimensions,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
    artist: bool,
) -> impl Bundle {
    create_card(
        data_index,
        item,
        columns,
        dims,
        icons,
        i18n,
        if artist {
            PooledCardLayoutKind::CatalogArtist
        } else {
            PooledCardLayoutKind::CatalogAlbum
        },
    )
}

pub(super) fn create_card(
    data_index: usize,
    item: &CardItem,
    columns: usize,
    dims: &CardDimensions,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
    layout_kind: PooledCardLayoutKind,
) -> impl Bundle {
    let (top, left) = card_position(data_index, columns, dims);
    let name_text = item.name().to_string();
    let subtitle_text = item.subtitle(i18n);
    let cover_hash = item.cover_hash().to_string();
    let cover_loaded = cover_hash.is_empty();
    let item_clone = item.clone();
    let icons_c = icons.clone();
    let folder_captions = match item {
        CardItem::LibraryFolder(_) => Some((
            i18n.t("library-card-songs"),
            i18n.t("library-card-folders"),
            i18n.t("library-detail-info"),
        )),
        _ => None,
    };

    let is_library_folder = matches!(item, CardItem::LibraryFolder(_));
    let layout_kind = if is_library_folder {
        PooledCardLayoutKind::LibraryFolder
    } else {
        layout_kind
    };
    let catalog_artist = layout_kind == PooledCardLayoutKind::CatalogArtist;
    let catalog_album = layout_kind == PooledCardLayoutKind::CatalogAlbum;
    let (flex_dir, padding, column_gap) = if catalog_artist {
        (
            FlexDirection::Row,
            UiRect::axes(Val::Px(8.0), Val::Px(6.0)),
            Val::Px(10.0),
        )
    } else if is_library_folder {
        (FlexDirection::Row, UiRect::all(Val::Px(12.0)), Val::Px(12.0))
    } else {
        (FlexDirection::Column, UiRect::ZERO, Val::ZERO)
    };
    let align_items = if is_library_folder || catalog_artist {
        AlignItems::Center
    } else {
        AlignItems::Stretch
    };
    let card_width = card_width_value(is_library_folder, columns, dims);
    // 外层卡片
    (
        PooledCardShellBundle {
            item: PooledCardItem {
                data_index: Some(data_index),
            },
            name: Name::new("pooled_card"),
            data: PooledCardData(item.clone()),
            layout_kind,
            rebind: NeedCardRebind {
                target_index: data_index,
            },
            button: Button,
            hovered: Hovered::default(),
            visibility: Visibility::Inherited,
            node: Node {
                position_type: PositionType::Absolute,
                top: Val::Px(top),
                left: Val::Px(left),
                width: card_width,
                height: Val::Px(dims.height),
                display: Display::Flex,
                flex_direction: flex_dir,
                align_items,
                column_gap,
                padding,
                border_radius: BorderRadius::all(Val::Px(8.0)),
                ..Default::default()
            },
            background: ThemeBackgroundColor(if is_library_folder {
                tokens::BG_CARD
            } else {
                tokens::TRANSPARENT
            }),
            hover_background: if is_library_folder {
                ThemeHoverBackgroundColor::new(tokens::BG_CARD, tokens::BG_CARD_HOVER)
            } else {
                ThemeHoverBackgroundColor::new(tokens::TRANSPARENT, tokens::SURFACE_HOVER)
            },
        },
        Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
            // 封面区域
            match &item_clone {
                CardItem::Album(_) => {
                    spawner.spawn(album_cover_bundle(
                        cover_hash,
                        cover_loaded,
                        if catalog_album {
                            icons_c.disc_3()
                        } else {
                            icons_c.music()
                        },
                        catalog_album,
                    ));
                }
                CardItem::Artist(_) => {
                    spawner.spawn(artist_cover_bundle(
                        cover_hash,
                        cover_loaded,
                        if catalog_artist {
                            icons_c.user_round()
                        } else {
                            icons_c.users()
                        },
                        catalog_artist,
                    ));
                }
                CardItem::LibraryFolder(folder) => {
                    let remote_ctx = folder.remote_context.clone();
                    spawner.spawn(library_folder_cover_bundle(
                        cover_hash,
                        cover_loaded,
                        remote_ctx,
                        icons_c.folder(),
                    ));
                }
            }
            // 信息区域
            match &item_clone {
                CardItem::Album(_) => {
                    spawner.spawn(album_info_bundle(name_text, subtitle_text, catalog_album));
                }
                CardItem::Artist(_) => {
                    spawner.spawn(artist_info_bundle(name_text, subtitle_text, catalog_artist));
                }
                CardItem::LibraryFolder(folder) => {
                    let Some((songs, folders, details)) = folder_captions else {
                        return;
                    };
                    spawner.spawn(library_folder_info_bundle(
                        name_text,
                        folder.music_count,
                        folder.children_count,
                        songs,
                        folders,
                    ));
                    let remote = folder.remote_context.is_some();
                    spawner.spawn((
                        super::LocalFolderChevron,
                        icons_c.chevron_right(),
                        Node {
                            display: if remote { Display::None } else { Display::Flex },
                            width: Val::Px(14.0),
                            height: Val::Px(14.0),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Pickable::IGNORE,
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ));
                    spawner.spawn((
                        Name::new("remote_folder_details"),
                        super::RemoteFolderDetails,
                        TabNavigationDisabled(!remote),
                        ds::icon_button_root(details, ButtonKind::Ghost),
                        Node {
                            display: if remote { Display::Flex } else { Display::None },
                            ..default()
                        },
                        children![ds::button_icon(icons_c.info())],
                        bevy::ui_widgets::observe(
                            crate::ui::widget::catalog_update_dialog::open_folder_library_actions,
                        ),
                    ));
                }
            }
        })),
    )
}

/// 专辑封面区域
fn album_cover_bundle(cover_hash: String, cover_loaded: bool, music_icon: impl Bundle, catalog: bool) -> impl Bundle {
    (
        PooledCardCover {
            cover_hash,
            entity: Entity::PLACEHOLDER,
            loaded: cover_loaded,
            remote_context: None,
        },
        RetiredCardCover::default(),
        ImageNode::default(),
        Node {
            display: Display::Flex,
            width: Val::Percent(100.0),
            aspect_ratio: Some(1.0),
            border_radius: BorderRadius::all(Val::Px(if catalog { 12.0 } else { 8.0 })),
            overflow: Overflow::clip(),
            flex_shrink: 0.0,
            margin: UiRect::bottom(Val::Px(if catalog { 8.0 } else { 10.0 })),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            PooledCardCoverFallback,
            music_icon,
            Node {
                width: Val::Px(if catalog { 36.0 } else { 32.0 }),
                height: Val::Px(if catalog { 36.0 } else { 32.0 }),
                ..Default::default()
            },
            ThemeTextColor(tokens::TEXT_TERTIARY),
        )],
    )
}

/// 艺术家封面区域（圆形头像）
fn artist_cover_bundle(cover_hash: String, cover_loaded: bool, users_icon: impl Bundle, catalog: bool) -> impl Bundle {
    (
        PooledCardCover {
            cover_hash,
            entity: Entity::PLACEHOLDER,
            loaded: cover_loaded,
            remote_context: None,
        },
        RetiredCardCover::default(),
        ImageNode::default(),
        Node {
            display: Display::Flex,
            width: if catalog { Val::Px(44.0) } else { Val::Percent(80.0) },
            height: if catalog { Val::Px(44.0) } else { Val::Auto },
            flex_shrink: 0.0,
            align_self: AlignSelf::Center,
            aspect_ratio: Some(1.0),
            border_radius: BorderRadius::all(Val::Percent(50.0)),
            overflow: Overflow::clip(),
            margin: UiRect::bottom(Val::Px(if catalog { 0.0 } else { 10.0 })),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..Default::default()
        },
        ThemeBackgroundColor(if catalog {
            tokens::BG_TERTIARY
        } else {
            tokens::ACCENT_DIM
        }),
        children![(
            PooledCardCoverFallback,
            users_icon,
            Node {
                width: Val::Px(if catalog { 18.0 } else { 32.0 }),
                height: Val::Px(if catalog { 18.0 } else { 32.0 }),
                ..Default::default()
            },
            ThemeTextColor(if catalog { tokens::TEXT_MUTED } else { tokens::ACCENT }),
        )],
    )
}

fn album_info_bundle(name_text: String, artist_text: String, catalog: bool) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            min_width: Val::Px(0.0),
            flex_shrink: 0.0,
            padding: UiRect::horizontal(Val::Px(2.0)),
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(2.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        children![
            (
                PooledCardName,
                Text::new(name_text),
                TextLayout::no_wrap(),
                (
                    Node {
                        overflow: Overflow::hidden(),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        weight: if catalog {
                            bevy::text::FontWeight::SEMIBOLD
                        } else {
                            bevy::text::FontWeight::MEDIUM
                        },
                        ..default()
                    },
                ),
                if catalog {
                    crate::ui::viewport::WidthFont(|font, _| {
                        font.font_size = FontSize::Px(14.0);
                    })
                } else {
                    crate::ui::viewport::WidthFont(|font, viewport| {
                        font.font_size = FontSize::Px(if viewport >= crate::ui::viewport::ViewportSize::Medium {
                            15.0
                        } else {
                            14.0
                        });
                    })
                },
                if catalog {
                    bevy::text::LineHeight::RelativeToFont(20.0 / 14.0)
                } else {
                    default()
                },
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
            (
                PooledCardSubtitle,
                Text::new(artist_text),
                TextLayout::no_wrap(),
                (
                    Node {
                        overflow: Overflow::hidden(),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                ),
                if catalog {
                    bevy::text::LineHeight::RelativeToFont(20.0 / 14.0)
                } else {
                    default()
                },
                ThemeTextColor(if catalog {
                    tokens::TEXT_MUTED
                } else {
                    tokens::TEXT_SECONDARY
                }),
            ),
        ],
    )
}

fn artist_info_bundle(name_text: String, subtitle: String, catalog: bool) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            min_width: Val::Px(0.0),
            flex_shrink: if catalog { 1.0 } else { 0.0 },
            width: if catalog { Val::Auto } else { Val::Percent(100.0) },
            flex_grow: if catalog { 1.0 } else { 0.0 },
            align_items: if catalog { AlignItems::Start } else { AlignItems::Center },
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(2.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        children![
            (
                PooledCardName,
                Text::new(name_text),
                TextLayout::no_wrap(),
                (
                    Node {
                        overflow: Overflow::hidden(),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        weight: bevy::text::FontWeight::SEMIBOLD,
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
            (
                PooledCardSubtitle,
                Text::new(subtitle),
                TextLayout::no_wrap(),
                (
                    Node {
                        overflow: Overflow::hidden(),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
        ],
    )
}

/// 固定目录图标尺寸，已有封面沿池化加载路径填充同一位置。
fn library_folder_cover_bundle(
    cover_hash: String,
    cover_loaded: bool,
    remote_context: Option<super::RemoteCoverContext>,
    folder_icon: impl Bundle,
) -> impl Bundle {
    (
        PooledCardCover {
            cover_hash,
            entity: Entity::PLACEHOLDER,
            loaded: cover_loaded,
            remote_context,
        },
        RetiredCardCover::default(),
        ImageNode::default(),
        Node {
            display: Display::Flex,
            width: Val::Px(40.0),
            height: Val::Px(40.0),
            flex_shrink: 0.0,
            border_radius: BorderRadius::all(Val::Px(14.0)),
            overflow: Overflow::clip(),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        children![(
            PooledCardCoverFallback,
            folder_icon,
            Node {
                width: Val::Px(16.0),
                height: Val::Px(16.0),
                ..Default::default()
            },
            Pickable::IGNORE,
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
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

fn library_folder_info_bundle(
    name: String,
    music_count: usize,
    children_count: usize,
    songs: String,
    folders: String,
) -> impl Bundle {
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
                PooledCardName,
                Text::new(name),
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
                    (PooledLibraryFolderMusicCount, folder_caption(music_count.to_string())),
                    folder_caption(songs),
                    (
                        PooledLibraryFolderChildrenStats,
                        Node {
                            display: if children_count > 0 {
                                Display::Flex
                            } else {
                                Display::None
                            },
                            align_items: AlignItems::Center,
                            column_gap: Val::Px(4.0),
                            ..default()
                        },
                        children![
                            folder_caption("·".into()),
                            (
                                PooledLibraryFolderChildrenCount,
                                folder_caption(children_count.to_string())
                            ),
                            folder_caption(folders),
                        ],
                    ),
                ],
            ),
        ],
    )
}

// ============================================================================
// Bundle
// ============================================================================

/// 池化卡片网格 Bundle
#[derive(Bundle)]
pub struct PooledCardGridBundle {
    pub config: PooledCardGrid,
    pub state: PooledCardGridState,
    pub binding: PooledCardGridBinding,
    pub scroll_position: ScrollPosition,
}

impl PooledCardGridBundle {
    pub fn new(total_count: usize, columns: usize, dims: CardDimensions) -> Self {
        let estimated_height = 800.0;
        let buffer_rows = 2usize;

        Self {
            config: PooledCardGrid {
                total_count,
                columns,
                buffer_rows,
                last_width: 0.0,
                dims,
                width_strategy: PooledCardGridWidthStrategy::Default,
                layout_kind: PooledCardLayoutKind::Standard,
            },
            state: PooledCardGridState {
                visible_range: initial_card_visible_range(total_count, columns, &dims),
                container_height: estimated_height,
                mobile_lock_state: Default::default(),
            },
            binding: PooledCardGridBinding::SelfOwned,
            scroll_position: ScrollPosition::default(),
        }
    }

    /// External 绑定：grid 自身不承担滚动，由外部滚动容器驱动。
    ///
    /// `scroll_owner` 是外部 `ScrollPosition` 持有者；`viewport_owner` 是
    /// 限制可见区几何的外部 viewport（通常同一实体）。
    pub fn external(
        total_count: usize,
        columns: usize,
        dims: CardDimensions,
        scroll_owner: Entity,
        viewport_owner: Entity,
    ) -> Self {
        let estimated_height = 800.0;
        Self {
            config: PooledCardGrid {
                total_count,
                columns,
                buffer_rows: 2usize,
                last_width: 0.0,
                dims,
                width_strategy: PooledCardGridWidthStrategy::Default,
                layout_kind: PooledCardLayoutKind::LibraryFolder,
            },
            state: PooledCardGridState {
                visible_range: initial_card_visible_range(total_count, columns, &dims),
                container_height: estimated_height,
                mobile_lock_state: Default::default(),
            },
            binding: PooledCardGridBinding::External {
                scroll_owner,
                viewport_owner,
            },
            scroll_position: ScrollPosition::default(),
        }
    }

    pub fn catalog(mut self, artist: bool) -> Self {
        self.config.layout_kind = if artist {
            PooledCardLayoutKind::CatalogArtist
        } else {
            PooledCardLayoutKind::CatalogAlbum
        };
        self
    }

    pub fn with_width_strategy(mut self, width_strategy: PooledCardGridWidthStrategy) -> Self {
        self.config.width_strategy = width_strategy;
        self
    }
}
