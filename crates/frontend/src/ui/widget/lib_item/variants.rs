use crate::ui::uses::scan_count::{
    RootStatKind, root_stats_values, use_folder_count, use_folder_scan, use_folder_summary, use_music_count,
    use_root_stat_value,
};
use bevy::picking::Pickable;
use bevy::{prelude::*, text::FontSize, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::library::{Library, RootLibraryScrapeStatsSnapshot};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBorderColor, ThemeHoverBackgroundColor, ThemeTextColor, tokens};

use super::super::catalog_cover::CatalogCover;
use super::cover::library_cover_bundle;
use super::{CatalogLibraryOpen, UiLibraryItem, WidgetLibItem};

pub(crate) fn catalog_library_row(
    name: &'static str,
    meta: lianyin_share::structs::library::LibraryMeta,
    endpoint_id: Option<String>,
    icon: bevy_resvg::prelude::UiSvg,
    copy: impl Bundle,
    action: impl Bundle,
) -> impl Bundle {
    let (button, hovered, tab_index, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-library-link");
    (
        Name::new(name),
        UiLibraryItem { meta, endpoint_id },
        ClassList::new("ordinary-library-row"),
        Node::default(),
        children![
            (
                CatalogLibraryOpen,
                button,
                hovered,
                tab_index,
                classes,
                Node::default(),
                children![catalog_library_icon(icon), copy],
            ),
            action,
        ],
    )
}

fn catalog_library_icon(icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ClassList::new("ordinary-library-icon"),
        Node::default(),
        Pickable::IGNORE,
        children![(
            icon,
            ClassList::new("button-icon"),
            Pickable::IGNORE,
            TextColor::default(),
            Node::default()
        )],
    )
}

pub(crate) fn catalog_library_copy(title: impl Bundle, summary: impl Bundle) -> impl Bundle {
    (
        ClassList::new("ordinary-library-copy"),
        Node::default(),
        children![title, summary],
    )
}

pub(crate) fn catalog_library_details_label(i18n: &crate::i18n::I18n, name: &str) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("name", name);
    i18n.t_args("library-card-details", &args)
}

pub(crate) fn catalog_library_source(source: impl Bundle) -> impl Bundle {
    (
        ClassList::new("ordinary-library-source"),
        Node::default(),
        children![source],
    )
}

#[derive(Component)]
pub(super) struct LibraryName;
#[derive(Component)]
pub(super) struct LibraryPath;

#[derive(Component, Clone, PartialEq, Eq)]
pub(super) struct LocalLibraryActions {
    pub source: Option<lianyin_share::structs::sharing::ContentSource>,
    pub music_count: u64,
}

impl LocalLibraryActions {
    fn from_library(lib: &Library) -> Self {
        Self {
            source: lib.private.source.clone(),
            music_count: lib.stats.music_count,
        }
    }
}

fn display_path_text(lib: &Library, default_path_label: &str) -> String {
    if let Some(source) = &lib.private.source {
        crate::ui::source_label::SourceLabel::source(source).initial_text()
    } else if let Some(source) = &lib.private.external {
        match source.kind {
            lianyin_share::structs::external_source::ExternalSourceKind::Navidrome => "Navidrome",
            lianyin_share::structs::external_source::ExternalSourceKind::WebDav => "WebDAV",
        }
        .to_string()
    } else if lib.private.is_default {
        default_path_label.to_string()
    } else {
        lib.meta.path.clone()
    }
}

fn readonly_library_card_shell<Main, Actions>(name: &str, main: Main, actions: Actions) -> impl Bundle
where
    Main: Bundle,
    Actions: Bundle,
{
    (
        Name::new(name.to_string()),
        Node {
            align_items: AlignItems::Center,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            padding: UiRect::axes(Val::Px(8.0), Val::Px(16.0)),
            border: UiRect::bottom(Val::Px(1.0)),
            ..default()
        },
        ThemeHoverBackgroundColor::new(tokens::TRANSPARENT, tokens::TRANSPARENT),
        ThemeBorderColor(tokens::BORDER),
        children![main, actions],
    )
}

fn library_info_bundle(
    name_str: String,
    path_str: String,
    source: Option<lianyin_share::structs::sharing::ContentSource>,
    stats_row: impl Bundle,
) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            min_width: Val::Px(0.0),
            overflow: Overflow::clip(),
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(2.0),
            ..default()
        },
        children![
            (
                LibraryName,
                ClassList::new("library-card-title"),
                Text::new(name_str),
                TextLayout::linebreak(LineBreak::WordOrCharacter),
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
                LibraryPath,
                ClassList::new("library-card-path"),
                source
                    .map(|source| crate::ui::source_label::SourceLabel::source(&source))
                    .unwrap_or_else(|| crate::ui::source_label::SourceLabel::new("", &path_str)),
                Text::new(path_str),
                TextLayout {
                    linebreak: LineBreak::NoWrap,
                    ..Default::default()
                },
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
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            stats_row,
        ],
    )
}

#[cfg(test)]
mod tests {

    use lianyin_share::structs::library::{Library, LibraryMeta, LibraryPrivate};

    use super::display_path_text;

    #[test]
    fn default_library_uses_internal_path_label() {
        let library = Library {
            meta: LibraryMeta {
                path: "/Users/demo/Music".to_string(),
                ..Default::default()
            },
            private: LibraryPrivate {
                is_default: true,
                ..Default::default()
            },
            ..Default::default()
        };

        assert_eq!(display_path_text(&library, "内部路径"), "内部路径");
    }

    #[test]
    fn non_default_library_keeps_original_path() {
        let library = Library {
            meta: LibraryMeta {
                path: "/Users/demo/Music".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };

        assert_eq!(display_path_text(&library, "内部路径"), "/Users/demo/Music");
    }
}

impl WidgetLibItem {
    fn standard_card_parts(
        &self,
        lib: &Library,
        default_path_label: &str,
        i18n: &crate::i18n::I18n,
    ) -> (impl Bundle + use<>, impl Bundle + use<>) {
        let enter_icon = (
            self.icons.chevron_right().clone(),
            Node {
                width: Val::Px(20.0),
                height: Val::Px(20.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_SECONDARY),
        );

        let name_str = crate::ui::display_name::library_display_name(i18n, &lib);
        let path_str = display_path_text(lib, default_path_label);
        let music_count = lib.stats.music_count;
        let children_count = lib.stats.children_count;
        let is_scanning = lib.private.is_scanning;
        let meta_id = lib.meta.id.clone();

        let icons_c = self.icons.clone();

        let icon_node = Node {
            width: Val::Px(13.0),
            height: Val::Px(13.0),
            ..Default::default()
        };

        let stats_row = (
            Node {
                align_items: AlignItems::Center,
                margin: UiRect::top(Val::Px(2.0)),
                flex_wrap: FlexWrap::Wrap,
                ..default()
            },
            ThemeTextColor(tokens::TEXT_TERTIARY),
            children![
                (
                    Node {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(3.0),
                        ..default()
                    },
                    children![
                        (icons_c.music(), icon_node.clone(), ThemeTextColor(tokens::TEXT_MUTED)),
                        use_music_count(
                            music_count,
                            meta_id.clone(),
                            (
                                TextFont {
                                    font_size: FontSize::Px(12.0),
                                    ..Default::default()
                                },
                                ThemeTextColor(tokens::TEXT_TERTIARY),
                            ),
                        ),
                    ],
                ),
                (
                    Text::new("·"),
                    ClassList::new("library-card-folders"),
                    TextFont {
                        font_size: FontSize::Px(10.0),
                        ..Default::default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                    Node {
                        margin: UiRect::horizontal(Val::Px(6.0)),
                        ..Default::default()
                    },
                ),
                (
                    ClassList::new("library-card-folders"),
                    Node {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(3.0),
                        ..default()
                    },
                    children![
                        (
                            icons_c.folder_open(),
                            icon_node.clone(),
                            ThemeTextColor(tokens::TEXT_MUTED)
                        ),
                        use_folder_count(
                            children_count,
                            meta_id.clone(),
                            (
                                TextFont {
                                    font_size: FontSize::Px(12.0),
                                    ..Default::default()
                                },
                                ThemeTextColor(tokens::TEXT_TERTIARY),
                            ),
                        ),
                    ],
                ),
                (
                    Node {
                        align_items: AlignItems::Center,
                        row_gap: Val::Px(4.0),
                        column_gap: Val::Px(4.0),
                        margin: UiRect::left(Val::Px(8.0)),
                        ..default()
                    },
                    children![use_folder_scan(is_scanning, meta_id, i18n.t("library-card-scanning"))],
                ),
            ],
        );

        let cover = (
            library_cover_bundle(self.icons.clone(), lib.meta.cover_hash.clone(), None, 48.0),
            ClassList::new("ordinary-home-media-cover"),
        );

        let info = library_info_bundle(name_str, path_str, lib.private.source.clone(), stats_row);

        let main = (
            Name::new("lib_item_main"),
            ClassList::new("ordinary-home-library-main"),
            Node {
                align_items: AlignItems::Center,
                row_gap: Val::Px(12.0),
                column_gap: Val::Px(12.0),
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                min_width: Val::Px(0.0),
                ..default()
            },
            children![cover, info],
        );

        let actions = (
            Node {
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                flex_shrink: 0.0,
                ..default()
            },
            children![enter_icon],
        );

        (main, actions)
    }

    /// 使用向导等只读位置复用正式音乐库卡片视觉，不携带导航、焦点或业务目标。
    pub(crate) fn new_readonly(
        &self,
        lib: &Library,
        default_path_label: &str,
        i18n: &crate::i18n::I18n,
    ) -> impl Bundle + use<> {
        let (main, _actions) = self.standard_card_parts(lib, default_path_label, i18n);

        readonly_library_card_shell("lib_item_readonly", main, ())
    }

    pub fn new_local(
        &self,
        lib: Library,
        default_path_label: &str,
        i18n: &crate::i18n::I18n,
        root_stats: Option<RootLibraryScrapeStatsSnapshot>,
    ) -> impl Bundle + use<> {
        let subscription = lib.private.source.clone();
        let stats = root_stats.as_ref().filter(|_| subscription.is_none());
        let total = root_stats_values(stats, lib.stats.music_count)[0];
        let scanning = stats.map_or(lib.private.is_scanning, |stats| stats.is_busy);
        let id = lib.meta.id.clone();
        let name = crate::ui::display_name::library_display_name(i18n, &lib);
        let path = display_path_text(&lib, default_path_label);
        let icon = if subscription.is_some() || lib.private.external.is_some() {
            self.icons.library_big()
        } else {
            self.icons.folder()
        };
        let source_label = subscription
            .as_ref()
            .map(crate::ui::source_label::SourceLabel::source)
            .unwrap_or_else(|| crate::ui::source_label::SourceLabel::new("", &path));
        let mutable_counts = subscription.is_none() && lib.private.external.is_none();
        let count_style = || (ClassList::new("ordinary-library-caption"), Pickable::IGNORE);
        let stats_i18n = i18n.clone();
        let summary = (
            Node::default(),
            ClassList::new("ordinary-library-summary"),
            children![
                catalog_library_source((
                    LibraryPath,
                    source_label,
                    Text::new(path),
                    TextLayout::no_wrap(),
                    ClassList::new("ordinary-library-caption"),
                    Pickable::IGNORE,
                )),
                (
                    ClassList::new("ordinary-library-count"),
                    Node::default(),
                    Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
                        let style = (ClassList::new("ordinary-library-caption"), Pickable::IGNORE);
                        if mutable_counts {
                            parent.spawn(use_root_stat_value(total, id.clone(), RootStatKind::Total, style));
                        } else {
                            parent.spawn(use_music_count(total, id.clone(), style));
                        }
                        parent.spawn((
                            Text::new(stats_i18n.t("library-card-songs")),
                            ClassList::new("ordinary-library-caption"),
                            Pickable::IGNORE,
                        ));
                        if !mutable_counts {
                            parent.spawn((
                                crate::ui::widget::catalog_update_dialog::target_status(
                                    lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(id),
                                    subscription,
                                    &stats_i18n,
                                ),
                                bevy::text::LineHeight::Px(18.0),
                                Pickable::IGNORE,
                            ));
                        }
                    })),
                ),
                use_folder_summary(
                    lib.stats.children_count,
                    lib.meta.id.clone(),
                    i18n.t("library-card-folders"),
                    count_style()
                ),
                (
                    use_folder_scan(scanning, lib.meta.id.clone(), i18n.t("library-card-scanning")),
                    bevy::text::LineHeight::Px(18.0),
                    Pickable::IGNORE,
                ),
            ],
        );
        let action_label = catalog_library_details_label(i18n, &name);
        (
            LocalLibraryActions::from_library(&lib),
            catalog_library_row(
                "lib_item_shared",
                lib.meta.clone(),
                None,
                icon,
                catalog_library_copy(
                    (
                        LibraryName,
                        Text::new(name),
                        TextLayout::no_wrap(),
                        Node::default(),
                        ClassList::new("ordinary-library-name"),
                        Pickable::IGNORE,
                    ),
                    summary,
                ),
                (
                    Name::new("local_library_details"),
                    Node::default(),
                    ds::icon_button_bundle(action_label, self.icons.more(), ButtonKind::Ghost),
                    observe(super::actions::open_local_library_actions),
                ),
            ),
        )
    }
}

/// Patch the actual retained card; action data lives on its owner, not in a spawn closure.
pub(crate) fn patch_local_library_card(
    world: &mut World,
    entity: Entity,
    lib: &Library,
    default_path_label: &str,
    i18n: &crate::i18n::I18n,
    root_stats: Option<&RootLibraryScrapeStatsSnapshot>,
) {
    let state = LocalLibraryActions::from_library(lib);
    if world
        .get::<LocalLibraryActions>(entity)
        .is_some_and(|current| current != &state)
    {
        world.entity_mut(entity).insert(state);
    }
    if let Some(mut item) = world.get_mut::<UiLibraryItem>(entity) {
        if item.meta != lib.meta {
            item.meta.clone_from(&lib.meta);
        }
    }
    let name = crate::ui::display_name::library_display_name(i18n, lib);
    let path = display_path_text(lib, default_path_label);
    let stats = root_stats_values(root_stats, lib.stats.music_count);
    let descendants: Vec<_> = world
        .query::<&Children>()
        .query(world)
        .iter_descendants(entity)
        .collect();
    for child in descendants {
        if let Some(cover) = world.get::<CatalogCover>(child) {
            if !cover.matches(&lib.meta.cover_hash, None) {
                CatalogCover::bind(world, child, lib.meta.cover_hash.clone(), None);
            }
            continue;
        }
        crate::ui::widget::catalog_update_dialog::refresh_target_source(
            world,
            child,
            lib.private.source.as_ref(),
            i18n,
        );
        let next = if world.get::<LibraryName>(child).is_some() {
            Some(name.clone())
        } else if world.get::<LibraryPath>(child).is_some() {
            if let Some(source) = &lib.private.source {
                let label = crate::ui::source_label::SourceLabel::source(source);
                let text = label.text(world);
                if world.get::<crate::ui::source_label::SourceLabel>(child) != Some(&label) {
                    world.entity_mut(child).insert(label);
                }
                Some(text)
            } else {
                world.entity_mut(child).remove::<crate::ui::source_label::SourceLabel>();
                Some(path.clone())
            }
        } else if let Some(stat) = world.get::<crate::ui::uses::scan_count::UiRootStats>(child) {
            Some(
                stats[match stat.kind {
                    RootStatKind::Total => 0,
                    RootStatKind::Direct => 1,
                    RootStatKind::Completed => 2,
                    RootStatKind::Failed => 3,
                }]
                .to_string(),
            )
        } else if world.get::<crate::ui::uses::scan_count::UiMusicCount>(child).is_some() {
            Some(lib.stats.music_count.to_string())
        } else if let Some(count) = world.get::<crate::ui::uses::scan_count::UiFolderCount>(child) {
            Some(count.text(lib.stats.children_count))
        } else if world.get::<crate::ui::uses::scan_count::UiFolderScan>(child).is_some() {
            crate::ui::uses::scan_count::update_scan_status(
                world.entity_mut(child).as_mutable(),
                root_stats.map_or(lib.private.is_scanning, |stats| stats.is_busy),
            );
            None
        } else {
            None
        };
        if let Some(next) = next {
            if let Some(mut text) = world.get_mut::<Text>(child) {
                if text.as_str() != next {
                    text.0 = next;
                }
            }
        }
    }
}
