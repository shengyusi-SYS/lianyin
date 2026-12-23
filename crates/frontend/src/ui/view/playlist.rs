//! 普通队列和全屏面板共享工具栏、曲序与版本校验。

use crate::router_setup::*;
use crate::ui::layout::ordinary_page_inset;
use crate::{
    invoke_sender::InvokeSender,
    plugin::AsyncTask,
    plugin::back_navigation::{BackTarget, BackTargetFamily},
    plugin::svg_icon::ResSvgIcons,
    router_setup::{R_PLAYLIST_DETAIL, R_PLAYLISTS},
    ui::{
        playback_projection::{
            bootstrap::{
                SharedPlaybackBootstrapApplyResult, SharedPlaybackBootstrapGuard, SharedPlaybackBootstrapRequest,
                apply_realtime_player_state_to_world, apply_shared_playback_bootstrap_payload_to_world,
                authority_zone_id_from_snapshot, begin_shared_playback_bootstrap, resolve_bootstrap_authority_snapshot,
                retarget_shared_playback_bootstrap_request,
            },
            context_reader::CurrentPlaybackContextReader,
            current_zone::{CurrentZonePlaybackProjection, refresh_current_zone_projection_resource},
        },
        player_state_cache::PlayerStateCache,
        ui_event::{ControlAuthorityChanged, WarningEvent},
        widget::{
            pooled_music_list::{
                MUSIC_ITEM_GAP, MUSIC_ITEM_HEIGHT, MusicListDataSource, MusicListItem, MusicRows, PooledMusicData,
                PooledPlaylistDragHandle,
            },
            sort_dialog::SortSelected,
        },
    },
};
use anyhow::Result;
use bevy::{
    camera::NormalizedRenderTarget,
    ecs::{schedule::common_conditions::resource_exists, world::CommandQueue},
    picking::Pickable,
    picking::{
        events::{PointerCancel, PointerDragDrop, PointerDragEnd, PointerDragOver, PointerDragStart, PointerState},
        pointer::{PointerButton, PointerId},
    },
    prelude::*,
};
use bevy_ui_router::prelude::{
    RouteQueries, RouteScroll, RouteScrollCommandsExt, RouteScrollRestorations, RouteScrollRestorePolicy,
};
use lianyin_share::structs::invoke::{GetZoneQueueWindowInvoke, GetZoneQueuesInvoke};
use lianyin_share::structs::zone_control::{ZoneQueueInfo, ZoneQueueReadVersion, ZoneTarget};
use lianyin_share::structs::{
    invoke::{
        DeletePlaylistInvoke, GetPlayerStateInvoke, GetPlaylistTracksInvoke, InvokeSenderTrait,
        MovePlaylistEntryInvoke, ReorderPlaylistInvoke,
    },
    music::MusicListEntryId,
    music_list::{MusicListId, SortField, SortOrder},
    player_state::{LiveZoneInfoResult, PlaybackOrderMode, PlayerState, ZoneControlAuthorityState},
    playlist_order::{
        PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, PlaylistMoveTarget, QueueWorkingOrderSummary,
        ResolvedPlaylistTrackOrderView, WorkingOrderAuthorityState,
    },
    query::PlayCursor,
};
use ui_widget::{
    NeedRebind, PooledList, PooledListBundle, PooledListItem, ThemeBackgroundColor, ThemeTextColor,
    calculate_content_height, calculate_item_top, tokens,
};

#[path = "playlist/copy_to_zone_dialog.rs"]
mod copy_to_zone_dialog;
#[path = "playlist/management_dialog.rs"]
mod management_dialog;
#[path = "playlist/save_dialog.rs"]
mod save_dialog;
#[path = "playlist/selector.rs"]
mod selector;

use save_dialog::OpenSavePlaylistAsMusiclistDialog;

// Re-exports for external consumers and sibling modules
pub(super) use bootstrap::apply_playlist_bootstrap_cache_update;
pub(super) use bootstrap::next_playlist_page_request_generation;
pub(super) use bootstrap::playlist_entry_from_state;
pub(super) use bootstrap::warning_event;
pub(super) use route_guard::capture_playlist_move_authority_guard;
pub(super) use route_guard::current_playlist_route_guard;
pub(super) use route_guard::current_playlist_zone_id;
pub(super) use route_guard::playlist_apply_guard_matches;
pub(super) use route_guard::playlist_authority_zone_id;
pub(crate) use route_guard::playlist_queue_edit_allowed;
#[cfg(test)]
pub(super) use route_guard::playlist_route_follows_current_zone_change;
pub(crate) use toolbar::playlist_membership_edit_disabled;
pub(crate) use toolbar::playlist_sort_button_disabled;
pub(crate) use toolbar::sync_playlist_toolbar_buttons;
pub(super) use types::PlaylistApplyGuard;
pub(crate) use types::PlaylistAuthorityIdentity;
pub(crate) use types::PlaylistDragIndicator;
pub(crate) use types::PlaylistDragRouteScope;
pub(crate) use types::PlaylistDragSession;
pub use types::PlaylistDragState;
pub(crate) use types::PlaylistDropInFlight;
pub(crate) use types::PlaylistPageRequest;
pub(super) use types::PlaylistPageRequestSequence;
pub(crate) use types::PlaylistPointerDragSession;
pub(crate) use types::PlaylistWriteGate;
pub use types::UiPlaylistContainer;

// Re-exports for test code (used via `use super::*` in tests.rs)
#[allow(unused_imports)]
#[cfg(test)]
use bootstrap::{bootstrap_playlist_selection, cached_playlist_selection, resolve_root_playlist_selection};
#[allow(unused_imports)]
pub(super) use drag::{
    ease_drag_row, edge_auto_scroll_delta, playlist_drag_route_scope, playlist_drag_row_shift_px,
    playlist_drag_session_matches_current_state, playlist_drop_indicator_top, playlist_drop_response_matches_pending,
    resolve_playlist_drop_target,
};
#[allow(unused_imports)]
pub(super) use route_guard::{
    playlist_apply_guard_matches_state, playlist_current_zone_change_target_zone_id, root_zone_guard_matches,
};

const PAGE_TAG: &str = "playlist";
const DRAG_INSERT_LINE_BASE_HEIGHT: f32 = 3.0;
const DRAG_INSERT_LINE_PULSE_HEIGHT: f32 = 0.0;
const DRAG_ROW_SHIFT_PX: f32 = 24.0;
const PLAYLIST_SORT_OPTIONS: &[(SortField, SortOrder, &str)] = &[
    (SortField::SortOrder, SortOrder::Asc, "sort-default-order"),
    (SortField::Title, SortOrder::Asc, "sort-title-asc"),
    (SortField::Title, SortOrder::Desc, "sort-title-desc"),
    (SortField::Artist, SortOrder::Asc, "sort-artist-asc"),
    (SortField::Artist, SortOrder::Desc, "sort-artist-desc"),
    (SortField::Duration, SortOrder::Asc, "sort-duration-asc"),
    (SortField::Duration, SortOrder::Desc, "sort-duration-desc"),
];

#[derive(Component)]
pub(crate) struct PlaylistCurrentSort {
    pub(crate) playlist_id: MusicListId,
    sort_field: SortField,
    sort_order: SortOrder,
    resolved_view: ResolvedPlaylistTrackOrderView,
    working_order: Option<QueueWorkingOrderSummary>,
    editable_authority: Option<PlaylistEditableAuthoritySnapshot>,
    pub(crate) write_gate: PlaylistWriteGate,
}

#[path = "playlist/native.rs"]
pub(crate) mod native;
pub(crate) mod surface;
mod types;

/// 播放列表选择器按钮标记
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
struct PlaylistSelectorBtn {
    container_id: Entity,
}

#[derive(Component, Clone)]
pub(crate) struct PlaylistLocateButton {
    container_id: Entity,
}

#[derive(Resource, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistSortDialogOwner {
    container_id: Entity,
    queue: lianyin_share::structs::zone_control::ZoneQueueRef,
    expected_version: ZoneQueueReadVersion,
}

/// Queue management overlay marker (also used by selector submission cleanup).
#[derive(Component)]
struct PlaylistDropdownPanel;

/// 该页面工作台的播放列表元数据，供所属选择器使用。
#[derive(Component, Clone, Default)]
struct AllPlaylistsMeta {
    queues: Vec<ZoneQueueInfo>,
    revision: u64,
    target: Option<ZoneTarget>,
    observed_publication: Option<(uuid::Uuid, u64)>,
}

impl From<lianyin_share::structs::zone_control::ZoneQueues> for AllPlaylistsMeta {
    fn from(directory: lianyin_share::structs::zone_control::ZoneQueues) -> Self {
        Self {
            queues: directory.queues,
            revision: directory.revision,
            target: Some(directory.target),
            observed_publication: None,
        }
    }
}

fn directory_after_read(world: &World, owner: Entity, mut directory: AllPlaylistsMeta) -> AllPlaylistsMeta {
    let Some(target) = directory.target.as_ref() else {
        return directory;
    };
    let started = world
        .get::<PlaylistPageRequest>(owner)
        .and_then(|request| request.workspace_snapshot_at_start);
    if let Some(snapshot) = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.observed_snapshot(target))
        && snapshot.workspace.target == *target
    {
        let publication = (snapshot.host_runtime_epoch, snapshot.snapshot_revision);
        if started.is_none_or(|(epoch, revision)| epoch != publication.0 || revision < publication.1)
            && snapshot.workspace.revision >= directory.revision
        {
            directory = AllPlaylistsMeta::from(snapshot.workspace.clone());
        }
        // Even when the direct read is newer, this already-observed publication
        // must not be replayed on a later unrelated PlayerState cache change.
        directory.observed_publication = Some(publication);
    }
    if let Some(current) = world.get::<AllPlaylistsMeta>(owner)
        && current.target == directory.target
        && current.revision > directory.revision
    {
        return current.clone();
    }
    directory
}

#[cfg(test)]
fn all_playlists_meta_from_workspace_snapshot(
    workspace_snapshot: Option<&lianyin_share::structs::playlist_order::ZoneWorkspaceSnapshot>,
) -> AllPlaylistsMeta {
    AllPlaylistsMeta {
        revision: workspace_snapshot.map_or(0, |snapshot| snapshot.revision),
        queues: workspace_snapshot
            .map(|snapshot| {
                snapshot
                    .queues
                    .iter()
                    .map(|queue| ZoneQueueInfo {
                        id: queue.id.clone(),
                        name: queue.name.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        ..Default::default()
    }
}

#[derive(Component)]
struct PlaylistRootContainer;

/// 删除播放列表事件
#[derive(Event)]
struct DeletePlaylistEvent {
    zone_target: ZoneTarget,
    remote: Option<lianyin_share::structs::invoke::RemoteZonePlaybackAuthority>,
    expected_revision: u64,
    playlist_id: MusicListId,
    container_id: Entity,
    generation: u64,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct PlaylistSelection {
    playlist_id: MusicListId,
    scroll_to_entry_id: Option<MusicListEntryId>,
}

/// 播放列表页面当前展示的来源上下文，在页面内容构建时捕获，
/// copy-to-zone dialog/submit/selector 统一从所属页面消费，避免重新推导。
#[derive(Component, Clone, Debug)]
pub(crate) struct PlaylistPageSourceContext {
    pub source_target: ZoneTarget,
    pub queue_id: String,
    pub authority_revision: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct PlaylistBootstrapCacheUpdate {
    live_zone: Option<LiveZoneInfoResult>,
    player_state: PlayerState,
    bootstrap_request: Option<SharedPlaybackBootstrapRequest>,
}

#[derive(Component, Clone)]
pub(crate) struct QueueWindowState {
    pub(crate) version: ZoneQueueReadVersion,
    pub(crate) metadata_epoch: uuid::Uuid,
    pub(crate) metadata_observation_generation: u64,
    pub(crate) metadata_revisions: std::collections::HashMap<MusicListEntryId, u64>,
}

fn install_queue_window_state(world: &mut World, owner: Entity, target: &ZoneTarget, mut window: QueueWindowState) {
    window.metadata_observation_generation = world
        .get::<PlaylistPageRequest>(owner)
        .and_then(|request| request.metadata_observation_at_start.as_ref())
        .filter(|(started_target, _)| started_target == target)
        .map_or(0, |(_, generation)| *generation);
    world.entity_mut(owner).insert(window);
}

#[cfg(test)]
use lianyin_share::structs::music_list::MusicList;
mod bootstrap;
mod loading;

#[derive(Event, Clone)]
pub(crate) struct RefreshPlaylistView {
    pub playlist_id: MusicListId,
    pub container_id: Entity,
    pub sort_field: Option<SortField>,
    pub sort_order: Option<SortOrder>,
    pub mutation_generation: u64,
    pub operation_warning_key: Option<&'static str>,
    pub refresh_workspace: bool,
}

pub(crate) fn mutation_refresh_request(
    playlist_id: MusicListId,
    container_id: Entity,
    generation: u64,
    sort_field: Option<SortField>,
    sort_order: Option<SortOrder>,
    operation_warning_key: Option<&'static str>,
) -> RefreshPlaylistView {
    RefreshPlaylistView {
        refresh_workspace: false,
        playlist_id,
        container_id,
        sort_field,
        sort_order,
        mutation_generation: generation,
        operation_warning_key,
    }
}

/// Enroll only the visible destination Queue in its existing mutation/refresh lifecycle.
pub(crate) fn begin_queue_add_refresh(
    world: &mut World,
    queue: &lianyin_share::structs::zone_control::ZoneQueueRef,
) -> Result<Option<RefreshPlaylistView>, ()> {
    let Some(entity) = surface::active_container(world) else {
        return Ok(None);
    };
    if !world
        .get::<PlaylistPageSourceContext>(entity)
        .is_some_and(|context| context.source_target == queue.target && context.queue_id == queue.queue_id)
    {
        return Ok(None);
    }
    let queue_id = &queue.queue_id;
    let Some(mut current) = world
        .get_mut::<PlaylistCurrentSort>(entity)
        .filter(|current| current.playlist_id == *queue_id)
    else {
        return Ok(None);
    };
    let generation = current.write_gate.begin_mutation().ok_or(())?;
    Ok(Some(mutation_refresh_request(
        queue_id.to_owned(),
        entity,
        generation,
        None,
        None,
        None,
    )))
}

#[derive(Event, Clone)]
pub(crate) struct PlaylistTrackRemovedLocally {
    pub queue: lianyin_share::structs::zone_control::ZoneQueueRef,
    pub entry_id: MusicListEntryId,
}

#[derive(Component, Clone)]
struct PlaylistListInnerContent {
    playlist_id: MusicListId,
    container_id: Entity,
}

/// UI nodes live under this page owner; empty/invalid results remove this binding before replacing children.
#[derive(Component, Clone, Copy)]
struct PlaylistPageUi;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlaylistListOwner(pub(crate) Entity);

#[derive(Component, Clone)]
pub(crate) struct PlaylistDragVisualRow {
    pub(crate) playlist_id: MusicListId,
    pub(crate) container_id: Entity,
}

#[derive(Component)]
struct PlaylistPendingFocus(usize);

/// Keep retained page memory current using the existing playback publication, without rereading rows.
fn remember_playlist_cursor(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Option<Res<PlayerStateCache>>,
    mut pages: Query<(&PlaylistPageSourceContext, &mut MusicListDataSource)>,
) {
    let Some(projection) = projection.filter(|projection| projection.is_changed()) else {
        return;
    };
    let Some(state) = projection.snapshot() else { return };
    let Some(queue) = state.music_list_id.as_deref() else {
        return;
    };
    let Some(entry) = playlist_entry_from_state(state, queue) else {
        return;
    };
    for (context, mut source) in &mut pages {
        if cache.as_deref().and_then(PlayerStateCache::effective_current_target) == Some(&context.source_target)
            && context.source_target.zone_id == state.zone_id
            && context.queue_id == queue
            && source.remembered_entry.as_ref() != Some(&entry)
        {
            source.remembered_entry = Some(entry.clone());
        }
    }
}

fn ready_playlist_scroll_restore(
    lists: Query<(
        Entity,
        &PlaylistListOwner,
        &RouteScroll,
        &PooledList,
        &ui_widget::PooledListBinding,
        &ComputedNode,
        Option<&PlaylistPendingFocus>,
    )>,
    pages: Query<&loading::PlaylistLoadState>,
    restores: RouteQueries,
    locates: locate::PendingLocate,
    mut commands: Commands,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
) {
    let restores = restores.read();
    for (entity, owner, marker, list, binding, computed, focus) in &lists {
        if pages.get(owner.0) == Ok(&loading::PlaylistLoadState::Ready)
            && computed.size().y > 0.0
            && ui_widget::list_extent_is_ready(list, binding, computed)
        {
            if let Some(restore) = restores.pending(entity, marker.key()) {
                commands.ready_route_scroll(restore.id());
                commands.entity(entity).remove::<PlaylistPendingFocus>();
                redraw.write(bevy::window::RequestRedraw);
                continue;
            }
            let scale = computed.inverse_scale_factor();
            let visible_height = computed.content_box().height() * scale;
            if visible_height <= 0.0 {
                continue;
            }
            let scroll = computed.scroll_position * scale;
            if locates.apply(owner.0, entity, list, visible_height, scroll, &mut commands) {
                if focus.is_some() {
                    commands.entity(entity).remove::<PlaylistPendingFocus>();
                }
                redraw.write(bevy::window::RequestRedraw);
            } else if let Some(focus) = focus {
                let top = calculate_item_top(focus.0, list.item_height, list.gap);
                locate::scroll_to_row(&mut commands, entity, scroll.x, top);
                commands.entity(entity).remove::<PlaylistPendingFocus>();
                redraw.write(bevy::window::RequestRedraw);
            }
        }
    }
}

mod locate;
mod toolbar;

mod route_guard;

mod drag;

#[cfg(test)]
pub(crate) fn test_playlist_current_sort(
    playlist_id: &str,
    working_order: Option<QueueWorkingOrderSummary>,
) -> PlaylistCurrentSort {
    PlaylistCurrentSort {
        playlist_id: playlist_id.to_string(),
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
        working_order,
        editable_authority: None,
        write_gate: PlaylistWriteGate::default(),
    }
}

#[cfg(test)]
pub(crate) fn test_playlist_current_sort_with_authority(
    playlist_id: &str,
    guard: PlaylistMoveAuthorityGuard,
) -> PlaylistCurrentSort {
    PlaylistCurrentSort {
        editable_authority: Some(PlaylistEditableAuthoritySnapshot { guard }),
        ..test_playlist_current_sort(playlist_id, None)
    }
}

fn playlist_write_gate_for_rebuild(
    world: &World,
    container_id: Entity,
    playlist_id: &str,
    apply_guard: &PlaylistApplyGuard,
) -> (PlaylistWriteGate, Option<&'static str>) {
    let Some(current) = world.get::<PlaylistCurrentSort>(container_id) else {
        return (PlaylistWriteGate::default(), None);
    };
    let same_domain = world
        .get::<PlaylistPageSourceContext>(container_id)
        .is_none_or(|previous| {
            apply_guard.zone_id.as_deref() == Some(previous.source_target.zone_id.as_str())
                && apply_guard
                    .target
                    .as_ref()
                    .is_none_or(|target| target == &previous.source_target)
                && world
                    .get_resource::<PlayerStateCache>()
                    .and_then(|cache| cache.control_authority_snapshot.as_ref())
                    .is_some_and(|snapshot| snapshot.control_authority_revision == previous.authority_revision)
        });
    if current.playlist_id == playlist_id && same_domain {
        let root_request_generation =
            (matches!(apply_guard.selection, surface::QueueSurfaceSelection::FollowZoneBrowse)
                && apply_guard.page_container_id == Some(container_id))
            .then_some(apply_guard.request_generation)
            .flatten();
        let active_root_request_generation = world
            .get::<PlaylistPageRequest>(container_id)
            .map(|generation| generation.generation);
        let gate =
            if world.get::<loading::PlaylistLoadState>(container_id) == Some(&loading::PlaylistLoadState::Loading) {
                current.write_gate.after_successful_reload()
            } else {
                current.write_gate
            };
        gate.settle_canonical_rebuild(root_request_generation, active_root_request_generation)
    } else {
        (current.write_gate.for_new_owner(), None)
    }
}

pub(crate) fn resolve_copy_to_zone_source_context(
    page_context: Option<&PlaylistPageSourceContext>,
) -> Option<lianyin_share::structs::zone_control::ZoneQueueRef> {
    let context = page_context?;
    if context.source_target.zone_id.is_empty() || context.queue_id.is_empty() {
        return None;
    }
    Some(lianyin_share::structs::zone_control::ZoneQueueRef {
        target: context.source_target.clone(),
        queue_id: context.queue_id.clone(),
    })
}

pub struct PlaylistViewPlugin;
impl Plugin for PlaylistViewPlugin {
    fn build(&self, app: &mut App) {
        management_dialog::install(app);
        native::install(app);
        app.add_observer(on_delete_playlist_event)
            .add_observer(observers::on_refresh_playlist_view)
            .add_observer(observers::on_playlist_track_removed_locally)
            .add_observer(drag::on_playlist_drag_handle_start)
            .add_observer(drag::on_playlist_drag_over_row)
            .add_observer(drag::on_playlist_drag_drop_row)
            .add_observer(drag::on_playlist_drag_handle_end)
            .add_observer(drag::on_playlist_drag_cancel)
            .add_systems(
                Update,
                (
                    drag::cancel_invalid_playlist_drag_session_system,
                    drag::update_playlist_drag_visual_feedback_system,
                    toolbar::sync_playlist_toolbar_buttons_system,
                ),
            )
            .add_observer(loading::on_authority_changed)
            .add_observer(loading::on_playlists_changed)
            .add_systems(
                Update,
                (
                    remember_playlist_cursor,
                    loading::invalidate_changed_playback,
                    loading::invalidate_shared_queue,
                    loading::sync_shared_workspace,
                    loading::refresh_shared_metadata
                        .before(crate::ui::widget::pooled_music_list::MusicListPresentation),
                    loading::reconcile_active_page,
                )
                    .chain()
                    .after(PageNavigationSet::Published),
            )
            .add_systems(
                Update,
                locate::deliver_routed_locate
                    .after(PageNavigationSet::Published)
                    .run_if(resource_exists::<locate::RoutedLocate>),
            )
            .add_message::<bevy::window::RequestRedraw>()
            .add_systems(
                PostUpdate,
                ready_playlist_scroll_restore.after(bevy::ui::UiSystems::Layout),
            )
            .init_resource::<PlaylistPageRequestSequence>()
            .init_resource::<PlaylistDragState>()
            .init_resource::<save_dialog::SavePlaylistAsMusiclistDialogState>()
            .add_observer(save_dialog::on_open_save_playlist_as_musiclist_dialog)
            .add_observer(save_dialog::save_dialog_request_close)
            .add_observer(save_dialog::dismiss_save_playlist_as_musiclist_dialog)
            .add_systems(
                Update,
                copy_to_zone_dialog::dismiss_departed
                    .after(PageNavigationSet::Published)
                    .run_if(any_with_component::<copy_to_zone_dialog::CopyPlaylistToZoneDialogOverlay>),
            );
    }
}

pub(crate) struct PlaylistBackQueries {
    save: QueryState<Entity, With<save_dialog::SavePlaylistAsMusiclistDialogOverlay>>,
}

impl FromWorld for PlaylistBackQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            save: world.query_filtered(),
        }
    }
}

impl PlaylistBackQueries {
    pub(crate) fn resolve(&mut self, world: &World) -> Option<BackTarget> {
        BackTarget::from_private(
            BackTargetFamily::SavePlaylistAsMusiclistDialog,
            save_dialog::resolve_save_playlist_private_back_with_query(world, &mut self.save),
        )
    }
}

pub(crate) fn trigger_playlist_private_back(world: &mut World, family: BackTargetFamily) -> bool {
    match family {
        BackTargetFamily::SavePlaylistAsMusiclistDialog => {
            save_dialog::trigger_save_playlist_private_back(world);
            true
        }
        _ => false,
    }
}

mod observers;

// Re-exports for test code (observers module declared after other modules)
#[cfg(test)]
#[allow(unused_imports)]
pub(super) use observers::{
    clear_playlist_root_container_metadata, clear_playlist_root_fail_closed_state,
    fail_closed_playlists_root_bootstrap_queue, remove_playlist_track_from_data_source,
};

fn on_delete_playlist_event(
    ev: On<DeletePlaylistEvent>,
    mut commands: Commands,
    drag_state: Option<Res<PlaylistDragState>>,
) {
    if drag_state.as_ref().is_some_and(|state| state.is_busy()) {
        return;
    }
    let zone_target = ev.zone_target.clone();
    let remote = ev.remote;
    let expected_revision = ev.expected_revision;
    let playlist_id = ev.playlist_id.clone();
    let container_id = ev.container_id;
    let generation = ev.generation;
    info!("Deleting playlist: {}", playlist_id);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let playlist_id = playlist_id.clone();
        let delete_result = ivk
            .delete_playlist(DeletePlaylistInvoke {
                playlist_id: playlist_id.clone(),
                zone_target: zone_target.clone(),
                remote,
                expected_revision,
            })
            .await
            .and_then(|outcome| {
                anyhow::ensure!(
                    outcome.receipt.target == zone_target,
                    "workspace receipt target changed"
                );
                let commit = outcome
                    .receipt
                    .result
                    .as_ref()
                    .map_err(|error| anyhow::anyhow!(error.clone()))?;
                anyhow::ensure!(
                    commit.deleted_queue_ids.contains(&playlist_id),
                    "workspace receipt did not delete the requested Queue"
                );
                Ok(outcome)
            });
        if let Err(error) = &delete_result {
            error!(%error, "delete_playlist failed");
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                let mut refresh = mutation_refresh_request(
                    playlist_id,
                    container_id,
                    generation,
                    None,
                    None,
                    Some("playlist-delete-failed"),
                );
                refresh.refresh_workspace = true;
                world.commands().trigger(refresh);
            });
            return Ok(cq);
        }
        info!("Playlist {} deleted", playlist_id);

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world
                .get::<PlaylistPageSourceContext>(container_id)
                .is_some_and(|context| context.source_target != zone_target)
            {
                return;
            }
            if delete_result.as_ref().is_ok_and(|outcome| !outcome.issues.is_empty())
                && playlist_delete_success_owner(world, &playlist_id, container_id, generation)
                    == PlaylistDeleteSuccessOwner::Current
            {
                world.commands().trigger(warning_event("playlist-delete-incomplete"));
            }
            apply_playlist_delete_success(world, &playlist_id, container_id, generation);
        });
        Ok(cq)
    }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaylistDeleteSuccessOwner {
    Current,
    Inactive,
    Stale,
    Unresolved,
}

fn playlist_delete_success_owner(
    world: &World,
    playlist_id: &str,
    container_id: Entity,
    generation: u64,
) -> PlaylistDeleteSuccessOwner {
    let Some(current) = world.get::<PlaylistCurrentSort>(container_id) else {
        return PlaylistDeleteSuccessOwner::Stale;
    };
    if current.playlist_id != playlist_id || !current.write_gate.owns_mutation(generation) {
        return PlaylistDeleteSuccessOwner::Stale;
    }
    if !surface::is_active(world, container_id) {
        return PlaylistDeleteSuccessOwner::Inactive;
    }
    let Some(owner) = world.get::<surface::QueueSurfaceOwner>(container_id) else {
        return PlaylistDeleteSuccessOwner::Stale;
    };
    match &owner.selection {
        surface::QueueSurfaceSelection::FollowZoneBrowse => {
            match world.get::<PlaylistPageSourceContext>(container_id) {
                Some(context) if context.queue_id == playlist_id => PlaylistDeleteSuccessOwner::Current,
                Some(_) => PlaylistDeleteSuccessOwner::Stale,
                None => PlaylistDeleteSuccessOwner::Unresolved,
            }
        }
        surface::QueueSurfaceSelection::PinnedQueue(queue) if queue == playlist_id => {
            PlaylistDeleteSuccessOwner::Current
        }
        _ => PlaylistDeleteSuccessOwner::Stale,
    }
}

fn apply_playlist_delete_success(world: &mut World, playlist_id: &str, container_id: Entity, generation: u64) {
    match playlist_delete_success_owner(world, playlist_id, container_id, generation) {
        PlaylistDeleteSuccessOwner::Current => {}
        PlaylistDeleteSuccessOwner::Inactive => {
            if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id) {
                current.write_gate.block_mutation(generation);
            }
            loading::invalidate_queue_views(world, playlist_id, None);
            sync_playlist_toolbar_buttons(world);
            return;
        }
        PlaylistDeleteSuccessOwner::Stale => return,
        PlaylistDeleteSuccessOwner::Unresolved => {
            if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id)
                && current.write_gate.block_mutation(generation)
            {
                world.commands().trigger(warning_event("playlist-refresh-failed"));
                if let Some(mut state) = world.get_mut::<loading::PlaylistLoadState>(container_id) {
                    *state = loading::PlaylistLoadState::Failed;
                }
                sync_playlist_toolbar_buttons(world);
            }
            return;
        }
    }
    if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id) {
        current.write_gate.block_mutation(generation);
    }
    loading::invalidate_queue_views(world, playlist_id, None);
    surface::set_selection(world, container_id, surface::QueueSurfaceSelection::FollowZoneBrowse);
}

pub fn build_playlist_detail(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    let playlist_id = params.raw("id").unwrap_or("").to_string();
    let container_id = world
        .spawn((
            ChildOf(parent),
            Name::new("playlist_detail_page"),
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::hidden(),
                ..default()
            },
        ))
        .id();
    native::page_body(world, container_id);
    surface::initialize_queue_surface(
        world,
        container_id,
        container_id,
        surface::QueueSurfaceSelection::PinnedQueue(playlist_id),
    );
    container_id
}

fn request_playlist_detail(world: &mut World, container_id: Entity, playlist_id: String) {
    let requested_view_hint = world
        .get::<PlaylistCurrentSort>(container_id)
        .map(|current| current.resolved_view.clone())
        .or_else(|| {
            world
                .get_resource::<CurrentZonePlaybackProjection>()
                .and_then(|projection| {
                    let availability = CurrentPlaybackContextReader::availability(projection);
                    (availability.queue_id.as_deref() == Some(playlist_id.as_str()))
                        .then(|| availability.active_working_order_view)
                        .flatten()
                })
        });
    let initial_authority_identity = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .map(PlaylistAuthorityIdentity::from_snapshot);
    if let Some(identity) = initial_authority_identity.clone() {
        world.entity_mut(container_id).insert(identity);
    }
    let current_zone_id = current_playlist_zone_id(world);
    let generation = next_playlist_page_request_generation(&mut world.resource_mut::<PlaylistPageRequestSequence>());
    let mut apply_guard = current_zone_id
        .map(|zone_id| PlaylistApplyGuard::detail(playlist_id.clone(), Some(zone_id)))
        .unwrap_or_else(|| PlaylistApplyGuard::detail_fail_closed(playlist_id.clone()));
    apply_guard.page_container_id = Some(container_id);
    apply_guard.host_page = world
        .get::<surface::QueueSurfaceOwner>(container_id)
        .map(|owner| owner.host_page);
    apply_guard.request_generation = Some(generation);
    loading::spawn_load(world, container_id, generation, move |ivk| async move {
        builder(
            ivk,
            playlist_id,
            container_id,
            requested_view_hint,
            None,
            apply_guard,
            None,
            initial_authority_identity,
            None,
        )
        .await
    });
}

pub fn build_playlists(world: &mut World, parent: Entity, _params: &PageArgs) -> Entity {
    let container = build_queue_view(world, parent);
    activate_queue_view(world, container);
    container
}

pub(crate) fn build_queue_view(world: &mut World, parent: Entity) -> Entity {
    let container = world
        .spawn((
            ChildOf(parent),
            Name::new("playlists_page"),
            PlaylistRootContainer,
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::hidden(),
                ..default()
            },
        ))
        .id();
    native::page_body(world, container);
    container
}

pub(crate) fn show_queue_loading(world: &mut World, container: Entity) {
    loading::show_feedback(world, container, false);
}

pub(crate) fn activate_queue_view(world: &mut World, container: Entity) {
    surface::initialize_queue_surface(
        world,
        container,
        container,
        surface::QueueSurfaceSelection::FollowZoneBrowse,
    );
}

fn request_playlists(world: &mut World, container_id: Entity) {
    let Some(host_page) = world
        .get::<surface::QueueSurfaceOwner>(container_id)
        .map(|owner| owner.host_page)
    else {
        return;
    };
    let request_generation = {
        let mut sequence = world.resource_mut::<PlaylistPageRequestSequence>();
        next_playlist_page_request_generation(&mut sequence)
    };
    let hints = QueueBrowseHints {
        temporary: world
            .get::<surface::DisplayedPlayingQueue>(container_id)
            .map(|choice| choice.0.clone()),
        displayed: world.get::<PlaylistPageSourceContext>(container_id).map(|page| {
            lianyin_share::structs::zone_control::ZoneQueueRef {
                target: page.source_target.clone(),
                queue_id: page.queue_id.clone(),
            }
        }),
        playing: world
            .get_resource::<CurrentZonePlaybackProjection>()
            .and_then(locate::playing_queue),
    };
    let (previous_zone_id, cached_authority_snapshot, had_cached_authority_snapshot, bootstrap_request) = {
        let mut cache = world.resource_mut::<PlayerStateCache>();
        let zone_id = playlist_authority_zone_id(&cache);
        debug!(
            cached_zone = ?zone_id,
            has_cached_snapshot = cache.control_authority_snapshot.is_some(),
            "playlist: build_playlists initial bootstrap"
        );
        let bootstrap_request = cache
            .control_authority_publication
            .as_ref()
            .and_then(|publication| authority_zone_id_from_snapshot(&publication.snapshot))
            .map(|zone| {
                let mut request = begin_shared_playback_bootstrap(
                    &mut cache,
                    surface::bootstrap_guard(Some(host_page), Some(request_generation)),
                );
                retarget_shared_playback_bootstrap_request(&mut cache, &mut request, &zone);
                request
            });
        (
            playlist_authority_zone_id(&cache),
            cache.control_authority_publication.clone(),
            cache.control_authority_publication.is_some(),
            bootstrap_request,
        )
    };
    if let Some(identity) = cached_authority_snapshot
        .as_ref()
        .map(|publication| PlaylistAuthorityIdentity::from_snapshot(&publication.snapshot))
    {
        world.entity_mut(container_id).insert(identity);
    }
    loading::spawn_load(world, container_id, request_generation, move |ivk| async move {
        let Some(authority_publication) =
            resolve_bootstrap_authority_snapshot(&ivk, cached_authority_snapshot, "playlist root bootstrap").await
        else {
            return Err(anyhow::anyhow!("playlist authority snapshot unavailable"));
        };
        let authority_revision = authority_publication.control_authority_revision;
        let authority_identity = PlaylistAuthorityIdentity::from_snapshot(&authority_publication.snapshot);
        let authoritative_target_zone_id = (authority_revision > 0)
            .then(|| {
                authority_publication
                    .snapshot
                    .authority
                    .target()
                    .map(|target| target.zone_id.clone())
            })
            .flatten();
        let mut cq = match authoritative_target_zone_id {
            Some(target_zone_id) => {
                let previous_zone_id = previous_zone_id.clone();
                build_playlists_root(
                    ivk.clone(),
                    container_id,
                    target_zone_id,
                    previous_zone_id,
                    request_generation,
                    bootstrap_request,
                    authority_identity.clone(),
                    host_page,
                    hints,
                )
                .await?
            }
            None => observers::fail_closed_playlists_root_bootstrap_queue(
                container_id,
                authority_identity,
                PlaylistApplyGuard {
                    host_page: Some(host_page),
                    ..PlaylistApplyGuard::root(None, previous_zone_id, container_id, request_generation)
                },
            ),
        };
        if !had_cached_authority_snapshot {
            let publication = authority_publication.clone();
            let mut seeded_cq = CommandQueue::default();
            seeded_cq.push(move |world: &mut World| {
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_control_authority_publication(&publication);
                refresh_current_zone_projection_resource(world);
            });
            seeded_cq.append(&mut cq);
            return Ok(seeded_cq);
        }
        Ok(cq)
    });
}

#[derive(Default)]
struct QueueBrowseHints {
    temporary: Option<lianyin_share::structs::zone_control::ZoneQueueRef>,
    displayed: Option<lianyin_share::structs::zone_control::ZoneQueueRef>,
    playing: Option<lianyin_share::structs::zone_control::ZoneQueueRef>,
}

async fn build_playlists_root(
    ivk: InvokeSender,
    container_id: Entity,
    target_zone_id: String,
    previous_zone_id: Option<String>,
    request_generation: u64,
    bootstrap_request: Option<SharedPlaybackBootstrapRequest>,
    authority_identity: PlaylistAuthorityIdentity,
    host_page: Entity,
    hints: QueueBrowseHints,
) -> Result<CommandQueue> {
    debug!(
        target_zone = %target_zone_id,
        request_generation,
        has_bootstrap = bootstrap_request.is_some(),
        "playlist: build_playlists_root started"
    );
    let target = authority_identity
        .authority
        .target()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Queue target unavailable"))?;
    let directory = ivk
        .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
        .await?;
    let mut apply_guard = PlaylistApplyGuard::root(
        Some(target_zone_id.clone()),
        previous_zone_id,
        container_id,
        request_generation,
    );

    apply_guard.host_page = Some(host_page);
    apply_guard.target = Some(target.clone());
    apply_guard.local_endpoint_id = authority_identity.local_endpoint_id;
    let valid = |hint: Option<&lianyin_share::structs::zone_control::ZoneQueueRef>| {
        hint.filter(|hint| {
            hint.target == target && directory.directory.queues.iter().any(|queue| queue.id == hint.queue_id)
        })
        .map(|hint| hint.queue_id.clone())
    };
    if let Some(playlist_id) = valid(hints.temporary.as_ref())
        .or(directory.browse_queue_id.clone())
        .or_else(|| valid(hints.displayed.as_ref()))
        .or_else(|| valid(hints.playing.as_ref()))
        .as_ref()
        .or_else(|| directory.directory.queues.first().map(|queue| &queue.id))
    {
        let playlist_id = playlist_id.clone();
        let scroll_to_entry_id = None;
        debug!(
            playlist_id = %playlist_id,
            scroll_to_entry_id = ?scroll_to_entry_id,
            queues_in_workspace = directory.directory.queues.len(),
            "playlist: building root with playlist"
        );
        builder(
            ivk,
            playlist_id,
            container_id,
            Some(ResolvedPlaylistTrackOrderView::QueueWorkingOrder),
            scroll_to_entry_id,
            apply_guard,
            None,
            Some(authority_identity),
            Some(directory),
        )
        .await
    } else {
        debug!(
            target_zone = %target_zone_id,
            "playlist: no current queue in workspace → show empty state"
        );
        let root_resolved_view = ResolvedPlaylistTrackOrderView::QueueWorkingOrder;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !playlist_apply_guard_matches(world, &apply_guard) {
                info!(
                    event = "playlist_root_apply_skipped",
                    reason = "page_guard_rejected",
                    target_zone = ?apply_guard.zone_id,
                    request_generation = ?apply_guard.request_generation,
                    empty_state = true,
                    "playlist root result no longer matches the active page"
                );
                return;
            }
            if let Ok(mut entity) = world.get_entity_mut(container_id) {
                entity.insert(authority_identity.clone());
            }
            observers::replace_playlists_root_with_empty_state(world, container_id, root_resolved_view.clone());
            world
                .entity_mut(container_id)
                .insert(AllPlaylistsMeta::from(directory.directory));
        });
        Ok(cq)
    }
}

async fn builder(
    ivk: InvokeSender,
    playlist_id: String,
    container_id: Entity,
    requested_view: Option<ResolvedPlaylistTrackOrderView>,
    scroll_to_entry_id: Option<MusicListEntryId>,
    apply_guard: PlaylistApplyGuard,
    bootstrap_cache_update: Option<PlaylistBootstrapCacheUpdate>,
    authority_identity: Option<PlaylistAuthorityIdentity>,
    directory: Option<lianyin_share::structs::invoke::GetZoneQueuesReturn>,
) -> Result<CommandQueue> {
    let mut cq = CommandQueue::default();
    info!("Loading playlist: {}", playlist_id);

    let target = authority_identity
        .as_ref()
        .and_then(|identity| identity.authority.target())
        .cloned()
        .or_else(|| apply_guard.target.clone())
        .ok_or_else(|| anyhow::anyhow!("Queue target unavailable"))?;
    let read_identity = loading::QueueReadIdentity {
        target: target.clone(),
        queue: playlist_id.clone(),
    };
    let result: Result<CommandQueue> = async move {
        let mut apply_guard = apply_guard;
        apply_guard.target = Some(target.clone());
        apply_guard.local_endpoint_id = authority_identity
            .as_ref()
            .and_then(|identity| identity.local_endpoint_id);
        let directory = match directory {
            Some(directory) => directory,
            None => {
                ivk.get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
                    .await?
            }
        };
        let Some(_) = directory.directory.queues.iter().find(|queue| queue.id == playlist_id) else {
            cq.push(move |world: &mut World| {
                if !playlist_apply_guard_matches(world, &apply_guard) {
                    return;
                }
                observers::clear_playlist_root_container_metadata(world, container_id);
                surface::set_selection(world, container_id, surface::QueueSurfaceSelection::FollowZoneBrowse);
            });
            return Ok(cq);
        };

        let all_playlists_meta = AllPlaylistsMeta::from(directory.directory);
        let mut window = ivk
            .get_zone_queue_window(GetZoneQueueWindowInvoke {
                after_entry_id: None,
                target: target.clone(),
                queue_id: playlist_id.clone(),
                offset: 0,
                limit: 512,
                expected_version: None,
            })
            .await?;
        let mut metadata_revisions: std::collections::HashMap<_, _> = window
            .items
            .iter()
            .map(|entry| (entry.entry_id.clone(), window.metadata_revision))
            .collect();
        // Keep the original page/list owner while reading a consistent versioned window.
        while window.has_more {
            let offset = u32::try_from(window.items.len())?;
            let next = ivk
                .get_zone_queue_window(GetZoneQueueWindowInvoke {
                    after_entry_id: None,
                    target: target.clone(),
                    queue_id: playlist_id.clone(),
                    offset,
                    limit: 512,
                    expected_version: Some(window.version.clone()),
                })
                .await?;
            anyhow::ensure!(
                next.target == target
                    && next.queue_id == playlist_id
                    && next.version == window.version
                    && next.metadata_epoch == window.metadata_epoch,
                "Queue window changed during page load"
            );
            anyhow::ensure!(!next.items.is_empty(), "Queue window made no progress");
            window.has_more = next.has_more;
            metadata_revisions.extend(
                next.items
                    .iter()
                    .map(|entry| (entry.entry_id.clone(), next.metadata_revision)),
            );
            window.items.extend(next.items);
        }
        let local_target = apply_guard.local_endpoint_id == Some(target.host_endpoint_id);
        let sort_by = window.sort_field;
        let sort_order = window.sort_order;
        let editable_authority = window.editable_authority.clone();
        let working_order = if local_target {
            ivk.get_playlist_tracks(GetPlaylistTracksInvoke {
                playlist_id: playlist_id.clone(),
                offset: 0,
                limit: 0,
                view: requested_view.clone(),
            })
            .await?
            .working_order
        } else {
            None
        };
        let playlist_tracks = window.items;
        let metadata_epoch = window.metadata_epoch;
        let remembered_entry = window.resume_entry_id;
        let scroll_index = scroll_to_entry_id
            .as_ref()
            .or(remembered_entry.as_ref())
            .and_then(|entry| playlist_tracks.iter().position(|track| &track.entry_id == entry));
        let total_count = window.total as usize;
        let resolved_view = ResolvedPlaylistTrackOrderView::QueueWorkingOrder;
        let read_version = window.version;
        let playlist_id_clone = playlist_id.clone();

        cq.push(move |world: &mut World| {
            if !playlist_apply_guard_matches(world, &apply_guard) {
                info!(
                    event = "playlist_root_apply_skipped",
                    reason = "page_guard_rejected",
                    target_zone = ?apply_guard.zone_id,
                    request_generation = ?apply_guard.request_generation,
                    empty_state = false,
                    "playlist root result no longer matches the active page"
                );
                return;
            }

            let same_domain = world
                .get::<PlaylistPageSourceContext>(container_id)
                .is_some_and(|source| source.queue_id == playlist_id_clone && source.source_target == target);
            let stale_read = same_domain
                && world
                    .get::<PlaylistPageRequest>(container_id)
                    .and_then(|request| request.write_at_start.as_ref())
                    .filter(|(queue, _)| *queue == playlist_id_clone)
                    .is_some_and(|(_, started)| {
                        world
                            .get::<PlaylistCurrentSort>(container_id)
                            .is_some_and(|current| !current.write_gate.accepts_read_started_at(*started))
                    })
                && world
                    .get::<PlaylistPageSourceContext>(container_id)
                    .zip(world.get_resource::<PlayerStateCache>())
                    .is_some_and(|(context, cache)| route_guard::playlist_page_owner_is_current(cache, context));
            if stale_read {
                let waiting_for_write = world
                    .get::<PlaylistCurrentSort>(container_id)
                    .is_some_and(|current| current.write_gate.is_in_flight());
                if let Some(mut state) = world.get_mut::<loading::PlaylistLoadState>(container_id) {
                    // The submitted operation will refresh after completion. Only retry now
                    // when that completion already happened and made this read obsolete.
                    *state = if waiting_for_write {
                        loading::PlaylistLoadState::Ready
                    } else {
                        loading::PlaylistLoadState::Stale
                    };
                }
                return;
            }

            if let Some(identity) = authority_identity.as_ref()
                && world
                    .get::<PlaylistAuthorityIdentity>(container_id)
                    .is_none_or(|bound| bound == identity)
                && let Ok(mut entity) = world.get_entity_mut(container_id)
            {
                entity.insert(identity.clone());
            }

            if let Some(update) = bootstrap_cache_update.as_ref()
                && !apply_playlist_bootstrap_cache_update(world, &apply_guard, update)
            {
                info!(
                    event = "playlist_bootstrap_cache_skipped",
                    target_zone = ?apply_guard.zone_id,
                    request_generation = ?apply_guard.request_generation,
                    empty_state = false,
                    "playlist cache bootstrap was rejected; applying the current page result"
                );
            }

            let has_page_list = world.get::<PlaylistPageUi>(container_id).is_some();
            let embedded = world.get::<native::NativeQueue>(container_id).is_some();
            let restore_key = format!(
                "body:{}:{}:{}",
                target.host_endpoint_id, target.zone_id, playlist_id_clone
            );
            let restoring_history = {
                let mut restores = bevy::ecs::system::SystemState::<RouteScrollRestorations>::new(world);
                restores
                    .get(world)
                    .ok()
                    .and_then(|restores| restores.pending(container_id, &restore_key))
                    .is_some()
            };
            let scroll_index = if (same_domain && (has_page_list || embedded)) || restoring_history {
                None
            } else {
                scroll_index
            };

            // 池化列表参数
            let item_height = MUSIC_ITEM_HEIGHT;
            let gap = MUSIC_ITEM_GAP;
            let total_count = total_count.max(playlist_tracks.len());

            let mut data_source =
                MusicListDataSource::from_playlist_tracks(playlist_id_clone.clone(), playlist_tracks, total_count);
            data_source.remembered_entry = remembered_entry;
            data_source.zone_queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
                target: target.clone(),
                queue_id: playlist_id_clone.clone(),
            });
            install_queue_window_state(
                world,
                container_id,
                &target,
                QueueWindowState {
                    version: read_version.clone(),
                    metadata_epoch,
                    metadata_revisions,
                    metadata_observation_generation: 0,
                },
            );
            world.entity_mut(container_id).insert(data_source);

            // 存储所有播放列表（供选择器使用）
            let all_playlists_meta = directory_after_read(world, container_id, all_playlists_meta);
            world.entity_mut(container_id).insert(all_playlists_meta);

            // ── 播放列表选择器 ──
            let (write_gate, rebuild_warning_key) =
                playlist_write_gate_for_rebuild(world, container_id, &playlist_id_clone, &apply_guard);
            let initial_current_sort = PlaylistCurrentSort {
                playlist_id: playlist_id_clone.clone(),
                sort_field: sort_by,
                sort_order,
                resolved_view: resolved_view.clone(),
                working_order: working_order.clone(),
                editable_authority: editable_authority.clone(),
                write_gate,
            };
            if embedded {
                let authority_revision = world
                    .get_resource::<PlayerStateCache>()
                    .and_then(|cache| cache.control_authority_snapshot.as_ref())
                    .map(|snapshot| snapshot.control_authority_revision)
                    .unwrap_or_default();
                world.entity_mut(container_id).insert((
                    initial_current_sort,
                    PlaylistPageSourceContext {
                        source_target: target.clone(),
                        queue_id: playlist_id_clone.clone(),
                        authority_revision,
                    },
                ));
                native::apply_window(world, container_id, &playlist_id_clone, scroll_index);
                loading::mark_ready(world, container_id);
                if let Some(warning_key) = rebuild_warning_key {
                    world.commands().trigger(warning_event(warning_key));
                }
                return;
            }
            if same_domain && has_page_list {
                observers::refresh_playlist_list_contents(world, container_id, &playlist_id_clone, total_count);
            } else {
                // A retained toolbar may be rebound after browsing on another
                // surface. A filter typed during the initial load still applies.
                if has_page_list {
                    locate::clear_search(world, container_id);
                }
                // 内部内容容器
                let inner_content = (
                    Name::new("playlist_list_inner"),
                    crate::ui::widget::pooled_music_list::PooledMusicListContent {
                        playlist_drag: Some(PlaylistDragVisualRow {
                            playlist_id: playlist_id_clone.clone(),
                            container_id,
                        }),
                        ..default()
                    },
                    PlaylistListInnerContent {
                        playlist_id: playlist_id_clone.clone(),
                        container_id,
                    },
                    Node {
                        position_type: PositionType::Relative,
                        width: Val::Percent(100.0),

                        flex_shrink: 0.0,
                        ..default()
                    },
                );

                let drag_indicator = (
                    Name::new("playlist_drag_indicator"),
                    PlaylistDragIndicator {
                        playlist_id: playlist_id_clone.clone(),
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
                        height: Val::Px(DRAG_INSERT_LINE_BASE_HEIGHT),
                        display: Display::None,
                        border_radius: BorderRadius::all(Val::Px(999.0)),
                        ..default()
                    },
                    crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
                        let inset = ordinary_page_inset(width, viewport);
                        node.left = Val::Px(inset + 24.0);
                        node.right = Val::Px(inset);
                    }),
                    ZIndex(20),
                );

                // 使用池化列表
                let list = (
                    Name::new("playlist_list"),
                    bevy_flair::prelude::ClassList::new("ordinary-queue-list"),
                    UiPlaylistContainer {
                        playlist_id: playlist_id_clone.clone(),
                    },
                    PlaylistListOwner(container_id),
                    RouteScroll::new(format!(
                        "body:{}:{}:{}",
                        target.host_endpoint_id, target.zone_id, playlist_id_clone
                    ))
                    .with_restore_policy(RouteScrollRestorePolicy::Explicit),
                    ui_widget::SmoothScroll,
                    PooledListBundle::new(total_count, item_height, gap),
                    crate::ui::layout::ShellScrollStart,
                    crate::ui::layout::ShellScrollEnd(16.0),
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            flex_grow: 1.0,
                            flex_shrink: 1.0,
                            flex_basis: Val::Percent(0.0),
                            overflow: Overflow {
                                x: OverflowAxis::Hidden,
                                y: OverflowAxis::Scroll,
                                ..default()
                            },
                            ..default()
                        },
                        crate::ui::viewport::ViewportWidthLayout(|node, width, viewport| {
                            let inset = Val::Px(ordinary_page_inset(width, viewport));
                            node.padding.left = inset;
                            node.padding.right = inset;
                        }),
                    ),
                    Children::spawn(SpawnWith(move |builder: &mut ChildSpawner| {
                        builder.spawn(inner_content);
                        builder.spawn(drag_indicator);
                    })),
                );

                let content = native::page_body(world, container_id);
                world.entity_mut(content).despawn_children();
                let message = world
                    .spawn((
                        native::QueueMessage::default(),
                        Node {
                            display: Display::None,
                            ..default()
                        },
                        bevy_flair::prelude::ClassList::new("queue-feedback"),
                        ChildOf(content),
                    ))
                    .id();
                let viewport = world.spawn((ui_widget::scroll_viewport_frame(), ChildOf(content))).id();
                let list = world
                    .spawn((list, native::EmptyMessage(message), ChildOf(viewport)))
                    .id();
                world.spawn((ui_widget::scrollbar(list), ChildOf(viewport)));
                world.entity_mut(container_id).insert(PlaylistPageUi);
            }

            world.entity_mut(container_id).insert(initial_current_sort);
            // 设置 PlaylistPageSourceContext，供 copy-to-zone dialog/selector 消费
            if apply_guard.zone_id.is_some() {
                let authority_revision = world
                    .get_resource::<PlayerStateCache>()
                    .and_then(|cache| cache.control_authority_snapshot.as_ref())
                    .map(|s| s.control_authority_revision)
                    .unwrap_or(0);
                world.entity_mut(container_id).insert(PlaylistPageSourceContext {
                    source_target: target.clone(),
                    queue_id: playlist_id_clone.clone(),
                    authority_revision,
                });
            }

            native::refresh_header(world, container_id);
            loading::mark_ready(world, container_id);
            sync_playlist_toolbar_buttons(world);
            if let Some(warning_key) = rebuild_warning_key {
                world.commands().trigger(warning_event(warning_key));
            }

            if let Some(target_index) = scroll_index {
                let mut q = world.query::<(Entity, &UiPlaylistContainer, &PlaylistListOwner, &PooledList)>();
                if let Some((list_entity, _, _, _)) = q.iter(world).find(|(_, container, owner, _)| {
                    container.playlist_id == playlist_id_clone && owner.0 == container_id
                }) {
                    world.entity_mut(list_entity).insert(PlaylistPendingFocus(target_index));
                }
            }
            info!("Playlist UI updated with pooled list");
        });

        Ok(cq)
    }
    .await;
    result.map_err(|error| error.context(read_identity))
}

pub(crate) fn on_playlist_sort_selected(
    ev: On<SortSelected>,
    contexts: Query<&PlaylistPageSourceContext>,
    mut commands: Commands,
    cache: Option<Res<PlayerStateCache>>,
    dialog_owner: Option<Res<PlaylistSortDialogOwner>>,
    mut sort_query: Query<&mut PlaylistCurrentSort>,
    drag_state: Option<Res<PlaylistDragState>>,
) {
    if ev.event().page_tag != PAGE_TAG || drag_state.as_ref().is_some_and(|state| state.is_busy()) {
        return;
    }
    let Some((sort_field, sort_order, _)) = PLAYLIST_SORT_OPTIONS.get(ev.event().index) else {
        return;
    };
    let Some(owner) = dialog_owner else {
        return;
    };
    let container_id = owner.container_id;
    let queue = owner.queue.clone();
    let expected_version = owner.expected_version.clone();
    commands.remove_resource::<PlaylistSortDialogOwner>();
    let Ok(mut current) = sort_query.get_mut(container_id) else {
        return;
    };
    let Ok(context) = contexts.get(container_id) else {
        return;
    };
    let Some(cache) = cache else {
        return;
    };
    if current.playlist_id != queue.queue_id
        || context.queue_id != queue.queue_id
        || context.source_target != queue.target
        || !route_guard::playlist_queue_edit_allowed(&cache, context)
        || playlist_sort_button_disabled(&current)
    {
        return;
    }
    let Some(guard) = cache.current_playback_guard() else {
        return;
    };
    let Some(generation) = current.write_gate.begin_mutation() else {
        return;
    };
    let sort_field = *sort_field;
    let sort_order = *sort_order;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .reorder_playlist(ReorderPlaylistInvoke {
                playlist_id: queue.queue_id.clone(),
                zone_target: queue.target.clone(),
                remote: guard.remote,
                expected_version,
                sort_field,
                sort_order,
            })
            .await;
        let warning_key = match &result {
            Ok(outcome) => match &outcome.receipt.result {
                Ok(_) => (!outcome.issues.is_empty()).then_some("playlist-update-incomplete"),
                Err(
                    lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged
                    | lianyin_share::structs::zone_control::ZoneEditError::Access(
                        lianyin_share::structs::zone_control::ZoneAccessError::StaleRevision,
                    ),
                ) => Some("playlist-sort-changed"),
                Err(_) => Some("playlist-sort-failed"),
            },
            Err(error) => {
                error!(%error, "reorder_playlist failed");
                Some("playlist-sort-failed")
            }
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world
                .get::<PlaylistPageSourceContext>(container_id)
                .is_none_or(|context| context.source_target != queue.target || context.queue_id != queue.queue_id)
            {
                return;
            }
            // Refresh the committed snapshot; never replace the page with an old full Queue.
            world.commands().trigger(mutation_refresh_request(
                queue.queue_id,
                container_id,
                generation,
                None,
                None,
                warning_key,
            ));
        });
        Ok(cq)
    }));
}

#[cfg(test)]
mod tests;
