use super::{
    AllPlaylistsMeta, PlaylistCurrentSort, PlaylistDragState, PlaylistDropdownPanel, PlaylistPageSourceContext,
    PlaylistSelectorBtn, locate,
};
use crate::{plugin::AsyncTask, ui::player_state_cache::PlayerStateCache};
use bevy::{prelude::*, ui_widgets::observe};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetZoneBrowseQueueInvoke},
    music_list::MusicListId,
};
use ui_widget::{
    ThemeTextColor,
    design_system::{ButtonKind, button_root},
    tokens,
};
#[derive(Component)]
pub(super) struct ConfirmDeletion;

#[cfg(test)]
use super::resolve_copy_to_zone_source_context;
#[cfg(test)]
fn copy_to_zone_action_available(
    page_context: Option<&super::PlaylistPageSourceContext>,
    all_playlists: Option<&AllPlaylistsMeta>,
    playlist_id: &str,
) -> bool {
    resolve_copy_to_zone_source_context(page_context).is_some()
        && page_context.is_some_and(|ctx| ctx.queue_id == playlist_id)
        && all_playlists.is_some_and(|all| {
            all.target.as_ref() == page_context.map(|context| &context.source_target)
                && all.queues.iter().any(|queue| queue.id == playlist_id)
        })
}

pub(crate) fn playlist_selector_owner_is_current(
    current: Option<&PlaylistCurrentSort>,
    page_context: Option<&super::PlaylistPageSourceContext>,
    cache: Option<&PlayerStateCache>,
    owner_playlist_id: &str,
    owner_queue_id: &str,
    owner_source_zone_id: &str,
    owner_authority_revision: u64,
) -> bool {
    current.is_some_and(|current| current.playlist_id == owner_playlist_id && current.write_gate.is_ready())
        && page_context.is_some_and(|context| {
            context.queue_id == owner_queue_id
                && context.source_target.zone_id == owner_source_zone_id
                && context.authority_revision == owner_authority_revision
        })
        && page_context
            .zip(cache)
            .is_some_and(|(context, cache)| super::route_guard::playlist_page_owner_is_current(cache, context))
}

/// Open the page-owned queue management dialog.
pub(super) fn on_selector_click(
    ev: On<ui_widget::TapActivate>,
    mut commands: Commands,
    selector_query: Query<(Entity, &PlaylistSelectorBtn, Has<ConfirmDeletion>)>,
    existing_panels: Query<Entity, With<PlaylistDropdownPanel>>,
    all_playlists: Query<&AllPlaylistsMeta>,
    drag_state: Option<Res<PlaylistDragState>>,
    page_context: Query<&super::PlaylistPageSourceContext>,
    cache: Option<Res<PlayerStateCache>>,
    sorts: Query<&PlaylistCurrentSort>,
    popup: Query<Entity, With<crate::ui::popup::PopupLayer>>,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    surfaces: super::surface::QueueSurfaces,
) {
    if drag_state.as_ref().is_some_and(|state| state.is_busy()) {
        return;
    }
    let Ok((selector_entity, selector, confirm_delete)) = selector_query.get(ev.event_target()) else {
        return;
    };
    let Some(owner) = surfaces.active_owner(selector.container_id) else {
        return;
    };
    let Ok(current) = sorts.get(selector.container_id) else {
        return;
    };
    if !current.write_gate.is_ready() {
        return;
    }
    let (Ok(page_context), Some(cache)) = (page_context.get(selector.container_id), cache.as_deref()) else {
        return;
    };
    if !super::route_guard::playlist_page_owner_is_current(cache, page_context) {
        return;
    }
    let container_id = selector.container_id;

    for panel_entity in existing_panels.iter() {
        super::management_dialog::close(&mut commands, panel_entity);
    }
    if !existing_panels.is_empty() {
        return;
    }

    let Ok(all_playlists) = all_playlists.get(container_id) else {
        return;
    };

    let Ok(popup) = popup.single() else {
        return;
    };
    super::management_dialog::open(
        &mut commands,
        popup,
        selector_entity,
        confirm_delete,
        container_id,
        owner.host_page,
        all_playlists,
        current.playlist_id.clone(),
        page_context,
        cache,
        &icons.icons,
        &i18n,
    );
}

#[derive(Component, Clone, PartialEq, Eq)]
pub(super) struct SelectionButtonBinding {
    pub meta_id: MusicListId,
    pub selector_entity: Entity,
    pub container_id: Entity,
    pub owner_playlist_id: MusicListId,
    pub owner_queue_id: MusicListId,
    pub owner_source_zone_id: String,
    pub owner_authority_revision: u64,
}

pub(super) fn selection_button(
    label: String,
    meta_id: MusicListId,
    selector_entity: Entity,
    container_id: Entity,
    owner_playlist_id: MusicListId,
    owner_queue_id: MusicListId,
    owner_source_zone_id: String,
    owner_authority_revision: u64,
) -> impl Bundle {
    let (button, hovered, tab, mut classes) = button_root(ButtonKind::Ghost);
    classes.add("ordinary-queue-management-choice");
    (
        button,
        hovered,
        tab,
        classes,
        super::management_dialog::QueueSelectButton,
        SelectionButtonBinding {
            meta_id,
            selector_entity,
            container_id,
            owner_playlist_id,
            owner_queue_id,
            owner_source_zone_id,
            owner_authority_revision,
        },
        Node {
            align_items: AlignItems::Center,
            padding: UiRect::all(Val::Px(8.0)),
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            min_width: Val::Px(0.0),
            min_height: Val::Px(44.0),
            overflow: Overflow::hidden(),
            ..default()
        },
        observe(
            move |ev: On<ui_widget::TapActivate>,
                  bindings: Query<&SelectionButtonBinding>,
                  mut commands: Commands,
                  drag_state: Option<Res<PlaylistDragState>>,
                  page_context: Query<&super::PlaylistPageSourceContext>,
                  cache: Option<Res<PlayerStateCache>>,
                  panels: Query<Entity, With<PlaylistDropdownPanel>>,
                  sorts: Query<&PlaylistCurrentSort>,
                  dialogs: Query<&super::management_dialog::Management>,
                  surfaces: super::surface::QueueSurfaces| {
                let Ok(binding) = bindings.get(ev.event_target()) else {
                    return;
                };
                let SelectionButtonBinding {
                    meta_id,
                    selector_entity: _,
                    container_id,
                    owner_playlist_id,
                    owner_queue_id,
                    owner_source_zone_id,
                    owner_authority_revision,
                } = binding.clone();
                if surfaces.active_owner(container_id).is_none()
                    || dialogs.iter().any(|dialog| dialog.blocks_selection(container_id))
                {
                    return;
                }
                if drag_state.as_ref().is_some_and(|state| state.is_busy()) {
                    return;
                }
                let Ok(current) = sorts.get(container_id) else {
                    return;
                };
                if !playlist_selector_owner_is_current(
                    Some(current),
                    page_context.get(container_id).ok(),
                    cache.as_deref(),
                    &owner_playlist_id,
                    &owner_queue_id,
                    &owner_source_zone_id,
                    owner_authority_revision,
                ) {
                    return;
                }
                for panel in &panels {
                    super::management_dialog::close(&mut commands, panel);
                }
                commands.queue(move |world: &mut World| {
                    select_queue(world, container_id, meta_id);
                });
            },
        ),
        children![(
            Text::new(label),
            (
                Node {
                    min_width: Val::Px(0.0),
                    ..default()
                },
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
            ),
            TextLayout::no_wrap(),
            ThemeTextColor(tokens::TEXT_PRIMARY),
        )],
    )
}

pub(super) fn queue_count(i18n: Option<&crate::i18n::I18n>, value: usize) -> String {
    let Some(i18n) = i18n else { return value.to_string() };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", value as i64);
    i18n.t_args("player-queue-track-count", &args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::zone_control::ZoneQueueInfo;

    #[test]
    fn copy_to_zone_action_uses_the_browsed_queue_namespace() {
        let source = crate::zone_test_support::target("source");
        let context = super::super::PlaylistPageSourceContext {
            source_target: source.clone(),
            queue_id: "queue-a".into(),
            authority_revision: 1,
        };
        let mut directory = AllPlaylistsMeta {
            target: Some(source),
            queues: vec![ZoneQueueInfo {
                id: "queue-a".into(),
                name: "Queue A".into(),
            }],
            ..Default::default()
        };
        assert!(copy_to_zone_action_available(
            Some(&context),
            Some(&directory),
            "queue-a"
        ));
        directory.target = Some(crate::zone_test_support::target("other"));
        assert!(!copy_to_zone_action_available(
            Some(&context),
            Some(&directory),
            "queue-a"
        ));
    }
}

/// Record the same browse choice for the selector and an explicit Locate.
pub(super) async fn save_browse_queue(
    ivk: crate::invoke_sender::InvokeSender,
    queue: lianyin_share::structs::zone_control::ZoneQueueRef,
    preserve: Option<Entity>,
) -> anyhow::Result<bevy::ecs::world::CommandQueue> {
    ivk.set_zone_browse_queue(SetZoneBrowseQueueInvoke {
        target: queue.target.clone(),
        queue_id: queue.queue_id.clone(),
    })
    .await?;
    let mut commands = bevy::ecs::world::CommandQueue::default();
    commands.push(move |world: &mut World| super::surface::invalidate_browse_views(world, &queue, preserve));
    Ok(commands)
}

/// Persist a manual browse choice from the management rows or Native menu.
pub(super) fn select_queue(world: &mut World, container: Entity, queue_id: MusicListId) {
    if !super::surface::is_active(world, container)
        || world
            .get::<PlaylistCurrentSort>(container)
            .is_none_or(|current| !current.write_gate.is_ready())
    {
        return;
    }
    if world
        .get_resource::<PlaylistDragState>()
        .is_some_and(PlaylistDragState::is_busy)
        || world
            .query::<&super::management_dialog::Management>()
            .iter(world)
            .any(|dialog| dialog.blocks_selection(container))
    {
        return;
    }
    let Some(source) = world.get::<PlaylistPageSourceContext>(container).cloned() else {
        return;
    };
    if world
        .get_resource::<PlayerStateCache>()
        .is_none_or(|cache| !super::route_guard::playlist_page_owner_is_current(cache, &source))
    {
        return;
    }
    super::CurrentZonePlaybackProjection::dismiss_queue_entry(world);
    let generation =
        super::next_playlist_page_request_generation(&mut world.resource_mut::<super::PlaylistPageRequestSequence>());
    world
        .entity_mut(container)
        .insert(super::PlaylistPageRequest::new(generation));
    world.entity_mut(container).remove::<locate::LocatePlayingQueue>();
    locate::clear_search(world, container);
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let mut commands = save_browse_queue(
            ivk,
            lianyin_share::structs::zone_control::ZoneQueueRef {
                target: source.source_target.clone(),
                queue_id: queue_id.clone(),
            },
            Some(container),
        )
        .await?;
        commands.push(move |world: &mut World| {
            if world
                .get::<super::PlaylistPageRequest>(container)
                .map(|request| request.generation)
                != Some(generation)
                || world.get::<PlaylistPageSourceContext>(container).is_none_or(|current| {
                    current.source_target != source.source_target
                        || current.queue_id != source.queue_id
                        || current.authority_revision != source.authority_revision
                })
                || world
                    .get_resource::<PlayerStateCache>()
                    .is_none_or(|cache| !super::route_guard::playlist_page_owner_is_current(cache, &source))
            {
                return;
            }
            // The browse mutation may finish while a retained route is hidden.
            // Settle its load state so returning reloads the accepted selection;
            // navigation and content application remain active-owner-only.
            if let Some(mut state) = world.get_mut::<super::loading::PlaylistLoadState>(container) {
                *state = super::loading::PlaylistLoadState::Stale;
            }
            super::surface::adopt_selected_queue(world, container, queue_id);
        });
        Ok(commands)
    }));
}
