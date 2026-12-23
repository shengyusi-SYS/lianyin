//! 歌单详情与曲目共用滚动视口，拖动指示器保持在虚拟列表内。

use super::catalog_detail;
use crate::router_setup::*;
use crate::ui::{source_label::SourceLabel, widget::catalog_cover::CatalogCover};
use crate::{
    invoke_sender::InvokeSender,
    plugin::AsyncTask,
    plugin::svg_icon::ResSvgIcons,
    router_setup::R_MUSICLISTS,
    ui::ui_event::{FavoritedContentChanged, MusiclistChangedEvent, NetworkRelationshipsRefreshed},
    ui::view::musiclist_detail_dialog::{
        LoadedRemoteMusiclistDetail, MusiclistDetailDialogTarget, OpenMusiclistDetailDialog,
    },
    ui::widget::{
        music_item_menu::{MusicItemRemoveTarget, MusiclistRefreshRequested, RemoveMusicItemRequested},
        pooled_music_list::{
            CATALOG_MUSIC_ITEM_GAP, CATALOG_MUSIC_ITEM_HEIGHT, MusicListDataSource, MusicRows, PooledPlaylistDragHandle,
        },
    },
};
use anyhow::Result;
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    picking::events::{PointerCancel, PointerDragDrop, PointerDragEnd, PointerDragOver, PointerDragStart},
    prelude::*,
};
use lianyin_share::structs::{
    emit::{FavoriteContentUpdateKind, MusiclistChangeKind},
    invoke::{
        GetListTracksInvoke, GetMusiclistEntriesInvoke, GetMusiclistInvoke, InvokeSenderTrait, LianYinlistInvoke,
        MoveMusiclistEntryInvoke, RemoveMusiclistEntryInvoke,
    },
    music_list::{ListKind, MusicList, MusicListId, SortField, SortOrder, SourceType},
    playlist_order::PlaylistMoveTarget,
    sharing::{SharedContentMode, SharedContentType},
};
use std::collections::HashSet;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{
    NeedRebind, PooledListBundle, PooledListItem, TapActivate, ThemeBackgroundColor, ThemeTextColor,
    controls::toast::ShowToast, tokens,
};

#[path = "musiclist/dialogs.rs"]
mod dialogs;
#[path = "musiclist/loading.rs"]
mod loading;

pub(crate) use dialogs::OpenDeleteMusiclistDialog;
use dialogs::{NavigateAfterAction, on_confirm_delete, on_navigate_after_action, on_open_delete_dialog};

#[derive(Component)]
pub(crate) struct MusiclistCurrentSort {
    musiclist_id: MusicListId,
    render_generation: u64,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
struct MusiclistStatistics {
    count: usize,
    duration_ms: u64,
}

#[derive(Component)]
struct MusiclistStatisticsOwner(Entity);

fn sync_statistics_from_source(
    router: Option<Res<PageNavigationState>>,
    mut active: Local<Option<Entity>>,
    sources: Query<Ref<MusicListDataSource>, With<MusiclistCurrentSort>>,
    statistics: Query<(Entity, Ref<MusiclistStatistics>, &MusiclistStatisticsOwner)>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let page = router.as_deref().and_then(|router| router.current()?.instance());
    let resumed = *active != page;
    *active = page;
    let Some(page) = page else { return };
    let Ok(source) = sources.get(page) else { return };
    for (entity, current, owner) in &statistics {
        if owner.0 != page || (!resumed && !source.is_changed() && !current.is_added()) {
            continue;
        }
        let next = MusiclistStatistics {
            count: source.items.len(),
            duration_ms: source.items.iter().map(|item| u64::from(item.music.duration_ms)).sum(),
        };
        if *current != next {
            commands.entity(entity).insert((
                next,
                Text::new(super::music::catalog_track_summary(&i18n, next.count, next.duration_ms)),
            ));
        }
    }
}

/// Page identity resolved from the local owner, independent of whether it has rows.
#[derive(Component)]
struct DefaultFavoritesDetail;

// ── 标记组件 ──

/// 歌单容器组件，用于双击播放
#[derive(Component)]
#[allow(dead_code)]
pub struct UiMusiclistContainer {
    pub musiclist_id: MusicListId,
}

/// 播放全部按钮标记
#[derive(Component)]
struct MusiclistPlayAllBtn {
    musiclist_id: MusicListId,
}

#[derive(Component)]
struct MusiclistTitle;

#[derive(Component)]
struct MusiclistArtwork;

#[derive(Component)]
struct MusiclistCredit;

#[derive(Component)]
struct EmptyMusiclist;

#[derive(Component)]
struct MusiclistDetailBtn {
    musiclist_meta: MusicList,
    resolved_cover_hash: String,
}

// ── 事件 ──

/// 播放歌单事件
#[derive(Event)]
struct LianYinlistEvent {
    musiclist_id: MusicListId,
}

pub(crate) mod scroll_restore;

pub struct MusiclistViewPlugin;
impl Plugin for MusiclistViewPlugin {
    fn build(&self, app: &mut App) {
        loading::install(app);
        app.init_resource::<MusiclistEntryMutationState>()
            .init_resource::<MusiclistEntryDragState>()
            .add_observer(on_play_musiclist_event)
            .add_observer(on_click_play_all)
            .add_observer(on_click_detail)
            .add_observer(on_open_delete_dialog)
            .add_observer(on_confirm_delete)
            .add_observer(on_navigate_after_action)
            .add_observer(on_favorited_musiclist_changed)
            .add_observer(on_remote_musiclist_detail_client_expired)
            .add_observer(on_remove_musiclist_entry_requested)
            .add_observer(on_musiclist_entries_changed)
            .add_observer(on_default_favorites_changed)
            .add_observer(on_musiclist_positions_changed)
            .add_observer(on_musiclist_entry_drag_start)
            .add_observer(on_musiclist_entry_drag_over)
            .add_observer(on_musiclist_entry_drag_drop)
            .add_observer(on_musiclist_entry_drag_end)
            .add_observer(on_musiclist_entry_drag_cancel)
            .add_systems(
                Update,
                (
                    cancel_invalid_musiclist_entry_drag_session,
                    update_musiclist_entry_drag_visual_feedback_system,
                ),
            )
            .add_systems(Update, sync_statistics_from_source)
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(
                PostUpdate,
                scroll_restore::ready
                    .after(bevy::ui::UiSystems::Layout)
                    .run_if(resource_exists::<bevy_ui_router::prelude::RouterNavigation>),
            );
    }
}

#[derive(Resource, Default)]
struct MusiclistEntryMutationState {
    removing: HashSet<lianyin_share::structs::music::MusicListEntryId>,
}

#[derive(Clone)]
struct MusiclistEntryDragSession {
    musiclist_id: MusicListId,
    entry_id: lianyin_share::structs::music::MusicListEntryId,
    source_index: usize,
    owner_generation: u64,
    container_id: Entity,
    hover_target: Option<PlaylistMoveTarget>,
    hover_index: Option<usize>,
    track_count: usize,
}

#[derive(Component, Clone)]
pub(crate) struct MusiclistDragVisualRow {
    pub(crate) musiclist_id: MusicListId,
    pub(crate) container_id: Entity,
}

#[derive(Component, Clone)]
struct MusiclistDragIndicator {
    musiclist_id: MusicListId,
    container_id: Entity,
}

#[derive(Clone)]
struct MusiclistEntryDragOperation {
    id: u64,
    musiclist_id: MusicListId,
    owner_generation: u64,
    container_id: Entity,
}

#[derive(Resource, Default)]
struct MusiclistEntryDragState {
    session: Option<MusiclistEntryDragSession>,
    next_operation_id: u64,
    in_flight: Option<MusiclistEntryDragOperation>,
}

fn musiclist_drag_operation_matches_session(
    operation: &MusiclistEntryDragOperation,
    session: &MusiclistEntryDragSession,
) -> bool {
    operation.musiclist_id == session.musiclist_id
        && operation.owner_generation == session.owner_generation
        && operation.container_id == session.container_id
}

fn musiclist_drag_operation_matches(
    operation: &MusiclistEntryDragOperation,
    expected: &MusiclistEntryDragOperation,
) -> bool {
    operation.id == expected.id
        && operation.musiclist_id == expected.musiclist_id
        && operation.owner_generation == expected.owner_generation
        && operation.container_id == expected.container_id
}

// ── 主页面构建 ──

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    let musiclist_id = params.raw("id").unwrap_or("").to_string();
    info!("Navigating to musiclist: {}", musiclist_id);
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("musiclist_page"),
            super::music::catalog_workspace(),
            MusiclistCurrentSort {
                musiclist_id: musiclist_id.clone(),
                render_generation: 1,
            },
        ))
        .id();
    loading::start(world, container_id, params);
    container_id
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteMusiclistSnapshotDetailContext {
    endpoint_id: String,
    musiclist_id: String,
    origin_display_name: String,
    revision_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteMusiclistSnapshotDetailError {
    InvalidSourceMetadata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MusiclistDetailActionPolicy {
    allow_content: bool,
    allow_play: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MusiclistEntryEditPolicy {
    allow_remove: bool,
}

fn musiclist_entry_edit_policy(musiclist: &MusicList, local_public_key: &str) -> Option<MusiclistEntryEditPolicy> {
    if musiclist.kind != ListKind::Collection
        || musiclist.source_type != SourceType::Explicit
        || musiclist.source_data.is_some()
        || musiclist.source_mode.is_some()
    {
        return None;
    }
    Some(MusiclistEntryEditPolicy {
        allow_remove: musiclist.id != format!("{local_public_key}:Favorites"),
    })
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteMusiclistDetailAvailability {
    pub endpoint_id: String,
}

fn remote_musiclist_snapshot_detail_context(
    musiclist: &MusicList,
) -> std::result::Result<Option<RemoteMusiclistSnapshotDetailContext>, RemoteMusiclistSnapshotDetailError> {
    if musiclist.source_type != lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot {
        return Ok(None);
    }
    let source = musiclist
        .source_filter
        .as_ref()
        .ok_or(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata)?;
    let endpoint_id = source
        .get("endpoint_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .ok_or(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata)?;
    let musiclist_id = source
        .get("musiclist_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .ok_or(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata)?;
    let origin_display_name = source
        .get("origin_display_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .ok_or(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata)?;
    if endpoint_id.is_empty() || musiclist_id.is_empty() || origin_display_name.is_empty() {
        return Err(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata);
    }
    let revision_id = source
        .get("revision_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|revision| !revision.is_empty())
        .map(str::to_string);
    Ok(Some(RemoteMusiclistSnapshotDetailContext {
        endpoint_id: endpoint_id.to_string(),
        musiclist_id: musiclist_id.to_string(),
        origin_display_name: origin_display_name.to_string(),
        revision_id,
    }))
}

fn musiclist_detail_action_policy(musiclist: &MusicList) -> MusiclistDetailActionPolicy {
    let is_remote_snapshot =
        musiclist.source_type == lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot;
    let remote_metadata_valid = !is_remote_snapshot || remote_musiclist_snapshot_detail_context(musiclist).is_ok();
    MusiclistDetailActionPolicy {
        allow_content: remote_metadata_valid,
        allow_play: remote_metadata_valid,
    }
}

fn musiclist_detail_trailing_actions(
    musiclist_meta: MusicList,
    resolved_cover_hash: String,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    label: String,
) -> impl Bundle {
    (
        Node {
            row_gap: Val::Px(4.0),
            column_gap: Val::Px(4.0),
            flex_shrink: 0.0,
            ..default()
        },
        Children::spawn(SpawnWith(move |builder: &mut ChildSpawner| {
            let (button, hovered, tab, mut classes, name) = ds::icon_button_root(label, ButtonKind::Ghost);
            classes.add("ordinary-catalog-header-action");
            builder.spawn((
                button,
                hovered,
                tab,
                classes,
                name,
                Node::default(),
                Name::new("musiclist_detail_btn"),
                MusiclistDetailBtn {
                    musiclist_meta,
                    resolved_cover_hash,
                },
                children![ds::button_icon(icons.more())],
            ));
        })),
    )
}

fn musiclist_detail_management_actions(
    musiclist_meta: MusicList,
    resolved_cover_hash: String,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    label: String,
) -> impl Bundle {
    (
        Visibility::Inherited,
        musiclist_detail_trailing_actions(musiclist_meta, resolved_cover_hash, icons, label),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FavoritedDetailChangeAction {
    Refresh,
    NavigateAway,
}

fn favorited_detail_change_action(
    update_kind: FavoriteContentUpdateKind,
    content_type: SharedContentType,
    local_musiclist_id: Option<&str>,
    current_musiclist_id: &str,
) -> Option<FavoritedDetailChangeAction> {
    if content_type != SharedContentType::Musiclist {
        return None;
    }
    if local_musiclist_id != Some(current_musiclist_id) {
        return None;
    }
    match update_kind {
        FavoriteContentUpdateKind::SnapshotUpdated
        | FavoriteContentUpdateKind::SyncMetaChanged
        | FavoriteContentUpdateKind::DirtyMarked => Some(FavoritedDetailChangeAction::Refresh),
        FavoriteContentUpdateKind::Unfavorited => Some(FavoritedDetailChangeAction::NavigateAway),
        FavoriteContentUpdateKind::Created => None,
    }
}

fn musiclist_build_is_current(
    world: &World,
    container_id: Entity,
    requested_musiclist_id: &str,
    expected_generation: u64,
) -> bool {
    world.get::<MusiclistCurrentSort>(container_id).is_some_and(|current| {
        current.musiclist_id == requested_musiclist_id && current.render_generation == expected_generation
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MusiclistBuildApplyDecision {
    Apply,
    Stale,
    RemoteUnavailable,
}

fn musiclist_build_apply_decision(
    world: &World,
    container_id: Entity,
    requested_musiclist_id: &str,
    expected_generation: u64,
    remote_endpoint_id: Option<&str>,
) -> MusiclistBuildApplyDecision {
    if !musiclist_build_is_current(world, container_id, requested_musiclist_id, expected_generation) {
        return MusiclistBuildApplyDecision::Stale;
    }
    if remote_endpoint_id
        .is_some_and(|endpoint_id| crate::emit_handler::remote_musiclist_source_unavailable(world, endpoint_id))
    {
        return MusiclistBuildApplyDecision::RemoteUnavailable;
    }
    MusiclistBuildApplyDecision::Apply
}

async fn build_musiclist(
    ivk: InvokeSender,
    musiclist_id: String,
    container_id: Entity,
    i18n: crate::i18n::I18n,
    expected_generation: u64,
) -> Result<CommandQueue> {
    let mut cq = CommandQueue::default();

    let start_time = std::time::Instant::now();
    let resp = ivk
        .get_musiclist(GetMusiclistInvoke {
            id: musiclist_id.clone(),
        })
        .await?;

    let resolved_cover_hash = resp.resolved_cover_hash;
    let musiclist = resp.music_list;
    let remote_snapshot_context_result = remote_musiclist_snapshot_detail_context(&musiclist);
    let remote_snapshot_context = remote_snapshot_context_result
        .as_ref()
        .ok()
        .and_then(|context| context.clone());
    let action_policy = musiclist_detail_action_policy(&musiclist);
    let (requested_sort_field, requested_sort_order) = (SortField::SortOrder, SortOrder::Asc);
    if !action_policy.allow_content {
        cq.push(move |world: &mut World| {
            if !musiclist_build_is_current(world, container_id, &musiclist_id, expected_generation) {
                return;
            }
            loading::show_unavailable(world, container_id, &i18n);
        });
        return Ok(cq);
    }
    let mut name_owner = None;
    let entry_edit_policy = if musiclist.kind == ListKind::Collection
        && musiclist.source_type == SourceType::Explicit
        && musiclist.source_data.is_none()
        && musiclist.source_mode.is_none()
    {
        let identity = ivk.get_local_identity().await?;
        name_owner = Some(identity.public_key.clone());
        musiclist_entry_edit_policy(&musiclist, &identity.public_key)
    } else {
        None
    };
    let data_source = if musiclist.kind == ListKind::Collection
        && matches!(
            musiclist.source_type,
            SourceType::Explicit | SourceType::RemoteMusiclistSnapshot
        ) {
        let tracks = ivk
            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                musiclist_id: musiclist_id.clone(),
                offset: 0,
                limit: u32::MAX,
            })
            .await?;
        if let Some(policy) = entry_edit_policy {
            MusicListDataSource::from_musiclist_tracks(
                musiclist_id.clone(),
                tracks.items,
                tracks.total as usize,
                policy.allow_remove,
            )
        } else {
            MusicListDataSource::from_readonly_musiclist_tracks(
                musiclist_id.clone(),
                tracks.items,
                tracks.total as usize,
            )
        }
    } else {
        let tracks = ivk
            .get_list_tracks(GetListTracksInvoke {
                list_id: musiclist_id.clone(),
                offset: 0,
                limit: u32::MAX,
                sort_by: Some(requested_sort_field),
                sort_order: Some(requested_sort_order),
            })
            .await?;
        MusicListDataSource::from_metas(tracks.items)
    };
    let music_count = data_source.items.len();
    let fetch_elapsed = start_time.elapsed();
    info!(
        "[PERF] musiclist: fetched {} musics in {:?}",
        music_count, fetch_elapsed
    );
    let musiclist_for_ui = musiclist.clone();
    let pending_remote_endpoint_id = remote_snapshot_context
        .as_ref()
        .map(|context| context.endpoint_id.clone());

    cq.push(move |world: &mut World| {
        match musiclist_build_apply_decision(
            world,
            container_id,
            &musiclist_id,
            expected_generation,
            pending_remote_endpoint_id.as_deref(),
        ) {
            MusiclistBuildApplyDecision::Stale => return,
            MusiclistBuildApplyDecision::RemoteUnavailable => {
                if let Some(endpoint_id) = pending_remote_endpoint_id {
                    world
                        .entity_mut(container_id)
                        .insert(RemoteMusiclistDetailAvailability { endpoint_id });
                }
                loading::show_unavailable(world, container_id, &i18n);
                return;
            }
            MusiclistBuildApplyDecision::Apply => {}
        }

        let icons = world.resource::<ResSvgIcons>();
        let play_icon = icons.icons.play_filled();

        let musiclist_meta = musiclist_for_ui.clone();
        let musiclist_id = musiclist_for_ui.id.clone();
        let name_origin = remote_snapshot_context
            .as_ref()
            .map(|context| (context.endpoint_id.as_str(), context.musiclist_id.as_str()))
            .or_else(|| name_owner.as_deref().map(|owner| (owner, musiclist_for_ui.id.as_str())));
        let musiclist_name = crate::ui::display_name::musiclist_display_name(&i18n, &musiclist_for_ui, name_origin);

        let liked = entry_edit_policy.is_some_and(|policy| !policy.allow_remove);
        let favorite = musiclist_meta
            .source_data
            .as_ref()
            .filter(|source| source.mode == SharedContentMode::Favorited);
        let cover_endpoint = remote_snapshot_context
            .as_ref()
            .map(|context| context.endpoint_id.clone())
            .or_else(|| favorite.map(|source| source.origin_endpoint_id.clone()));
        let artwork = if liked {
            String::new()
        } else if resolved_cover_hash.is_empty() {
            favorite
                .and_then(|source| source.resolved_cover_hash_snapshot.clone())
                .filter(|hash| !hash.is_empty())
                .unwrap_or_else(|| musiclist_meta.cover.clone())
        } else {
            resolved_cover_hash.clone()
        };
        let credit = if let Some(context) = &remote_snapshot_context {
            SourceLabel::new(&context.endpoint_id, &context.origin_display_name)
                .suffix(format!(" · {}", i18n.t("musiclist-read-only")))
        } else if let Some(source) = favorite {
            SourceLabel::source(source).prefix(format!("{} · ", i18n.t("musiclist-tab-favorites")))
        } else {
            SourceLabel::default()
        };
        let credit_text = credit.text(world);
        let credit_display = if credit_text.is_empty() {
            Display::None
        } else {
            Display::Flex
        };

        let icons_arc = icons.icons.clone();

        // 统计信息
        let total_duration_ms: u64 = data_source.items.iter().map(|item| item.music.duration_ms as u64).sum();

        // 池化列表参数
        let item_height = CATALOG_MUSIC_ITEM_HEIGHT;
        let gap = CATALOG_MUSIC_ITEM_GAP;
        let total_count = data_source.items.len();

        // Ordinary refresh patches the mounted list; Router and its scroll owner survive.
        if entry_edit_policy.is_some_and(|policy| !policy.allow_remove) {
            world.entity_mut(container_id).insert(DefaultFavoritesDetail);
        } else {
            world.entity_mut(container_id).remove::<DefaultFavoritesDetail>();
        }
        if let Some(context) = &remote_snapshot_context {
            world
                .entity_mut(container_id)
                .insert(RemoteMusiclistDetailAvailability {
                    endpoint_id: context.endpoint_id.clone(),
                });
        } else {
            world
                .entity_mut(container_id)
                .remove::<RemoteMusiclistDetailAvailability>();
        }
        let descendants = crate::ui::catalog_refresh::descendants(world, container_id);
        if let Some(list) = descendants
            .iter()
            .copied()
            .find(|&entity| world.get::<ui_widget::PooledList>(entity).is_some())
        {
            crate::ui::widget::pooled_music_list::replace_music_list_source(world, list, data_source);
            for entity in descendants {
                if world.get::<EmptyMusiclist>(entity).is_some()
                    && let Some(mut node) = world.get_mut::<Node>(entity)
                {
                    node.display = if total_count == 0 { Display::Flex } else { Display::None };
                }
                if world.get::<MusiclistArtwork>(entity).is_some() {
                    CatalogCover::bind(world, entity, artwork.clone(), cover_endpoint.clone());
                }
                if world.get::<MusiclistCredit>(entity).is_some() {
                    world
                        .entity_mut(entity)
                        .insert((credit.clone(), Text::new(credit_text.clone())));
                    if let Some(mut node) = world.get_mut::<Node>(entity) {
                        node.display = credit_display;
                    }
                }
                if world.get::<MusiclistTitle>(entity).is_some()
                    && let Some(mut text) = world.get_mut::<Text>(entity)
                    && text.0 != musiclist_name
                {
                    text.0 = musiclist_name.clone();
                }
                if let Some(mut detail) = world.get_mut::<MusiclistDetailBtn>(entity) {
                    detail.musiclist_meta = musiclist_meta.clone();
                    detail.resolved_cover_hash = resolved_cover_hash.clone();
                }
                if world.get::<MusiclistPlayAllBtn>(entity).is_some() {
                    world.entity_mut(entity).insert(if action_policy.allow_play {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                }
            }
            return;
        }
        world.entity_mut(container_id).insert(data_source);

        let toolbar = (
            Name::new("musiclist_toolbar"),
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Start,
                width: Val::Percent(100.0),
                flex_shrink: 0.0,
                row_gap: Val::Px(8.0),
                ..default()
            },
            children![
                super::music::catalog_back(&i18n, &icons_arc),
                (
                    Node {
                        width: Val::Percent(100.0),
                        ..default()
                    },
                    bevy_flair::prelude::ClassList::new("ordinary-catalog-hero"),
                    children![
                        (
                            MusiclistArtwork,
                            catalog_detail::hero_cover(
                                artwork,
                                cover_endpoint,
                                BorderRadius::all(Val::Px(12.0)),
                                if liked {
                                    icons_arc.heart_filled()
                                } else {
                                    icons_arc.list()
                                }
                            ),
                        ),
                        (
                            Node::default(),
                            bevy_flair::prelude::ClassList::new("ordinary-catalog-hero-copy"),
                            children![
                                (MusiclistTitle, super::music::catalog_hero_title(musiclist_name)),
                                (
                                    MusiclistCredit,
                                    Node {
                                        display: credit_display,
                                        ..default()
                                    },
                                    credit,
                                    Text::new(credit_text),
                                    catalog_detail::stat_style()
                                ),
                                (
                                    MusiclistStatisticsOwner(container_id),
                                    MusiclistStatistics {
                                        count: music_count,
                                        duration_ms: total_duration_ms
                                    },
                                    Text::new(super::music::catalog_track_summary(
                                        &i18n,
                                        music_count,
                                        total_duration_ms
                                    )),
                                    catalog_detail::stat_style(),
                                ),
                                (
                                    Node {
                                        align_items: AlignItems::Center,
                                        column_gap: Val::Px(4.0),
                                        ..default()
                                    },
                                    children![
                                        (
                                            ds::labelled_button(
                                                i18n.t("play-all"),
                                                ButtonKind::Primary,
                                                Some(play_icon)
                                            ),
                                            Name::new("musiclist_play_all_btn"),
                                            super::music::CatalogPlayAll(container_id),
                                            MusiclistPlayAllBtn {
                                                musiclist_id: musiclist_id.clone()
                                            },
                                            if action_policy.allow_play {
                                                Visibility::Inherited
                                            } else {
                                                Visibility::Hidden
                                            },
                                        ),
                                        musiclist_detail_management_actions(
                                            musiclist_meta,
                                            resolved_cover_hash,
                                            icons_arc,
                                            i18n.t("musiclist-detail")
                                        ),
                                    ],
                                ),
                            ],
                        ),
                    ],
                ),
            ],
        );

        // 内部内容容器
        let inner_content = (
            Name::new("musiclist_list_inner"),
            crate::ui::widget::pooled_music_list::PooledMusicListContent {
                catalog: Some(crate::ui::widget::pooled_music_list::CatalogMusicList::default()),
                musiclist_drag: Some(MusiclistDragVisualRow {
                    musiclist_id: musiclist_id.clone(),
                    container_id,
                }),
                ..default()
            },
            Node {
                position_type: PositionType::Relative,
                width: Val::Percent(100.0),

                flex_shrink: 0.0,
                ..default()
            },
        );

        let drag_indicator = (
            Name::new("musiclist_drag_indicator"),
            MusiclistDragIndicator {
                musiclist_id: musiclist_id.clone(),
                container_id,
            },
            Pickable::IGNORE,
            Visibility::Hidden,
            ThemeBackgroundColor(tokens::ACCENT),
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(32.0),
                right: Val::Px(8.0),
                top: Val::Px(0.0),
                height: Val::Px(3.0),
                display: Display::None,
                border_radius: BorderRadius::all(Val::Px(999.0)),
                ..default()
            },
            ZIndex(20),
        );

        let content = SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            let mut viewport = parent.spawn((
                Name::new("musiclist_list"),
                UiMusiclistContainer { musiclist_id },
                bevy_ui_router::prelude::RouteScroll::new("body")
                    .with_restore_policy(bevy_ui_router::prelude::RouteScrollRestorePolicy::Explicit),
                ui_widget::SmoothScroll,
                ScrollPosition::default(),
                crate::ui::layout::ShellScrollEnd(12.0),
                super::music::catalog_scroll_style(),
            ));
            let scroll = viewport.id();
            viewport.with_children(|builder| {
                builder.spawn(toolbar);
                builder.spawn((
                    EmptyMusiclist,
                    Text::new(i18n.t("musiclist-tracks-empty")),
                    catalog_detail::stat_style(),
                    Node {
                        display: if total_count == 0 { Display::Flex } else { Display::None },
                        margin: UiRect::vertical(Val::Px(16.0)),
                        align_self: AlignSelf::Center,
                        ..default()
                    },
                ));
                builder.spawn((
                    Name::new("musiclist_tracks"),
                    PooledListBundle::external(total_count, item_height, gap, scroll, scroll),
                    Node {
                        flex_direction: FlexDirection::Column,
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![inner_content, drag_indicator],
                ));
            });
            parent.spawn(ui_widget::scrollbar(scroll));
        });

        world.commands().entity(container_id).despawn_children();
        world.flush();
        let mut container = world.entity_mut(container_id);
        container.insert(children![(
            ui_widget::scroll_viewport_frame(),
            Children::spawn(content)
        )]);
        info!("Musiclist UI updated with pooled list");
    });

    Ok(cq)
}

fn on_remote_musiclist_detail_client_expired(
    ev: On<NetworkRelationshipsRefreshed>,
    mut commands: Commands,
    mut details: Query<(Entity, &mut MusiclistCurrentSort, &RemoteMusiclistDetailAvailability)>,
    i18n: Res<crate::i18n::I18n>,
) {
    if !ev.read.is_current() {
        return;
    }
    for (entity, mut current, availability) in &mut details {
        if !crate::ui::ui_event::remote_musiclist_source_unavailable(&ev.clients, &availability.endpoint_id) {
            continue;
        }
        current.render_generation = current.render_generation.wrapping_add(1);
        let generation = current.render_generation;
        let read = ev.read.clone();
        let i18n = i18n.clone();
        commands.queue(move |world: &mut World| {
            if read.is_current()
                && world
                    .get::<MusiclistCurrentSort>(entity)
                    .is_some_and(|current| current.render_generation == generation)
            {
                loading::show_unavailable(world, entity, &i18n);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::router_setup::{PageArgs, PageNavigationState};
    use crate::router_setup::{page_location, register_page_fixture, with_page_navigation};
    use crate::ui::viewport::ViewportPlugin;
    use bevy::{
        asset::AssetPlugin,
        camera::NormalizedRenderTarget,
        ecs::world::CommandQueue,
        picking::{
            backend::HitData,
            events::{PointerCancel, PointerDragDrop, PointerDragOver},
            pointer::{Location, PointerButton, PointerId},
        },
        prelude::*,
    };
    use bevy::{ui::InteractionDisabled, ui_widgets::Activate};
    use bevy_resvg::prelude::{SvgAsset, SvgPlugin};
    use lianyin_share::structs::{
        emit::{FavoriteContentUpdateKind, FavoritedContentUpdatedMsg, RemoteEndpointContent},
        identity::{DeviceType, LocalIdentityInfo},
        invoke::{GetMusiclistEntriesInvoke, GetMusiclistEntriesReturn, GetMusiclistReturn, Ivk, PlaylistTrackEntry},
        music::{MusicId, MusicListEntryId},
        music_list::{ListKind, MusicList},
        playlist_order::PlaylistMoveTarget,
        sharing::{SharedContentMode, SharedContentType},
    };
    use tokio::sync::mpsc;
    use ui_widget::{NeedRebind, PooledListItem, TapActivate, controls::toast::ShowToast};

    use super::{
        FavoritedContentChanged, MusiclistCurrentSort, MusiclistDetailBtn, MusiclistDragIndicator,
        MusiclistDragVisualRow, MusiclistEntryDragSession, MusiclistEntryDragState, MusiclistEntryMutationState,
        MusiclistPlayAllBtn, MusiclistViewPlugin, RemoteMusiclistDetailAvailability,
        RemoteMusiclistSnapshotDetailError, UiMusiclistContainer, build_musiclist, dialogs, musiclist_build_is_current,
        musiclist_detail_action_policy, musiclist_detail_trailing_actions, musiclist_drag_operation_matches,
        musiclist_entry_edit_policy, on_click_detail, on_favorited_musiclist_changed, on_musiclist_entries_changed,
        on_musiclist_entry_drag_drop, on_musiclist_entry_drag_over, on_remove_musiclist_entry_requested,
        remote_musiclist_snapshot_detail_context, update_musiclist_entry_drag_visual_feedback_system,
    };
    use lianyin_share::structs::music_list::SourceType;

    use crate::ui::{
        ui_event::RemoteSharedMusiclistsChanged,
        view::musiclists::MusiclistsPlugin,
        widget::{
            music_item_menu::{
                MusicItemMenuButton, MusicItemMenuPlugin, MusicItemMenuTarget, MusicItemRemoveTarget,
                MusiclistRefreshRequested, RemoveMusicItemAction, RemoveMusicItemRequested, music_item_menu_target,
            },
            pooled_music_list::{
                MusicListDataSource, MusicListItem, MusiclistTrackBinding, PooledMusicData, PooledPlaylistDragHandle,
            },
        },
    };
    use crate::{
        invoke_sender::InvokeSender,
        plugin::{
            AsyncTask,
            svg_icon::{Icons, ResSvgIcons},
        },
        router_setup::{R_MUSICLIST_DETAIL, R_MUSICLISTS},
        ui::view::musiclist_detail_dialog::{MusiclistDetailDialogTarget, OpenMusiclistDetailDialog},
    };

    #[derive(Resource, Default)]
    struct AsyncTaskCount(u32);

    #[test]
    fn music_metadata_projection_refreshes_collection_statistics_without_finishing_the_edit() {
        use crate::ui::{ui_event::MusicMetadataUpdated, widget::pooled_music_list::PooledMusicListPlugin};
        use lianyin_share::structs::{emit::MusicMetadataUpdatedMsg, resource::MusicIdentityRedirect};
        // T2: the production row observer feeds the Collection's display system; no query or drag completion.
        let (mut app, container, first, second) = musiclist_entry_test_app();
        app.add_plugins((bevy::time::TimePlugin, SvgPlugin, PooledMusicListPlugin));
        app.init_resource::<Assets<Image>>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons: icons.clone() });
        let statistics = app
            .world_mut()
            .spawn((
                ChildOf(container),
                super::MusiclistStatisticsOwner(container),
                super::MusiclistStatistics {
                    count: 2,
                    duration_ms: 0,
                },
                Text::new("initial statistics"),
            ))
            .id();
        let original = app.world().get::<MusicListDataSource>(container).unwrap().items[0]
            .reference_music_id()
            .clone();
        app.world_mut().resource_mut::<MusiclistEntryDragState>().in_flight =
            Some(super::MusiclistEntryDragOperation {
                id: 9,
                musiclist_id: "owner:Roadtrip".into(),
                owner_generation: 4,
                container_id: container,
            });
        let adopted = lianyin_share::structs::music::MusicMeta {
            id: test_music_id(99),
            title: "Adopted".into(),
            duration_ms: 60_000,
            ..default()
        };
        app.world_mut().trigger(MusicMetadataUpdated(MusicMetadataUpdatedMsg {
            metas: vec![adopted.clone()],
            redirects: vec![MusicIdentityRedirect {
                previous_id: original.clone(),
                effective_id: adopted.id.clone(),
            }],
            ..Default::default()
        }));
        app.world_mut().flush();
        app.world_mut()
            .run_system_cached(super::sync_statistics_from_source)
            .unwrap();
        app.world_mut().flush();
        assert_eq!(musiclist_entry_order(&app, container), vec![first, second]);
        assert!(
            app.world()
                .get::<MusicListDataSource>(container)
                .unwrap()
                .items
                .iter()
                .all(|item| item.reference_music_id() == &original && item.music == adopted)
        );
        let children = crate::ui::catalog_refresh::descendants(app.world_mut(), statistics);
        assert_eq!(app.world().get::<Text>(statistics).unwrap().0, "2 tracks · 2m");
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .unwrap()
                .render_generation,
            4
        );
        assert_eq!(
            app.world()
                .resource::<MusiclistEntryDragState>()
                .in_flight
                .as_ref()
                .unwrap()
                .id,
            9
        );
        assert!(app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty());
        let mut renamed = adopted;
        renamed.title = "Renamed".into();
        app.world_mut().trigger(MusicMetadataUpdated(vec![renamed].into()));
        app.world_mut().flush();
        app.world_mut()
            .run_system_cached(super::sync_statistics_from_source)
            .unwrap();
        assert_eq!(
            crate::ui::catalog_refresh::descendants(app.world_mut(), statistics),
            children,
            "unchanged statistics keep their mounted children"
        );
        app.world_mut().flush();
        app.world_mut()
            .run_system_cached(super::sync_statistics_from_source)
            .unwrap();
        assert_eq!(
            crate::ui::catalog_refresh::descendants(app.world_mut(), statistics),
            children
        );
        // Re-mounted statistics must initialize even though the source did not change.
        app.world_mut().entity_mut(statistics).despawn();
        let replacement = app
            .world_mut()
            .spawn((
                ChildOf(container),
                super::MusiclistStatisticsOwner(container),
                super::MusiclistStatistics {
                    count: 0,
                    duration_ms: 0,
                },
            ))
            .id();
        app.world_mut()
            .run_system_cached(super::sync_statistics_from_source)
            .unwrap();
        app.world_mut().flush();
        assert_eq!(
            *app.world().get::<super::MusiclistStatistics>(replacement).unwrap(),
            super::MusiclistStatistics {
                count: 2,
                duration_ms: 120_000
            }
        );
    }

    #[derive(Resource, Default)]
    struct CapturedMusiclistEntryTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct CapturedMusiclistEntryToasts(usize);

    #[derive(Resource, Default)]
    struct CapturedDetailTargets(Vec<MusiclistDetailDialogTarget>);

    fn capture_detail_target(ev: On<OpenMusiclistDetailDialog>, mut targets: ResMut<CapturedDetailTargets>) {
        targets.0.push(ev.target.clone());
    }

    fn capture_musiclist_entry_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedMusiclistEntryTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    fn capture_musiclist_entry_toast(_ev: On<ShowToast>, mut toasts: ResMut<CapturedMusiclistEntryToasts>) {
        toasts.0 += 1;
    }

    fn test_music_id(seed: u128) -> MusicId {
        MusicId::from(uuid::Uuid::from_u128(seed))
    }

    fn test_entry_id(seed: u128) -> MusicListEntryId {
        MusicListEntryId::from(uuid::Uuid::from_u128(seed))
    }

    fn musiclist_entry_test_app() -> (App, Entity, MusicListEntryId, MusicListEntryId) {
        let mut app = App::new();
        app.add_plugins((
            crate::router_setup::TestNavigationPlugin::default(),
            MusicItemMenuPlugin,
        ))
        .init_resource::<MusiclistEntryMutationState>()
        .init_resource::<MusiclistEntryDragState>()
        .init_resource::<CapturedMusiclistEntryTasks>()
        .init_resource::<CapturedMusiclistEntryToasts>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_observer(capture_musiclist_entry_task)
        .add_observer(capture_musiclist_entry_toast)
        .add_observer(on_remove_musiclist_entry_requested)
        .add_observer(on_musiclist_entry_drag_over)
        .add_observer(on_musiclist_entry_drag_drop);
        {
            register_page_fixture(
                &mut app,
                R_MUSICLIST_DETAIL,
                |world: &mut World, _parent: Entity, _params: &PageArgs| {
                    world
                        .spawn(MusiclistCurrentSort {
                            musiclist_id: "owner:Roadtrip".to_string(),
                            render_generation: 4,
                        })
                        .id()
                },
            );
            register_page_fixture(
                &mut app,
                R_MUSICLISTS,
                |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
            );
            with_page_navigation(app.world_mut(), |navigation| {
                navigation.push(page_location(
                    R_MUSICLIST_DETAIL,
                    PageArgs::from([("id", "owner:Roadtrip")]),
                ))
            })
            .expect("navigation resources")
            .expect("push musiclist detail route");
        }
        crate::router_setup::test_support::settle_navigation(&mut app);
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .and_then(|frame| frame.instance())
            .expect("detail route instance");
        let first_entry = test_entry_id(31);
        let repeated_entry = test_entry_id(32);
        let repeated_music = test_music_id(30);
        app.world_mut()
            .entity_mut(container)
            .insert(MusicListDataSource::from_musiclist_tracks(
                "owner:Roadtrip".to_string(),
                vec![
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: first_entry.clone(),
                        sort_order: 0,
                        music_id: repeated_music.clone().clone(),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: repeated_music.clone(),
                            ..default()
                        },
                    },
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: repeated_entry.clone(),
                        sort_order: 1,
                        music_id: repeated_music.clone(),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: repeated_music,
                            ..default()
                        },
                    },
                ],
                2,
                true,
            ));
        (app, container, first_entry, repeated_entry)
    }

    fn trigger_musiclist_menu_remove(app: &mut App, entry_id: MusicListEntryId) {
        let row = app
            .world_mut()
            .spawn(PooledMusicData(MusicListItem {
                music: lianyin_share::structs::music::MusicMeta {
                    id: test_music_id(30),
                    ..default()
                },
                musiclist_track: Some(MusiclistTrackBinding {
                    musiclist_id: "owner:Roadtrip".to_string(),
                    entry_id,
                    music_id: test_music_id(30),
                    allow_move: true,
                    allow_remove: true,
                }),
                ..default()
            }))
            .id();
        let button = app.world_mut().spawn((MusicItemMenuButton, ChildOf(row))).id();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query_filtered::<Entity, (With<RemoveMusicItemAction>, Without<InteractionDisabled>)>()
            .single(app.world())
            .expect("musiclist menu creates one active remove action");
        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();
    }

    fn musiclist_entry_order(app: &App, container: Entity) -> Vec<MusicListEntryId> {
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items
            .iter()
            .map(|item| {
                item.musiclist_track
                    .as_ref()
                    .expect("entry-aware fixture")
                    .entry_id
                    .clone()
            })
            .collect()
    }

    fn musiclist_build_test_app(musiclist_id: &str, generation: u64) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.insert_resource(crate::i18n::build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.update();
        let container = app
            .world_mut()
            .spawn(MusiclistCurrentSort {
                musiclist_id: musiclist_id.to_string(),
                render_generation: generation,
            })
            .id();
        (app, container)
    }

    // T2: a real detail load remains owned by its page while client-only display
    // receipts arrive. No extra full load or materialization belongs to this event.
    #[tokio::test]
    async fn network_notification_batch_does_not_restart_an_in_flight_local_detail_load() {
        let list_id = "owner:Stable detail";
        let (mut app, container) = musiclist_build_test_app(list_id, 1);
        let source = crate::display_invalidation::DisplayInvalidation::default();
        app.insert_resource(source.clone())
            .init_resource::<CapturedMusiclistEntryTasks>()
            .add_observer(capture_musiclist_entry_task);
        super::loading::install(&mut app);
        app.world_mut()
            .entity_mut(container)
            .insert(MusicListDataSource::from_metas(Vec::new()));
        super::loading::start(app.world_mut(), container, &PageArgs::from([("id", list_id)]));
        app.world_mut().flush();
        let mut job = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("original detail read");
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let task = tokio::spawn(job.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetMusiclist(reply, _) = rx.recv().await.unwrap() else {
            panic!("original detail metadata");
        };
        for _ in 0..3 {
            source.clients_changed(false);
            app.world_mut()
                .trigger(crate::ui::ui_event::NetworkRelationshipsRefreshed {
                    clients: Default::default(),
                    refresh_pending: false,
                    read: source.client_read(),
                });
            app.world_mut().flush();
        }
        assert!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty(),
            "client display receipts must not start overlapping detail loads"
        );
        reply
            .send(Ok(GetMusiclistReturn {
                music_list: MusicList {
                    id: list_id.into(),
                    name: "Loaded stable detail".into(),
                    kind: ListKind::Collection,
                    ..default()
                },
                music_ids: Vec::new(),
                resolved_cover_hash: String::new(),
                can_delete: false,
                can_rename: false,
            }))
            .unwrap();
        let Ivk::GetLocalIdentity(reply) = rx.recv().await.unwrap() else {
            panic!("detail identity");
        };
        reply
            .send(Ok(LocalIdentityInfo {
                public_key: "owner".into(),
                display_name: "Local".into(),
                device_type: DeviceType::Desktop,
            }))
            .unwrap();
        let Ivk::GetMusiclistEntries(reply, _) = rx.recv().await.unwrap() else {
            panic!("detail entries");
        };
        reply.send(Ok(Default::default())).unwrap();
        task.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Loaded stable detail")
        );
        assert!(app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty());
    }

    async fn complete_musiclist_build(
        list: MusicList,
        container: Entity,
        generation: u64,
        entry_id: MusicListEntryId,
        i18n: crate::i18n::I18n,
    ) -> (CommandQueue, GetMusiclistEntriesInvoke) {
        let list_id = list.id.clone();
        let music_id = test_music_id(generation as u128 + 100);
        let (ivk_tx, mut ivk_rx) = mpsc::channel(3);
        let invocation = tokio::spawn(build_musiclist(
            InvokeSender { ivk_tx },
            list_id.clone(),
            container,
            i18n,
            generation,
        ));
        let mut entries_params = None;
        while entries_params.is_none() {
            match ivk_rx.recv().await.expect("musiclist build invoke is sent") {
                Ivk::GetMusiclist(reply, params) => {
                    assert_eq!(params.id, list_id);
                    reply
                        .send(Ok(GetMusiclistReturn {
                            music_list: list.clone(),
                            music_ids: vec![music_id.clone()],
                            resolved_cover_hash: String::new(),
                            can_delete: true,
                            can_rename: true,
                        }))
                        .expect("reply musiclist metadata");
                }
                Ivk::GetLocalIdentity(reply) => {
                    reply
                        .send(Ok(LocalIdentityInfo {
                            public_key: "owner".to_string(),
                            display_name: "Local".to_string(),
                            device_type: DeviceType::Desktop,
                        }))
                        .expect("reply local identity");
                }
                Ivk::GetMusiclistEntries(reply, params) => {
                    entries_params = Some(params.clone());
                    reply
                        .send(Ok(GetMusiclistEntriesReturn {
                            items: vec![PlaylistTrackEntry {
                                live_source: None,
                                entry_id: entry_id.clone(),
                                sort_order: 0,
                                music_id: music_id.clone(),
                                music: lianyin_share::structs::music::MusicMeta {
                                    id: music_id.clone(),
                                    title: "Entry".to_string(),
                                    ..default()
                                },
                            }],
                            total: 1,
                            has_more: false,
                        }))
                        .expect("reply musiclist entries");
                }
                _ => panic!("unexpected musiclist build invoke"),
            }
        }
        (
            invocation
                .await
                .expect("musiclist build task does not panic")
                .expect("musiclist build returns a command queue"),
            entries_params.expect("entry-aware build invokes GetMusiclistEntries"),
        )
    }

    fn spawn_musiclist_drop_target(
        app: &mut App,
        container: Entity,
        index: usize,
        entry_id: MusicListEntryId,
    ) -> Entity {
        let item = app
            .world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items
            .get(index)
            .expect("drop target item exists")
            .clone();
        assert_eq!(
            item.musiclist_track.as_ref().expect("target binding").entry_id,
            entry_id
        );
        app.world_mut()
            .spawn((
                PooledMusicData(item),
                PooledListItem {
                    data_index: Some(index),
                },
                MusiclistDragVisualRow {
                    musiclist_id: "owner:Roadtrip".to_string(),
                    container_id: container,
                },
                ChildOf(container),
            ))
            .id()
    }

    fn trigger_musiclist_drag_drop(app: &mut App, target: Entity) {
        let camera = app.world_mut().spawn_empty().id();
        let dropped = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(PointerDragDrop {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity: target,
            button: PointerButton::Primary,
            dropped,
            hit: HitData::new(camera, 0.0, None, None),
        });
        app.world_mut().flush();
    }

    fn trigger_musiclist_drag_over(app: &mut App, target: Entity) {
        let camera = app.world_mut().spawn_empty().id();
        let dragged = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(PointerDragOver {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity: target,
            button: PointerButton::Primary,
            dragged,
            hit: HitData::new(camera, 0.0, None, None),
        });
        app.world_mut().flush();
    }

    #[test]
    fn remote_musiclist_snapshot_detail_ui_uses_device_name_short_revision_and_keeps_creator() {
        let musiclist = MusicList {
            creator: "Original Creator".to_string(),
            source_type: SourceType::RemoteMusiclistSnapshot,
            source_filter: Some(serde_json::json!({
                "endpoint_id": "endpoint-secret-id",
                "musiclist_id": "remote-list",
                "origin_display_name": "Living Room",
                "revision_id": "sha256:0123456789abcdef",
            })),
            ..MusicList::default()
        };

        let context = remote_musiclist_snapshot_detail_context(&musiclist)
            .expect("valid remote snapshot metadata should parse")
            .expect("remote snapshot should expose controlled detail context");
        assert_eq!(context.origin_display_name, "Living Room");
        assert_eq!(context.revision_id.as_deref(), Some("sha256:0123456789abcdef"));
        assert_eq!(context.endpoint_id, "endpoint-secret-id");
        assert_ne!(context.origin_display_name, context.endpoint_id);
        assert_eq!(musiclist.creator, "Original Creator");
    }

    #[tokio::test]
    async fn remote_musiclist_snapshot_page_shows_read_only_origin_without_revision() {
        let generation = 71;
        let (mut app, container) = musiclist_build_test_app("remote-snapshot", generation);
        app.add_plugins(MusiclistsPlugin);
        app.update();
        app.world_mut()
            .trigger(RemoteSharedMusiclistsChanged(vec![RemoteEndpointContent {
                endpoint_id: "endpoint-a".to_string(),
                display_name: "Living Room".to_string(),
                items: Vec::new(),
            }]));
        app.update();
        let remote = MusicList {
            id: "remote-snapshot".to_string(),
            name: "Remote Mix".to_string(),
            kind: ListKind::Collection,
            source_type: SourceType::RemoteMusiclistSnapshot,
            source_filter: Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list",
                "origin_display_name": "Living Room",
                "revision_id": "sha256:0123456789abcdef",
            })),
            ..MusicList::default()
        };
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let responder_remote = remote.clone();
        let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
        let invocation = tokio::spawn(build_musiclist(
            InvokeSender { ivk_tx },
            remote.id.clone(),
            container,
            i18n.clone(),
            generation,
        ));
        for _ in 0..2 {
            match ivk_rx.recv().await.expect("remote detail build invoke") {
                Ivk::GetMusiclist(reply, params) => {
                    assert_eq!(params.id, "remote-snapshot");
                    reply
                        .send(Ok(GetMusiclistReturn {
                            music_list: responder_remote.clone(),
                            music_ids: Vec::new(),
                            resolved_cover_hash: "remote-cover".to_string(),
                            can_delete: false,
                            can_rename: false,
                        }))
                        .expect("reply remote snapshot metadata");
                }
                Ivk::GetMusiclistEntries(reply, params) => {
                    assert_eq!(params.musiclist_id, "remote-snapshot");
                    reply
                        .send(Ok(Default::default()))
                        .expect("reply remote snapshot tracks");
                }
                _ => panic!("unexpected remote detail build invoke"),
            }
        }
        let mut cq = invocation
            .await
            .expect("remote detail build task does not panic")
            .expect("remote detail build returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        let texts: Vec<String> = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect();
        assert!(texts.contains(&format!("Living Room · {}", i18n.t("musiclist-read-only"))));
        assert!(!texts.contains(&format!("{}: 01234567", i18n.t("musiclist-detail-revision"))));
    }

    #[test]
    fn remote_musiclist_snapshot_more_routes_to_remote_detail() {
        let mut app = App::new();
        app.init_resource::<CapturedDetailTargets>()
            .add_observer(on_click_detail)
            .add_observer(capture_detail_target);
        let button = app
            .world_mut()
            .spawn(MusiclistDetailBtn {
                musiclist_meta: MusicList {
                    id: "remote-snapshot".to_string(),
                    name: "Remote Mix".to_string(),
                    source_type: SourceType::RemoteMusiclistSnapshot,
                    source_filter: Some(serde_json::json!({
                        "endpoint_id": "endpoint-a",
                        "musiclist_id": "remote-list",
                        "origin_display_name": "Living Room",
                        "revision_id": "sha256:0123456789abcdef",
                    })),
                    ..MusicList::default()
                },
                resolved_cover_hash: "remote-cover".to_string(),
            })
            .id();

        app.world_mut().trigger(TapActivate { entity: button });
        app.update();

        let targets = &app.world().resource::<CapturedDetailTargets>().0;
        assert_eq!(targets.len(), 1);
        assert!(matches!(
            &targets[0],
            MusiclistDetailDialogTarget::Remote {
                endpoint_id,
                display_name,
                musiclist_id,
                loaded_detail: Some(loaded_detail),
                ..
            } if endpoint_id == "endpoint-a"
                && display_name == "Living Room"
                && musiclist_id == "remote-list"
                && loaded_detail.musiclist.id == "remote-snapshot"
                && loaded_detail.revision_id == "sha256:0123456789abcdef"
                && loaded_detail.resolved_cover_hash == "remote-cover"
        ));
    }

    // T2: the real async detail builder retains snapshot entry identity while keeping it readonly.
    #[tokio::test]
    async fn musiclist_entry_readonly_build_pipeline_retains_entries_without_edit_capabilities() {
        let favorite = MusicList {
            kind: ListKind::Collection,
            source_type: SourceType::Explicit,
            source_mode: Some("Favorited".into()),
            ..favorited_musiclist("readonly-favorite")
        };
        let remote = MusicList {
            id: "readonly-remote".into(),
            kind: ListKind::Collection,
            source_type: SourceType::RemoteMusiclistSnapshot,
            source_filter: Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list",
                "origin_display_name": "Remote",
                "revision_id": "revision",
            })),
            ..default()
        };
        for (list, generation) in [(favorite, 91), (remote, 92)] {
            let (mut app, container) = musiclist_build_test_app(&list.id, generation);
            if list.source_type == SourceType::RemoteMusiclistSnapshot {
                app.add_plugins(MusiclistsPlugin);
                app.world_mut()
                    .trigger(RemoteSharedMusiclistsChanged(vec![RemoteEndpointContent {
                        endpoint_id: "endpoint-a".into(),
                        display_name: "Remote".into(),
                        items: Vec::new(),
                    }]));
                app.update();
            }
            let entry_id = test_entry_id(generation as u128);
            let i18n = app.world().resource::<crate::i18n::I18n>().clone();
            let (mut cq, _) = complete_musiclist_build(list, container, generation, entry_id.clone(), i18n).await;
            cq.apply(app.world_mut());
            app.world_mut().flush();

            let source = app.world().get::<MusicListDataSource>(container).unwrap();
            let binding = source.items[0]
                .musiclist_track
                .as_ref()
                .expect("snapshot retains entry identity");
            assert_eq!(binding.entry_id, entry_id);
            assert_eq!(
                source.items[0].reference_music_id(),
                &test_music_id(generation as u128 + 100)
            );
            assert!(!binding.allow_move);
            assert!(!binding.allow_remove);
        }
    }

    #[test]
    fn musiclist_entry_edit_policy_allows_regular_remove_and_favorites_move_only() {
        let regular = MusicList {
            id: "owner:Roadtrip".to_string(),
            kind: lianyin_share::structs::music_list::ListKind::Collection,
            source_type: SourceType::Explicit,
            ..default()
        };
        let favorites = MusicList {
            id: "owner:Favorites".to_string(),
            ..regular.clone()
        };
        assert!(musiclist_entry_edit_policy(&regular, "owner").unwrap().allow_remove);
        assert!(!musiclist_entry_edit_policy(&favorites, "owner").unwrap().allow_remove);
        assert!(musiclist_entry_edit_policy(&favorited_musiclist("snapshot"), "owner").is_none());
    }

    #[tokio::test]
    async fn musiclist_entry_edit_build_pipeline_uses_typed_entries_and_owner_policy() {
        for (musiclist_id, allow_remove, seed) in
            [("owner:Roadtrip", true, 61_u128), ("owner:Favorites", false, 62_u128)]
        {
            let generation = seed as u64;
            let entry_id = test_entry_id(seed);
            let (mut app, container) = musiclist_build_test_app(musiclist_id, generation);
            crate::ui::widget::pooled_music_list::tests::install_catalog_pool(&mut app);
            let list = MusicList {
                id: musiclist_id.to_string(),
                name: musiclist_id.to_string(),
                kind: lianyin_share::structs::music_list::ListKind::Collection,
                source_type: SourceType::Explicit,
                ..default()
            };
            let i18n = app.world().resource::<crate::i18n::I18n>().clone();
            let (mut cq, params) = complete_musiclist_build(list, container, generation, entry_id.clone(), i18n).await;
            assert_eq!(params.musiclist_id, musiclist_id);
            assert_eq!(params.offset, 0);
            assert_eq!(params.limit, u32::MAX);
            cq.apply(app.world_mut());
            app.world_mut().flush();
            // External layout input only: let the production range/build/bind
            // consumer materialize the row before observing its drag grip.
            let viewport = app
                .world_mut()
                .query_filtered::<Entity, With<UiMusiclistContainer>>()
                .single(app.world())
                .unwrap();
            let (tracks, row_height) = app
                .world_mut()
                .query::<(Entity, &ui_widget::PooledList)>()
                .single(app.world())
                .map(|(entity, list)| (entity, list.item_height))
                .unwrap();
            for (entity, height) in [(viewport, 600.), (tracks, row_height)] {
                let mut layout = app.world_mut().get_mut::<ComputedNode>(entity).unwrap();
                layout.size = Vec2::new(800., height);
                layout.inverse_scale_factor = 1.;
            }
            app.update();
            app.update();

            let source = app
                .world()
                .get::<MusicListDataSource>(container)
                .expect("the fixture page owns its list data");
            let binding = source.items[0]
                .musiclist_track
                .as_ref()
                .expect("build materializes entry identity");
            assert_eq!(binding.musiclist_id, musiclist_id);
            assert_eq!(binding.entry_id, entry_id);
            assert!(binding.allow_move);
            assert_eq!(binding.allow_remove, allow_remove);
            let target = music_item_menu_target(
                source.items[0].music.id.clone(),
                None,
                Some((
                    binding.musiclist_id.clone(),
                    binding.entry_id.clone(),
                    binding.allow_remove,
                )),
                false,
            );
            if allow_remove {
                assert!(matches!(
                    target.remove,
                    Some(MusicItemRemoveTarget::Musiclist { ref musiclist_id, entry_id: ref target_entry })
                        if musiclist_id == "owner:Roadtrip" && target_entry == &entry_id
                ));
            } else {
                assert!(target.remove.is_none(), "default Favorites must not expose remove");
            }
            let handles = app
                .world_mut()
                .query::<&PooledPlaylistDragHandle>()
                .iter(app.world())
                .filter(|handle| handle.entry_id.as_ref() == Some(&entry_id))
                .collect::<Vec<_>>();
            assert_eq!(handles.len(), 1, "editable explicit entries keep one drag grip");
            assert_eq!(handles[0].playlist_id.as_deref(), Some(musiclist_id));
            let visual_rows = app
                .world_mut()
                .query::<&MusiclistDragVisualRow>()
                .iter(app.world())
                .filter(|marker| marker.container_id == container && marker.musiclist_id == musiclist_id)
                .count();
            assert_eq!(visual_rows, 1, "the materialized row carries drag feedback ownership");
            let indicators = app
                .world_mut()
                .query::<&MusiclistDragIndicator>()
                .iter(app.world())
                .filter(|marker| marker.container_id == container && marker.musiclist_id == musiclist_id)
                .count();
            assert_eq!(indicators, 1, "the materialized list owns one insertion indicator");
        }
    }

    #[test]
    fn picker_append_success_refreshes_only_the_current_musiclist_owner() {
        let mut app = App::new();
        app.add_plugins(crate::router_setup::TestNavigationPlugin::default())
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(AsyncTaskCount::default())
            .add_observer(on_musiclist_entries_changed)
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| count.0 += 1);
        {
            register_page_fixture(
                &mut app,
                R_MUSICLIST_DETAIL,
                |world: &mut World, _parent: Entity, _params: &PageArgs| {
                    world
                        .spawn(MusiclistCurrentSort {
                            musiclist_id: "owner:Roadtrip".to_string(),
                            render_generation: 4,
                        })
                        .id()
                },
            );
            with_page_navigation(app.world_mut(), |navigation| {
                navigation.push(page_location(
                    R_MUSICLIST_DETAIL,
                    PageArgs::from([("id", "owner:Roadtrip")]),
                ))
            })
            .expect("navigation resources")
            .expect("push current detail");
        }
        crate::router_setup::test_support::settle_navigation(&mut app);
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .and_then(|frame| frame.instance())
            .expect("detail route instance");

        app.world_mut().trigger(MusiclistRefreshRequested {
            musiclist_id: "owner:Elsewhere".to_string(),
        });
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .unwrap()
                .render_generation,
            4
        );

        app.world_mut().trigger(MusiclistRefreshRequested {
            musiclist_id: "owner:Roadtrip".to_string(),
        });
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .unwrap()
                .render_generation,
            5
        );
    }

    #[tokio::test]
    async fn favorites_detail_refreshes_from_backend_like_changes_even_when_empty() {
        let list_id = "owner:Favorites";
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            SvgPlugin,
            ViewportPlugin,
            crate::router_setup::TestNavigationPlugin,
        ));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.insert_resource(crate::i18n::build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        crate::router_setup::register_page_fixture(
            &mut app,
            R_MUSICLIST_DETAIL,
            move |world: &mut World, _: Entity, _: &PageArgs| {
                world
                    .spawn(MusiclistCurrentSort {
                        musiclist_id: list_id.into(),
                        render_generation: 4,
                    })
                    .id()
            },
        );
        crate::router_setup::push_page_fixture(app.world_mut(), R_MUSICLIST_DETAIL, PageArgs::from([("id", list_id)]));
        crate::router_setup::test_support::settle_navigation(&mut app);
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .and_then(|frame| frame.instance())
            .unwrap();
        let list = MusicList {
            id: list_id.into(),
            kind: lianyin_share::structs::music_list::ListKind::Collection,
            source_type: SourceType::Explicit,
            ..default()
        };
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let (mut cq, _) = complete_musiclist_build(list.clone(), container, 4, test_entry_id(86), i18n).await;
        cq.apply(app.world_mut());
        app.world_mut().flush();
        app.add_plugins(MusiclistViewPlugin)
            .init_resource::<AsyncTaskCount>()
            .init_resource::<CapturedMusiclistEntryTasks>()
            .add_observer(capture_musiclist_entry_task)
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| count.0 += 1);
        app.update();
        assert!(app.world().get::<super::DefaultFavoritesDetail>(container).is_some());
        assert!(super::musiclist_detail_route_is_current(
            app.world().resource::<PageNavigationState>(),
            list_id
        ));
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .and_then(|frame| frame.instance()),
            Some(container)
        );
        let changed = |id: &str| {
            crate::ui::ui_event::MusiclistChangedEvent(lianyin_share::structs::emit::MusiclistChangedMsg {
                kind: lianyin_share::structs::emit::MusiclistChangeKind::Updated,
                musiclist_id: id.into(),
                musiclist: None,
            })
        };
        app.world_mut().trigger(changed("owner:Other"));
        app.world_mut().flush();
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
        app.world_mut().trigger(changed(list_id));
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<AsyncTaskCount>().0,
            1,
            "backend like update must refresh visible favorites"
        );
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .unwrap()
                .render_generation,
            5
        );

        let mut task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .unwrap();
        let (ivk_tx, mut ivk_rx) = mpsc::channel(3);
        let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        for _ in 0..3 {
            match ivk_rx.recv().await.unwrap() {
                Ivk::GetMusiclist(reply, params) => {
                    assert_eq!(params.id, list_id);
                    reply
                        .send(Ok(GetMusiclistReturn {
                            music_list: list.clone(),
                            music_ids: vec![],
                            resolved_cover_hash: String::new(),
                            can_delete: false,
                            can_rename: false,
                        }))
                        .unwrap();
                }
                Ivk::GetLocalIdentity(reply) => {
                    reply
                        .send(Ok(LocalIdentityInfo {
                            public_key: "owner".into(),
                            display_name: "Local".into(),
                            device_type: DeviceType::Desktop,
                        }))
                        .unwrap();
                }
                Ivk::GetMusiclistEntries(reply, params) => {
                    assert_eq!(params.musiclist_id, list_id);
                    reply
                        .send(Ok(GetMusiclistEntriesReturn {
                            items: vec![],
                            total: 0,
                            has_more: false,
                        }))
                        .unwrap();
                }
                _ => panic!("unexpected favorites refresh request"),
            }
        }
        let mut cq = invocation.await.unwrap().unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world()
                .get::<MusicListDataSource>(container)
                .expect("the fixture page owns its list data")
                .items
                .is_empty()
        );
        assert_eq!(
            app.world()
                .get::<MusicListDataSource>(container)
                .expect("the fixture page owns its list data")
                .total_count,
            0
        );
        app.world_mut().trigger(changed(list_id));
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<AsyncTaskCount>().0,
            2,
            "liking into an empty list must also refresh"
        );
    }

    #[tokio::test]
    async fn musiclist_entry_edit_remove_success_uses_exact_entry_and_refreshes_once() {
        let (mut app, container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let before = musiclist_entry_order(&app, container);
        trigger_musiclist_menu_remove(&mut app, repeated_entry.clone());
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("remove task exists");
        let run = task.0.take().expect("remove task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::RemoveMusiclistEntry(reply, params) = ivk_rx.recv().await.expect("remove invoke is sent") else {
            panic!("unexpected musiclist remove invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.entry_id, repeated_entry);
        assert_ne!(params.entry_id, first_entry);
        reply.send(Ok(())).expect("reply remove success");
        let mut cq = invocation
            .await
            .expect("remove task does not panic")
            .expect("remove task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(
            musiclist_entry_order(&app, container),
            before,
            "no optimistic removal is allowed"
        );
        assert_eq!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.len(),
            1,
            "one successful mutation owns one canonical detail reread"
        );
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .expect("detail owner remains")
                .render_generation,
            5
        );
    }

    #[tokio::test]
    async fn concurrent_remove_completions_each_schedule_a_newer_canonical_read() {
        let (mut app, container, first_entry, second_entry) = musiclist_entry_test_app();
        for entry_id in [first_entry, second_entry] {
            app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
                music_id: test_music_id(30),
                remove: Some(MusicItemRemoveTarget::Musiclist {
                    musiclist_id: "owner:Roadtrip".to_string(),
                    entry_id,
                }),
                can_add_to_musiclist: true,
            }));
            app.world_mut().flush();
        }
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedMusiclistEntryTasks>().0);
        assert_eq!(tasks.len(), 2, "different entries may mutate concurrently");

        let mut first_task = tasks.remove(0);
        let first_run = first_task.0.take().expect("first remove task has a body");
        let (first_tx, mut first_rx) = mpsc::channel(1);
        let first_invocation = tokio::spawn(first_run(InvokeSender { ivk_tx: first_tx }));
        let Ivk::RemoveMusiclistEntry(first_reply, _) = first_rx.recv().await.expect("first remove invoke") else {
            panic!("unexpected first remove invoke");
        };

        let mut second_task = tasks.remove(0);
        let second_run = second_task.0.take().expect("second remove task has a body");
        let (second_tx, mut second_rx) = mpsc::channel(1);
        let second_invocation = tokio::spawn(second_run(InvokeSender { ivk_tx: second_tx }));
        let Ivk::RemoveMusiclistEntry(second_reply, _) = second_rx.recv().await.expect("second remove invoke") else {
            panic!("unexpected second remove invoke");
        };

        second_reply.send(Ok(())).expect("complete second transaction first");
        let mut second_cq = second_invocation.await.unwrap().unwrap();
        second_cq.apply(app.world_mut());
        app.world_mut().flush();
        first_reply.send(Ok(())).expect("complete first transaction last");
        let mut first_cq = first_invocation.await.unwrap().unwrap();
        first_cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(app.world().resource::<CapturedMusiclistEntryTasks>().0.len(), 2);
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .unwrap()
                .render_generation,
            6,
            "the later completion owns the latest read generation"
        );
    }

    #[tokio::test]
    async fn musiclist_entry_edit_remove_failure_keeps_order_without_refresh() {
        let (mut app, container, _, repeated_entry) = musiclist_entry_test_app();
        let before = musiclist_entry_order(&app, container);
        app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
            music_id: test_music_id(30),
            remove: Some(MusicItemRemoveTarget::Musiclist {
                musiclist_id: "owner:Roadtrip".to_string(),
                entry_id: repeated_entry.clone(),
            }),
            can_add_to_musiclist: true,
        }));
        app.world_mut().flush();
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("remove task exists");
        let run = task.0.take().expect("remove task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::RemoveMusiclistEntry(reply, _) = ivk_rx.recv().await.expect("remove invoke is sent") else {
            panic!("unexpected musiclist remove invoke");
        };
        reply
            .send(Err(anyhow::anyhow!("synthetic remove failure")))
            .expect("reply remove failure");
        let mut cq = invocation
            .await
            .expect("remove task does not panic")
            .expect("remove task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(musiclist_entry_order(&app, container), before);
        assert!(app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty());
        assert_eq!(app.world().resource::<CapturedMusiclistEntryToasts>().0, 1);
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .expect("detail owner remains")
                .render_generation,
            4
        );
        assert!(
            !app.world()
                .resource::<MusiclistEntryMutationState>()
                .removing
                .contains(&repeated_entry),
            "failed removal releases the exact entry gate"
        );
        app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
            music_id: test_music_id(30),
            remove: Some(MusicItemRemoveTarget::Musiclist {
                musiclist_id: "owner:Roadtrip".to_string(),
                entry_id: repeated_entry,
            }),
            can_add_to_musiclist: true,
        }));
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.len(),
            1,
            "the owner accepts a second remove after failure"
        );

        let mut late_task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("second remove task exists");
        let late_run = late_task.0.take().expect("second remove task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let late_invocation = tokio::spawn(late_run(InvokeSender { ivk_tx }));
        let Ivk::RemoveMusiclistEntry(reply, _) = ivk_rx.recv().await.expect("late remove invoke is sent") else {
            panic!("unexpected late remove invoke");
        };
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_MUSICLISTS, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("leave detail route");
        reply
            .send(Err(anyhow::anyhow!("late failure after leaving detail")))
            .expect("reply late remove failure");
        let mut late_cq = late_invocation
            .await
            .expect("late remove task does not panic")
            .expect("late remove task returns a command queue");
        late_cq.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedMusiclistEntryToasts>().0,
            1,
            "a failure arriving after leaving detail must be silent"
        );
    }

    #[tokio::test]
    async fn musiclist_entry_edit_move_success_invokes_target_and_refreshes_once() {
        let (mut app, container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let before = musiclist_entry_order(&app, container);
        let target_row = spawn_musiclist_drop_target(&mut app, container, 0, first_entry.clone());
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry.clone(),
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });
        trigger_musiclist_drag_drop(&mut app, target_row);
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("move task exists");
        let run = task.0.take().expect("move task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::MoveMusiclistEntry(reply, params) = ivk_rx.recv().await.expect("move invoke is sent") else {
            panic!("unexpected musiclist move invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.entry_id, repeated_entry);
        assert_eq!(
            params.target,
            lianyin_share::structs::playlist_order::PlaylistMoveTarget::Head
        );
        reply.send(Ok(())).expect("reply move success");
        let mut cq = invocation
            .await
            .expect("move task does not panic")
            .expect("move task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(
            musiclist_entry_order(&app, container),
            before,
            "move waits for canonical reread"
        );
        assert_eq!(app.world().resource::<CapturedMusiclistEntryTasks>().0.len(), 1);
        assert!(
            app.world().resource::<MusiclistEntryDragState>().in_flight.is_some(),
            "the move gate remains held until canonical order is applied"
        );
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .expect("detail owner remains")
                .render_generation,
            4,
            "an order-only refresh must not rebuild the detail page"
        );

        let mut refresh_task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("canonical order refresh task exists");
        let refresh_run = refresh_task.0.take().expect("refresh task has a body");
        let (refresh_tx, mut refresh_rx) = mpsc::channel(1);
        let refresh = tokio::spawn(refresh_run(InvokeSender { ivk_tx: refresh_tx }));
        let Ivk::GetMusiclistEntries(reply, params) = refresh_rx.recv().await.expect("order refresh invoke is sent")
        else {
            panic!("unexpected musiclist order refresh invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.offset, 0);
        assert_eq!(params.limit, u32::MAX);
        reply
            .send(Ok(GetMusiclistEntriesReturn {
                items: vec![
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: repeated_entry.clone(),
                        sort_order: 0,
                        music_id: test_music_id(30),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: test_music_id(30),
                            ..default()
                        },
                    },
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: first_entry.clone(),
                        sort_order: 1,
                        music_id: test_music_id(30),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: test_music_id(30),
                            ..default()
                        },
                    },
                ],
                total: 2,
                has_more: false,
            }))
            .expect("reply canonical order");
        let mut refresh_cq = refresh
            .await
            .expect("refresh task does not panic")
            .expect("refresh task returns a command queue");
        refresh_cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(
            musiclist_entry_order(&app, container),
            vec![repeated_entry, first_entry]
        );
        assert!(app.world().resource::<MusiclistEntryDragState>().in_flight.is_none());
        assert!(
            app.world_mut().query::<&NeedRebind>().iter(app.world()).count() >= 1,
            "currently bound pooled rows are rebound without replacing the page"
        );
        assert!(app.world().get_entity(container).is_ok(), "detail owner is preserved");
    }

    #[tokio::test]
    async fn musiclist_entry_edit_move_failure_keeps_order_without_refresh() {
        let (mut app, container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let before = musiclist_entry_order(&app, container);
        let target_row = spawn_musiclist_drop_target(&mut app, container, 0, first_entry.clone());
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry,
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });
        trigger_musiclist_drag_drop(&mut app, target_row);
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedMusiclistEntryTasks>()
            .0
            .pop()
            .expect("move task exists");
        let run = task.0.take().expect("move task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::MoveMusiclistEntry(reply, _) = ivk_rx.recv().await.expect("move invoke is sent") else {
            panic!("unexpected musiclist move invoke");
        };
        reply
            .send(Err(anyhow::anyhow!("synthetic move failure")))
            .expect("reply move failure");
        let mut cq = invocation
            .await
            .expect("move task does not panic")
            .expect("move task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(musiclist_entry_order(&app, container), before);
        assert!(app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty());
        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(container)
                .expect("detail owner remains")
                .render_generation,
            4
        );
        assert!(app.world().resource::<MusiclistEntryDragState>().in_flight.is_none());
    }

    #[test]
    fn musiclist_entry_drag_drop_stale_owner_generation_emits_no_invoke() {
        let (mut app, container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let target_row = spawn_musiclist_drop_target(&mut app, container, 0, first_entry.clone());
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry,
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });
        app.world_mut()
            .get_mut::<MusiclistCurrentSort>(container)
            .expect("detail owner remains")
            .render_generation = 5;

        trigger_musiclist_drag_drop(&mut app, target_row);

        assert!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.is_empty(),
            "a drop captured by a stale detail generation must not emit an Invoke"
        );
        assert!(app.world().resource::<MusiclistEntryDragState>().session.is_none());
    }

    #[test]
    fn musiclist_entry_drag_cancel_and_route_invalidation_clear_session() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(crate::i18n::build_i18n("en"))
            .add_plugins(crate::router_setup::TestNavigationPlugin::default())
            .add_plugins(MusiclistViewPlugin);
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        let container = app
            .world_mut()
            .spawn(MusiclistCurrentSort {
                musiclist_id: "owner:Roadtrip".to_string(),
                render_generation: 4,
            })
            .id();
        let session = MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: test_entry_id(52),
            source_index: 0,
            owner_generation: 4,
            container_id: container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        };
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(session.clone());
        let camera = app.world_mut().spawn_empty().id();
        let target = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(PointerCancel {
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity: target,
            hit: HitData::new(camera, 0.0, None, None),
        });
        app.world_mut().flush();
        assert!(
            app.world().resource::<MusiclistEntryDragState>().session.is_none(),
            "pointer cancellation must release the drag gate"
        );

        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(session);
        app.update();
        assert!(
            app.world().resource::<MusiclistEntryDragState>().session.is_none(),
            "a missing/currently unrelated route invalidates the drag owner"
        );
    }

    #[test]
    fn musiclist_entry_drag_over_reuses_playlist_target_for_visual_feedback() {
        let (mut app, container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let target_row = spawn_musiclist_drop_target(&mut app, container, 0, first_entry);
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry,
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });

        trigger_musiclist_drag_over(&mut app, target_row);

        let session = app
            .world()
            .resource::<MusiclistEntryDragState>()
            .session
            .as_ref()
            .expect("valid drag remains active");
        assert_eq!(session.hover_target, Some(PlaylistMoveTarget::Head));
        assert_eq!(session.hover_index, Some(0));
        assert_eq!(session.track_count, 2);
    }

    #[test]
    fn musiclist_entry_drag_drop_uses_last_valid_hover_target_when_release_misses_row() {
        let (mut app, container, _, repeated_entry) = musiclist_entry_test_app();
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry,
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: Some(PlaylistMoveTarget::Head),
            hover_index: Some(0),
            track_count: 2,
        });
        let release_target = app.world_mut().spawn_empty().id();

        trigger_musiclist_drag_drop(&mut app, release_target);

        assert_eq!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.len(),
            1,
            "release outside the pooled row must keep the last valid drag-over target"
        );
    }

    #[test]
    fn musiclist_entry_drag_visual_feedback_shifts_hovered_row_and_resets_after_end() {
        let mut app = App::new();
        app.init_resource::<MusiclistEntryDragState>()
            .add_systems(Update, update_musiclist_entry_drag_visual_feedback_system);
        let container = app.world_mut().spawn_empty().id();
        let row = app
            .world_mut()
            .spawn((
                MusiclistDragVisualRow {
                    musiclist_id: "owner:Roadtrip".to_string(),
                    container_id: container,
                },
                PooledListItem { data_index: Some(0) },
                UiTransform::default(),
            ))
            .id();
        let indicator = app
            .world_mut()
            .spawn((
                MusiclistDragIndicator {
                    musiclist_id: "owner:Roadtrip".to_string(),
                    container_id: container,
                },
                Node {
                    display: Display::None,
                    ..default()
                },
                Visibility::Hidden,
            ))
            .id();
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: test_entry_id(53),
            source_index: 1,
            owner_generation: 4,
            container_id: container,
            hover_target: Some(lianyin_share::structs::playlist_order::PlaylistMoveTarget::Head),
            hover_index: Some(0),
            track_count: 2,
        });

        app.update();

        let shifted_y = match app.world().get::<UiTransform>(row).unwrap().translation.y {
            Val::Px(value) => value,
            other => panic!("drag feedback must use pixel translation, got {other:?}"),
        };
        assert!(shifted_y > 0.0 && shifted_y < 24.0);
        let indicator_node = app.world().get::<Node>(indicator).unwrap();
        assert_eq!(indicator_node.display, Display::Flex);
        assert_eq!(indicator_node.top, Val::Px(0.0));
        assert_eq!(app.world().get::<Visibility>(indicator), Some(&Visibility::Inherited));

        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = None;
        for _ in 0..24 {
            app.update();
        }

        assert_eq!(app.world().get::<UiTransform>(row).unwrap().translation.y, Val::Px(0.0));
        assert_eq!(app.world().get::<Node>(indicator).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Visibility>(indicator), Some(&Visibility::Hidden));
    }

    #[tokio::test]
    async fn musiclist_entry_drag_in_flight_old_owner_does_not_block_or_release_new_owner() {
        let (mut app, first_container, first_entry, repeated_entry) = musiclist_entry_test_app();
        let first_target = spawn_musiclist_drop_target(&mut app, first_container, 0, first_entry.clone());
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Roadtrip".to_string(),
            entry_id: repeated_entry,
            source_index: 1,
            owner_generation: 4,
            container_id: first_container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });
        trigger_musiclist_drag_drop(&mut app, first_target);
        assert_eq!(app.world().resource::<CapturedMusiclistEntryTasks>().0.len(), 1);

        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(
                R_MUSICLIST_DETAIL,
                PageArgs::from([("id", "owner:Second")]),
            ))
        })
        .expect("navigation resources")
        .expect("push replacement musiclist detail route");
        crate::router_setup::test_support::settle_navigation(&mut app);
        let second_container = app
            .world_mut()
            .spawn(MusiclistCurrentSort {
                musiclist_id: "owner:Second".to_string(),
                render_generation: 9,
            })
            .id();
        let second_head = test_entry_id(61);
        let second_moved = test_entry_id(62);
        app.world_mut()
            .entity_mut(second_container)
            .insert(MusicListDataSource::from_musiclist_tracks(
                "owner:Second".to_string(),
                vec![
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: second_head.clone(),
                        sort_order: 0,
                        music_id: test_music_id(60).clone(),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: test_music_id(60),
                            ..default()
                        },
                    },
                    PlaylistTrackEntry {
                        live_source: None,
                        entry_id: second_moved.clone(),
                        sort_order: 1,
                        music_id: test_music_id(63).clone(),
                        music: lianyin_share::structs::music::MusicMeta {
                            id: test_music_id(63),
                            ..default()
                        },
                    },
                ],
                2,
                true,
            ));
        let second_target = spawn_musiclist_drop_target(&mut app, second_container, 0, second_head);
        app.world_mut().resource_mut::<MusiclistEntryDragState>().session = Some(MusiclistEntryDragSession {
            musiclist_id: "owner:Second".to_string(),
            entry_id: second_moved,
            source_index: 1,
            owner_generation: 9,
            container_id: second_container,
            hover_target: None,
            hover_index: None,
            track_count: 0,
        });

        trigger_musiclist_drag_drop(&mut app, second_target);

        assert_eq!(
            app.world().resource::<CapturedMusiclistEntryTasks>().0.len(),
            2,
            "an old owner's in-flight request must not globally block the replacement owner"
        );

        let expected_new_operation = app
            .world()
            .resource::<MusiclistEntryDragState>()
            .in_flight
            .clone()
            .expect("replacement owner owns the current operation");
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedMusiclistEntryTasks>().0);
        let mut new_task = tasks.pop().expect("new owner move task");
        let mut old_task = tasks.pop().expect("old owner move task");

        let old_run = old_task.0.take().expect("old move task has a body");
        let (old_ivk_tx, mut old_ivk_rx) = mpsc::channel(1);
        let old_invocation = tokio::spawn(old_run(InvokeSender { ivk_tx: old_ivk_tx }));
        let Ivk::MoveMusiclistEntry(old_reply, _) = old_ivk_rx.recv().await.expect("old move invoke") else {
            panic!("unexpected old move invoke");
        };

        let new_run = new_task.0.take().expect("new move task has a body");
        let (new_ivk_tx, mut new_ivk_rx) = mpsc::channel(1);
        let new_invocation = tokio::spawn(new_run(InvokeSender { ivk_tx: new_ivk_tx }));
        let Ivk::MoveMusiclistEntry(new_reply, _) = new_ivk_rx.recv().await.expect("new move invoke") else {
            panic!("unexpected new move invoke");
        };

        old_reply.send(Ok(())).expect("reply old move success");
        let mut old_cq = old_invocation
            .await
            .expect("old move task does not panic")
            .expect("old move returns a command queue");
        old_cq.apply(app.world_mut());
        app.world_mut().flush();
        let actual_operation = app
            .world()
            .resource::<MusiclistEntryDragState>()
            .in_flight
            .as_ref()
            .expect("old callback must not release the replacement operation");
        assert!(musiclist_drag_operation_matches(
            actual_operation,
            &expected_new_operation
        ));

        new_reply
            .send(Err(anyhow::anyhow!("synthetic replacement failure")))
            .expect("reply new move failure");
        let mut new_cq = new_invocation
            .await
            .expect("new move task does not panic")
            .expect("new move returns a command queue");
        new_cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world().resource::<MusiclistEntryDragState>().in_flight.is_none(),
            "the matching callback releases exactly its own operation"
        );
    }

    #[test]
    fn musiclist_detail_action_visibility_keeps_remote_detail_without_delete() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin);
        let remote = MusicList {
            id: "remote-snapshot".to_string(),
            source_type: SourceType::RemoteMusiclistSnapshot,
            source_filter: Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list",
                "origin_display_name": "Living Room",
            })),
            ..MusicList::default()
        };
        let asset_server = app.world().resource::<AssetServer>().clone();
        let actions = app
            .world_mut()
            .spawn(super::musiclist_detail_management_actions(
                remote,
                String::new(),
                crate::plugin::svg_icon::Icons::new(asset_server),
                "Details".into(),
            ))
            .id();

        assert_eq!(app.world().get::<Visibility>(actions), Some(&Visibility::Inherited));
        assert_eq!(detail_action_counts(&app, actions), (1, 1));
    }

    #[test]
    fn remote_musiclist_snapshot_detail_ui_rejects_missing_or_malformed_source_metadata() {
        let malformed_filters = [
            None,
            Some(serde_json::json!({})),
            Some(serde_json::json!({
                "endpoint_id": 7,
                "musiclist_id": "remote-list",
                "origin_display_name": "Living Room",
                "revision_id": "sha256:abcdef0123456789",
            })),
            Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "",
                "origin_display_name": "Living Room",
                "revision_id": "sha256:abcdef0123456789",
            })),
        ];

        for source_filter in malformed_filters {
            let malformed = MusicList {
                source_type: SourceType::RemoteMusiclistSnapshot,
                source_filter,
                source_data: favorited_musiclist("favorite-local").source_data,
                ..MusicList::default()
            };

            assert_eq!(
                remote_musiclist_snapshot_detail_context(&malformed),
                Err(RemoteMusiclistSnapshotDetailError::InvalidSourceMetadata),
                "remote snapshot must not fall back to source_data or local detail semantics"
            );
            let policy = musiclist_detail_action_policy(&malformed);
            assert!(!policy.allow_content);
            assert!(!policy.allow_play);
        }

        for existing_source in [MusicList::default(), favorited_musiclist("favorite-local")] {
            assert_eq!(
                remote_musiclist_snapshot_detail_context(&existing_source),
                Ok(None),
                "local and favorited sources keep their existing detail path"
            );
            let policy = musiclist_detail_action_policy(&existing_source);
            assert!(policy.allow_content);
            assert!(policy.allow_play);
        }
    }

    fn favorited_musiclist(id: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            name: "Favorites".to_string(),
            source_data: Some(lianyin_share::structs::sharing::ContentSource {
                mode: SharedContentMode::Favorited,
                ..Default::default()
            }),
            ..MusicList::default()
        }
    }

    fn favorited_musiclist_msg(
        update_kind: FavoriteContentUpdateKind,
        content_type: SharedContentType,
        local_musiclist_id: Option<&str>,
    ) -> FavoritedContentChanged {
        FavoritedContentChanged(FavoritedContentUpdatedMsg {
            update_kind,
            content_type,
            local_musiclist_id: local_musiclist_id.map(str::to_string),
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list".to_string(),
            favorite: None,
            sync_meta: None,
            track_resolution: None,
        })
    }

    fn detail_change_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(crate::router_setup::TestNavigationPlugin::default())
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(AsyncTaskCount::default())
            .add_observer(on_favorited_musiclist_changed)
            .add_observer(dialogs::on_navigate_after_action)
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
                count.0 += 1;
            });
        {
            register_page_fixture(
                &mut app,
                R_MUSICLISTS,
                |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
            );
            register_page_fixture(
                &mut app,
                R_MUSICLIST_DETAIL,
                |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
            );
            with_page_navigation(app.world_mut(), |navigation| {
                navigation.push(page_location(
                    R_MUSICLIST_DETAIL,
                    PageArgs::from([("id", "favorite-local")]),
                ))
            })
            .expect("navigation resources")
            .expect("push detail route");
        }
        app.world_mut().spawn(MusiclistCurrentSort {
            musiclist_id: "favorite-local".to_string(),
            render_generation: 1,
        });
        crate::router_setup::test_support::settle_navigation(&mut app);
        app
    }

    fn spawn_detail_actions(musiclist: MusicList) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin);

        let asset_server = app.world().resource::<AssetServer>().clone();
        let actions = app
            .world_mut()
            .spawn(musiclist_detail_trailing_actions(
                musiclist,
                String::new(),
                crate::plugin::svg_icon::Icons::new(asset_server),
                "Details".into(),
            ))
            .id();

        (app, actions)
    }

    fn detail_action_counts(app: &App, actions: Entity) -> (usize, usize) {
        let action_children = app
            .world()
            .get::<Children>(actions)
            .expect("toolbar actions should spawn direct children");

        let detail_count = action_children
            .iter()
            .filter(|child| app.world().get::<super::MusiclistDetailBtn>(*child).is_some())
            .count();
        (action_children.len(), detail_count)
    }

    #[test]
    fn musiclist_toolbar_only_exposes_detail_entry() {
        for musiclist in [MusicList::default(), favorited_musiclist("favorite-local")] {
            let (app, actions) = spawn_detail_actions(musiclist);
            assert_eq!(detail_action_counts(&app, actions), (1, 1));
            let button = app.world().get::<Children>(actions).unwrap()[0];
            assert!(app.world().get::<Node>(button).is_some());
        }
    }

    #[test]
    fn favorited_detail_content_change_refreshes_current_detail_for_snapshot_sync_meta_and_dirty_marked() {
        for update_kind in [
            FavoriteContentUpdateKind::SnapshotUpdated,
            FavoriteContentUpdateKind::SyncMetaChanged,
            FavoriteContentUpdateKind::DirtyMarked,
        ] {
            let mut app = detail_change_test_app();

            app.world_mut().trigger(favorited_musiclist_msg(
                update_kind.clone(),
                SharedContentType::Musiclist,
                Some("favorite-local"),
            ));
            app.update();

            assert_eq!(
                app.world().resource::<AsyncTaskCount>().0,
                1,
                "update kind {:?} should refresh current favorited detail",
                update_kind
            );
        }
    }

    #[test]
    fn favorited_detail_content_change_unfavorited_navigates_away() {
        let mut app = detail_change_test_app();

        app.world_mut().trigger(favorited_musiclist_msg(
            FavoriteContentUpdateKind::Unfavorited,
            SharedContentType::Musiclist,
            Some("favorite-local"),
        ));
        crate::router_setup::test_support::settle_navigation(&mut app);
        crate::router_setup::test_support::settle_navigation(&mut app);

        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .map(|frame| frame.route_id.as_str()),
            Some(R_MUSICLISTS)
        );
    }

    #[test]
    fn musiclist_detail_stale_build_guard_keeps_newer_sort_children() {
        let mut world = World::default();
        let container = world
            .spawn(MusiclistCurrentSort {
                musiclist_id: "list-a".to_string(),
                render_generation: 2,
            })
            .id();
        let sentinel = world.spawn((Name::new("newer-sort-child"), ChildOf(container))).id();

        assert!(!musiclist_build_is_current(&world, container, "list-a", 1));

        assert!(world.get_entity(sentinel).is_ok());
        let current = world
            .get::<MusiclistCurrentSort>(container)
            .expect("sort state should remain");
        assert_eq!(current.render_generation, 2);
    }

    // T2: validates confirmed source loss -> detail observer -> ECS hierarchy.
    #[test]
    fn remote_musiclist_detail_expiry_invalidates_generation_and_removes_playback_entries() {
        let mut app = App::new();
        app.add_plugins((
            crate::router_setup::TestNavigationPlugin::default(),
            MusiclistViewPlugin,
        ))
        .insert_resource(crate::i18n::build_i18n("en"));
        app.init_asset::<SvgAsset>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });

        let detail_root = app
            .world_mut()
            .spawn((
                MusiclistCurrentSort {
                    musiclist_id: "remote-snapshot-local-id".to_string(),
                    render_generation: 7,
                },
                RemoteMusiclistDetailAvailability {
                    endpoint_id: "endpoint-a".to_string(),
                },
            ))
            .id();
        let play_all = app
            .world_mut()
            .spawn((
                MusiclistPlayAllBtn {
                    musiclist_id: "remote-snapshot-local-id".to_string(),
                },
                ChildOf(detail_root),
            ))
            .id();
        let pooled_list = app
            .world_mut()
            .spawn((
                UiMusiclistContainer {
                    musiclist_id: "remote-snapshot-local-id".to_string(),
                },
                ChildOf(detail_root),
            ))
            .id();
        let song_row = app
            .world_mut()
            .spawn((PooledMusicData(MusicListItem::default()), ChildOf(pooled_list)))
            .id();

        let mut snapshot = crate::ui::ui_event::browse_snapshot(&["endpoint-a"]);
        snapshot.clients_mut()[0].browse_availability =
            lianyin_share::structs::invoke::RemoteBrowseAvailability::Offline;
        app.world_mut().trigger(snapshot);
        app.update();

        assert_eq!(
            app.world()
                .get::<MusiclistCurrentSort>(detail_root)
                .expect("detail state should remain for existing back navigation")
                .render_generation,
            8,
            "expiry must invalidate any late detail command queue"
        );
        assert!(app.world().get_entity(play_all).is_err());
        assert!(app.world().get_entity(pooled_list).is_err());
        assert!(
            app.world().get_entity(song_row).is_err(),
            "the expired detail must not leave a song-row click target"
        );
    }
}

// ── 按钮点击事件处理 ──

fn musiclist_detail_route_is_current(router: &PageNavigationState, musiclist_id: &str) -> bool {
    !router.has_pending()
        && router.current().is_some_and(|frame| {
            frame.route_id.as_str() == crate::router_setup::R_MUSICLIST_DETAIL
                && frame.params.raw("id") == Some(musiclist_id)
        })
}

fn musiclist_entry_drag_session_still_valid(
    session: &MusiclistEntryDragSession,
    router: &PageNavigationState,
    current: &Query<&MusiclistCurrentSort>,
    data_source: Option<&MusicListDataSource>,
) -> bool {
    if !musiclist_detail_route_is_current(router, &session.musiclist_id) {
        return false;
    }
    let Ok(owner) = current.get(session.container_id) else {
        return false;
    };
    if owner.musiclist_id != session.musiclist_id || owner.render_generation != session.owner_generation {
        return false;
    }
    data_source
        .and_then(|source| source.items.get(session.source_index))
        .and_then(|item| item.musiclist_track.as_ref())
        .is_some_and(|binding| binding.musiclist_id == session.musiclist_id && binding.entry_id == session.entry_id)
}

fn cancel_invalid_musiclist_entry_drag_session(
    mut drag: ResMut<MusiclistEntryDragState>,
    router: Res<PageNavigationState>,
    current: Query<&MusiclistCurrentSort>,
    sources: Query<&MusicListDataSource>,
) {
    if drag.session.as_ref().is_some_and(|session| {
        !musiclist_entry_drag_session_still_valid(session, &router, &current, sources.get(session.container_id).ok())
    }) {
        drag.session = None;
    }
}

fn update_musiclist_entry_drag_visual_feedback_system(
    drag: Res<MusiclistEntryDragState>,
    mut settling: Local<bool>,
    mut indicators: Query<(&MusiclistDragIndicator, &mut Node, &mut Visibility)>,
    mut rows: Query<(&MusiclistDragVisualRow, &PooledListItem, &mut UiTransform)>,
) {
    let session = drag.session.as_ref();

    if session.is_none() && !drag.is_changed() && !*settling {
        return;
    }
    *settling = false;
    for (row_marker, pooled_item, transform) in &mut rows {
        let desired_y = match (session, pooled_item.data_index) {
            (Some(session), Some(row_index))
                if row_marker.container_id == session.container_id
                    && row_marker.musiclist_id == session.musiclist_id =>
            {
                crate::ui::view::playlist::playlist_drag_row_shift_px(
                    row_index,
                    session.hover_index,
                    session.hover_target.as_ref(),
                )
            }
            _ => 0.0,
        };
        *settling |= crate::ui::view::playlist::ease_drag_row(transform, desired_y);
    }

    for (indicator, mut node, mut visibility) in &mut indicators {
        let desired_top = session.and_then(|session| {
            (indicator.container_id == session.container_id && indicator.musiclist_id == session.musiclist_id)
                .then(|| {
                    let hover_index = session.hover_index?;
                    let target = session.hover_target.as_ref()?;
                    Some(crate::ui::view::playlist::playlist_drop_indicator_top(
                        hover_index,
                        target,
                        session.track_count,
                    ))
                })
                .flatten()
        });
        let Some(desired_top) = desired_top else {
            if node.display != Display::None {
                node.display = Display::None;
            }
            if *visibility != Visibility::Hidden {
                *visibility = Visibility::Hidden;
            }
            continue;
        };
        if node.display != Display::Flex {
            node.display = Display::Flex;
        }
        if node.top != Val::Px(desired_top) {
            node.top = Val::Px(desired_top);
        }
        if node.height != Val::Px(3.0) {
            node.height = Val::Px(3.0);
        }
        if *visibility != Visibility::Inherited {
            *visibility = Visibility::Inherited;
        }
    }
}

fn musiclist_entry_drag_target_row(
    entity: Entity,
    rows: &MusicRows,
) -> Option<(MusicListId, lianyin_share::structs::music::MusicListEntryId, usize)> {
    let (item, pooled) = rows.bound(entity)?;
    let binding = item.musiclist_track.as_ref()?;
    Some((
        binding.musiclist_id.clone(),
        binding.entry_id.clone(),
        pooled.data_index?,
    ))
}

fn on_musiclist_entry_drag_over(
    ev: On<PointerDragOver>,
    mut drag: ResMut<MusiclistEntryDragState>,
    router: Res<PageNavigationState>,
    current: Query<&MusiclistCurrentSort>,
    rows: MusicRows,
    sources: Query<&MusicListDataSource>,
) {
    let Some(session) = drag.session.as_ref() else { return };
    if !musiclist_entry_drag_session_still_valid(session, &router, &current, sources.get(session.container_id).ok()) {
        drag.session = None;
        return;
    }
    let Ok(data_source) = sources.get(session.container_id) else {
        return;
    };
    let Some((musiclist_id, hover_entry_id, hover_index)) = musiclist_entry_drag_target_row(ev.entity, &rows) else {
        return;
    };
    let Some(session) = drag.session.as_mut() else { return };
    if musiclist_id != session.musiclist_id {
        return;
    }
    let track_count = data_source.items.len();
    let next_target = crate::ui::view::playlist::resolve_playlist_drop_target(
        session.source_index,
        hover_index,
        &hover_entry_id,
        &session.entry_id,
        track_count,
    );
    session.hover_index = next_target.as_ref().map(|_| hover_index);
    session.hover_target = next_target;
    session.track_count = track_count;
}

fn on_musiclist_entry_drag_start(
    ev: On<PointerDragStart>,
    mut drag: ResMut<MusiclistEntryDragState>,
    handles: Query<&PooledPlaylistDragHandle>,
    rows: MusicRows,
    parents: Query<&ChildOf>,
    current: Query<(Entity, &MusiclistCurrentSort)>,
    router: Res<PageNavigationState>,
) {
    if drag.session.is_some() {
        return;
    }
    let Ok(handle) = handles.get(ev.entity) else { return };
    let Some((row, _)) = rows.bound(ev.entity) else { return };
    let Some(binding) = row.musiclist_track.as_ref() else {
        return;
    };
    if !binding.allow_move {
        return;
    }
    let Some((container_id, owner)) = parents
        .iter_ancestors::<ChildOf>(ev.entity)
        .find_map(|entity| current.get(entity).ok())
    else {
        return;
    };
    if owner.musiclist_id != binding.musiclist_id || !musiclist_detail_route_is_current(&router, &binding.musiclist_id)
    {
        return;
    }
    let session = MusiclistEntryDragSession {
        musiclist_id: binding.musiclist_id.clone(),
        entry_id: binding.entry_id.clone(),
        source_index: handle.data_index,
        owner_generation: owner.render_generation,
        container_id,
        hover_target: None,
        hover_index: None,
        track_count: 0,
    };
    if drag
        .in_flight
        .as_ref()
        .is_some_and(|operation| musiclist_drag_operation_matches_session(operation, &session))
    {
        return;
    }
    drag.session = Some(session);
}

fn on_musiclist_entry_drag_drop(
    ev: On<PointerDragDrop>,
    mut commands: Commands,
    mut drag: ResMut<MusiclistEntryDragState>,
    i18n: Res<crate::i18n::I18n>,
    router: Res<PageNavigationState>,
    current: Query<&MusiclistCurrentSort>,
    rows: MusicRows,
    sources: Query<&MusicListDataSource>,
) {
    let Some(session) = drag.session.take() else { return };
    if drag
        .in_flight
        .as_ref()
        .is_some_and(|operation| musiclist_drag_operation_matches_session(operation, &session))
    {
        return;
    }
    if !musiclist_entry_drag_session_still_valid(&session, &router, &current, sources.get(session.container_id).ok()) {
        return;
    }
    let Ok(data_source) = sources.get(session.container_id) else {
        return;
    };
    let target = musiclist_entry_drag_target_row(ev.entity, &rows)
        .and_then(|(target_musiclist_id, target_entry_id, hover_index)| {
            (target_musiclist_id == session.musiclist_id).then(|| {
                crate::ui::view::playlist::resolve_playlist_drop_target(
                    session.source_index,
                    hover_index,
                    &target_entry_id,
                    &session.entry_id,
                    data_source.items.len(),
                )
            })?
        })
        .or_else(|| session.hover_target.clone());
    let Some(target) = target else { return };
    drag.next_operation_id = drag.next_operation_id.wrapping_add(1);
    let operation = MusiclistEntryDragOperation {
        id: drag.next_operation_id,
        musiclist_id: session.musiclist_id.clone(),
        owner_generation: session.owner_generation,
        container_id: session.container_id,
    };
    drag.in_flight = Some(operation.clone());
    let i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .move_musiclist_entry(MoveMusiclistEntryInvoke {
                musiclist_id: session.musiclist_id.clone(),
                entry_id: session.entry_id,
                target,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let owns_operation = world
                .get_resource::<MusiclistEntryDragState>()
                .and_then(|drag| drag.in_flight.as_ref())
                .is_some_and(|current| musiclist_drag_operation_matches(current, &operation));
            if !owns_operation {
                return;
            }
            if result.is_err() {
                finish_musiclist_entry_drag_operation(world, &operation);
                if musiclist_entry_owner_is_current(world, &operation.musiclist_id) {
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("musiclist-entry-move-failed")).duration_ms(5000));
                }
                return;
            }
            let allow_remove = world
                .get::<MusicListDataSource>(operation.container_id)
                .and_then(|source| {
                    source.items.iter().find_map(|item| {
                        item.musiclist_track.as_ref().and_then(|binding| {
                            (binding.musiclist_id == operation.musiclist_id).then_some(binding.allow_remove)
                        })
                    })
                });
            let Some(allow_remove) = allow_remove else {
                finish_musiclist_entry_drag_operation(world, &operation);
                if musiclist_entry_operation_owner_is_current(world, &operation) {
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("playlist-refresh-failed")).duration_ms(5000));
                }
                return;
            };
            if !schedule_musiclist_entry_order_refresh(world, operation.clone(), allow_remove, i18n) {
                finish_musiclist_entry_drag_operation(world, &operation);
            }
        });
        Ok(cq)
    }));
}

fn on_musiclist_entry_drag_end(_ev: On<PointerDragEnd>, mut drag: ResMut<MusiclistEntryDragState>) {
    drag.session = None;
}

fn on_musiclist_entry_drag_cancel(_ev: On<PointerCancel>, mut drag: ResMut<MusiclistEntryDragState>) {
    drag.session = None;
}

fn finish_musiclist_entry_drag_operation(world: &mut World, operation: &MusiclistEntryDragOperation) {
    let owns_operation = world
        .get_resource::<MusiclistEntryDragState>()
        .and_then(|drag| drag.in_flight.as_ref())
        .is_some_and(|current| musiclist_drag_operation_matches(current, operation));
    if owns_operation {
        world.resource_mut::<MusiclistEntryDragState>().in_flight = None;
    }
}

fn musiclist_entry_operation_owner_is_current(world: &World, operation: &MusiclistEntryDragOperation) -> bool {
    world
        .get_resource::<PageNavigationState>()
        .and_then(|router| {
            musiclist_detail_route_is_current(router, &operation.musiclist_id)
                .then(|| router.current().and_then(|frame| frame.instance()))
                .flatten()
        })
        .is_some_and(|container_id| container_id == operation.container_id)
        && world
            .get::<MusiclistCurrentSort>(operation.container_id)
            .is_some_and(|current| {
                current.musiclist_id == operation.musiclist_id
                    && current.render_generation == operation.owner_generation
            })
}

fn schedule_musiclist_entry_order_refresh(
    world: &mut World,
    operation: MusiclistEntryDragOperation,
    allow_remove: bool,
    i18n: crate::i18n::I18n,
) -> bool {
    if !musiclist_entry_operation_owner_is_current(world, &operation) {
        return false;
    }
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                musiclist_id: operation.musiclist_id.clone(),
                offset: 0,
                limit: u32::MAX,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let owns_operation = world
                .get_resource::<MusiclistEntryDragState>()
                .and_then(|drag| drag.in_flight.as_ref())
                .is_some_and(|current| musiclist_drag_operation_matches(current, &operation));
            if !owns_operation {
                return;
            }
            let owner_is_current = musiclist_entry_operation_owner_is_current(world, &operation);
            let Ok(tracks) = result else {
                finish_musiclist_entry_drag_operation(world, &operation);
                if owner_is_current {
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("playlist-refresh-failed")).duration_ms(5000));
                }
                return;
            };
            if !owner_is_current {
                finish_musiclist_entry_drag_operation(world, &operation);
                return;
            }
            let Some(mut data_source) = world.get_mut::<MusicListDataSource>(operation.container_id) else {
                finish_musiclist_entry_drag_operation(world, &operation);
                world
                    .commands()
                    .trigger(ShowToast::warning(i18n.t("playlist-refresh-failed")).duration_ms(5000));
                return;
            };
            let refreshed = MusicListDataSource::from_musiclist_tracks(
                operation.musiclist_id.clone(),
                tracks.items,
                tracks.total as usize,
                allow_remove,
            );
            data_source.items = refreshed.items;
            data_source.total_count = refreshed.total_count;
            data_source.fully_loaded = refreshed.fully_loaded;
            data_source.remote_context = refreshed.remote_context;
            drop(data_source);

            let visible_rows = {
                let mut rows = world.query::<(Entity, &MusiclistDragVisualRow, &PooledListItem)>();
                rows.iter(world)
                    .filter_map(|(entity, marker, item)| {
                        (marker.container_id == operation.container_id && marker.musiclist_id == operation.musiclist_id)
                            .then_some(item.data_index)
                            .flatten()
                            .map(|target_index| (entity, target_index))
                    })
                    .collect::<Vec<_>>()
            };
            for (entity, target_index) in visible_rows {
                world.commands().entity(entity).insert(NeedRebind { target_index });
            }
            finish_musiclist_entry_drag_operation(world, &operation);
        });
        Ok(cq)
    }));
    true
}

fn schedule_musiclist_entry_refresh(world: &mut World, musiclist_id: MusicListId, _i18n: crate::i18n::I18n) -> bool {
    let Some(container_id) = world.get_resource::<PageNavigationState>().and_then(|router| {
        musiclist_detail_route_is_current(router, &musiclist_id)
            .then(|| router.current().and_then(|frame| frame.instance()))
            .flatten()
    }) else {
        return false;
    };
    if !world
        .get::<MusiclistCurrentSort>(container_id)
        .is_some_and(|current| current.musiclist_id == musiclist_id)
    {
        return false;
    }
    loading::load(world, container_id);
    true
}

fn musiclist_entry_owner_is_current(world: &mut World, musiclist_id: &str) -> bool {
    world
        .get_resource::<PageNavigationState>()
        .and_then(|router| {
            musiclist_detail_route_is_current(router, musiclist_id)
                .then(|| router.current().and_then(|frame| frame.instance()))
                .flatten()
        })
        .and_then(|container_id| world.get::<MusiclistCurrentSort>(container_id))
        .is_some_and(|current| current.musiclist_id == musiclist_id)
}

fn on_musiclist_entries_changed(
    ev: On<MusiclistRefreshRequested>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let musiclist_id = ev.musiclist_id.clone();
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        schedule_musiclist_entry_refresh(world, musiclist_id, i18n);
    });
}

fn on_musiclist_positions_changed(
    ev: On<crate::ui::ui_event::CatalogPositionsChanged>,
    details: Query<
        (Entity, &MusicListDataSource),
        (With<MusiclistCurrentSort>, Without<RemoteMusiclistDetailAvailability>),
    >,
    mut commands: Commands,
) {
    if details.is_empty() {
        return;
    }
    let affected: std::collections::HashSet<_> = ev.0.iter().collect();
    for (entity, data) in &details {
        if data.items.iter().any(|row| affected.contains(&row.music.id)) {
            commands.queue(move |world: &mut World| {
                if world.get::<MusiclistCurrentSort>(entity).is_some() {
                    loading::load(world, entity);
                }
            });
        }
    }
}

fn on_default_favorites_changed(
    ev: On<MusiclistChangedEvent>,
    details: Query<&MusiclistCurrentSort, With<DefaultFavoritesDetail>>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    if ev.0.kind != MusiclistChangeKind::Updated
        || !details.iter().any(|current| current.musiclist_id == ev.0.musiclist_id)
    {
        return;
    }
    let musiclist_id = ev.0.musiclist_id.clone();
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        schedule_musiclist_entry_refresh(world, musiclist_id, i18n);
    });
}

fn on_remove_musiclist_entry_requested(
    ev: On<RemoveMusicItemRequested>,
    mut commands: Commands,
    mut state: ResMut<MusiclistEntryMutationState>,
    current: Query<(Entity, &MusiclistCurrentSort)>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Some(MusicItemRemoveTarget::Musiclist { musiclist_id, entry_id }) = ev.0.remove.as_ref() else {
        return;
    };
    let Some((_container_id, _current)) = current
        .iter()
        .find(|(_, current)| current.musiclist_id == *musiclist_id)
    else {
        return;
    };
    if !state.removing.insert(entry_id.clone()) {
        return;
    }
    let musiclist_id = musiclist_id.clone();
    let entry_id = entry_id.clone();
    let i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .remove_musiclist_entry(RemoveMusiclistEntryInvoke {
                musiclist_id: musiclist_id.clone(),
                entry_id: entry_id.clone(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(mut state) = world.get_resource_mut::<MusiclistEntryMutationState>() {
                state.removing.remove(&entry_id);
            }
            if result.is_err() {
                if musiclist_entry_owner_is_current(world, &musiclist_id) {
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("musiclist-entry-remove-failed")).duration_ms(5000));
                }
                return;
            }
            schedule_musiclist_entry_refresh(world, musiclist_id, i18n);
        });
        Ok(cq)
    }));
}

fn on_play_musiclist_event(
    ev: On<LianYinlistEvent>,
    mut commands: Commands,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
) {
    let Some(guard) =
        crate::ui::playback_projection::selection_feedback::selection_guard(&mut commands, cache.as_deref(), None)
    else {
        return;
    };
    let musiclist_id = ev.musiclist_id.clone();
    info!("Playing musiclist: {}", musiclist_id);
    let task = crate::ui::playback_projection::selection_feedback::selection_task(
        &mut commands,
        guard.clone(),
        None,
        async move |ivk| {
            let result = ivk.play_musiclist(LianYinlistInvoke { guard, musiclist_id }).await;
            Ok(crate::ui::playback_projection::selection_feedback::selection_result(
                result,
                "play_musiclist",
                None,
            ))
        },
    );
    commands.trigger(task);
}

fn on_click_play_all(ev: On<TapActivate>, mut commands: Commands, btn: Single<(Entity, &MusiclistPlayAllBtn)>) {
    if ev.event_target() == btn.0.entity() {
        let musiclist_id = btn.1.musiclist_id.clone();
        commands.trigger(LianYinlistEvent { musiclist_id });
    }
}

fn on_click_detail(ev: On<TapActivate>, mut commands: Commands, btn: Single<(Entity, &MusiclistDetailBtn)>) {
    if ev.event_target() == btn.0.entity() {
        let musiclist_meta = btn.1.musiclist_meta.clone();
        let remote_context = match remote_musiclist_snapshot_detail_context(&musiclist_meta) {
            Ok(context) => context,
            Err(_) => {
                warn!("Ignored musiclist detail action with invalid remote snapshot metadata");
                return;
            }
        };
        let target = if let Some(context) = remote_context {
            let revision_id = context.revision_id.unwrap_or_default();
            MusiclistDetailDialogTarget::Remote {
                endpoint_id: context.endpoint_id,
                display_name: context.origin_display_name,
                musiclist_id: context.musiclist_id,
                musiclist_name: musiclist_meta.name.clone(),
                loaded_detail: Some(LoadedRemoteMusiclistDetail {
                    musiclist: musiclist_meta.clone(),
                    revision_id,
                    resolved_cover_hash: btn.1.resolved_cover_hash.clone(),
                }),
            }
        } else if musiclist_meta
            .source_data
            .as_ref()
            .is_some_and(|source| source.mode == SharedContentMode::Favorited)
        {
            MusiclistDetailDialogTarget::Favorited {
                musiclist_id: musiclist_meta.id.clone(),
                musiclist_name: musiclist_meta.name.clone(),
            }
        } else {
            MusiclistDetailDialogTarget::Local {
                musiclist_id: musiclist_meta.id.clone(),
                musiclist_name: musiclist_meta.name.clone(),
            }
        };
        commands.trigger(OpenMusiclistDetailDialog { target });
    }
}

fn on_favorited_musiclist_changed(
    ev: On<FavoritedContentChanged>,
    mut commands: Commands,
    sort_query: Query<(Entity, &MusiclistCurrentSort)>,
) {
    let Ok((container_id, current)) = sort_query.single() else {
        return;
    };
    let Some(action) = favorited_detail_change_action(
        ev.0.update_kind.clone(),
        ev.0.content_type.clone(),
        ev.0.local_musiclist_id.as_deref(),
        &current.musiclist_id,
    ) else {
        return;
    };

    match action {
        FavoritedDetailChangeAction::Refresh => {
            commands.queue(move |world: &mut World| loading::load(world, container_id));
        }
        FavoritedDetailChangeAction::NavigateAway => {
            commands.trigger(NavigateAfterAction {
                route_id: R_MUSICLISTS,
                params: PageArgs::new(),
            });
        }
    }
}
