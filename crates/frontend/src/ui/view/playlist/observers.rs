use super::*;

pub(super) fn on_refresh_playlist_view(
    ev: On<RefreshPlaylistView>,
    mut commands: Commands,
    cache: Res<PlayerStateCache>,
    surfaces: surface::QueueSurfaces,
    mut root_request_sequence: ResMut<PlaylistPageRequestSequence>,
    page_requests: Query<&PlaylistPageRequest>,
    mut sort_query: Query<&mut PlaylistCurrentSort>,
    contexts: Query<&PlaylistPageSourceContext>,
    windows: Query<(), With<QueueWindowState>>,
) {
    let playlist_id = ev.playlist_id.clone();
    let container_id = ev.container_id;
    let route_accepts_queue = surfaces.active_owner(container_id).is_some_and(|owner| {
        owner.accepts_queue(&playlist_id)
            && sort_query
                .get(container_id)
                .is_ok_and(|current| current.playlist_id == playlist_id)
            && contexts
                .get(container_id)
                .is_ok_and(|context| route_guard::playlist_page_owner_is_current(&cache, context))
    });
    if !route_accepts_queue || ev.refresh_workspace {
        let request = ev.event().clone();
        commands.queue(move |world: &mut World| {
            let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(request.container_id) else {
                return;
            };
            if current.playlist_id != request.playlist_id
                || current
                    .write_gate
                    .begin_refresh(request.mutation_generation, request.operation_warning_key)
                    .is_none()
            {
                return;
            }
            drop(current);
            defer_playlist_refresh(
                world,
                request.container_id,
                request.mutation_generation,
                request.sort_field.zip(request.sort_order),
                None,
            );
        });
        return;
    }

    let sort_field = ev.sort_field;
    let sort_order = ev.sort_order;
    let Ok(mut current) = sort_query.get_mut(container_id) else {
        return;
    };
    if current.playlist_id != playlist_id {
        return;
    }
    let Some(refresh_generation) = current
        .write_gate
        .begin_refresh(ev.mutation_generation, ev.operation_warning_key)
    else {
        return;
    };
    drop(current);
    commands.queue(move |world: &mut World| {
        if let Some(mut state) = world.get_mut::<loading::PlaylistLoadState>(container_id)
            && *state == loading::PlaylistLoadState::Loading
        {
            *state = loading::PlaylistLoadState::Stale;
        }
    });

    // Pages loaded from a shared window refresh that same versioned snapshot,
    // whether hosted here or remotely. This also refreshes subsequent edit guards.
    if windows.contains(container_id) {
        commands.queue(move |world: &mut World| {
            defer_playlist_refresh(
                world,
                container_id,
                refresh_generation,
                sort_field.zip(sort_order),
                None,
            )
        });
        return;
    }

    let Some(owner) = surfaces.active_owner(container_id) else {
        return;
    };
    let root_request = matches!(owner.selection, surface::QueueSurfaceSelection::FollowZoneBrowse).then(|| {
        let request_generation = next_playlist_page_request_generation(&mut root_request_sequence);
        commands
            .entity(container_id)
            .insert(PlaylistPageRequest::new(request_generation));
        (container_id, request_generation)
    });
    let current_zone_id = playlist_authority_zone_id(&cache);
    let Some(mut apply_guard) = current_playlist_route_guard(
        owner,
        container_id,
        current_zone_id.as_deref(),
        &playlist_id,
        root_request,
    ) else {
        if let Ok(mut current) = sort_query.get_mut(container_id) {
            current.write_gate.block_refresh(refresh_generation);
        }
        return;
    };
    if apply_guard.request_generation.is_none() {
        apply_guard.request_generation = page_requests
            .get(container_id)
            .ok()
            .map(|generation| generation.generation);
    }

    commands.trigger(AsyncTask::spawn(async move |ivk| {
        refresh_playlist_track_order(
            ivk,
            playlist_id,
            container_id,
            apply_guard,
            sort_field,
            sort_order,
            refresh_generation,
        )
        .await
    }));
}

pub(crate) fn clear_playlist_root_container_metadata(world: &mut World, container_id: Entity) {
    let Ok(mut container) = world.get_entity_mut(container_id) else {
        return;
    };
    container.remove::<(
        PlaylistCurrentSort,
        PlaylistPageUi,
        MusicListDataSource,
        PlaylistPageSourceContext,
        QueueWindowState,
        AllPlaylistsMeta,
        loading::RetainedRefresh,
    )>();
    drop(container);
    super::native::clear_binding(world, container_id);
}

pub(crate) fn clear_playlist_root_fail_closed_state(world: &mut World, container_id: Entity) {
    clear_playlist_root_container_metadata(world, container_id);
}

pub(super) fn replace_playlists_root_with_empty_state(
    world: &mut World,
    container_id: Entity,
    _root_resolved_view: ResolvedPlaylistTrackOrderView,
) {
    clear_playlist_root_fail_closed_state(world, container_id);
    if world.get::<super::native::NativeQueue>(container_id).is_some() {
        world.entity_mut(container_id).insert(MusicListDataSource::default());
        loading::mark_ready(world, container_id);
        return;
    }
    let content = super::native::page_body(world, container_id);
    world.entity_mut(content).despawn_children();
    let i18n = world.resource::<crate::i18n::I18n>();
    let empty_body = (
        Name::new("playlist_empty"),
        crate::ui::layout::ShellScrollStart,
        crate::ui::layout::ShellScrollEnd(16.),
        bevy::ui::Node {
            flex_direction: bevy::ui::FlexDirection::Column,
            align_items: bevy::ui::AlignItems::Center,
            justify_content: bevy::ui::JustifyContent::Center,
            flex_grow: 1.0,
            row_gap: bevy::ui::Val::Px(16.0),
            column_gap: bevy::ui::Val::Px(16.0),
            padding: bevy::ui::UiRect::horizontal(bevy::ui::Val::Px(20.0)),
            min_height: bevy::ui::Val::Px(0.0),
            ..Default::default()
        },
        children![(
            Text::new(i18n.t("playlist-empty-hint")),
            bevy::text::TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..Default::default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    );

    world.spawn((empty_body, ChildOf(content)));
    loading::mark_ready(world, container_id);
}

pub(crate) fn fail_closed_playlists_root_bootstrap_queue(
    container_id: Entity,
    authority_identity: PlaylistAuthorityIdentity,
    apply_guard: PlaylistApplyGuard,
) -> CommandQueue {
    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        if !playlist_apply_guard_matches(world, &apply_guard) {
            info!(
                event = "playlist_root_apply_skipped",
                reason = "page_guard_rejected",
                target_zone = ?apply_guard.zone_id,
                request_generation = ?apply_guard.request_generation,
                empty_state = true,
                "late fail-closed playlist root bootstrap was rejected"
            );
            return;
        }
        if !world
            .get::<PlaylistAuthorityIdentity>(container_id)
            .is_none_or(|bound| bound == &authority_identity)
        {
            info!(
                event = "playlist_root_apply_skipped",
                reason = "authority_identity_rejected",
                target_zone = ?apply_guard.zone_id,
                request_generation = ?apply_guard.request_generation,
                empty_state = true,
                "late fail-closed playlist root bootstrap authority identity was rejected"
            );
            return;
        }
        if let Ok(mut entity) = world.get_entity_mut(container_id) {
            entity.insert(authority_identity.clone());
        }
        replace_playlists_root_with_empty_state(world, container_id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder);
    });
    cq
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlaylistTrackLocalUpdate {
    pub(super) removed_index: usize,
    pub(super) total_count: usize,
}

pub(crate) fn remove_playlist_track_from_data_source(
    data_source: &mut MusicListDataSource,
    playlist_id: &str,
    entry_id: &MusicListEntryId,
) -> Option<PlaylistTrackLocalUpdate> {
    let removed_index = data_source.items.iter().position(|item| {
        item.playlist_track
            .as_ref()
            .is_some_and(|track| track.playlist_id == playlist_id && &track.entry_id == entry_id)
    })?;

    data_source.items.remove(removed_index);
    data_source.total_count = data_source.items.len();

    Some(PlaylistTrackLocalUpdate {
        removed_index,
        total_count: data_source.items.len(),
    })
}

/// 精确刷新播放列表曲目顺序（不重建 UI 树）
///
/// async 部分：获取最新 tracks、player state、current zone
/// CQ 部分：原子更新 MusicListDataSource、PlaylistCurrentSort、PooledList、
///          content_height、ScrollPosition、NeedRebind、PlayerStateCache
pub(super) async fn refresh_playlist_track_order(
    ivk: InvokeSender,
    playlist_id: MusicListId,
    container_id: Entity,
    apply_guard: PlaylistApplyGuard,
    sort_field: Option<SortField>,
    sort_order: Option<SortOrder>,
    refresh_generation: u64,
) -> Result<CommandQueue> {
    let tracks_result = match ivk
        .get_playlist_tracks(GetPlaylistTracksInvoke {
            playlist_id: playlist_id.clone(),
            offset: 0,
            limit: u32::MAX,
            view: None, // 保持当前 view，后端自动沿用
        })
        .await
    {
        Ok(result) => result,
        Err(error) => {
            error!(%error, "refresh playlist tracks failed");
            return Ok(playlist_refresh_failure_queue(
                container_id,
                apply_guard,
                refresh_generation,
            ));
        }
    };

    let player_state = if let Some(zone_id) = apply_guard.zone_id.clone() {
        match ivk.get_player_state(GetPlayerStateInvoke { zone_id }).await {
            Ok(state) => Some(state),
            Err(error) => {
                error!(%error, "refresh playlist player state failed");
                return Ok(playlist_refresh_failure_queue(
                    container_id,
                    apply_guard,
                    refresh_generation,
                ));
            }
        }
    } else {
        None
    };

    let new_items = tracks_result.items;
    let remembered_entry = tracks_result.queue_playback_state.as_ref().and_then(|memory| {
        [memory.current_entry_id.as_ref(), memory.last_entry_id.as_ref()]
            .into_iter()
            .flatten()
            .find(|entry| new_items.iter().any(|item| &item.entry_id == *entry))
            .cloned()
    });
    let new_total_count = tracks_result.total as usize;
    let resolved_view = tracks_result.resolved_view;
    let working_order = tracks_result.working_order.clone();
    let editable_authority = tracks_result.editable_authority.clone();

    // 判断是否为当前 queue
    let is_current_queue = player_state
        .as_ref()
        .is_some_and(|ps| ps.music_list_id.as_deref() == Some(playlist_id.as_str()));

    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        if !playlist_refresh_result_is_current(world, container_id, refresh_generation, &apply_guard) {
            return;
        }
        let foreground = surface::is_active(world, container_id);
        if !foreground || !playlist_apply_guard_matches(world, &apply_guard) {
            defer_playlist_refresh(
                world,
                container_id,
                refresh_generation,
                sort_field.zip(sort_order),
                None,
            );
            return;
        }

        if world.get::<MusicListDataSource>(container_id).is_none() {
            if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id) {
                current.write_gate.block_refresh(refresh_generation);
            }
            sync_playlist_toolbar_buttons(world);
            world.commands().trigger(warning_event("playlist-refresh-failed"));
            return;
        }

        // 1. 更新 PlayerStateCache（仅在 playlist 是当前 queue 且 apply guard 仍绑定 authority zone 时）
        if is_current_queue {
            if let Some(ref player_state) = player_state {
                if let Some(mut cache) = world.get_resource_mut::<PlayerStateCache>() {
                    cache.apply_player_state_change(player_state);
                }
                refresh_current_zone_projection_resource(world);
            }
        }

        // 2. 更新 MusicListDataSource（原地修改 owner 的数据字段）
        let Some(mut data_source) = world.get_mut::<MusicListDataSource>(container_id) else {
            return;
        };
        data_source.items = new_items
            .into_iter()
            .map(|entry| MusicListItem::from_playlist_track(&playlist_id, entry))
            .collect();
        data_source.total_count = new_total_count;
        data_source.remembered_entry = remembered_entry;

        // 3a. 先捕获 PlaylistPageSourceContext（必须在 working_order 被 move 之前）
        if let Some(zone_id) = apply_guard.zone_id.clone() {
            let authority_revision = world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.control_authority_snapshot.as_ref())
                .map(|s| s.control_authority_revision)
                .unwrap_or(0);
            let _epoch = working_order.as_ref().and_then(|wo| wo.current_epoch).unwrap_or(0);
            let source_target = ZoneTarget {
                zone_id,
                host_endpoint_id: world
                    .resource::<PlayerStateCache>()
                    .control_authority_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.local_endpoint_id)
                    .expect("local mutation refresh validated authority"),
            };
            world.entity_mut(container_id).insert(PlaylistPageSourceContext {
                source_target,
                queue_id: playlist_id.to_string(),
                authority_revision,
            });
        }

        // 3b. 更新 PlaylistCurrentSort
        let mut sort_q = world.query::<&mut PlaylistCurrentSort>();
        if let Ok(mut current) = sort_q.get_mut(world, container_id) {
            if let (Some(sf), Some(so)) = (sort_field, sort_order) {
                current.sort_field = sf;
                current.sort_order = so;
            }
            current.resolved_view = resolved_view;
            current.working_order = working_order;
            current.editable_authority = editable_authority;
        }

        refresh_playlist_list_contents(world, container_id, &playlist_id, new_total_count);
        finish_playlist_refresh(world, container_id, refresh_generation);
        loading::mark_ready(world, container_id);
        loading::invalidate_queue_views(world, &playlist_id, Some(container_id));
    });

    Ok(cq)
}

/// Refresh the existing viewport and pooled bindings after its owner's data changes.
pub(super) fn refresh_playlist_list_contents(
    world: &mut World,
    container_id: Entity,
    playlist_id: &str,
    new_total_count: usize,
) {
    // 4. 更新 PooledList.total_count + ScrollPosition clamp

    let scroll_scope = world
        .query::<(Entity, &PlaylistListOwner, &RouteScroll)>()
        .iter(world)
        .find(|(_, owner, _)| owner.0 == container_id)
        .map(|(entity, _, marker)| (entity, marker.key().to_owned()));
    let restoring = scroll_scope.is_some_and(|(entity, key)| {
        let mut system = bevy::ecs::system::SystemState::<RouteScrollRestorations>::new(world);
        system
            .get(world)
            .ok()
            .and_then(|restores| restores.pending(entity, &key))
            .is_some()
    });

    let list_entity = {
        let mut list_q = world.query::<(
            Entity,
            &UiPlaylistContainer,
            &PlaylistListOwner,
            &mut PooledList,
            &mut ScrollPosition,
            Option<&ComputedNode>,
        )>();
        list_q
            .iter_mut(world)
            .find(|(_, container, owner, _, _, _)| owner.0 == container_id && container.playlist_id == playlist_id)
            .map(|(entity, _, _, mut pooled_list, mut scroll_position, computed)| {
                pooled_list.total_count = new_total_count;
                if let Some(computed) = computed.filter(|_| !restoring) {
                    let content_height =
                        calculate_content_height(new_total_count, pooled_list.item_height, pooled_list.gap);
                    let viewport_height = computed.size().y * computed.inverse_scale_factor();
                    let max_scroll = (content_height - viewport_height).max(0.0);
                    scroll_position.y = scroll_position.y.min(max_scroll);
                }
                entity
            })
    };

    if let Some(list_entity) = list_entity {
        world.entity_mut(list_entity).insert(ui_widget::PooledListInvalidated);
    }
}

pub(super) fn playlist_refresh_generation_is_current(
    world: &World,
    container_id: Entity,
    refresh_generation: u64,
) -> bool {
    world
        .get::<PlaylistCurrentSort>(container_id)
        .is_some_and(|current| current.write_gate.accepts_refresh(refresh_generation))
}

fn playlist_refresh_result_is_current(
    world: &World,
    owner: Entity,
    generation: u64,
    guard: &PlaylistApplyGuard,
) -> bool {
    playlist_refresh_generation_is_current(world, owner, generation)
        && guard
            .request_generation
            .is_none_or(|request| route_guard::active_playlist_request_generation(world, guard) == Some(request))
        && guard.queue_id.as_deref().is_none_or(|queue| {
            world
                .get::<PlaylistCurrentSort>(owner)
                .is_some_and(|current| current.playlist_id == queue)
        })
}

pub(super) fn finish_playlist_refresh(world: &mut World, container_id: Entity, refresh_generation: u64) -> bool {
    let Some(operation_warning) = world
        .get_mut::<PlaylistCurrentSort>(container_id)
        .and_then(|mut current| current.write_gate.finish_refresh(refresh_generation))
    else {
        return false;
    };
    if let Some(key) = operation_warning {
        world.commands().trigger(warning_event(key));
    }
    sync_playlist_toolbar_buttons(world);
    true
}

pub(super) fn defer_playlist_refresh(
    world: &mut World,
    owner: Entity,
    generation: u64,
    display_sort: Option<(SortField, SortOrder)>,
    failure_warning: Option<&'static str>,
) {
    let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(owner) else {
        return;
    };
    let Some(warning) = current.write_gate.defer_refresh(generation) else {
        return;
    };
    if let Some((field, order)) = display_sort {
        current.sort_field = field;
        current.sort_order = order;
    }
    let queue_id = current.playlist_id.clone();
    drop(current);
    loading::invalidate_queue_views(world, &queue_id, None);
    if let Some(key) = warning.or(failure_warning) {
        world.commands().trigger(warning_event(key));
    }
    sync_playlist_toolbar_buttons(world);
}

pub(super) fn playlist_refresh_failure_queue(
    container_id: Entity,
    apply_guard: PlaylistApplyGuard,
    refresh_generation: u64,
) -> CommandQueue {
    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        if !playlist_refresh_result_is_current(world, container_id, refresh_generation, &apply_guard) {
            return;
        }
        let foreground = surface::is_active(world, container_id);
        if !foreground || !playlist_apply_guard_matches(world, &apply_guard) {
            defer_playlist_refresh(
                world,
                container_id,
                refresh_generation,
                None,
                Some("playlist-refresh-failed"),
            );
            return;
        }
        if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id)
            && current.write_gate.block_refresh(refresh_generation)
        {
            if let Some(mut state) = world.get_mut::<loading::PlaylistLoadState>(container_id) {
                *state = loading::PlaylistLoadState::Failed;
            }
            world.commands().trigger(warning_event("playlist-refresh-failed"));
            sync_playlist_toolbar_buttons(world);
        }
    });
    cq
}

pub(super) fn on_playlist_track_removed_locally(
    ev: On<PlaylistTrackRemovedLocally>,
    mut commands: Commands,
    mut sources: Query<(Entity, &mut MusicListDataSource, Option<&PlaylistPageSourceContext>)>,
    children_query: Query<&Children>,
    mut playlist_lists: Query<(
        Entity,
        &UiPlaylistContainer,
        &PlaylistListOwner,
        &mut PooledList,
        &mut ScrollPosition,
        Option<&ComputedNode>,
    )>,
    mut pooled_items: Query<&mut PooledListItem>,
    mut inner_contents: Query<(Entity, &PlaylistListInnerContent, &mut Node)>,
) {
    let playlist_id = ev.queue.queue_id.clone();
    let entry_id = ev.entry_id.clone();

    let updates: std::collections::HashMap<_, _> = sources
        .iter_mut()
        .filter_map(|(owner, mut source, context)| {
            let same_queue = source
                .zone_queue
                .as_ref()
                .map(|queue| queue == &ev.queue)
                .unwrap_or_else(|| {
                    context.is_some_and(|context| {
                        context.source_target == ev.queue.target && context.queue_id == ev.queue.queue_id
                    })
                });
            if !same_queue {
                return None;
            }
            remove_playlist_track_from_data_source(&mut source, &playlist_id, &entry_id).map(|update| (owner, update))
        })
        .collect();
    let mut content_heights = std::collections::HashMap::new();

    for (list_entity, container, owner, mut pooled_list, mut scroll_position, computed) in &mut playlist_lists {
        if container.playlist_id != playlist_id {
            continue;
        }
        let owner = owner.0;
        let Some(update) = updates.get(&owner) else { continue };

        pooled_list.total_count = update.total_count;
        let content_height = calculate_content_height(update.total_count, pooled_list.item_height, pooled_list.gap);
        content_heights.insert(owner, content_height);
        if let Some(computed) = computed {
            let viewport_height = computed.size().y * computed.inverse_scale_factor();
            let max_scroll = (content_height - viewport_height).max(0.0);
            scroll_position.y = scroll_position.y.min(max_scroll);
        }

        let item_entities = children_query
            .iter_descendants(list_entity)
            .filter(|entity| pooled_items.contains(*entity))
            .collect::<Vec<_>>();

        for item_entity in item_entities {
            let Ok(mut pooled_item) = pooled_items.get_mut(item_entity) else {
                continue;
            };
            match pooled_item.data_index {
                Some(index) if index < update.total_count && index >= update.removed_index => {
                    commands.entity(item_entity).insert(NeedRebind { target_index: index });
                }
                Some(index) if index < update.removed_index => {}
                _ => {
                    pooled_item.data_index = None;
                    commands.entity(item_entity).insert(Visibility::Hidden);
                }
            }
        }
    }

    for (_, marker, mut node) in &mut inner_contents {
        if marker.playlist_id != playlist_id {
            continue;
        }

        let owner = marker.container_id;
        let Some(update) = updates.get(&owner) else { continue };
        let content_height = content_heights
            .get(&owner)
            .copied()
            .unwrap_or_else(|| calculate_content_height(update.total_count, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP));
        node.height = Val::Px(content_height);
        node.min_height = Val::Px(content_height);
    }
}
