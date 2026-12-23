//! 歌单卡片 Bundle 构建

use bevy::{prelude::*, ui::widget::ImageNode, ui_widgets::Button};
use lianyin_share::structs::{
    musiclist_display::MusicListDisplayMeta,
    sharing::{
        AvailabilityState, ContentSyncState, FavoriteAccessState, FavoriteSourceState, FavoritedSyncMetaDto,
        SubscriptionState,
    },
};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use crate::ui::widget::{
    card_grid::{CardGridItem, CardItemShellResponsiveLayout},
    catalog_preview as preview,
    pooled_card_grid::{PooledCardCover, PooledCardCoverFallback, RemoteCoverContext},
};

use super::favorite_sync_projection::track_resolution_is_complete;

#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub(crate) struct MusiclistCardTarget(pub String);

#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub(super) struct RemoteMusiclistCardTarget {
    pub(super) endpoint_id: String,
    pub(super) musiclist_id: String,
}

#[derive(Component, Debug, Clone, Copy, Default)]
pub(super) struct MusiclistCardControl;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::ui::view) struct MusiclistCardDisplayData {
    pub musiclist_id: String,
    pub name: String,
    pub count: usize,
    pub count_label: String,
    pub resolved_cover_hash: String,
    pub shared: bool,
    pub remote_context: Option<RemoteCoverContext>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FavoriteCardAction {
    Refreshable,
    SourceDeleted,
}

#[derive(Component)]
struct MusiclistCardName;
#[derive(Component)]
struct MusiclistCardStatistics;

const MUSICLIST_CARD_LAYOUT: CardItemShellResponsiveLayout = CardItemShellResponsiveLayout {
    desktop_padding: 0.0,
    mobile_padding: 0.0,
    desktop_radius: 8.0,
    mobile_radius: 8.0,
};

fn musiclist_card_shell(is_mobile: bool) -> impl Bundle {
    let padding = if is_mobile {
        MUSICLIST_CARD_LAYOUT.mobile_padding
    } else {
        MUSICLIST_CARD_LAYOUT.desktop_padding
    };
    let radius = if is_mobile {
        MUSICLIST_CARD_LAYOUT.mobile_radius
    } else {
        MUSICLIST_CARD_LAYOUT.desktop_radius
    };

    (
        CardGridItem,
        MUSICLIST_CARD_LAYOUT,
        Name::new("musiclist_card_shell"),
        Button,
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            padding: UiRect::all(Val::Px(padding)),
            border_radius: BorderRadius::all(Val::Px(radius)),
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::TRANSPARENT),
    )
}

fn readonly_musiclist_card_shell(is_mobile: bool) -> impl Bundle {
    let padding = if is_mobile {
        MUSICLIST_CARD_LAYOUT.mobile_padding
    } else {
        MUSICLIST_CARD_LAYOUT.desktop_padding
    };
    let radius = if is_mobile {
        MUSICLIST_CARD_LAYOUT.mobile_radius
    } else {
        MUSICLIST_CARD_LAYOUT.desktop_radius
    };

    (
        CardGridItem,
        MUSICLIST_CARD_LAYOUT,
        Name::new("musiclist_card_readonly_shell"),
        Node {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            padding: UiRect::all(Val::Px(padding)),
            border_radius: BorderRadius::all(Val::Px(radius)),
            ..Default::default()
        },
        ThemeBackgroundColor(tokens::TRANSPARENT),
    )
}

fn sync_meta_is_refreshable(meta: &FavoritedSyncMetaDto) -> bool {
    if matches!(
        meta.content_sync_state,
        ContentSyncState::Dirty | ContentSyncState::SyncFailed
    ) {
        return true;
    }
    if meta.availability_state == AvailabilityState::SourceOffline
        || meta.access_state != FavoriteAccessState::Allowed
        || meta.source_state == FavoriteSourceState::NotShared
    {
        return true;
    }
    if meta.subscription_state == SubscriptionState::PendingSubscribe {
        return true;
    }
    if meta.last_sync_error.is_some() {
        return true;
    }
    meta.last_track_resolution
        .as_ref()
        .is_some_and(|summary| !track_resolution_is_complete(summary))
}

pub(super) fn favorite_card_action(meta: &FavoritedSyncMetaDto) -> Option<FavoriteCardAction> {
    if meta.source_state == FavoriteSourceState::SourceDeleted {
        return Some(FavoriteCardAction::SourceDeleted);
    }
    if sync_meta_is_refreshable(meta) {
        return Some(FavoriteCardAction::Refreshable);
    }
    None
}

pub(in crate::ui::view) fn musiclist_card_display_data(
    meta: &MusicListDisplayMeta,
    i18n: &crate::i18n::I18n,
    origin: Option<(&str, &str)>,
) -> MusiclistCardDisplayData {
    MusiclistCardDisplayData {
        musiclist_id: meta.music_list.id.clone(),
        name: crate::ui::display_name::musiclist_display_name(i18n, &meta.music_list, origin),
        count: meta.music_list.music_count as usize,
        count_label: crate::ui::view::music::track_count(i18n, meta.music_list.music_count as u64),
        resolved_cover_hash: meta.resolved_cover_hash.clone(),
        shared: meta.music_list.shared,
        remote_context: None,
    }
}

pub(super) fn musiclist_card_display_data_with_remote_context(
    meta: &MusicListDisplayMeta,
    remote_context: Option<RemoteCoverContext>,
    i18n: &crate::i18n::I18n,
) -> MusiclistCardDisplayData {
    let mut data = musiclist_card_display_data(
        meta,
        i18n,
        remote_context
            .as_ref()
            .map(|context| (context.endpoint_id.as_str(), context.remote_library_id.as_str())),
    );
    data.remote_context = remote_context;
    data
}

#[cfg(test)]
pub(super) fn musiclist_card_cover_hash(meta: &MusicListDisplayMeta) -> &str {
    meta.resolved_cover_hash.as_str()
}

/// Cover and two-line caption shared by the catalog and the read-only guide.
fn musiclist_card_body_bundle(
    data: MusiclistCardDisplayData,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    status_icon: Option<bevy_resvg::prelude::UiSvg>,
) -> impl Bundle {
    Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
        let mut cover = parent.spawn((
            Name::new("musiclist_card_cover"),
            ImageNode::default(),
            Node {
                width: Val::Percent(100.0),
                aspect_ratio: Some(1.0),
                border_radius: BorderRadius::all(Val::Px(8.0)),
                overflow: Overflow::clip(),
                margin: UiRect::bottom(Val::Px(8.0)),
                flex_shrink: 0.0,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            ThemeBackgroundColor(tokens::BG_TERTIARY),
            children![(
                PooledCardCoverFallback,
                icons.list(),
                Node {
                    width: Val::Px(32.0),
                    height: Val::Px(32.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            )],
        ));
        let entity = cover.id();
        cover.insert(PooledCardCover {
            loaded: data.resolved_cover_hash.is_empty(),
            cover_hash: data.resolved_cover_hash,
            entity,
            remote_context: data.remote_context,
        });

        parent.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(2.0),
                min_height: Val::Px(44.0),
                margin: UiRect::bottom(Val::Px(4.0)),
                padding: UiRect::horizontal(Val::Px(2.0)),
                overflow: Overflow::clip(),
                ..default()
            },
            bevy_flair::prelude::ClassList::new("ordinary-musiclist-caption"),
            Children::spawn(SpawnWith(move |caption: &mut ChildSpawner| {
                caption.spawn((
                    Node {
                        min_width: Val::ZERO,
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(4.0),
                        ..default()
                    },
                    Children::spawn(SpawnWith(move |title: &mut ChildSpawner| {
                        title.spawn((
                            MusiclistCardName,
                            Text::new(data.name),
                            TextLayout::no_wrap(),
                            Node {
                                flex_grow: 1.0,
                                min_width: Val::ZERO,
                                overflow: Overflow::clip(),
                                ..default()
                            },
                            ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                            bevy::text::LineHeight::RelativeToFont(1.5),
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                        ));
                        if let Some(icon) = status_icon {
                            title.spawn((
                                icon,
                                Node {
                                    width: Val::Px(14.0),
                                    height: Val::Px(14.0),
                                    flex_shrink: 0.0,
                                    ..default()
                                },
                            ));
                        }
                    })),
                ));
                caption.spawn((
                    MusiclistCardStatistics,
                    Text::new(data.count_label),
                    TextLayout::no_wrap(),
                    ui_widget::ui_text_font(12.0),
                    bevy::text::LineHeight::RelativeToFont(1.5),
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            })),
        ));
    }))
}

pub(super) fn musiclist_card_bundle(
    data: MusiclistCardDisplayData,
    is_mobile: bool,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    status_icon: Option<bevy_resvg::prelude::UiSvg>,
) -> impl Bundle {
    (
        musiclist_card_shell(is_mobile),
        musiclist_card_body_bundle(data, icons, status_icon),
    )
}

pub(super) fn navigable_musiclist_card_bundle(
    data: MusiclistCardDisplayData,
    is_mobile: bool,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    status_icon: Option<bevy_resvg::prelude::UiSvg>,
) -> impl Bundle {
    (
        MusiclistCardTarget(data.musiclist_id.clone()),
        musiclist_card_bundle(data, is_mobile, icons, status_icon),
    )
}

fn home_data(
    meta: &MusicListDisplayMeta,
    i18n: &crate::i18n::I18n,
    owner: Option<&str>,
) -> (MusiclistCardDisplayData, bool) {
    let mut data = musiclist_card_display_data(meta, i18n, owner.map(|owner| (owner, meta.music_list.id.as_str())));
    let liked = owner.is_some_and(|id| data.musiclist_id.strip_suffix(":Favorites") == Some(id));
    if liked {
        data.resolved_cover_hash.clear();
    }
    (data, liked)
}

pub(crate) fn home_local_musiclist_card_bundle(
    meta: &MusicListDisplayMeta,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
    owner: Option<&str>,
) -> impl Bundle + use<> {
    let (data, liked) = home_data(meta, i18n, owner);
    (
        preview::row(),
        MusiclistCardTarget(data.musiclist_id),
        Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
            let mut cover = row.spawn((
                ImageNode::default(),
                bevy_flair::prelude::ClassList::new("ordinary-home-media-cover"),
                Node {
                    width: Val::Px(36.0),
                    height: Val::Px(36.0),
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    overflow: Overflow::clip(),
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                children![(
                    PooledCardCoverFallback,
                    if liked { icons.heart_filled() } else { icons.list() },
                    Node {
                        width: Val::Px(16.0),
                        height: Val::Px(16.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED)
                )],
            ));
            let entity = cover.id();
            cover.insert(PooledCardCover {
                cover_hash: data.resolved_cover_hash.clone(),
                entity,
                loaded: data.resolved_cover_hash.is_empty(),
                remote_context: None,
            });
            row.spawn((ui_widget::flex_text_clip_node(), Pickable::IGNORE))
                .with_child((MusiclistCardName, preview::title(data.name)));
            row.spawn((MusiclistCardStatistics, preview::count(data.count_label)));
        })),
    )
}

/// Update the Home variant in place; navigation remains bound to its stable ID.
pub(crate) fn patch_home_local_musiclist_card(
    world: &mut World,
    entity: Entity,
    meta: &MusicListDisplayMeta,
    i18n: &crate::i18n::I18n,
    owner: Option<&str>,
) {
    let (data, _) = home_data(meta, i18n, owner);
    patch_musiclist_card(world, entity, &data);
}

/// Shared body of the ordinary Home/local/favorite/remote card variants.
pub(super) fn patch_musiclist_card(world: &mut World, entity: Entity, data: &MusiclistCardDisplayData) {
    let mut children_query = world.query::<&Children>();
    let descendants: Vec<_> = children_query.query(world).iter_descendants(entity).collect();
    for child in descendants {
        if world.get::<MusiclistCardName>(child).is_some() {
            if let Some(mut text) = world.get_mut::<Text>(child) {
                if text.as_str() != data.name {
                    text.0.clone_from(&data.name);
                }
            }
        }
        if world.get::<MusiclistCardStatistics>(child).is_some() {
            if let Some(mut text) = world.get_mut::<Text>(child) {
                if text.0 != data.count_label {
                    text.0.clone_from(&data.count_label);
                }
                continue;
            }
        }
        if let Some(mut cover) = world.get_mut::<PooledCardCover>(child) {
            if cover.remote_context != data.remote_context {
                cover.remote_context.clone_from(&data.remote_context);
            }
        }
        let cover_changed = world
            .get::<PooledCardCover>(child)
            .is_some_and(|cover| cover.cover_hash != data.resolved_cover_hash);
        if cover_changed {
            if let Some(mut cover) = world.get_mut::<PooledCardCover>(child) {
                cover.cover_hash.clone_from(&data.resolved_cover_hash);
                cover.loaded = cover.cover_hash.is_empty();
            }
            if let Some(mut image) = world.get_mut::<ImageNode>(child) {
                if image.image != Handle::default() {
                    image.image = Handle::default();
                }
                if image.rect.is_some() {
                    image.rect = None;
                }
            }
            let fallbacks: Vec<_> = world
                .get::<Children>(child)
                .into_iter()
                .flat_map(|children| children.iter())
                .filter(|entity| world.get::<PooledCardCoverFallback>(*entity).is_some())
                .collect();
            for fallback in fallbacks {
                if let Some(mut visibility) = world.get_mut::<Visibility>(fallback) {
                    if *visibility != Visibility::Inherited {
                        *visibility = Visibility::Inherited;
                    }
                }
            }
        }
    }
}

/// 使用向导中的本地普通歌单只读投影。复用正式歌单卡片，但不暴露详情页导航。
pub(in crate::ui::view) fn onboarding_local_musiclist_card_bundle(
    data: MusiclistCardDisplayData,
    is_mobile: bool,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle + use<> {
    (
        readonly_musiclist_card_shell(is_mobile),
        musiclist_card_body_bundle(data, icons, None),
    )
}

/// 主页“导入歌单”动作卡沿用歌单卡的壳，但不构造虚假的歌单 ID/DTO。
pub(super) fn remote_musiclist_card_bundle(
    data: MusiclistCardDisplayData,
    endpoint_id: String,
    is_mobile: bool,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle {
    (
        RemoteMusiclistCardTarget {
            endpoint_id,
            musiclist_id: data.musiclist_id.clone(),
        },
        musiclist_card_bundle(data, is_mobile, icons, None),
    )
}

#[cfg(test)]
mod tests {
    use bevy::{asset::AssetPlugin, prelude::*};
    use bevy_resvg::prelude::SvgPlugin;
    use lianyin_share::structs::sharing::{
        AvailabilityState, ContentSyncState, FavoriteAccessState, FavoriteSourceState, FavoritedSyncMetaDto,
        SubscriptionState, SyncErrorKind, TrackResolutionSummary,
    };

    use super::{
        FavoriteCardAction, MusiclistCardDisplayData, MusiclistCardTarget, RemoteMusiclistCardTarget,
        favorite_card_action, musiclist_card_bundle, navigable_musiclist_card_bundle, remote_musiclist_card_bundle,
    };

    fn sample_card() -> MusiclistCardDisplayData {
        MusiclistCardDisplayData {
            musiclist_id: "musiclist-1".to_string(),
            name: "Local".to_string(),
            count: 1,
            count_label: "1 track".into(),
            resolved_cover_hash: "resolved-cover".to_string(),
            shared: false,
            remote_context: None,
        }
    }

    fn sync_meta() -> FavoritedSyncMetaDto {
        FavoritedSyncMetaDto::default()
    }

    fn partial_tracks() -> TrackResolutionSummary {
        TrackResolutionSummary {
            total_count: 3,
            resolved_count: 2,
            unavailable_count: 1,
        }
    }

    #[test]
    fn favorite_card_action_only_deleted_source_blocks_refresh() {
        let deleted = FavoritedSyncMetaDto {
            source_state: FavoriteSourceState::SourceDeleted,
            ..sync_meta()
        };
        assert_eq!(favorite_card_action(&deleted), Some(FavoriteCardAction::SourceDeleted));
        for meta in [
            FavoritedSyncMetaDto {
                access_state: FavoriteAccessState::AccessRevoked,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                access_state: FavoriteAccessState::PermissionDenied,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                source_state: FavoriteSourceState::NotShared,
                ..sync_meta()
            },
        ] {
            assert_eq!(favorite_card_action(&meta), Some(FavoriteCardAction::Refreshable));
        }
    }

    #[test]
    fn favorite_card_action_returns_refreshable_for_recoverable_reasons() {
        let cases = [
            FavoritedSyncMetaDto {
                content_sync_state: ContentSyncState::Dirty,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                content_sync_state: ContentSyncState::SyncFailed,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                availability_state: AvailabilityState::SourceOffline,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                subscription_state: SubscriptionState::PendingSubscribe,
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                last_sync_error: Some(SyncErrorKind::SnapshotFailed),
                ..sync_meta()
            },
            FavoritedSyncMetaDto {
                last_track_resolution: Some(partial_tracks()),
                ..sync_meta()
            },
        ];

        for meta in cases {
            assert_eq!(favorite_card_action(&meta), Some(FavoriteCardAction::Refreshable));
        }
    }

    #[test]
    fn favorite_card_action_treats_every_incomplete_track_resolution_as_refreshable() {
        let meta = FavoritedSyncMetaDto {
            last_track_resolution: Some(TrackResolutionSummary {
                total_count: 2,
                resolved_count: 3,
                unavailable_count: 0,
            }),
            ..sync_meta()
        };

        assert_eq!(favorite_card_action(&meta), Some(FavoriteCardAction::Refreshable));
    }

    #[test]
    fn favorite_card_action_keeps_retry_for_historical_denial() {
        for last_sync_error in [SyncErrorKind::PermissionDenied, SyncErrorKind::AccessRevoked] {
            let meta = FavoritedSyncMetaDto {
                last_sync_error: Some(last_sync_error),
                ..sync_meta()
            };
            assert_eq!(favorite_card_action(&meta), Some(FavoriteCardAction::Refreshable));
        }
    }

    #[test]
    fn favorite_card_action_returns_none_for_healthy_sync_meta() {
        let meta = sync_meta();

        assert_eq!(favorite_card_action(&meta), None);
    }

    #[test]
    fn navigable_bundle_adds_navigation_marker_but_plain_bundle_does_not() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin);

        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);

        let plain_card = app
            .world_mut()
            .spawn(musiclist_card_bundle(sample_card(), false, icons.clone(), None))
            .id();
        let navigable_card = app
            .world_mut()
            .spawn(navigable_musiclist_card_bundle(sample_card(), false, icons, None))
            .id();

        assert!(!app.world().entity(plain_card).contains::<MusiclistCardTarget>());
        assert!(app.world().entity(navigable_card).contains::<MusiclistCardTarget>());
    }

    #[test]
    fn remote_musiclist_card_navigation_bundle_carries_remote_identity_only() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin);

        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);
        let remote_card = app
            .world_mut()
            .spawn(remote_musiclist_card_bundle(
                sample_card(),
                "endpoint-a".to_string(),
                false,
                icons,
            ))
            .id();

        let target = app
            .world()
            .get::<RemoteMusiclistCardTarget>(remote_card)
            .expect("remote card should carry endpoint and remote musiclist identity");
        assert_eq!(target.endpoint_id, "endpoint-a");
        assert_eq!(target.musiclist_id, "musiclist-1");
        assert!(
            !app.world().entity(remote_card).contains::<MusiclistCardTarget>(),
            "remote identity must not enter the local-detail route before materialization"
        );
    }

    #[test]
    fn musiclist_card_bundle_fills_current_grid_track() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin);

        let asset_server = app.world().resource::<AssetServer>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(asset_server);

        let card = app
            .world_mut()
            .spawn(musiclist_card_bundle(sample_card(), false, icons, None))
            .id();

        let node = app.world().entity(card).get::<Node>().expect("musiclist card node");
        assert_eq!(node.width, Val::Percent(100.0));
    }
}
