use crate::router_setup::*;
use bevy::{
    ecs::world::CommandQueue,
    input_focus::tab_navigation::NavAction,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, MenuAction, MenuEvent, MenuFocusState, popover::PopoverAlign},
};
#[cfg(test)]
use bevy::{
    picking::events::{Pointer, PointerClick, PointerPress},
    ui_widgets::Button,
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{
        AppendMusiclistEntryInvoke, GetMusicLikeStateInvoke, GetMusicLikeStateReturn, InvokeSenderTrait,
        MusicLikeUnavailableReason, SetMusicLikedInvoke, SetMusicLikedReturn, ZoneQueueAddSource,
    },
    music::MusicId,
    music_list::{ListKind, MusicList, SourceType},
    musiclist_display::MusicListDisplayMeta,
    zone_control::ZoneQueueRef,
};
use ui_widget::{ThemeBackgroundColor, controls::toast::ShowToast, design_system as ds, tokens};

#[cfg(test)]
use crate::router_setup::R_HOME;
use crate::{
    plugin::{AsyncTask, DeferredTask},
    ui::{
        popup::PopupLayer,
        widget::search_playlist_target_picker::{OpenSearchPlaylistTargetPicker, PlayMusicNext},
    },
};
mod search_actions;
pub(crate) use search_actions::{SearchMusicList, SearchRow};
mod target_picker;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MusicItemRemoveTarget {
    Queue {
        container: Option<Entity>,
        queue: ZoneQueueRef,
        entry_id: lianyin_share::structs::music::MusicListEntryId,
    },
    Musiclist {
        musiclist_id: String,
        entry_id: lianyin_share::structs::music::MusicListEntryId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MusicItemMenuTarget {
    pub music_id: MusicId,
    pub remove: Option<MusicItemRemoveTarget>,
    pub can_add_to_musiclist: bool,
}

#[derive(Component)]
pub(crate) struct MusicItemMenuButton;

#[derive(Component)]
struct MusicItemMenuPopup {
    overlay: Entity,
    page_owner: Option<Entity>,
}

#[derive(Component)]
struct MusicItemMenuOverlay {
    popup: Entity,
}

#[derive(Component)]
struct MusicItemMenuClosing;

#[derive(Component, Clone)]
struct MusicDetailAction(super::music_detail_dialog::OpenMusicDetailDialog);

#[derive(Component, Clone)]
struct AddToMusiclistAction(
    MusicItemMenuTarget,
    Option<lianyin_share::structs::music::TrackSelection>,
);

#[derive(Component, Clone)]
struct UnlikeMusicAction {
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    music_id: MusicId,
    musiclist_id: String,
}

#[derive(Component, Clone)]
struct AddToPlaylistAction(ZoneQueueAddSource);

#[derive(Component, Clone)]
pub(crate) struct RemoveMusicItemAction(pub MusicItemMenuTarget);

#[derive(Event, Clone)]
pub(crate) struct RemoveMusicItemRequested(pub MusicItemMenuTarget);

#[derive(Event, Clone)]
pub(crate) struct OpenMusiclistTargetPicker {
    pub selection: Option<lianyin_share::structs::music::TrackSelection>,
    pub music_id: MusicId,
}

#[derive(Event, Clone)]
pub(crate) struct MusiclistRefreshRequested {
    pub musiclist_id: String,
}

#[derive(Component)]
struct MusiclistTargetPickerOverlay {
    generation: u64,
}

#[derive(Component)]
struct MusiclistTargetPickerClosing;

#[derive(Component, Clone)]
struct MusiclistTargetChoice {
    musiclist_id: String,
    music_id: MusicId,
    generation: u64,
}

#[derive(Component, Clone)]
struct MusiclistLikeChoice {
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    musiclist_id: String,
    music_id: MusicId,
    generation: u64,
    is_liked: Option<bool>,
}

#[derive(Component)]
struct MusiclistLikeIconOutline;

#[derive(Component)]
struct MusiclistLikeIconFilled;

#[derive(Component)]
struct MusiclistLikeIconSlot;

struct MusiclistTargetPickerSession {
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    generation: u64,
    music_id: MusicId,
    overlay: Entity,
    submitting: bool,
}

#[derive(Resource, Default)]
struct MusiclistTargetPickerState {
    generation: u64,
    current: Option<MusiclistTargetPickerSession>,
}

fn musiclist_target_picker_session_matches(
    state: &MusiclistTargetPickerState,
    generation: u64,
    music_id: &MusicId,
    overlay: Entity,
) -> bool {
    state.current.as_ref().is_some_and(|session| {
        session.generation == generation && session.music_id == *music_id && session.overlay == overlay
    })
}

fn defer_musiclist_target_picker_close(commands: &mut Commands, overlay: Entity) {
    commands
        .entity(overlay)
        .insert((Visibility::Hidden, InteractionDisabled, MusiclistTargetPickerClosing));
    commands.trigger(DeferredTask::next(move |commands| {
        commands.entity(overlay).despawn();
    }));
}

fn close_current_musiclist_target_picker_in_world(
    world: &mut World,
    generation: u64,
    music_id: &MusicId,
    overlay: Entity,
) -> bool {
    let matches = world
        .get_resource::<MusiclistTargetPickerState>()
        .is_some_and(|state| musiclist_target_picker_session_matches(state, generation, music_id, overlay));
    if !matches {
        return false;
    }
    if let Some(mut state) = world.get_resource_mut::<MusiclistTargetPickerState>() {
        state.current = None;
    }
    defer_musiclist_target_picker_close(&mut world.commands(), overlay);
    true
}

pub struct MusicItemMenuPlugin;

impl Plugin for MusicItemMenuPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MusiclistTargetPickerState>()
            .add_observer(open_music_item_menu)
            .add_observer(close_music_item_menu_from_overlay)
            .add_observer(close_music_item_menu_from_menu_event)
            .add_observer(close_music_item_menu_request)
            .add_observer(open_musiclist_target_picker)
            .add_observer(submit_musiclist_target)
            .add_observer(close_musiclist_target_picker_request)
            .add_systems(
                Update,
                cleanup_music_item_menu_pairs.after(PageNavigationSet::Published),
            );
    }
}

pub(crate) fn music_item_menu_target(
    music_id: MusicId,
    queue: Option<(ZoneQueueRef, lianyin_share::structs::music::MusicListEntryId)>,
    musiclist: Option<(String, lianyin_share::structs::music::MusicListEntryId, bool)>,
    remote_unmaterialized: bool,
) -> MusicItemMenuTarget {
    let remove = queue
        .map(|(queue, entry_id)| MusicItemRemoveTarget::Queue {
            container: None,
            queue,
            entry_id,
        })
        .or_else(|| {
            musiclist.and_then(|(musiclist_id, entry_id, allow_remove)| {
                allow_remove.then_some(MusicItemRemoveTarget::Musiclist { musiclist_id, entry_id })
            })
        });
    MusicItemMenuTarget {
        music_id,
        remove,
        can_add_to_musiclist: !remote_unmaterialized,
    }
}

fn music_item_playlist_target(
    item: &super::pooled_music_list::MusicListItem,
    queue: Option<&ZoneQueueRef>,
) -> Option<ZoneQueueAddSource> {
    if let Some(queue) = queue {
        let track = item.playlist_track.as_ref()?;
        if track.playlist_id != queue.queue_id {
            return None;
        }
        return Some(ZoneQueueAddSource::Entry {
            entry: lianyin_share::structs::zone_control::ZoneEntryRef {
                target: queue.target.clone(),
                queue_id: queue.queue_id.clone(),
                entry_id: track.entry_id.clone(),
            },
        });
    }
    if item.playlist_track.is_some()
        || item.reference_music_id().as_str().is_empty()
        || (item.unmaterialized_remote && item.remote_music_endpoint.is_none())
    {
        return None;
    }
    Some(ZoneQueueAddSource::Music {
        selection: item.music.selection.clone(),
        music_id: item.reference_music_id().clone(),
        endpoint_id: item
            .unmaterialized_remote
            .then(|| item.remote_music_endpoint.clone())
            .flatten(),
    })
}

pub(crate) fn filter_musiclist_targets(metas: Vec<MusicListDisplayMeta>, local_public_key: &str) -> Vec<MusicList> {
    let favorites_id = format!("{local_public_key}:Favorites");
    metas
        .into_iter()
        .map(|meta| meta.music_list)
        .filter(|list| {
            list.id != favorites_id
                && list.kind == ListKind::Collection
                && list.source_type == SourceType::Explicit
                && list.source_data.is_none()
                && list.source_mode.is_none()
                && list.is_visible
        })
        .collect()
}

fn set_musiclist_like_visual(world: &mut World, choice_entity: Entity, is_liked: bool) {
    if let Some(mut node) = world.get_mut::<bevy::a11y::AccessibilityNode>(choice_entity) {
        node.set_toggled(if is_liked {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        });
    }
    let choice_children = world
        .get::<Children>(choice_entity)
        .map(|children| children.to_vec())
        .unwrap_or_default();
    let slot = choice_children.into_iter().find(|child| {
        world
            .get_entity(*child)
            .is_ok_and(|entity| entity.contains::<MusiclistLikeIconSlot>())
    });
    let Some(slot) = slot else { return };
    let children = world
        .get::<Children>(slot)
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        let visibility = if world
            .get_entity(child)
            .is_ok_and(|entity| entity.contains::<MusiclistLikeIconFilled>())
        {
            if is_liked {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            }
        } else if world
            .get_entity(child)
            .is_ok_and(|entity| entity.contains::<MusiclistLikeIconOutline>())
        {
            if is_liked {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            }
        } else {
            continue;
        };
        let Ok(mut child_entity) = world.get_entity_mut(child) else {
            continue;
        };
        if child_entity.get::<Visibility>() != Some(&visibility) {
            child_entity.insert(visibility);
        }
    }
}

fn close_music_item_menu_pair(commands: &mut Commands, popup: Entity, overlay: Entity) {
    commands
        .entity(popup)
        .insert((Visibility::Hidden, InteractionDisabled, MusicItemMenuClosing));
    commands
        .entity(overlay)
        .insert((Visibility::Hidden, InteractionDisabled, MusicItemMenuClosing));
    commands.trigger(DeferredTask::next(move |commands| {
        commands.entity(popup).try_despawn();
        commands.entity(overlay).try_despawn();
    }));
}

fn close_all_music_item_menus(commands: &mut Commands, popups: &Query<(Entity, &MusicItemMenuPopup)>) {
    for (popup, marker) in popups {
        close_music_item_menu_pair(commands, popup, marker.overlay);
    }
}

fn open_music_item_menu(
    ev: On<Activate>,
    sources: super::pooled_music_list::MusicListSources,
    network: Option<Res<crate::emit_handler::FrontendNetworkRefreshState>>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
    mut commands: Commands,
    buttons: Query<(), With<MusicItemMenuButton>>,
    parents: Query<&ChildOf>,
    rows: Query<&super::pooled_music_list::PooledMusicData>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    existing: Query<(Entity, &MusicItemMenuPopup)>,
    i18n: Res<crate::i18n::I18n>,
    navigation: Option<Res<PageNavigationState>>,
) {
    let queue = sources.get(ev.entity).and_then(|source| source.zone_queue.as_ref());
    let private_actions_allowed = queue.is_none_or(|queue| {
        cache
            .as_deref()
            .and_then(|cache| cache.control_authority_snapshot.as_ref())
            .and_then(|snapshot| snapshot.local_endpoint_id)
            == Some(queue.target.host_endpoint_id)
    });
    if queue.is_some_and(|queue| {
        cache.as_deref().and_then(|cache| cache.effective_current_target()) != Some(&queue.target)
            || (!private_actions_allowed
                && !cache.as_deref().is_some_and(|cache| {
                    cache.current_action_allowed(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT)
                }))
    }) {
        return;
    }
    if !buttons.contains(ev.entity) {
        return;
    }
    let Some(row) = parents
        .iter_ancestors::<ChildOf>(ev.entity)
        .find(|entity| rows.contains(*entity))
    else {
        return;
    };
    let Ok(item) = rows.get(row) else { return };
    let mut target = music_item_menu_target(
        item.0.reference_music_id().clone(),
        item.0.playlist_track.as_ref().and_then(|track| {
            let queue = queue.cloned().or_else(|| {
                cache
                    .as_deref()
                    .and_then(|cache| cache.effective_current_target())
                    .map(|target| ZoneQueueRef {
                        target: target.clone(),
                        queue_id: track.playlist_id.clone(),
                    })
            })?;
            (queue.queue_id == track.playlist_id).then(|| (queue, track.entry_id.clone()))
        }),
        item.0
            .musiclist_track
            .as_ref()
            .map(|track| (track.musiclist_id.clone(), track.entry_id.clone(), track.allow_remove)),
        item.0.unmaterialized_remote,
    );
    if let Some(MusicItemRemoveTarget::Queue { container, .. }) = target.remove.as_mut() {
        *container = sources.owner(row);
    }
    target.can_add_to_musiclist &= private_actions_allowed;
    let source_queue = match &target.remove {
        Some(MusicItemRemoveTarget::Queue { queue, .. }) => Some(queue),
        _ => queue,
    };
    let search = sources
        .search_list(row)
        .map(|(list, _)| SearchRow::new(list, &item.0.music));
    let search_playlist = music_item_playlist_target(&item.0, source_queue).filter(|_| {
        use lianyin_share::structs::permission::Permissions;
        search.is_none()
            || (cache
                .as_deref()
                .is_some_and(|cache| cache.current_action_allowed(Permissions::ZONE_QUEUE_EDIT))
                && item.0.remote_music_endpoint.as_ref().is_none_or(|endpoint| {
                    network
                        .as_deref()
                        .and_then(|state| state.clients())
                        .and_then(|clients| {
                            clients
                                .iter()
                                .find(|client| client.is_reachable && &client.endpoint_id == endpoint)
                        })
                        .and_then(|client| client.relationship_view.facts.effective_remote_permissions)
                        .is_some_and(|permissions| permissions.contains(Permissions::LIB_STREAM_AUDIO))
                }))
    });
    close_all_music_item_menus(&mut commands, &existing);
    let Ok(popup_layer) = popup_layers.single() else { return };

    let overlay = commands
        .spawn((
            ChildOf(popup_layer),
            Name::new("MusicItemMenuOverlay"),
            ui_widget::dialog_surface_bundle(),
        ))
        .insert((ThemeBackgroundColor(tokens::TRANSPARENT), GlobalZIndex(200)))
        .id();
    let popup = commands
        .spawn((
            ChildOf(ev.entity),
            Name::new("MusicItemMenuPopup"),
            ds::menu_panel_root(PopoverAlign::End, ClassList::new("ordinary-track-menu")),
            MenuFocusState::Opening(NavAction::First),
        ))
        .id();
    commands.entity(overlay).insert(MusicItemMenuOverlay { popup });
    let page_owner = navigation
        .as_deref()
        .and_then(|state| state.current())
        .and_then(|page| page.instance())
        .filter(|owner| {
            parents
                .iter_ancestors::<ChildOf>(ev.entity)
                .any(|ancestor| ancestor == *owner)
        });
    commands.entity(popup).insert((
        MusicItemMenuPopup { overlay, page_owner },
        ui_widget::design_system::ForeignOverlay {
            return_focus: Some(ev.entity),
            backdrop: Some(overlay),
        },
    ));
    let can_show_song_details = private_actions_allowed && item.0.live_source().is_none();
    let remote_cover = can_show_song_details
        .then(|| sources.remote_cover_request(row, &item.0.music.id, &item.0.music.cover_hash, true))
        .flatten();
    if let Some(search) = search.clone().filter(|_| target.can_add_to_musiclist) {
        search_actions::load_like(&mut commands, popup, search, item.0.music.selection.clone());
    }
    let saved = (search.is_none() && target.can_add_to_musiclist).then(|| {
        (
            ds::labelled_menu_item(i18n.t("music-item-add-to-musiclist"), false),
            AddToMusiclistAction(target.clone(), item.0.music.selection.clone()),
        )
    });
    let queue_row = item.0.playlist_track.is_some();
    let mut detail = can_show_song_details.then(|| {
        (
            ds::labelled_menu_item(i18n.t("music-item-detail"), false),
            MusicDetailAction(super::music_detail_dialog::OpenMusicDetailDialog {
                opener: ev.entity,
                music_id: target.music_id.clone(),
                fallback_meta: item.0.music.clone(),
                unmaterialized_remote: item.0.unmaterialized_remote,
                origin: super::music_detail_dialog::DetailOrigin::Catalog(Some(Box::new(
                    super::music_detail_dialog::DetailRow(row, item.0.clone(), remote_cover),
                ))),
            }),
        )
    });
    let mut unbound = None;
    commands.entity(popup).with_children(|panel| {
        if search.is_none()
            && let Some(detail) = detail.take()
        {
            panel.spawn(detail);
        }
        if let Some(saved) = saved {
            panel.spawn(saved);
        }
        if let Some(search_target) = search_playlist {
            panel.spawn((
                ds::labelled_menu_item(i18n.t("music-item-play-next"), false),
                PlayMusicNext(search_target.clone(), search.clone()),
            ));
            if search.is_none() {
                panel.spawn((
                    ds::labelled_menu_item(i18n.t("music-item-add-to-playlist"), false),
                    AddToPlaylistAction(search_target),
                ));
            }
        }
        if let Some(detail) = detail {
            panel.spawn(detail);
        }
        if let Some(remove) = target.remove.as_ref() {
            let key = match remove {
                MusicItemRemoveTarget::Queue { .. } => "music-item-remove-from-queue",
                MusicItemRemoveTarget::Musiclist { .. } => "music-item-remove-from-musiclist",
            };
            panel.spawn((ds::labelled_menu_item(i18n.t(key), true), RemoveMusicItemAction(target)));
        }
        // Only the editable default Favorites supports movement with SetMusicLiked membership.
        if !queue_row && !item.0.unmaterialized_remote {
            if let Some(track) = item
                .0
                .musiclist_track
                .as_ref()
                .filter(|track| track.allow_move && !track.allow_remove)
            {
                let mut button = panel.spawn((
                    ds::labelled_menu_item(i18n.t("player-unlike"), true),
                    UnlikeMusicAction {
                        selection: item.0.music.selection.clone(),
                        music_id: track.music_id.clone(),
                        musiclist_id: track.musiclist_id.clone(),
                    },
                ));
                // Unassigned rows have no playback handle. Capture their
                // action target on open, never after the click.
                if item.0.music.selection.is_none() {
                    button.insert(InteractionDisabled);
                    unbound = Some((button.id(), track));
                }
            }
        }
    });
    if let Some((button, track)) = unbound {
        refresh_like_target(
            &mut commands,
            button,
            track.musiclist_id.clone(),
            GetMusicLikeStateInvoke {
                music_id: track.music_id.clone(),
                selection: None,
            },
        );
    }
}

fn close_music_item_menu_from_overlay(
    ev: On<Activate>,
    mut commands: Commands,
    overlays: Query<&MusicItemMenuOverlay>,
    detail_actions: Query<&MusicDetailAction>,
    add_actions: Query<&AddToMusiclistAction>,
    playlist_actions: Query<&AddToPlaylistAction>,
    next_actions: Query<&PlayMusicNext>,
    search_likes: Query<&search_actions::SearchLike>,
    remove_actions: Query<&RemoveMusicItemAction>,
    unlike_actions: Query<&UnlikeMusicAction, Without<InteractionDisabled>>,
    popups: Query<(Entity, &MusicItemMenuPopup)>,
    parents: Query<&ChildOf>,
    closing: Query<(), With<MusicItemMenuClosing>>,
    i18n: Res<crate::i18n::I18n>,
) {
    if let Ok(marker) = overlays.get(ev.entity) {
        if closing.contains(ev.entity) {
            return;
        }
        close_music_item_menu_pair(&mut commands, marker.popup, ev.entity);
        return;
    }
    if parents
        .iter_ancestors::<ChildOf>(ev.entity)
        .any(|entity| closing.contains(entity))
    {
        return;
    }
    if let Ok(action) = detail_actions.get(ev.entity) {
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(action.0.clone());
        return;
    }
    if let Ok(action) = add_actions.get(ev.entity) {
        let music_id = action.0.music_id.clone();
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(OpenMusiclistTargetPicker {
            selection: action.1.clone(),
            music_id,
        });
        return;
    }
    if let Ok(action) = search_likes.get(ev.entity) {
        close_all_music_item_menus(&mut commands, &popups);
        search_actions::submit_like(&mut commands, action.clone());
        return;
    }
    if let Ok(action) = next_actions.get(ev.entity) {
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(action.clone());
        return;
    }
    if let Ok(action) = playlist_actions.get(ev.entity) {
        let target = action.0.clone();
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(OpenSearchPlaylistTargetPicker(
            target,
            lianyin_share::structs::invoke::QueueInsertPosition::End,
        ));
        return;
    }
    if let Ok(action) = remove_actions.get(ev.entity) {
        let target = action.0.clone();
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(RemoveMusicItemRequested(target));
        return;
    }
    if let Ok(action) = unlike_actions.get(ev.entity) {
        let action = action.clone();
        let failure = i18n.t("player-like-failed");
        close_all_music_item_menus(&mut commands, &popups);
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .set_music_liked(SetMusicLikedInvoke {
                    selection: action.selection,
                    music_id: action.music_id.clone(),
                    is_liked: false,
                })
                .await;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                match result {
                    Ok(SetMusicLikedReturn::Applied { state, changed })
                        if state.requested_music_id == action.music_id
                            && state.musiclist_id == action.musiclist_id
                            && !state.is_liked =>
                    {
                        // Real mutations publish MusiclistChanged. Only a no-op
                        // needs a local refresh to remove an already-stale row.
                        if !changed {
                            world.commands().trigger(MusiclistRefreshRequested {
                                musiclist_id: action.musiclist_id,
                            });
                        }
                    }
                    rejection => {
                        if matches!(
                            rejection,
                            Ok(SetMusicLikedReturn::Rejected(
                                MusicLikeUnavailableReason::SelectionChanged
                            ))
                        ) {
                            world.commands().trigger(MusiclistRefreshRequested {
                                musiclist_id: action.musiclist_id,
                            });
                        }
                        world.commands().trigger(ShowToast::warning(failure).duration_ms(5000));
                    }
                }
            });
            Ok(cq)
        }));
    }
}

fn close_music_item_menu_from_menu_event(
    ev: On<MenuEvent>,
    mut commands: Commands,
    popups: Query<(Entity, &MusicItemMenuPopup)>,
) {
    if matches!(ev.action, MenuAction::CloseAll) && popups.get(ev.source).is_ok() {
        close_all_music_item_menus(&mut commands, &popups);
    }
}

fn close_music_item_menu_request(
    mut ev: On<ui_widget::design_system::RequestClose>,
    popups: Query<&MusicItemMenuPopup>,
    overlays: Res<ui_widget::design_system::OpenOverlays>,
    mut commands: Commands,
) {
    let Ok(popup) = popups.get(ev.source) else { return };
    if overlays.top() != Some(ev.source) {
        return;
    }
    ev.propagate(false);
    close_music_item_menu_pair(&mut commands, ev.source, popup.overlay);
}

fn cleanup_music_item_menu_pairs(
    mut commands: Commands,
    overlays: Query<(Entity, &MusicItemMenuOverlay)>,
    popups: Query<(Entity, &MusicItemMenuPopup)>,
    closing: Query<(), With<MusicItemMenuClosing>>,
    navigation: Option<Res<PageNavigationState>>,
) {
    for (overlay, marker) in &overlays {
        if popups.get(marker.popup).is_err() {
            commands.entity(overlay).despawn();
        }
    }
    for (popup, marker) in &popups {
        if overlays.get(marker.overlay).is_err() {
            commands.entity(popup).despawn();
        } else if !closing.contains(popup)
            && marker.page_owner.is_some_and(|owner| {
                navigation
                    .as_deref()
                    .and_then(|state| state.current())
                    .and_then(|page| page.instance())
                    != Some(owner)
            })
        {
            close_music_item_menu_pair(&mut commands, popup, marker.overlay);
        }
    }
}

fn open_musiclist_target_picker(
    ev: On<OpenMusiclistTargetPicker>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    existing: Query<
        Entity,
        (
            With<MusiclistTargetPickerOverlay>,
            Without<MusiclistTargetPickerClosing>,
        ),
    >,
    mut state: ResMut<MusiclistTargetPickerState>,
) {
    let Ok(popup_layer) = popup_layers.single() else { return };
    for overlay in &existing {
        defer_musiclist_target_picker_close(&mut commands, overlay);
    }
    state.current = None;
    state.generation = state.generation.wrapping_add(1);
    let generation = state.generation;
    let music_id = ev.music_id.clone();
    let overlay = commands
        .spawn((
            ChildOf(popup_layer),
            Name::new("MusiclistTargetPickerOverlay"),
            MusiclistTargetPickerOverlay { generation },
            ui_widget::DialogOverlay,
            ui_widget::ManagedDialogClose,
            super::picker_dialog::overlay_skin(),
        ))
        .id();
    let selection = ev.selection.clone();
    state.current = Some(MusiclistTargetPickerSession {
        selection: selection.clone(),
        generation,
        music_id: music_id.clone(),
        overlay,
        submitting: false,
    });
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let (result, like_result) = tokio::join!(
            async { tokio::try_join!(ivk.get_musiclists_meta(), ivk.get_local_identity()) },
            ivk.get_music_like_state(GetMusicLikeStateInvoke {
                selection,
                music_id: music_id.clone(),
            }),
        );
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let is_current = world
                .get_resource::<MusiclistTargetPickerState>()
                .is_some_and(|state| musiclist_target_picker_session_matches(state, generation, &music_id, overlay));
            if !is_current {
                return;
            }
            match result {
                Ok((metas, identity)) => {
                    let favorites_id = format!("{}:Favorites", identity.public_key);
                    let like_query_failed = like_result.is_err();
                    let like_state = match like_result {
                        Ok(GetMusicLikeStateReturn::Available(state))
                            if state.requested_music_id == music_id && state.musiclist_id == favorites_id =>
                        {
                            Some(state)
                        }
                        Ok(GetMusicLikeStateReturn::Available(_))
                        | Ok(GetMusicLikeStateReturn::Unavailable(_))
                        | Err(_) => None,
                    };
                    let i18n = world.resource::<crate::i18n::I18n>();
                    let favorites_label = metas
                        .iter()
                        .find(|meta| meta.music_list.id == favorites_id)
                        .map(|meta| {
                            crate::ui::display_name::musiclist_display_name(
                                i18n,
                                &meta.music_list,
                                Some((&identity.public_key, &favorites_id)),
                            )
                        })
                        .unwrap_or_else(|| i18n.t("musiclist-default-favorites"));
                    let targets = filter_musiclist_targets(metas, &identity.public_key);
                    populate_target_picker(
                        world,
                        overlay,
                        generation,
                        music_id,
                        favorites_id,
                        favorites_label,
                        like_state,
                        targets,
                    );
                    if like_query_failed {
                        let failure = world
                            .resource::<crate::i18n::I18n>()
                            .t("musiclist-target-like-unavailable");
                        world.commands().trigger(ShowToast::warning(failure).duration_ms(5000));
                    }
                }
                Err(_) => {
                    if !close_current_musiclist_target_picker_in_world(world, generation, &music_id, overlay) {
                        return;
                    }
                    let failure = world
                        .resource::<crate::i18n::I18n>()
                        .t("musiclist-target-picker-failed");
                    world.commands().trigger(ShowToast::warning(failure).duration_ms(5000));
                }
            }
        });
        Ok(cq)
    }));
}

fn populate_target_picker(
    world: &mut World,
    overlay: Entity,
    generation: u64,
    music_id: MusicId,
    favorites_id: String,
    favorites_label: String,
    like_state: Option<lianyin_share::structs::invoke::MusicLikeState>,
    targets: Vec<MusicList>,
) {
    if world
        .get::<MusiclistTargetPickerOverlay>(overlay)
        .is_none_or(|marker| marker.generation != generation)
    {
        return;
    }
    let like_choice = MusiclistLikeChoice {
        musiclist_id: favorites_id,
        music_id: music_id.clone(),
        generation,
        is_liked: like_state.as_ref().map(|state| state.is_liked),
        selection: like_state.and_then(|state| state.selection),
    };
    if !target_picker::mount(world, overlay, like_choice, favorites_label, targets)
        && close_current_musiclist_target_picker_in_world(world, generation, &music_id, overlay)
    {
        let message = world
            .resource::<crate::i18n::I18n>()
            .t("musiclist-target-picker-failed");
        world.trigger(ShowToast::warning(message).duration_ms(5000));
    }
}

// Both entities live only for the lifetime of their original menu or picker.
fn refresh_like_target(commands: &mut Commands, button: Entity, list_id: String, target: GetMusicLikeStateInvoke) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let id = target.music_id.clone();
        let mut cq = CommandQueue::default();
        if let Ok(GetMusicLikeStateReturn::Available(state)) = ivk.get_music_like_state(target).await
            && state.requested_music_id == id
            && state.musiclist_id == list_id
        {
            cq.push(move |world: &mut World| {
                if let Some(mut action) = world.get_mut::<UnlikeMusicAction>(button) {
                    if !state.is_liked {
                        world
                            .commands()
                            .trigger(MusiclistRefreshRequested { musiclist_id: list_id });
                        return;
                    }
                    action.selection = state.selection;
                } else if let Some(mut choice) = world.get_mut::<MusiclistLikeChoice>(button) {
                    choice.selection = state.selection;
                    choice.is_liked = Some(state.is_liked);
                    set_musiclist_like_visual(world, button, state.is_liked);
                } else {
                    return;
                }
                world.entity_mut(button).remove::<InteractionDisabled>();
            });
        } else {
            // The picker has already reported a stale write. Only the
            // still-open quick menu is waiting on an initial read here.
            cq.push(move |world: &mut World| {
                if world.get::<UnlikeMusicAction>(button).is_some()
                    && let Some(popup) = world.get::<ChildOf>(button)
                    && world.get::<MusicItemMenuClosing>(popup.parent()).is_none()
                {
                    let message = world
                        .resource::<crate::i18n::I18n>()
                        .t("musiclist-target-like-unavailable");
                    world.commands().trigger(ShowToast::warning(message).duration_ms(5000));
                }
            });
        }
        Ok(cq)
    }));
}

fn submit_musiclist_target(
    ev: On<Activate>,
    mut commands: Commands,
    choices: Query<
        (Entity, Option<&MusiclistTargetChoice>, Option<&MusiclistLikeChoice>),
        (
            Or<(With<MusiclistTargetChoice>, With<MusiclistLikeChoice>)>,
            Without<InteractionDisabled>,
        ),
    >,
    mut state: ResMut<MusiclistTargetPickerState>,
) {
    let Ok((choice_entity, target, like)) = choices.get(ev.entity) else {
        return;
    };
    let (generation, music_id, musiclist_id, desired_like) = match (target, like) {
        (Some(choice), None) => (choice.generation, &choice.music_id, &choice.musiclist_id, None),
        (None, Some(choice)) => {
            let Some(liked) = choice.is_liked else { return };
            (choice.generation, &choice.music_id, &choice.musiclist_id, Some(!liked))
        }
        _ => return,
    };
    let Some(session) = state.current.as_mut() else { return };
    if session.generation != generation || &session.music_id != music_id || session.submitting {
        return;
    }
    session.submitting = true;
    let selection = like.map_or_else(|| session.selection.clone(), |choice| choice.selection.clone());
    let overlay = session.overlay;
    let music_id = music_id.clone();
    let musiclist_id = musiclist_id.clone();
    // Only restore controls disabled by this submission. An unavailable favorite stays disabled.
    let mut disabled = Vec::new();
    for (entity, target, like) in &choices {
        if target.is_some_and(|choice| choice.generation == generation)
            || like.is_some_and(|choice| choice.generation == generation && choice.is_liked.is_some())
        {
            commands.entity(entity).insert(InteractionDisabled);
            disabled.push(entity);
        }
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut confirmed = None;
        let mut stale = false;
        let applied = if let Some(is_liked) = desired_like {
            match ivk
                .set_music_liked(SetMusicLikedInvoke {
                    selection,
                    music_id: music_id.clone(),
                    is_liked,
                })
                .await
            {
                Ok(SetMusicLikedReturn::Applied { state, .. })
                    if state.requested_music_id == music_id
                        && state.musiclist_id == musiclist_id
                        && state.is_liked == is_liked =>
                {
                    confirmed = state.selection;
                    true
                }
                Ok(SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged)) => {
                    stale = true;
                    false
                }
                _ => false,
            }
        } else {
            ivk.append_musiclist_entry(AppendMusiclistEntryInvoke {
                selection,
                musiclist_id: musiclist_id.clone(),
                music_id: music_id.clone(),
            })
            .await
            .is_ok()
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut state) = world.get_resource_mut::<MusiclistTargetPickerState>() else {
                return;
            };
            if !musiclist_target_picker_session_matches(&state, generation, &music_id, overlay) {
                return;
            }
            if applied && desired_like.is_none() {
                state.current = None;
                defer_musiclist_target_picker_close(&mut world.commands(), overlay);
                let success = world
                    .resource::<crate::i18n::I18n>()
                    .t("musiclist-target-picker-success");
                world.commands().trigger(MusiclistRefreshRequested { musiclist_id });
                world.commands().trigger(ShowToast::success(success).duration_ms(4000));
                return;
            }
            if let Some(session) = state.current.as_mut() {
                session.submitting = false;
                if stale {
                    let target = GetMusicLikeStateInvoke {
                        music_id,
                        selection: session.selection.clone(),
                    };
                    disabled.retain(|&id| id != choice_entity);
                    refresh_like_target(&mut world.commands(), choice_entity, musiclist_id, target);
                }
            }
            if !applied {
                let failure = world
                    .resource::<crate::i18n::I18n>()
                    .t("musiclist-target-picker-failed");
                world.commands().trigger(ShowToast::warning(failure).duration_ms(5000));
            } else if let Some(is_liked) = desired_like {
                if let Some(mut choice) = world.get_mut::<MusiclistLikeChoice>(choice_entity) {
                    choice.selection = confirmed;
                    choice.is_liked = Some(is_liked);
                }
                set_musiclist_like_visual(world, choice_entity, is_liked);
            }
            for entity in disabled {
                world.commands().entity(entity).try_remove::<InteractionDisabled>();
            }
        });
        Ok(cq)
    }));
}

fn close_musiclist_target_picker_request(
    mut ev: On<ui_widget::RequestDialogClose>,
    mut commands: Commands,
    overlays: Query<&MusiclistTargetPickerOverlay>,
    mut state: ResMut<MusiclistTargetPickerState>,
) {
    let Ok(marker) = overlays.get(ev.entity) else { return };
    ev.propagate(false);
    let Some(session) = state.current.as_ref() else { return };
    if session.generation != marker.generation || session.overlay != ev.entity || session.submitting {
        return;
    }
    state.current = None;
    defer_musiclist_target_picker_close(&mut commands, ev.entity);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use lianyin_share::structs::identity::{DeviceType, LocalIdentityInfo};
    use lianyin_share::structs::invoke::{
        GetMusicLikeStateReturn, Ivk, MusicLikeState, PlaylistTrackEntry, SetMusicLikedReturn,
    };
    use lianyin_share::structs::music::MusicListEntryId;
    use tokio::sync::mpsc;
    use ui_widget::controls::toast::ToastLevel;

    #[test]
    fn music_item_menu_label_ignores_color_propagated_from_trigger() {
        // A dynamically mounted native menu sits below its styled trigger.
        let mut app = App::new();
        app.insert_resource(ui_widget::UiTheme::from_id(ui_widget::ThemeId::default()));
        app.add_plugins((
            ui_widget::theme::ThemePlugin,
            bevy::app::HierarchyPropagatePlugin::<TextColor>::new(PostUpdate),
        ));
        let trigger = app
            .world_mut()
            .spawn((ds::button_root(ds::ButtonKind::Ghost), TextColor(Color::WHITE)))
            .id();
        let popup = app.world_mut().spawn((Node::default(), ChildOf(trigger))).id();
        let rows = ["Add", "Remove"].map(|label| {
            app.world_mut()
                .spawn((ds::labelled_menu_item(label.into(), false), ChildOf(popup)))
                .id()
        });
        app.update();
        let labels = rows.map(|row| app.world().get::<Children>(row).unwrap()[0]);
        let initial = labels.map(|label| *app.world().get::<TextColor>(label).unwrap());
        for color in [Color::srgb(0.2, 0.6, 0.8), Color::WHITE] {
            app.world_mut().entity_mut(trigger).insert(TextColor(color));
            app.update();
            for (label, expected) in labels.into_iter().zip(initial) {
                assert_eq!(
                    app.world().get::<TextColor>(label),
                    Some(&expected),
                    "a trigger color change must not recolor menu labels"
                );
            }
        }
    }
    #[derive(Resource, Default)]
    struct CapturedPickerTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct CapturedPickerToasts(Vec<ShowToast>);

    #[derive(Resource, Default)]
    struct CapturedAppendSuccesses(Vec<String>);

    fn capture_picker_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedPickerTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    fn capture_picker_toast(ev: On<ShowToast>, mut toasts: ResMut<CapturedPickerToasts>) {
        toasts.0.push(ev.event().clone());
    }

    fn capture_append_success(ev: On<MusiclistRefreshRequested>, mut events: ResMut<CapturedAppendSuccesses>) {
        events.0.push(ev.musiclist_id.clone());
    }

    #[derive(Resource, Default)]
    struct MenuInteractionCounts {
        row_play: usize,
        add_action: usize,
        remove_action: usize,
        last_add_music_id: Option<MusicId>,
    }

    fn count_row_play(
        ev: On<ui_widget::TapActivate>,
        rows: Query<(), With<super::super::pooled_music_list::PooledMusicData>>,
        mut counts: ResMut<MenuInteractionCounts>,
    ) {
        if rows.contains(ev.event_target()) {
            counts.row_play += 1;
        }
    }

    fn count_add_action(ev: On<OpenMusiclistTargetPicker>, mut counts: ResMut<MenuInteractionCounts>) {
        counts.add_action += 1;
        counts.last_add_music_id = Some(ev.music_id.clone());
    }

    fn count_remove_action(_ev: On<RemoveMusicItemRequested>, mut counts: ResMut<MenuInteractionCounts>) {
        counts.remove_action += 1;
    }

    fn menu_interaction_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_plugins(bevy::input_focus::InputFocusPlugin);
        app.add_plugins(bevy::ui_widgets::ButtonPlugin);
        app.add_plugins(bevy::ui_widgets::MenuPlugin);
        app.add_plugins(ui_widget::DragGuardPlugin);
        app.add_plugins(ui_widget::DialogPlugin)
            .add_plugins(MusicItemMenuPlugin);
        app.world_mut().flush();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<MenuInteractionCounts>()
            .add_observer(count_row_play)
            .add_observer(count_add_action);
        app.world_mut().spawn(PopupLayer);
        app.update();
        app
    }

    fn search_menu_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(bevy::input_focus::InputFocusPlugin)
            .add_plugins(bevy::ui_widgets::ButtonPlugin)
            .add_plugins(bevy::ui_widgets::MenuPlugin)
            .add_plugins(ui_widget::DragGuardPlugin)
            .add_plugins(crate::router_setup::TestNavigationPlugin::default())
            .add_plugins(ui_widget::DialogPlugin)
            .add_plugins(MusicItemMenuPlugin)
            .insert_resource(crate::i18n::build_i18n("en"));
        // Navigation mounts the production PopupLayer.
        app.update();
        app
    }

    fn deferred_menu_close_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>()
            .add_plugins(bevy::camera::visibility::VisibilityPlugin);
        app.add_plugins(bevy::input_focus::InputFocusPlugin);
        app.add_plugins(crate::plugin::async_task::AsyncTaskPlugin);
        app.add_plugins(bevy::ui_widgets::ButtonPlugin);
        app.add_plugins(bevy::ui_widgets::MenuPlugin);
        app.add_plugins(ui_widget::DragGuardPlugin);
        app.add_plugins((ui_widget::DialogPlugin, ui_widget::design_system::OverlayPlugin))
            .add_plugins(MusicItemMenuPlugin);
        app.world_mut().flush();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.update();
        app
    }

    fn assert_menu_pair_hidden_and_disabled(app: &App, popup: Entity, overlay: Entity) {
        assert_eq!(app.world().get::<Visibility>(popup), Some(&Visibility::Hidden));
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        assert!(app.world().get::<InteractionDisabled>(popup).is_some());
        assert!(app.world().get::<InteractionDisabled>(overlay).is_some());
    }

    fn advance_deferred_menu_close(app: &mut App) {
        app.update();
        app.update();
    }

    fn picker_submission_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((
            bevy::app::TaskPoolPlugin::default(),
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
        ))
        .add_plugins(ui_widget::DialogPlugin)
        .add_plugins(MusicItemMenuPlugin)
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<CapturedPickerTasks>()
        .init_resource::<CapturedPickerToasts>()
        .init_resource::<CapturedAppendSuccesses>()
        .add_observer(capture_picker_task)
        .add_observer(capture_picker_toast)
        .add_observer(capture_append_success);
        app.world_mut().spawn(PopupLayer);
        app
    }

    fn picker_load_layout_test_app() -> App {
        let mut app = picker_submission_test_app();
        app.add_plugins(bevy_resvg::prelude::SvgPlugin);
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app
    }

    async fn complete_picker_load(task: AsyncTask, target_id: &str, target_name: &str) -> CommandQueue {
        complete_picker_load_with_like(task, target_id, target_name, Some(false)).await
    }

    async fn complete_picker_load_with_like(
        mut task: AsyncTask,
        target_id: &str,
        target_name: &str,
        is_liked: Option<bool>,
    ) -> CommandQueue {
        let run = task.0.take().expect("picker load task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(3);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        for _ in 0..3 {
            match ivk_rx.recv().await.expect("picker load invoke is sent") {
                Ivk::GetMusiclistsMeta(reply) => {
                    let mut meta = MusicListDisplayMeta::default();
                    meta.music_list = MusicList {
                        id: target_id.to_string(),
                        name: target_name.to_string(),
                        kind: ListKind::Collection,
                        source_type: SourceType::Explicit,
                        is_visible: true,
                        ..default()
                    };
                    reply.send(Ok(vec![meta])).expect("reply picker metas");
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
                Ivk::GetMusicLikeState(reply, params) => {
                    let result = is_liked.map_or_else(
                        || Err(anyhow::anyhow!("synthetic like query failure")),
                        |is_liked| {
                            Ok(GetMusicLikeStateReturn::Available(MusicLikeState {
                                selection: None,
                                requested_music_id: params.music_id.clone(),
                                resolved_music_id: params.music_id,
                                musiclist_id: "owner:Favorites".to_string(),
                                musiclist_revision: 1,
                                is_liked,
                            }))
                        },
                    );
                    reply.send(result).expect("reply music like state");
                }
                _ => panic!("unexpected picker load invoke"),
            }
        }
        invocation
            .await
            .expect("picker load task does not panic")
            .expect("picker load returns a command queue")
    }

    fn spawn_picker_choice(app: &mut App, musiclist_id: &str, music_id: MusicId) -> (Entity, Entity) {
        let generation = {
            let mut state = app.world_mut().resource_mut::<MusiclistTargetPickerState>();
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let overlay = app
            .world_mut()
            .spawn((
                MusiclistTargetPickerOverlay { generation },
                ui_widget::DialogOverlay,
                ui_widget::ManagedDialogClose,
            ))
            .id();
        let choice = app
            .world_mut()
            .spawn((
                MusiclistTargetChoice {
                    musiclist_id: musiclist_id.to_string(),
                    music_id: music_id.clone(),
                    generation,
                },
                ChildOf(overlay),
            ))
            .id();
        app.world_mut().resource_mut::<MusiclistTargetPickerState>().current = Some(MusiclistTargetPickerSession {
            selection: None,
            generation,
            music_id,
            overlay,
            submitting: false,
        });
        (overlay, choice)
    }

    fn spawn_picker_like_choice(app: &mut App, music_id: MusicId, is_liked: bool) -> (Entity, Entity) {
        let generation = {
            let mut state = app.world_mut().resource_mut::<MusiclistTargetPickerState>();
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let overlay = app
            .world_mut()
            .spawn((
                MusiclistTargetPickerOverlay { generation },
                ui_widget::DialogOverlay,
                ui_widget::ManagedDialogClose,
            ))
            .id();
        let choice = app
            .world_mut()
            .spawn((
                Button,
                MusiclistLikeChoice {
                    selection: None,
                    musiclist_id: "owner:Favorites".to_string(),
                    music_id: music_id.clone(),
                    generation,
                    is_liked: Some(is_liked),
                },
                ChildOf(overlay),
            ))
            .id();
        app.world_mut().resource_mut::<MusiclistTargetPickerState>().current = Some(MusiclistTargetPickerSession {
            selection: None,
            generation,
            music_id,
            overlay,
            submitting: false,
        });
        (overlay, choice)
    }

    fn assert_picker_like_visual(app: &mut App, is_liked: bool) {
        let choice = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistLikeChoice>>()
            .single(app.world())
            .expect("picker exposes one like choice");
        assert_eq!(
            app.world().get::<MusiclistLikeChoice>(choice).unwrap().is_liked,
            Some(is_liked)
        );
        let slot = app
            .world()
            .get::<Children>(choice)
            .unwrap()
            .iter()
            .find(|child| app.world().entity(*child).contains::<MusiclistLikeIconSlot>())
            .expect("like icons use a fixed slot");
        let slot_node = app.world().get::<Node>(slot).expect("like icon slot node");
        assert_eq!(slot_node.position_type, PositionType::Relative);
        assert_eq!(slot_node.width, Val::Px(16.0));
        assert_eq!(slot_node.height, Val::Px(16.0));
        let icon_children = app.world().get::<Children>(slot).expect("like icon children");
        assert_eq!(icon_children.iter().count(), 2);
        let outline = icon_children
            .iter()
            .find(|child| app.world().entity(*child).contains::<MusiclistLikeIconOutline>())
            .expect("outline heart icon");
        let filled = icon_children
            .iter()
            .find(|child| app.world().entity(*child).contains::<MusiclistLikeIconFilled>())
            .expect("filled heart icon");
        for icon in [outline, filled] {
            let icon_node = app.world().get::<Node>(icon).expect("heart icon node");
            assert_eq!(icon_node.position_type, PositionType::Absolute);
            assert_eq!(icon_node.width, Val::Px(16.0));
            assert_eq!(icon_node.height, Val::Px(16.0));
        }
        let outline_visibility = if is_liked {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        let filled_visibility = if is_liked {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        assert_eq!(app.world().get::<Visibility>(outline), Some(&outline_visibility));
        assert_eq!(app.world().get::<Visibility>(filled), Some(&filled_visibility));
    }

    fn spawn_menu_button(app: &mut App, music_id: MusicId) -> Entity {
        spawn_menu_button_with_remote_state(app, music_id, false)
    }

    #[test]
    fn music_item_menu_favorites_offers_unlike_without_generic_remove() {
        for (list_id, allow_move, allow_remove, expected_unlike) in [
            ("owner:Favorites", true, false, true),
            ("owner:Roadtrip", true, true, false),
            ("readonly-snapshot", false, false, false),
        ] {
            let mut app = menu_interaction_test_app();
            let button = spawn_menu_button(&mut app, MusicId::from(uuid::Uuid::from_u128(81)));
            let row = app.world().get::<ChildOf>(button).unwrap().parent();
            app.world_mut()
                .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
                .unwrap()
                .0
                .musiclist_track = Some(super::super::pooled_music_list::MusiclistTrackBinding {
                musiclist_id: list_id.into(),
                entry_id: uuid::Uuid::from_u128(82).into(),
                music_id: uuid::Uuid::from_u128(81).into(),
                allow_move,
                allow_remove,
            });
            app.world_mut().trigger(Activate { entity: button });
            app.world_mut().flush();
            let labels: Vec<_> = app
                .world_mut()
                .query::<&Text>()
                .iter(app.world())
                .map(|text| text.0.clone())
                .collect();
            assert_eq!(labels.iter().any(|label| label == "Unlike"), expected_unlike);
            assert_eq!(
                labels.iter().any(|label| label == "Remove from collection"),
                allow_remove
            );
        }
    }

    #[tokio::test]
    async fn music_item_menu_unlike_keeps_target_and_refreshes_stale_selection_without_retry() {
        for (changed, stale) in [(Some(true), false), (Some(false), false), (None, false), (None, true)] {
            let mut app = menu_interaction_test_app();
            app.init_resource::<CapturedPickerTasks>()
                .init_resource::<CapturedPickerToasts>()
                .init_resource::<CapturedAppendSuccesses>()
                .add_observer(capture_picker_task)
                .add_observer(capture_picker_toast)
                .add_observer(capture_append_success);
            let music_id = MusicId::from(uuid::Uuid::from_u128(83));
            let button = spawn_menu_button(&mut app, music_id.clone());
            let row = app.world().get::<ChildOf>(button).unwrap().parent();
            app.world_mut()
                .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
                .unwrap()
                .0
                .musiclist_track = Some(super::super::pooled_music_list::MusiclistTrackBinding {
                musiclist_id: "owner:Favorites".into(),
                entry_id: uuid::Uuid::from_u128(84).into(),
                music_id: music_id.clone(),
                allow_move: true,
                allow_remove: false,
            });
            let selection = Some(lianyin_share::structs::music::TrackSelection {
                member_id: 8,
                members: "8,12".into(),
            });
            app.world_mut()
                .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
                .unwrap()
                .0
                .music
                .selection = selection.clone();
            app.world_mut().trigger(Activate { entity: button });
            app.world_mut().flush();
            let action = app
                .world_mut()
                .query_filtered::<Entity, With<UnlikeMusicAction>>()
                .single(app.world())
                .expect("favorites menu exposes unlike");
            app.world_mut()
                .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
                .unwrap()
                .0
                .music
                .id = MusicId::from(uuid::Uuid::from_u128(85));
            app.world_mut().trigger(Activate { entity: action });
            app.world_mut().flush();
            app.world_mut().trigger(Activate { entity: action });
            app.world_mut().flush();
            let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
            assert_eq!(tasks.len(), 1, "closing menu cannot submit twice");
            assert!(app.world().resource::<CapturedAppendSuccesses>().0.is_empty());
            let mut task = tasks.pop().unwrap();
            let (tx, mut rx) = mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: tx }));
            let Ivk::SetMusicLiked(reply, params) = rx.recv().await.unwrap() else {
                panic!("unlike must use SetMusicLiked, not entry removal");
            };
            assert_eq!(params.music_id, music_id, "pooled rebind must not retarget the action");
            assert_eq!(params.selection, selection);
            assert!(!params.is_liked);
            let result = if let Some(changed) = changed {
                Ok(SetMusicLikedReturn::Applied {
                    state: MusicLikeState {
                        selection: None,
                        requested_music_id: music_id.clone(),
                        resolved_music_id: music_id,
                        musiclist_id: "owner:Favorites".into(),
                        musiclist_revision: 2,
                        is_liked: false,
                    },
                    changed,
                })
            } else if stale {
                Ok(SetMusicLikedReturn::Rejected(
                    lianyin_share::structs::invoke::MusicLikeUnavailableReason::SelectionChanged,
                ))
            } else {
                Err(anyhow::anyhow!("synthetic unlike failure"))
            };
            reply.send(result).unwrap();
            let mut cq = invocation.await.unwrap().unwrap();
            cq.apply(app.world_mut());
            app.world_mut().flush();
            if let Some(changed) = changed {
                if changed {
                    assert!(
                        app.world().resource::<CapturedAppendSuccesses>().0.is_empty(),
                        "backend event owns real mutation refresh"
                    );
                } else {
                    assert_eq!(app.world().resource::<CapturedAppendSuccesses>().0, ["owner:Favorites"]);
                }
                assert!(app.world().resource::<CapturedPickerToasts>().0.is_empty());
            } else {
                assert_eq!(
                    app.world().resource::<CapturedAppendSuccesses>().0.len(),
                    usize::from(stale)
                );
                assert_eq!(app.world().resource::<CapturedPickerToasts>().0.len(), 1);
            }
            assert!(app.world().resource::<CapturedPickerTasks>().0.is_empty());
            assert_eq!(app.world().resource::<MenuInteractionCounts>().row_play, 0);
        }
    }

    fn detail_menu_test_app() -> App {
        let mut app = menu_interaction_test_app();
        app.add_plugins((
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy_resvg::prelude::SvgPlugin,
            ui_widget::design_system::OverlayPlugin,
        ));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons {
            icons: crate::plugin::svg_icon::Icons::new(asset_server),
        });
        app.add_plugins(super::super::music_detail_dialog::MusicDetailDialogPlugin);
        app
    }

    // T2/default: the detail action freezes the exact manual cover request,
    // even after this logical view has remembered a previous NoImage result.
    // Typed fake transport isolates preferences/backend/network from the UI.
    #[tokio::test]
    async fn remote_song_menu_fetch_cover_retries_remembered_no_image_manually() {
        use super::super::pooled_music_list::{MusicListDataSource, PooledMusicListPlugin};
        use lianyin_share::structs::{invoke::RemoteSongCoverResult, music::MusicMeta};
        let mut app = detail_menu_test_app();
        app.add_plugins(PooledMusicListPlugin)
            .init_resource::<PageNavigationState>()
            .init_resource::<crate::router_setup::ResLibraryDetailContext>()
            .init_resource::<CapturedPickerTasks>()
            .add_observer(capture_picker_task);
        let music_id = MusicId::new();
        let button = spawn_menu_button_with_remote_state(&mut app, music_id.clone(), true);
        let row = app.world().get::<ChildOf>(button).unwrap().parent();
        app.world_mut()
            .entity_mut(row)
            .insert(MusicListDataSource::from_search_metas(
                vec![MusicMeta {
                    id: music_id.clone(),
                    ..default()
                }],
                Some("remote-a".into()),
            ));
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        assert!(
            !app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|t| t.0 == "Get cover")
        );
        let detail = app
            .world_mut()
            .query_filtered::<Entity, With<MusicDetailAction>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(Activate { entity: detail });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find(|(_, name)| name.as_str() == "track_file_fetch_cover")
            .unwrap()
            .0;
        for _ in 0..2 {
            assert!(ui_widget::focus::is_displayed(app.world(), action));
            for _ in 0..2 {
                app.world_mut().trigger(ui_widget::TapActivate { entity: action });
                app.world_mut().flush();
            }
            let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
            assert_eq!(tasks.len(), 1, "manual action must bypass a remembered NoImage");
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let invocation = tokio::spawn(tasks.pop().unwrap().0.take().unwrap()(InvokeSender { ivk_tx }));
            let Ivk::GetRemoteSongCover(reply, request) = ivk_rx.recv().await.unwrap() else {
                panic!("remote menu must retain its exact source rather than call local ensure_covers");
            };
            assert_eq!(request.endpoint_id, "remote-a");
            assert_eq!(request.music_id, music_id);
            assert!(request.cover_hash.is_empty());
            assert!(
                request.manual,
                "manual demand bypasses automatic acquisition preference"
            );
            reply.send(Ok(RemoteSongCoverResult::NoImage)).unwrap();
            let mut completion = invocation.await.unwrap().unwrap();
            completion.apply(app.world_mut());
            app.world_mut().flush();
        }
    }

    fn spawn_menu_button_with_remote_state(app: &mut App, music_id: MusicId, unmaterialized_remote: bool) -> Entity {
        let row = app
            .world_mut()
            .spawn((
                bevy::ui_widgets::Button,
                super::super::pooled_music_list::PooledMusicData(super::super::pooled_music_list::MusicListItem {
                    music: lianyin_share::structs::music::MusicMeta {
                        id: music_id,
                        ..default()
                    },
                    unmaterialized_remote,
                    remote_music_endpoint: unmaterialized_remote.then(|| "remote-a".into()),
                    ..default()
                }),
            ))
            .id();
        app.world_mut()
            .spawn((bevy::ui_widgets::Button, MusicItemMenuButton, ChildOf(row)))
            .id()
    }

    fn pointer_press(entity: Entity, camera: Entity) -> PointerPress {
        PointerPress {
            pointer: Pointer::new(
                bevy::picking::pointer::PointerId::Mouse,
                bevy::picking::pointer::Location {
                    target: bevy::camera::NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity,
            button: bevy::picking::pointer::PointerButton::Primary,
            hit: bevy::picking::backend::HitData::new(camera, 0.0, None, None),
            count: 1,
        }
    }

    fn pointer_click(entity: Entity, camera: Entity) -> PointerClick {
        PointerClick {
            pointer: Pointer::new(
                bevy::picking::pointer::PointerId::Mouse,
                bevy::picking::pointer::Location {
                    target: bevy::camera::NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            entity,
            button: bevy::picking::pointer::PointerButton::Primary,
            hit: bevy::picking::backend::HitData::new(camera, 0.0, None, None),
            duration: std::time::Duration::ZERO,
            count: 1,
        }
    }

    fn click_pointer_chain(app: &mut App, entity: Entity, camera: Entity) {
        app.world_mut()
            .entity_mut(entity)
            .trigger(|target| pointer_press(target, camera));
        app.update();
        app.world_mut()
            .entity_mut(entity)
            .trigger(|target| pointer_click(target, camera));
        app.update();
    }

    fn display(list: MusicList) -> MusicListDisplayMeta {
        MusicListDisplayMeta {
            music_list: list,
            resolved_cover_hash: String::new(),
        }
    }

    #[test]
    fn music_item_menu_target_keeps_snapshot_after_row_rebind() {
        let original_music_id = MusicId::from(uuid::Uuid::from_u128(1));
        let rebound_music_id = MusicId::from(uuid::Uuid::from_u128(2));
        let original_entry_id = MusicListEntryId::from(uuid::Uuid::from_u128(3));
        let rebound_entry_id = MusicListEntryId::from(uuid::Uuid::from_u128(4));
        let original = music_item_menu_target(
            original_music_id.clone(),
            Some((
                ZoneQueueRef {
                    target: crate::zone_test_support::target("zone-a"),
                    queue_id: "queue-a".into(),
                },
                original_entry_id.clone(),
            )),
            None,
            false,
        );
        let rebound = music_item_menu_target(
            rebound_music_id,
            Some((
                ZoneQueueRef {
                    target: crate::zone_test_support::target("zone-a"),
                    queue_id: "queue-a".into(),
                },
                rebound_entry_id,
            )),
            None,
            false,
        );
        assert_ne!(original, rebound);
        assert_eq!(original.music_id, original_music_id);
        assert!(
            matches!(original.remove, Some(MusicItemRemoveTarget::Queue { ref entry_id, .. }) if entry_id == &original_entry_id)
        );
    }

    #[test]
    fn music_item_menu_open_target_survives_pooled_row_rebind() {
        use super::super::pooled_music_list::MusicListDataSource;
        let mut app = menu_interaction_test_app();
        let original = MusicId::from(uuid::Uuid::from_u128(5));
        let adopted = MusicId::from(uuid::Uuid::from_u128(7));
        let rebound = MusicId::from(uuid::Uuid::from_u128(6));
        let button = spawn_menu_button(&mut app, original.clone());
        let row = app
            .world()
            .get::<ChildOf>(button)
            .expect("menu button belongs to pooled row")
            .parent();
        let data = MusicListDataSource::from_musiclist_tracks(
            "collection".into(),
            vec![PlaylistTrackEntry {
                live_source: None,
                entry_id: uuid::Uuid::from_u128(8).into(),
                music_id: original.clone(),
                sort_order: 0,
                music: lianyin_share::structs::music::MusicMeta {
                    id: adopted,
                    ..default()
                },
            }],
            1,
            true,
        );
        app.world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .unwrap()
            .0 = data.items[0].clone();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        assert_eq!(
            app.world_mut()
                .query::<&MusicDetailAction>()
                .single(app.world())
                .unwrap()
                .0
                .music_id,
            original,
        );
        assert!(matches!(
            &app.world_mut().query::<&PlayMusicNext>().single(app.world()).unwrap().0,
            ZoneQueueAddSource::Music { music_id, endpoint_id: None, .. } if music_id == &original
        ));
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<AddToMusiclistAction>>()
            .single(app.world())
            .expect("one add action should be created");
        app.world_mut()
            .entity_mut(row)
            .insert(super::super::pooled_music_list::PooledMusicData(
                super::super::pooled_music_list::MusicListItem {
                    music: lianyin_share::structs::music::MusicMeta {
                        id: rebound,
                        ..default()
                    },
                    ..default()
                },
            ));

        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .resource::<MenuInteractionCounts>()
                .last_add_music_id
                .as_ref(),
            Some(&original)
        );
        assert_eq!(app.world().resource::<MenuInteractionCounts>().row_play, 0);
    }

    #[test]
    fn music_item_menu_remote_unmaterialized_has_no_local_add_action() {
        let target = music_item_menu_target(MusicId::from(uuid::Uuid::from_u128(1)), None, None, true);
        assert!(!target.can_add_to_musiclist);
    }

    #[test]
    fn music_item_playlist_target_preserves_source_and_rejects_missing_remote_identity() {
        let mut item = super::super::pooled_music_list::MusicListItem::default();
        item.music.id = MusicId::from(uuid::Uuid::from_u128(33));
        assert!(matches!(
            music_item_playlist_target(&item, None),
            Some(ZoneQueueAddSource::Music { endpoint_id: None, .. })
        ));
        item.unmaterialized_remote = true;
        assert!(music_item_playlist_target(&item, None).is_none());
        item.remote_music_endpoint = Some("remote-a".into());
        let target = music_item_playlist_target(&item, None).unwrap();
        item.remote_music_endpoint = Some("remote-b".into());
        assert!(
            matches!(target, ZoneQueueAddSource::Music { endpoint_id: Some(ref endpoint), .. } if endpoint == "remote-a")
        );
        let queue = ZoneQueueRef {
            target: crate::zone_test_support::target("shared-source"),
            queue_id: "source-queue".into(),
        };
        let entry_id = lianyin_share::structs::music::MusicListEntryId::from(uuid::Uuid::from_u128(133));
        item.playlist_track = Some(super::super::pooled_music_list::PlaylistTrackBinding {
            live_source: None,
            playlist_id: queue.queue_id.clone(),
            entry_id: entry_id.clone(),
            music_id: item.music.id.clone(),
        });
        item.remote_music_endpoint = None;
        assert!(music_item_playlist_target(&item, None).is_none());
        assert_eq!(
            music_item_playlist_target(&item, Some(&queue)),
            Some(ZoneQueueAddSource::Entry {
                entry: lianyin_share::structs::zone_control::ZoneEntryRef {
                    target: queue.target.clone(),
                    queue_id: queue.queue_id.clone(),
                    entry_id,
                },
            })
        );
        item.playlist_track.as_mut().unwrap().playlist_id = "rebound-queue".into();
        assert!(music_item_playlist_target(&item, Some(&queue)).is_none());
    }

    #[test]
    fn search_playlist_add_ui_remote_menu_tree_freezes_endpoint_in_queue_action() {
        let mut app = search_menu_test_app();
        register_page_fixture(
            &mut app,
            R_HOME,
            |world: &mut World, _parent: Entity, _params: &crate::router_setup::PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_HOME, crate::router_setup::PageArgs::default()))
        })
        .expect("navigation resources")
        .expect("home route queues");
        crate::router_setup::test_support::settle_navigation(&mut app);
        let music_id = MusicId::from(uuid::Uuid::from_u128(34));
        let button = spawn_menu_button_with_remote_state(&mut app, music_id.clone(), true);
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();

        let action = app
            .world_mut()
            .query::<&AddToPlaylistAction>()
            .single(app.world())
            .expect("remote search menu contains Queue action");
        assert!(
            matches!(&action.0, ZoneQueueAddSource::Music { music_id: id, endpoint_id: Some(endpoint), .. } if id == &music_id && endpoint == "remote-a")
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<AddToMusiclistAction>>()
                .iter(app.world())
                .count(),
            0,
            "remote unmaterialized search rows still exclude the Collection action"
        );

        let row = app.world().get::<ChildOf>(button).expect("menu trigger row").parent();
        app.world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .expect("pooled music row")
            .0
            .remote_music_endpoint = Some("remote-b".into());
        let action = app
            .world_mut()
            .query::<&AddToPlaylistAction>()
            .single(app.world())
            .expect("existing menu action survives row rebind");
        assert!(
            matches!(&action.0, ZoneQueueAddSource::Music { endpoint_id: Some(endpoint), .. } if endpoint == "remote-a")
        );
    }

    #[test]
    fn play_next_menu_dispatch_preserves_remote_row_target_after_rebind() {
        #[derive(Resource, Default)]
        struct CapturedNext(Vec<ZoneQueueAddSource>);
        let mut app = menu_interaction_test_app();
        app.init_resource::<CapturedNext>()
            .add_observer(|ev: On<PlayMusicNext>, mut seen: ResMut<CapturedNext>| {
                seen.0.push(ev.0.clone());
            });
        let id = MusicId::from(uuid::Uuid::from_u128(37));
        let button = spawn_menu_button_with_remote_state(&mut app, id.clone(), true);
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<PlayMusicNext>>()
            .single(app.world())
            .unwrap();
        let row = app
            .world_mut()
            .query_filtered::<Entity, With<super::super::pooled_music_list::PooledMusicData>>()
            .single(app.world())
            .unwrap();
        let mut data = app
            .world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .unwrap();
        data.0.music.id = MusicId::from(uuid::Uuid::from_u128(38));
        data.0.remote_music_endpoint = Some("remote-b".into());
        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();
        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();
        let captured = &app.world().resource::<CapturedNext>().0;
        assert_eq!(captured.len(), 1);
        assert!(
            matches!(&captured[0], ZoneQueueAddSource::Music { music_id, endpoint_id: Some(endpoint), .. } if music_id == &id && endpoint == "remote-a")
        );
        assert_eq!(app.world().resource::<MenuInteractionCounts>().row_play, 0);
    }

    #[test]
    fn queue_track_source_menu_hides_song_details_and_cover() {
        use super::super::pooled_music_list::{MusicListDataSource, PooledMusicData};
        use lianyin_share::structs::invoke::{PlaylistTrackEntry, QueueLiveSource};
        for live in [false, true] {
            let mut app = menu_interaction_test_app();
            let music_id = MusicId::new();
            let button = spawn_menu_button(&mut app, music_id.clone());
            let row = app.world().get::<ChildOf>(button).unwrap().parent();
            let item = MusicListDataSource::from_playlist_tracks(
                "queue".into(),
                vec![PlaylistTrackEntry {
                    live_source: live.then_some(QueueLiveSource { owner: None }),
                    entry_id: uuid::Uuid::nil().into(),
                    sort_order: 0,
                    music_id: music_id.clone(),
                    music: lianyin_share::structs::music::MusicMeta {
                        id: music_id,
                        ..Default::default()
                    },
                }],
                1,
            )
            .items
            .remove(0);
            app.world_mut().entity_mut(row).insert(PooledMusicData(item));
            app.world_mut().trigger(Activate { entity: button });
            app.world_mut().flush();
            assert_eq!(
                app.world_mut().query::<&MusicDetailAction>().iter(app.world()).count(),
                usize::from(!live)
            );
        }
    }

    #[test]
    fn music_item_queue_actions_are_available_outside_search() {
        let mut app = menu_interaction_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(36));
        let button = spawn_menu_button(&mut app, music_id.clone());
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query::<&AddToPlaylistAction>()
            .single(app.world())
            .expect("ordinary song rows offer adding to a Queue without search context");
        assert!(
            matches!(&action.0, ZoneQueueAddSource::Music { music_id: id, endpoint_id: None, .. } if id == &music_id)
        );
    }

    #[test]
    fn search_playlist_add_ui_local_menu_tree_contains_queue_and_collection_actions() {
        let mut app = search_menu_test_app();
        register_page_fixture(
            &mut app,
            R_HOME,
            |world: &mut World, _parent: Entity, _params: &crate::router_setup::PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_HOME, crate::router_setup::PageArgs::default()))
        })
        .expect("navigation resources")
        .expect("home route queues");
        crate::router_setup::test_support::settle_navigation(&mut app);
        let music_id = MusicId::from(uuid::Uuid::from_u128(35));
        let button = spawn_menu_button(&mut app, music_id.clone());
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();

        let queue_action = app
            .world_mut()
            .query::<&AddToPlaylistAction>()
            .single(app.world())
            .expect("local search menu contains Queue action");
        assert!(
            matches!(&queue_action.0, ZoneQueueAddSource::Music { music_id: id, endpoint_id: None, .. } if id == &music_id)
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<AddToMusiclistAction>>()
                .iter(app.world())
                .count(),
            1,
            "materialized local search rows keep the existing Collection action"
        );
    }

    #[test]
    fn musiclist_target_picker_filters_exact_local_explicit_collections() {
        let regular = MusicList {
            id: "owner:Roadtrip".into(),
            kind: ListKind::Collection,
            source_type: SourceType::Explicit,
            name: "Roadtrip".into(),
            ..default()
        };
        let favorites = MusicList {
            id: "owner:Favorites".into(),
            kind: ListKind::Collection,
            source_type: SourceType::Explicit,
            ..default()
        };
        let queue = MusicList {
            id: "queue".into(),
            kind: ListKind::Queue,
            source_type: SourceType::Explicit,
            ..default()
        };
        let dynamic = MusicList {
            id: "dynamic".into(),
            kind: ListKind::Collection,
            source_type: SourceType::Album,
            ..default()
        };
        let targets = filter_musiclist_targets(
            vec![display(regular), display(favorites), display(queue), display(dynamic)],
            "owner",
        );
        assert_eq!(
            targets.iter().map(|list| list.id.as_str()).collect::<Vec<_>>(),
            ["owner:Roadtrip"]
        );
    }

    #[test]
    fn music_item_menu_popup_and_overlay_are_cleaned_as_a_pair() {
        let mut app = App::new();
        app.add_systems(Update, cleanup_music_item_menu_pairs);

        let popup = app.world_mut().spawn_empty().id();
        let overlay = app.world_mut().spawn(MusicItemMenuOverlay { popup }).id();
        app.world_mut().entity_mut(popup).insert(MusicItemMenuPopup {
            overlay,
            page_owner: None,
        });
        app.world_mut().despawn(popup);
        app.update();
        assert!(app.world().get_entity(overlay).is_err());

        let popup = app.world_mut().spawn_empty().id();
        let overlay = app.world_mut().spawn(MusicItemMenuOverlay { popup }).id();
        app.world_mut().entity_mut(popup).insert(MusicItemMenuPopup {
            overlay,
            page_owner: None,
        });
        app.world_mut().despawn(overlay);
        app.update();
        assert!(app.world().get_entity(popup).is_err());
    }

    #[test]
    fn retained_source_menu_and_global_overlay_close_when_navigation_leaves() {
        // T2: actual menu construction and Router Back, while the keep-alive Library source survives.
        let mut app = search_menu_test_app();
        app.add_plugins(crate::plugin::async_task::AsyncTaskPlugin);
        crate::router_setup::push_page_fixture(app.world_mut(), R_SETTINGS, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        crate::router_setup::push_page_fixture(app.world_mut(), crate::router_setup::R_LIBRARY, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .and_then(|frame| frame.instance())
            .expect("Library source published");
        let row = app
            .world_mut()
            .spawn((
                ChildOf(source),
                super::super::pooled_music_list::PooledMusicData(super::super::pooled_music_list::MusicListItem {
                    music: lianyin_share::structs::music::MusicMeta {
                        id: MusicId::new(),
                        ..default()
                    },
                    ..default()
                }),
            ))
            .id();
        let button = app.world_mut().spawn((ChildOf(row), MusicItemMenuButton)).id();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        let (popup, overlay) = app
            .world_mut()
            .query::<(Entity, &MusicItemMenuPopup)>()
            .single(app.world())
            .map(|(entity, menu)| (entity, menu.overlay))
            .expect("production menu opens");
        app.update();
        assert!(
            app.world().get_entity(popup).is_ok(),
            "active source keeps its open menu"
        );
        assert!(
            with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap(),
            "Back is available"
        );
        crate::router_setup::test_support::settle_navigation(&mut app);
        advance_deferred_menu_close(&mut app);
        assert!(
            app.world().get_entity(source).is_ok(),
            "Router retains the actual source"
        );
        assert!(
            app.world().get_entity(popup).is_err(),
            "departed source closes its menu"
        );
        assert!(
            app.world().get_entity(overlay).is_err(),
            "global overlay cannot obstruct the new page"
        );
    }

    #[test]
    fn music_item_menu_close_all_cleans_popup_and_overlay_pair() {
        let mut app = deferred_menu_close_test_app();
        let popup = app.world_mut().spawn_empty().id();
        let overlay = app.world_mut().spawn(MusicItemMenuOverlay { popup }).id();
        app.world_mut().entity_mut(popup).insert(MusicItemMenuPopup {
            overlay,
            page_owner: None,
        });

        app.world_mut().trigger(bevy::ui_widgets::MenuEvent {
            source: popup,
            action: bevy::ui_widgets::MenuAction::CloseAll,
        });
        app.world_mut().flush();

        assert_menu_pair_hidden_and_disabled(&app, popup, overlay);
        advance_deferred_menu_close(&mut app);

        assert!(app.world().get_entity(popup).is_err());
        assert!(app.world().get_entity(overlay).is_err());
    }

    #[test]
    fn music_item_menu_button_and_overlay_event_chain_replaces_pair_without_row_play() {
        let mut app = deferred_menu_close_test_app();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<MenuInteractionCounts>()
            .add_observer(count_row_play)
            .add_observer(count_add_action);
        app.world_mut().spawn(PopupLayer);
        let old_popup = app.world_mut().spawn_empty().id();
        let old_overlay = app.world_mut().spawn(MusicItemMenuOverlay { popup: old_popup }).id();
        app.world_mut().entity_mut(old_popup).insert(MusicItemMenuPopup {
            overlay: old_overlay,
            page_owner: None,
        });
        let button = spawn_menu_button(&mut app, MusicId::from(uuid::Uuid::from_u128(11)));
        let camera = app.world_mut().spawn_empty().id();

        click_pointer_chain(&mut app, button, camera);

        assert_menu_pair_hidden_and_disabled(&app, old_popup, old_overlay);
        let popups = app
            .world_mut()
            .query_filtered::<Entity, With<MusicItemMenuPopup>>()
            .iter(app.world())
            .filter(|entity| app.world().get::<Visibility>(*entity) != Some(&Visibility::Hidden))
            .collect::<Vec<_>>();
        let overlays = app
            .world_mut()
            .query_filtered::<Entity, With<MusicItemMenuOverlay>>()
            .iter(app.world())
            .filter(|entity| app.world().get::<Visibility>(*entity) != Some(&Visibility::Hidden))
            .collect::<Vec<_>>();
        assert_eq!(popups.len(), 1);
        assert_eq!(overlays.len(), 1);
        assert_eq!(app.world().resource::<MenuInteractionCounts>().row_play, 0);

        click_pointer_chain(&mut app, overlays[0], camera);
        assert_menu_pair_hidden_and_disabled(&app, popups[0], overlays[0]);
        advance_deferred_menu_close(&mut app);
        assert!(app.world().get_entity(popups[0]).is_err());
        assert!(app.world().get_entity(overlays[0]).is_err());
        assert!(app.world().get_entity(old_popup).is_err());
        assert!(app.world().get_entity(old_overlay).is_err());
        assert_eq!(
            app.world().resource::<MenuInteractionCounts>().row_play,
            0,
            "the overlay observer must own the activation instead of forwarding a row play"
        );
    }

    #[test]
    fn music_item_menu_action_event_chain_dispatches_once_without_row_play() {
        let mut app = deferred_menu_close_test_app();
        app.init_resource::<MenuInteractionCounts>()
            .add_observer(count_row_play)
            .add_observer(count_remove_action);
        app.world_mut().spawn(PopupLayer);
        let mut cache = crate::ui::player_state_cache::PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("zone-a").host_endpoint_id),
            control_authority_revision: 1,
            authority: lianyin_share::structs::player_state::ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: vec![],
        });
        app.insert_resource(cache);
        let button = spawn_menu_button(&mut app, MusicId::from(uuid::Uuid::from_u128(12)));
        let row = app
            .world()
            .get::<ChildOf>(button)
            .expect("menu button belongs to row")
            .parent();
        app.world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .expect("row binding exists")
            .0
            .playlist_track = Some(super::super::pooled_music_list::PlaylistTrackBinding {
            live_source: None,
            playlist_id: "queue-a".to_string(),
            entry_id: MusicListEntryId::from(uuid::Uuid::from_u128(13)),
            music_id: MusicId::from(uuid::Uuid::from_u128(12)),
        });
        let camera = app.world_mut().spawn_empty().id();
        click_pointer_chain(&mut app, button, camera);
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<RemoveMusicItemAction>>()
            .single(app.world())
            .expect("one remove action should be created");
        let popup = app
            .world()
            .get::<ChildOf>(action)
            .expect("action belongs to popup")
            .parent();
        let overlay = app
            .world()
            .get::<MusicItemMenuPopup>(popup)
            .expect("popup pair exists")
            .overlay;

        click_pointer_chain(&mut app, action, camera);

        let counts = app.world().resource::<MenuInteractionCounts>();
        assert_eq!(counts.remove_action, 1);
        assert_eq!(counts.row_play, 0);
        assert_menu_pair_hidden_and_disabled(&app, popup, overlay);
        advance_deferred_menu_close(&mut app);
        assert!(app.world().get_entity(action).is_err());
    }

    #[test]
    fn musiclist_target_picker_overlay_close_hides_before_deferred_despawn() {
        let mut app = deferred_menu_close_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(20));
        let (overlay, _) = spawn_picker_choice(&mut app, "owner:Roadtrip", music_id);

        app.world_mut().trigger(Activate { entity: overlay });
        app.world_mut().flush();

        assert!(
            app.world().resource::<MusiclistTargetPickerState>().current.is_none(),
            "overlay activation clears its exact picker session immediately"
        );
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        assert!(app.world().get::<InteractionDisabled>(overlay).is_some());

        advance_deferred_menu_close(&mut app);
        assert!(app.world().get_entity(overlay).is_err());
    }

    #[test]
    fn musiclist_target_picker_cancel_button_closes_ready_session() {
        let mut app = picker_submission_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(23));
        let (overlay, _) = spawn_picker_choice(&mut app, "owner:Roadtrip", music_id.clone());
        let targets = (0..32)
            .map(|index| MusicList {
                id: format!("owner:List{index}"),
                name: format!("List {index}"),
                ..default()
            })
            .collect();
        populate_target_picker(
            app.world_mut(),
            overlay,
            1,
            music_id,
            "owner:Favorites".to_string(),
            "Liked music".to_string(),
            None,
            targets,
        );
        app.world_mut().flush();

        let cancel_label = app.world().resource::<crate::i18n::I18n>().t("cancel");
        let cancel_label_entity = {
            let mut texts = app.world_mut().query::<(Entity, &Text)>();
            texts
                .iter(app.world())
                .find_map(|(entity, text)| (text.to_string() == cancel_label).then_some(entity))
                .expect("target picker exposes a visible cancel action")
        };
        let cancel_button = app
            .world()
            .get::<ChildOf>(cancel_label_entity)
            .expect("cancel label belongs to its button")
            .parent();
        let header = app
            .world()
            .get::<ChildOf>(cancel_button)
            .expect("cancel button belongs to the fixed header")
            .parent();
        let dialog = app
            .world()
            .get::<ChildOf>(header)
            .expect("fixed header belongs to the picker dialog")
            .parent();
        assert_eq!(app.world().get::<Node>(header).unwrap().flex_shrink, 0.0);
        assert_eq!(
            app.world().get::<Children>(dialog).unwrap().first().copied(),
            Some(header),
            "the cancel action stays before an overflowing target list"
        );

        app.world_mut().trigger(Activate { entity: cancel_button });
        app.world_mut().flush();

        assert!(app.world().resource::<MusiclistTargetPickerState>().current.is_none());
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        assert!(app.world().get::<InteractionDisabled>(overlay).is_some());
    }

    #[tokio::test]
    async fn musiclist_target_picker_success_single_submits_and_closes() {
        let mut app = picker_submission_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(21));
        let (overlay, choice) = spawn_picker_choice(&mut app, "owner:Roadtrip", music_id.clone());

        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
        assert_eq!(tasks.len(), 1, "an in-flight picker choice emits one append task");
        assert!(app.world().get::<InteractionDisabled>(choice).is_some());

        let mut task = tasks.pop().expect("append task exists");
        let run = task.0.take().expect("append task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::AppendMusiclistEntry(reply, params) = ivk_rx.recv().await.expect("append invoke is sent") else {
            panic!("unexpected picker invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.music_id, music_id);
        reply.send(Ok(())).expect("reply append success");
        let mut cq = invocation
            .await
            .expect("append task does not panic")
            .expect("append task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().resource::<MusiclistTargetPickerState>().current.is_none());
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        assert!(app.world().get::<InteractionDisabled>(overlay).is_some());

        let success_message = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("musiclist-target-picker-success");
        let toasts = &app.world().resource::<CapturedPickerToasts>().0;
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].level, ToastLevel::Success);
        assert_eq!(toasts[0].message, success_message);
        assert_eq!(
            app.world().resource::<CapturedAppendSuccesses>().0,
            ["owner:Roadtrip"],
            "the matching successful picker session emits one detail refresh fact"
        );

        let (_, repeated_choice) = spawn_picker_choice(&mut app, "owner:Roadtrip", music_id.clone());
        app.world_mut().trigger(Activate {
            entity: repeated_choice,
        });
        app.world_mut().flush();
        let mut repeated_task = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("repeated append task exists");
        let repeated_run = repeated_task.0.take().expect("repeated append task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let repeated_invocation = tokio::spawn(repeated_run(InvokeSender { ivk_tx }));
        let Ivk::AppendMusiclistEntry(reply, params) = ivk_rx.recv().await.expect("second append invoke is sent")
        else {
            panic!("unexpected repeated picker invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.music_id, music_id);
        reply.send(Ok(())).expect("reply repeated append success");
        let mut cq = repeated_invocation
            .await
            .expect("repeated append task does not panic")
            .expect("repeated append task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CapturedPickerToasts>().0.len(), 2);
    }

    #[tokio::test]
    async fn musiclist_target_picker_failure_keeps_dialog_and_allows_retry() {
        let mut app = picker_submission_test_app();
        let (overlay, choice) =
            spawn_picker_choice(&mut app, "owner:Roadtrip", MusicId::from(uuid::Uuid::from_u128(22)));
        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("append task exists");
        let run = task.0.take().expect("append task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::AppendMusiclistEntry(reply, _) = ivk_rx.recv().await.expect("append invoke is sent") else {
            panic!("unexpected picker invoke");
        };
        reply
            .send(Err(anyhow::anyhow!("synthetic append failure")))
            .expect("reply append failure");
        let mut cq = invocation
            .await
            .expect("append task does not panic")
            .expect("append task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert!(app.world().get_entity(overlay).is_ok());
        assert!(app.world().get::<InteractionDisabled>(choice).is_none());
        assert!(
            !app.world()
                .resource::<MusiclistTargetPickerState>()
                .current
                .as_ref()
                .expect("failed picker session remains")
                .submitting
        );
        let warning_message = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("musiclist-target-picker-failed");
        let toasts = &app.world().resource::<CapturedPickerToasts>().0;
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].level, ToastLevel::Warning);
        assert_eq!(toasts[0].message, warning_message);
        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CapturedPickerTasks>().0.len(), 1);
    }

    #[tokio::test]
    async fn musiclist_target_picker_loads_both_like_states_in_fixed_icon_slot() {
        for (index, is_liked) in [false, true].into_iter().enumerate() {
            let mut app = picker_load_layout_test_app();
            let music_id = MusicId::from(uuid::Uuid::from_u128(26 + index as u128));
            app.world_mut().trigger(OpenMusiclistTargetPicker {
                selection: None,
                music_id: music_id.clone(),
            });
            app.world_mut().flush();
            let task = app
                .world_mut()
                .resource_mut::<CapturedPickerTasks>()
                .0
                .pop()
                .expect("picker load task");
            let mut cq = complete_picker_load_with_like(task, "owner:Roadtrip", "Roadtrip", Some(is_liked)).await;
            cq.apply(app.world_mut());
            app.world_mut().flush();
            assert_picker_like_visual(&mut app, is_liked);
        }
    }

    #[tokio::test]
    async fn musiclist_target_picker_like_query_failure_keeps_ordinary_append_available() {
        let mut app = picker_submission_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(28));
        app.world_mut().trigger(OpenMusiclistTargetPicker {
            selection: None,
            music_id: music_id.clone(),
        });
        app.world_mut().flush();
        let task = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("picker load task");
        let mut cq = complete_picker_load_with_like(task, "owner:Roadtrip", "Roadtrip", None).await;
        cq.apply(app.world_mut());
        app.world_mut().flush();

        let like_choice = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistLikeChoice>>()
            .single(app.world())
            .expect("like choice remains visible but unavailable");
        assert!(app.world().get::<InteractionDisabled>(like_choice).is_some());
        let toasts = app.world().resource::<CapturedPickerToasts>();
        assert_eq!(toasts.0.len(), 1);
        assert_eq!(toasts.0[0].level, ToastLevel::Warning);
        let ordinary_choice = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistTargetChoice>>()
            .single(app.world())
            .expect("ordinary choice remains available");
        assert!(app.world().get::<InteractionDisabled>(ordinary_choice).is_none());
        app.world_mut().trigger(Activate {
            entity: ordinary_choice,
        });
        app.world_mut().flush();
        let mut append_task = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("ordinary append task remains available");
        let run = append_task.0.take().expect("ordinary append has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::AppendMusiclistEntry(reply, params) = ivk_rx.recv().await.expect("append invoke is sent") else {
            panic!("unexpected ordinary picker invoke");
        };
        assert_eq!(params.musiclist_id, "owner:Roadtrip");
        assert_eq!(params.music_id, music_id);
        reply.send(Ok(())).expect("reply ordinary append");
        let mut cq = invocation
            .await
            .expect("ordinary append task does not panic")
            .expect("ordinary append task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().resource::<MusiclistTargetPickerState>().current.is_none());
    }

    #[tokio::test]
    async fn musiclist_target_picker_like_choice_toggles_with_set_invoke_and_uses_applied_state() {
        let mut app = picker_submission_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(24));
        let (_, choice) = spawn_picker_like_choice(&mut app, music_id.clone(), false);

        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
        assert_eq!(tasks.len(), 1, "an in-flight like choice emits one set task");
        assert!(app.world().get::<InteractionDisabled>(choice).is_some());

        let run = tasks
            .pop()
            .expect("like task exists")
            .0
            .take()
            .expect("like task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SetMusicLiked(reply, params) = ivk_rx.recv().await.expect("like invoke is sent") else {
            panic!("unexpected like invoke");
        };
        assert_eq!(params.music_id, music_id);
        assert!(params.is_liked);
        let confirmed = Some(lianyin_share::structs::music::TrackSelection {
            member_id: 12,
            members: "12,13".into(),
        });
        reply
            .send(Ok(SetMusicLikedReturn::Applied {
                state: MusicLikeState {
                    selection: confirmed.clone(),
                    requested_music_id: music_id.clone(),
                    resolved_music_id: music_id.clone(),
                    musiclist_id: "owner:Favorites".to_string(),
                    musiclist_revision: 2,
                    is_liked: true,
                },
                changed: true,
            }))
            .expect("reply like success");
        let mut cq = invocation
            .await
            .expect("like task does not panic")
            .expect("like task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert_eq!(
            app.world().get::<MusiclistLikeChoice>(choice).unwrap().is_liked,
            Some(true)
        );
        assert!(app.world().get::<InteractionDisabled>(choice).is_none());
        assert!(
            !app.world()
                .resource::<MusiclistTargetPickerState>()
                .current
                .as_ref()
                .unwrap()
                .submitting
        );

        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
        assert_eq!(tasks.len(), 1, "the applied state permits a second toggle");
        let run = tasks
            .pop()
            .expect("unlike task exists")
            .0
            .take()
            .expect("unlike task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SetMusicLiked(reply, params) = ivk_rx.recv().await.expect("unlike invoke is sent") else {
            panic!("unexpected unlike invoke");
        };
        assert_eq!(params.music_id, music_id);
        assert_eq!(params.selection, confirmed);
        assert!(!params.is_liked);
        reply
            .send(Ok(SetMusicLikedReturn::Applied {
                state: MusicLikeState {
                    selection: None,
                    requested_music_id: music_id.clone(),
                    resolved_music_id: music_id,
                    musiclist_id: "owner:Favorites".to_string(),
                    musiclist_revision: 3,
                    is_liked: false,
                },
                changed: true,
            }))
            .expect("reply unlike success");
        let mut cq = invocation
            .await
            .expect("unlike task does not panic")
            .expect("unlike task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<MusiclistLikeChoice>(choice).unwrap().is_liked,
            Some(false)
        );
        assert!(app.world().resource::<CapturedPickerToasts>().0.is_empty());
    }

    #[tokio::test]
    async fn musiclist_target_picker_like_failure_keeps_confirmed_state_and_allows_retry() {
        let mut app = picker_submission_test_app();
        let music_id = MusicId::from(uuid::Uuid::from_u128(25));
        let (overlay, choice) = spawn_picker_like_choice(&mut app, music_id.clone(), true);
        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();

        let mut task = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("unlike task exists");
        let run = task.0.take().expect("unlike task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::SetMusicLiked(reply, params) = ivk_rx.recv().await.expect("unlike invoke is sent") else {
            panic!("unexpected like invoke");
        };
        assert_eq!(params.music_id, music_id);
        assert!(!params.is_liked);
        reply
            .send(Err(anyhow::anyhow!("synthetic unlike failure")))
            .expect("reply unlike failure");
        let mut cq = invocation
            .await
            .expect("unlike task does not panic")
            .expect("unlike task returns a command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        assert!(app.world().get_entity(overlay).is_ok());
        assert_eq!(
            app.world().get::<MusiclistLikeChoice>(choice).unwrap().is_liked,
            Some(true)
        );
        assert!(app.world().get::<InteractionDisabled>(choice).is_none());
        assert_eq!(app.world().resource::<CapturedPickerToasts>().0.len(), 1);

        app.world_mut().trigger(Activate { entity: choice });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<CapturedPickerTasks>().0.len(), 1);
    }

    #[tokio::test]
    async fn musiclist_target_picker_late_load_cannot_replace_newer_music_session() {
        let mut app = picker_submission_test_app();
        let first_music = MusicId::from(uuid::Uuid::from_u128(41));
        let second_music = MusicId::from(uuid::Uuid::from_u128(42));
        app.world_mut().trigger(OpenMusiclistTargetPicker {
            selection: None,
            music_id: first_music,
        });
        app.world_mut().flush();
        app.world_mut().trigger(OpenMusiclistTargetPicker {
            selection: None,
            music_id: second_music.clone(),
        });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPickerTasks>().0);
        assert_eq!(tasks.len(), 2);
        let second = tasks.pop().expect("newer load task");
        let first = tasks.pop().expect("older load task");

        let mut second_cq = complete_picker_load(second, "owner:Second", "Second").await;
        second_cq.apply(app.world_mut());
        app.world_mut().flush();
        let mut first_cq = complete_picker_load(first, "owner:First", "First").await;
        first_cq.apply(app.world_mut());
        app.world_mut().flush();

        let current_generation = app
            .world()
            .resource::<MusiclistTargetPickerState>()
            .current
            .as_ref()
            .expect("replacement picker remains current")
            .generation;
        let choices = app
            .world_mut()
            .query::<&MusiclistTargetChoice>()
            .iter(app.world())
            .filter(|choice| choice.generation == current_generation)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(choices.len(), 1, "only the latest picker session may materialize");
        assert_eq!(choices[0].musiclist_id, "owner:Second");
        assert_eq!(choices[0].music_id, second_music);
    }

    #[tokio::test]
    async fn musiclist_target_picker_old_submit_success_cannot_close_newer_session() {
        let mut app = picker_submission_test_app();
        let first_music = MusicId::from(uuid::Uuid::from_u128(43));
        app.world_mut().trigger(OpenMusiclistTargetPicker {
            selection: None,
            music_id: first_music,
        });
        app.world_mut().flush();
        let first_load = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("first load task");
        let mut first_cq = complete_picker_load(first_load, "owner:First", "First").await;
        first_cq.apply(app.world_mut());
        app.world_mut().flush();
        let first_choice = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistTargetChoice>>()
            .single(app.world())
            .expect("first choice");
        app.world_mut().trigger(Activate { entity: first_choice });
        app.world_mut().flush();
        let mut old_submit = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("old submit task");

        let second_music = MusicId::from(uuid::Uuid::from_u128(44));
        app.world_mut().trigger(OpenMusiclistTargetPicker {
            selection: None,
            music_id: second_music.clone(),
        });
        app.world_mut().flush();
        let second_load = app
            .world_mut()
            .resource_mut::<CapturedPickerTasks>()
            .0
            .pop()
            .expect("second load task");
        let mut second_cq = complete_picker_load(second_load, "owner:Second", "Second").await;
        second_cq.apply(app.world_mut());
        app.world_mut().flush();

        let run = old_submit.0.take().expect("old submit has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::AppendMusiclistEntry(reply, _) = ivk_rx.recv().await.expect("old append invoke") else {
            panic!("unexpected old submit invoke");
        };
        reply.send(Ok(())).expect("reply old append success");
        let mut old_cq = invocation
            .await
            .expect("old append does not panic")
            .expect("old append returns queue");
        old_cq.apply(app.world_mut());
        app.world_mut().flush();

        assert!(
            app.world().resource::<CapturedAppendSuccesses>().0.is_empty(),
            "a replaced picker session must not publish append success to the detail owner"
        );

        let current_generation = app
            .world()
            .resource::<MusiclistTargetPickerState>()
            .current
            .as_ref()
            .expect("replacement picker remains current")
            .generation;
        let choices = app
            .world_mut()
            .query::<&MusiclistTargetChoice>()
            .iter(app.world())
            .filter(|choice| choice.generation == current_generation)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(choices.len(), 1, "old success must not close the replacement picker");
        assert_eq!(choices[0].musiclist_id, "owner:Second");
        assert_eq!(choices[0].music_id, second_music);
    }
    #[test]
    fn music_detail_menu_opens_frozen_target_without_playing_row() {
        let mut app = detail_menu_test_app();
        let original = MusicId::new();
        let trigger = spawn_menu_button_with_remote_state(&mut app, original.clone(), true);
        let row = app.world().get::<ChildOf>(trigger).unwrap().parent();
        app.world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .unwrap()
            .0
            .music
            .title = "Original file".into();
        app.world_mut().trigger(Activate { entity: trigger });
        app.world_mut().flush();
        let action = app
            .world_mut()
            .query_filtered::<Entity, With<MusicDetailAction>>()
            .single(app.world())
            .unwrap();
        let frozen = &app.world().get::<MusicDetailAction>(action).unwrap().0;
        assert_eq!(frozen.music_id, original);
        let super::super::music_detail_dialog::DetailOrigin::Catalog(Some(playback)) = frozen.origin.clone() else {
            panic!("the detail retains its playback row");
        };
        let mut data = app
            .world_mut()
            .get_mut::<super::super::pooled_music_list::PooledMusicData>(row)
            .unwrap();
        data.0.music.id = MusicId::new();
        data.0.music.title = "Rebound file".into();
        assert!(!playback.matches(&data.0));
        app.world_mut().trigger(Activate { entity: action });
        app.world_mut().flush();
        let detail = app
            .world_mut()
            .query::<&ui_widget::design_system::DismissibleModal>()
            .single(app.world())
            .expect("one detail modal");
        assert_eq!(detail.return_focus, trigger);
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Original file")
        );
        assert!(
            !app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Rebound file")
        );
        assert_eq!(app.world().resource::<MenuInteractionCounts>().row_play, 0);
    }
}
