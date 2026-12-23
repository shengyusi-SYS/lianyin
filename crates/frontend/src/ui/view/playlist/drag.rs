use super::*;

fn playlist_drag_source(entity: Entity, rows: &MusicRows) -> Entity {
    rows.slot(entity).map_or(entity, |(row, _)| row)
}

fn playlist_pointer_drag_matches(
    session: &PlaylistPointerDragSession,
    pointer: &Pointer,
    button: PointerButton,
    source: Entity,
    rows: &MusicRows,
) -> bool {
    session.pointer == pointer.id
        && session.button == button
        && session.target == pointer.target
        && session.source == playlist_drag_source(source, rows)
}

pub(crate) fn playlist_drag_route_scope(
    selection: &surface::QueueSurfaceSelection,
    playlist_id: &str,
) -> Option<PlaylistDragRouteScope> {
    match selection {
        surface::QueueSurfaceSelection::FollowZoneBrowse => Some(PlaylistDragRouteScope::RootWorkspaceQueue),
        surface::QueueSurfaceSelection::PinnedQueue(queue) if queue == playlist_id => {
            Some(PlaylistDragRouteScope::DetailRouteQueue)
        }
        _ => None,
    }
}

pub(crate) fn resolve_playlist_drop_target(
    source_index: usize,
    hover_index: usize,
    hover_entry_id: &MusicListEntryId,
    moved_entry_id: &MusicListEntryId,
    track_count: usize,
) -> Option<PlaylistMoveTarget> {
    if hover_entry_id == moved_entry_id || hover_index == source_index {
        return None;
    }
    if hover_index > source_index {
        if track_count > 0 && hover_index.saturating_add(1) >= track_count {
            Some(PlaylistMoveTarget::Tail)
        } else {
            Some(PlaylistMoveTarget::After(hover_entry_id.clone()))
        }
    } else {
        if hover_index == 0 {
            Some(PlaylistMoveTarget::Head)
        } else {
            Some(PlaylistMoveTarget::Before(hover_entry_id.clone()))
        }
    }
}

pub(crate) fn playlist_drop_indicator_top(hover_index: usize, target: &PlaylistMoveTarget, track_count: usize) -> f32 {
    match target {
        PlaylistMoveTarget::Head => 0.0,
        PlaylistMoveTarget::Tail => {
            if track_count == 0 {
                0.0
            } else {
                calculate_item_top(track_count.saturating_sub(1), MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP)
                    + MUSIC_ITEM_HEIGHT
                    + MUSIC_ITEM_GAP
            }
        }
        PlaylistMoveTarget::Before(_) => calculate_item_top(hover_index, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP),
        PlaylistMoveTarget::After(_) => {
            calculate_item_top(hover_index, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP) + MUSIC_ITEM_HEIGHT + MUSIC_ITEM_GAP
        }
    }
}

pub(crate) fn playlist_drag_row_shift_px(
    row_index: usize,
    hover_index: Option<usize>,
    target: Option<&PlaylistMoveTarget>,
) -> f32 {
    if hover_index != Some(row_index) {
        return 0.0;
    }
    match target {
        Some(PlaylistMoveTarget::Head | PlaylistMoveTarget::Before(_)) => DRAG_ROW_SHIFT_PX,
        Some(PlaylistMoveTarget::Tail | PlaylistMoveTarget::After(_)) => -DRAG_ROW_SHIFT_PX,
        None => 0.0,
    }
}

/// Continue visiting rows only while a drag is active or a shifted row is
/// still returning to rest. A settled transform must not invalidate layout.
pub(crate) fn ease_drag_row(mut transform: Mut<UiTransform>, desired: f32) -> bool {
    let current = match transform.translation.y {
        Val::Px(value) => value,
        _ => 0.0,
    };
    let distance = desired - current;
    if distance == 0.0 {
        return false;
    }
    let moving = distance.abs() > 0.2;
    transform.translation.y = Val::Px(if moving { current + distance * 0.35 } else { desired });
    moving
}

/// 计算拖拽边缘自动滚动的 delta。
/// 热区对称（顶部和底部相同），对齐 dnd-kit 默认 20% 比例。
pub(crate) fn edge_auto_scroll_delta(
    pointer_y: f32,
    viewport_top: f32,
    viewport_bottom: f32,
    hot_zone: f32,
    speed: f32,
) -> f32 {
    if hot_zone <= 0.0 || speed <= 0.0 || viewport_bottom <= viewport_top {
        return 0.0;
    }
    let top_edge = viewport_top + hot_zone;
    let bottom_edge = viewport_bottom - hot_zone;
    if pointer_y < top_edge {
        -speed * ((top_edge - pointer_y) / hot_zone).clamp(0.0, 1.0)
    } else if pointer_y > bottom_edge {
        speed * ((pointer_y - bottom_edge) / hot_zone).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub(crate) fn apply_playlist_edge_auto_scroll(
    container_id: Entity,
    pointer_local_y: f32,
    lists: &mut Query<(
        &PlaylistListOwner,
        &PooledList,
        &mut ScrollPosition,
        &ComputedNode,
        &UiGlobalTransform,
    )>,
) -> Option<()> {
    const HOT_ZONE_RATIO: f32 = 0.20;
    const HOT_ZONE_MIN: f32 = 36.0;
    const SPEED: f32 = 4.0;

    for (container, config, mut scroll_position, computed, _transform) in lists.iter_mut() {
        if container.0 != container_id {
            continue;
        }
        let scale_inv = computed.inverse_scale_factor();
        let viewport_height = computed.content_box().height() * scale_inv;
        if viewport_height <= 0. {
            return None;
        }
        let content_height = calculate_content_height(config.total_count, config.item_height, config.gap);
        let max_scroll = (content_height - viewport_height).max(0.);
        let pointer_y = pointer_local_y - computed.content_inset().min_inset.y * scale_inv;
        let effective_bottom = (content_height - scroll_position.y).clamp(0.0, viewport_height);
        let hot_zone = (effective_bottom * HOT_ZONE_RATIO).max(HOT_ZONE_MIN);
        let delta = edge_auto_scroll_delta(pointer_y, 0.0, effective_bottom, hot_zone, SPEED);
        if delta == 0.0 {
            return None;
        }
        scroll_position.y = (scroll_position.y + delta).clamp(0.0, max_scroll);
        return None;
    }

    None
}

pub(crate) fn playlist_drop_response_matches_pending(
    pending: Option<&PlaylistDropInFlight>,
    playlist_id: &str,
    container_id: Entity,
    route_scope: &PlaylistDragRouteScope,
    authority_guard: &PlaylistMoveAuthorityGuard,
) -> bool {
    pending.is_some_and(|pending| {
        pending.playlist_id == playlist_id
            && pending.container_id == container_id
            && pending.route_scope == *route_scope
            && pending.authority_guard == *authority_guard
    })
}

fn playlist_drop_response_owner_is_current(world: &World, pending: &PlaylistDropInFlight) -> bool {
    world
        .get::<PlaylistPageSourceContext>(pending.container_id)
        .is_some_and(|context| context.source_target == pending.zone_target)
        && world
            .get::<PlaylistCurrentSort>(pending.container_id)
            .is_some_and(|current| {
                current.playlist_id == pending.playlist_id && current.write_gate.owns_mutation(pending.generation)
            })
}

pub(crate) fn playlist_drag_session_matches_current_state(
    session: &PlaylistDragSession,
    selection: Option<&surface::QueueSurfaceSelection>,
    current_sort: Option<&PlaylistCurrentSort>,
) -> bool {
    let Some(current_sort) = current_sort else {
        return false;
    };
    if !current_sort.write_gate.is_ready() {
        return false;
    }
    if current_sort.playlist_id != session.playlist_id {
        return false;
    }
    if !route_guard::capture_playlist_move_authority_guard(current_sort)
        .is_some_and(|current| session.authority_guard.has_same_move_context(&current))
    {
        return false;
    }
    selection
        .and_then(|selection| playlist_drag_route_scope(selection, &session.playlist_id))
        .as_ref()
        == Some(&session.route_scope)
}

pub(crate) fn playlist_drag_session_still_valid(
    session: &PlaylistDragSession,
    surfaces: &surface::QueueSurfaces,
    sorts: &Query<&PlaylistCurrentSort>,
) -> bool {
    let Some(owner) = surfaces.active_owner(session.container_id) else {
        return false;
    };
    playlist_drag_session_matches_current_state(session, Some(&owner.selection), sorts.get(session.container_id).ok())
}

fn playlist_drag_anchor<'a>(
    rows: &'a MusicRows,
    entity: Entity,
    session: &PlaylistDragSession,
) -> Option<(&'a MusicListEntryId, usize)> {
    let (item, slot) = rows.bound(entity)?;
    let track = item.playlist_track.as_ref()?;
    (track.playlist_id == session.playlist_id).then_some((&track.entry_id, slot.data_index.unwrap_or(0)))
}

fn drag_entry_index(source: &MusicListDataSource, entry: &MusicListEntryId, hint: usize) -> Option<usize> {
    let matches = |item: &MusicListItem| {
        item.playlist_track
            .as_ref()
            .is_some_and(|track| &track.entry_id == entry)
    };
    source
        .items
        .get(hint)
        .filter(|item| matches(item))
        .map(|_| hint)
        .or_else(|| source.items.iter().position(matches))
}

/// Rows are pooled and indices can change during a gesture. Keep the gesture's
/// stable entry/anchor, deriving only its current visual positions from the page.
fn drag_positions(
    session: &PlaylistDragSession,
    source: &MusicListDataSource,
) -> Option<(usize, Option<usize>, usize)> {
    let source_index = drag_entry_index(source, &session.moved_entry_id, session.source_index)?;
    let hover_index = match session.hover_target.as_ref() {
        Some(PlaylistMoveTarget::Before(entry) | PlaylistMoveTarget::After(entry)) => {
            Some(drag_entry_index(source, entry, session.hover_index.unwrap_or(0))?)
        }
        Some(PlaylistMoveTarget::Head) => Some(0),
        Some(PlaylistMoveTarget::Tail) => Some(source.items.len().checked_sub(1)?),
        None => None,
    };
    Some((source_index, hover_index, source.items.len()))
}

fn refresh_drag_positions(session: &mut PlaylistDragSession, source: &MusicListDataSource) -> bool {
    let Some((source_index, hover_index, track_count)) = drag_positions(session, source) else {
        return false;
    };
    session.source_index = source_index;
    session.hover_index = hover_index;
    session.track_count = track_count;
    true
}

pub(crate) fn cancel_invalid_playlist_drag_session_system(
    mut drag_state: ResMut<PlaylistDragState>,
    surfaces: surface::QueueSurfaces,
    sorts: Query<&PlaylistCurrentSort>,
    sources: Query<Ref<MusicListDataSource>>,
    contexts: Query<&PlaylistPageSourceContext>,
    cache: Res<PlayerStateCache>,
    pointer_state: Option<Res<PointerState>>,
    rows: MusicRows,
) {
    let Some(input) = drag_state.session.as_ref() else {
        return;
    };
    if pointer_state.as_ref().is_some_and(|state| {
        !state.get(input.pointer, input.button).is_some_and(|button| {
            button.pressing.iter().any(|(entity, (location, _, _))| {
                playlist_drag_source(*entity, &rows) == input.source && location.target == input.target
            })
        })
    }) {
        drag_state.session = None;
        return;
    }
    let session = &input.move_state;
    if contexts.get(session.container_id).ok().is_none_or(|context| {
        context.source_target != session.zone_target
            || !route_guard::playlist_queue_edit_allowed(&cache, context)
            || cache.current_playback_guard().and_then(|guard| guard.remote) != session.remote
    }) || !playlist_drag_session_still_valid(session, &surfaces, &sorts)
    {
        drag_state.session = None;
        return;
    }
    let Ok(source) = sources.get(session.container_id) else {
        drag_state.session = None;
        return;
    };
    if !source.is_changed() {
        return;
    }
    let Some(positions) = drag_positions(session, &source) else {
        drag_state.session = None;
        return;
    };
    if positions != (session.source_index, session.hover_index, session.track_count) {
        let session = &mut drag_state
            .session
            .as_mut()
            .expect("gesture was checked above")
            .move_state;
        (session.source_index, session.hover_index, session.track_count) = positions;
    }
}

pub(crate) fn update_playlist_drag_visual_feedback_system(
    time: Res<Time>,
    drag_state: Res<PlaylistDragState>,
    mut settling: Local<bool>,
    mut indicators: Query<(&PlaylistDragIndicator, &mut Node, &mut Visibility)>,
    mut rows: Query<(&PlaylistDragVisualRow, &PooledListItem, &mut UiTransform)>,
    projections: Query<&crate::ui::widget::pooled_music_list::MusicListProjection>,
    lists: Query<(&PlaylistListOwner, &PooledList, &ComputedNode)>,
) {
    let session = drag_state.session.as_ref().map(|input| &input.move_state);
    if session.is_none() && !drag_state.is_changed() && !*settling {
        return;
    }
    *settling = false;
    let visible_hover = session.and_then(|session| {
        let index = session.hover_index?;
        match projections.get(session.container_id) {
            Ok(projection) => projection.visible_index(index),
            Err(_) => Some(index),
        }
    });

    for (row_marker, pooled_item, transform) in &mut rows {
        let row_index = pooled_item.data_index;
        let desired_y = match (session, row_index) {
            (Some(session), Some(row_index))
                if row_marker.container_id == session.container_id && row_marker.playlist_id == session.playlist_id =>
            {
                playlist_drag_row_shift_px(row_index, visible_hover, session.hover_target.as_ref())
            }
            _ => 0.0,
        };

        *settling |= ease_drag_row(transform, desired_y);
    }

    for (indicator, mut node, mut visibility) in &mut indicators {
        let target = session
            .filter(|session| {
                indicator.container_id == session.container_id && indicator.playlist_id == session.playlist_id
            })
            .and_then(|session| Some((visible_hover?, session.hover_target.as_ref()?, session.track_count)));
        let Some((hover_index, target, track_count)) = target else {
            if node.display != Display::None {
                node.display = Display::None;
            }
            if *visibility != Visibility::Hidden {
                *visibility = Visibility::Hidden;
            }
            continue;
        };

        let top =
            if let Some((_, config, computed)) = lists.iter().find(|(owner, ..)| owner.0 == indicator.container_id) {
                let index = match target {
                    PlaylistMoveTarget::Head => 0,
                    PlaylistMoveTarget::Tail => config.total_count,
                    PlaylistMoveTarget::Before(_) => hover_index,
                    PlaylistMoveTarget::After(_) => hover_index + 1,
                };
                let inset = computed.padding().min_inset.y * computed.inverse_scale_factor();
                Val::Px(inset + calculate_item_top(index, config.item_height, config.gap))
            } else {
                Val::Px(playlist_drop_indicator_top(hover_index, target, track_count))
            };
        let height = Val::Px(
            DRAG_INSERT_LINE_BASE_HEIGHT + DRAG_INSERT_LINE_PULSE_HEIGHT * ((time.elapsed_secs() * 8.0).sin().abs()),
        );
        if node.display != Display::Flex {
            node.display = Display::Flex;
        }
        if node.top != top {
            node.top = top;
        }
        if node.height != height {
            node.height = height;
        }
        if *visibility != Visibility::Inherited {
            *visibility = Visibility::Inherited;
        }
    }
}

pub(crate) fn on_playlist_drag_handle_start(
    ev: On<PointerDragStart>,
    mut commands: Commands,
    mut drag_state: ResMut<PlaylistDragState>,
    handles: Query<&PooledPlaylistDragHandle>,
    rows: MusicRows,
    parents: Query<&ChildOf>,
    sorts: Query<(Entity, &PlaylistCurrentSort)>,
    contexts: Query<&PlaylistPageSourceContext>,
    cache: Res<PlayerStateCache>,
    lists: Query<(Entity, &PlaylistListOwner)>,
    surfaces: surface::QueueSurfaces,
) {
    if drag_state.is_busy() {
        return;
    }
    let Ok(handle) = handles.get(ev.entity) else {
        return;
    };
    let (Some(playlist_id), Some(entry_id)) = (handle.playlist_id.clone(), handle.entry_id.clone()) else {
        return;
    };
    // Picking may report any descendant as the original drag source. Bind its
    // pooled row so later Over/Drop/End events can use any hit within that row.
    let Some((row_entity, _)) = rows.slot(ev.entity) else {
        return;
    };
    let mut owning_containers = parents
        .iter_ancestors::<ChildOf>(row_entity)
        .filter_map(|entity| sorts.get(entity).ok());
    let Some((container_id, current_sort)) = owning_containers.next() else {
        return;
    };
    if owning_containers.next().is_some() || current_sort.playlist_id != playlist_id {
        return;
    }
    if !current_sort.write_gate.is_ready() {
        return;
    }
    let Ok(context) = contexts.get(container_id) else {
        return;
    };
    if !route_guard::playlist_queue_edit_allowed(&cache, context) {
        return;
    }
    let zone_target = context.source_target.clone();
    let Some(authority_guard) = capture_playlist_move_authority_guard(current_sort) else {
        return;
    };
    let Some(owner) = surfaces.active_owner(container_id) else {
        return;
    };
    let Some(route_scope) = playlist_drag_route_scope(&owner.selection, &playlist_id) else {
        return;
    };

    for (viewport, owner) in &lists {
        if owner.0 == container_id {
            commands.trigger(ui_widget::StopScroll { entity: viewport });
        }
    }
    let move_state = PlaylistDragSession {
        remote: cache.current_playback_guard().and_then(|guard| guard.remote),
        zone_target,
        playlist_id,
        moved_entry_id: entry_id,
        source_index: handle.data_index,
        container_id,
        route_scope,
        authority_guard,
        hover_target: None,
        hover_index: None,
        track_count: 0,
    };
    drag_state.session = Some(PlaylistPointerDragSession {
        pointer: ev.pointer.id,
        button: ev.button,
        source: row_entity,
        target: ev.pointer.target.clone(),
        move_state,
    });
    if let Some(input) = drag_state.session.as_ref() {
        let session = &input.move_state;
        info!(
            playlist_id = %session.playlist_id,
            moved_entry_id = %session.moved_entry_id,
            source_index = session.source_index,
            route_scope = ?session.route_scope,
            "playlist drag started"
        );
    }
}

pub(crate) fn on_playlist_drag_over_row(
    ev: On<PointerDragOver>,
    mut drag_state: ResMut<PlaylistDragState>,
    rows: MusicRows,
    surfaces: surface::QueueSurfaces,
    ui_scale: Res<UiScale>,
    sorts: Query<&PlaylistCurrentSort>,
    sources: Query<&MusicListDataSource>,
    mut lists: Query<(
        &PlaylistListOwner,
        &PooledList,
        &mut ScrollPosition,
        &ComputedNode,
        &UiGlobalTransform,
    )>,
) {
    let Some(input) = drag_state.session.as_mut() else {
        return;
    };
    if !playlist_pointer_drag_matches(input, &ev.pointer, ev.button, ev.dragged, &rows) {
        return;
    }
    let session = &mut input.move_state;
    if !playlist_drag_session_still_valid(session, &surfaces, &sorts) {
        drag_state.session = None;
        return;
    }
    let Ok(source) = sources.get(session.container_id) else {
        return;
    };
    if !refresh_drag_positions(session, source) {
        drag_state.session = None;
        return;
    }
    let container_id = session.container_id;
    // Pointer positions use window logical units; list geometry uses UI logical units.
    let pointer_ui_y = ev.pointer.position.y / ui_scale.0;
    let pointer_local_y = lists
        .iter()
        .find_map(|(container, _, _, computed, transform)| {
            (container.0 == container_id).then(|| {
                let scale_inv = computed.inverse_scale_factor();
                let list_top_logical = (transform.translation.y - computed.size().y * 0.5) * scale_inv;
                pointer_ui_y - list_top_logical
            })
        })
        .unwrap_or(pointer_ui_y);
    apply_playlist_edge_auto_scroll(container_id, pointer_local_y, &mut lists);
    let Some((entry, hint)) = playlist_drag_anchor(&rows, ev.entity, session) else {
        return;
    };
    let Some(hover_index) = drag_entry_index(source, entry, hint) else {
        return;
    };
    let track_count = source.items.len();
    let next_target = resolve_playlist_drop_target(
        session.source_index,
        hover_index,
        entry,
        &session.moved_entry_id,
        track_count,
    );
    session.hover_target = next_target.clone();
    session.hover_index = next_target.as_ref().map(|_| hover_index);
    session.track_count = track_count;
}

pub(crate) fn on_playlist_drag_drop_row(
    ev: On<PointerDragDrop>,
    mut commands: Commands,
    mut drag_state: ResMut<PlaylistDragState>,
    rows: MusicRows,
    surfaces: surface::QueueSurfaces,
    sources: Query<&MusicListDataSource>,
    filters: Query<&crate::ui::widget::pooled_music_list::MusicListFilter>,
    mut sorts: ParamSet<(Query<&PlaylistCurrentSort>, Query<&mut PlaylistCurrentSort>)>,
    contexts: Query<&PlaylistPageSourceContext>,
    cache: Res<PlayerStateCache>,
) {
    let Some(input) = drag_state.session.as_ref() else {
        return;
    };
    // A stale drop must not consume the current gesture before its identity is checked.
    if !playlist_pointer_drag_matches(input, &ev.pointer, ev.button, ev.dropped, &rows) {
        return;
    }
    let Some(input) = drag_state.session.take() else {
        return;
    };
    let mut session = input.move_state;
    if contexts.get(session.container_id).ok().is_none_or(|context| {
        context.source_target != session.zone_target
            || !route_guard::playlist_queue_edit_allowed(&cache, context)
            || cache.current_playback_guard().and_then(|guard| guard.remote) != session.remote
    }) || !playlist_drag_session_still_valid(&session, &surfaces, &sorts.p0())
    {
        return;
    }
    let Ok(source) = sources.get(session.container_id) else {
        return;
    };
    if !refresh_drag_positions(&mut session, source) {
        return;
    }
    let track_count = source.items.len();
    let target = playlist_drag_anchor(&rows, ev.entity, &session)
        .and_then(|(entry, hint)| {
            if matches!(
                session.hover_target.as_ref(),
                Some(PlaylistMoveTarget::Before(anchor) | PlaylistMoveTarget::After(anchor)) if anchor == entry
            ) {
                return session.hover_target.clone();
            }
            let hover_index = drag_entry_index(source, entry, hint)?;
            if filters.contains(session.container_id) && entry != &session.moved_entry_id {
                return Some(if hover_index > session.source_index {
                    PlaylistMoveTarget::After(entry.clone())
                } else {
                    PlaylistMoveTarget::Before(entry.clone())
                });
            }
            resolve_playlist_drop_target(
                session.source_index,
                hover_index,
                entry,
                &session.moved_entry_id,
                track_count,
            )
        })
        .or_else(|| session.hover_target.clone());
    let Some(target) = target else {
        return;
    };
    session.hover_target = Some(target.clone());
    if !refresh_drag_positions(&mut session, source) {
        return;
    }

    info!(
        playlist_id = %session.playlist_id,
        moved_entry_id = %session.moved_entry_id,
        source_index = session.source_index,
        hover_index = ?session.hover_index,
        target = ?target,
        route_scope = ?session.route_scope,
        "playlist drag drop submitted"
    );

    let mut write_sorts = sorts.p1();
    let Ok(mut current) = write_sorts.get_mut(session.container_id) else {
        return;
    };
    submit_move(&mut commands, &mut drag_state, &mut current, session, target);
}

/// One mutation/gate/receipt path for pointer drops and Native menu moves.
pub(super) fn submit_move(
    commands: &mut Commands,
    drag_state: &mut PlaylistDragState,
    current: &mut PlaylistCurrentSort,
    session: PlaylistDragSession,
    target: PlaylistMoveTarget,
) {
    let zone_target = session.zone_target.clone();
    let playlist_id = session.playlist_id.clone();
    let moved_entry_id = session.moved_entry_id.clone();
    let authority_guard = session.authority_guard.clone();
    let container_id = session.container_id;
    let route_scope = session.route_scope.clone();
    let Some(generation) = current.write_gate.begin_mutation() else {
        return;
    };
    drag_state.drop_in_flight = Some(PlaylistDropInFlight {
        zone_target: zone_target.clone(),
        playlist_id: playlist_id.clone(),
        container_id,
        route_scope: route_scope.clone(),
        authority_guard: authority_guard.clone(),
        generation,
    });

    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let move_result = ivk
            .move_playlist_entry(MovePlaylistEntryInvoke {
                zone_target: zone_target.clone(),
                remote: session.remote,
                queue_id: playlist_id.clone(),
                moved_entry_id,
                target,
                authority_guard: authority_guard.clone(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let pending = world.get_resource_mut::<PlaylistDragState>().and_then(|mut state| {
                let matches_pending = playlist_drop_response_matches_pending(
                    state.drop_in_flight.as_ref(),
                    &playlist_id,
                    container_id,
                    &route_scope,
                    &authority_guard,
                );
                if matches_pending
                    && state
                        .drop_in_flight
                        .as_ref()
                        .is_some_and(|pending| pending.generation == generation && pending.zone_target == zone_target)
                {
                    state.drop_in_flight.take()
                } else {
                    None
                }
            });
            let Some(pending) = pending else {
                return;
            };
            apply_playlist_drag_response(world, pending, move_result);
        });
        Ok(cq)
    }));
}

pub(crate) fn apply_playlist_drag_response(
    world: &mut World,
    pending: PlaylistDropInFlight,
    result: anyhow::Result<lianyin_share::structs::invoke::MovePlaylistEntryReturn>,
) {
    if !playlist_drop_response_owner_is_current(world, &pending) {
        info!(playlist_id = %pending.playlist_id, "playlist drag response ignored: owner or mutation changed");
        return;
    }
    let result = result.and_then(|outcome| {
        anyhow::ensure!(
            outcome.receipt.queue.target == pending.zone_target
                && outcome.receipt.queue.queue_id == pending.playlist_id,
            "queue receipt target changed"
        );
        outcome
            .receipt
            .result
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?;
        Ok(outcome)
    });
    match &result {
        Ok(_) => info!(playlist_id = %pending.playlist_id, "playlist drag move applied"),
        Err(error) => warn!(
            playlist_id = %pending.playlist_id,
            %error,
            "playlist drag move failed"
        ),
    }
    let mut refresh = drag_refresh_request(
        pending.playlist_id,
        pending.container_id,
        pending.generation,
        result.is_ok(),
    );
    if result.as_ref().is_ok_and(|outcome| !outcome.issues.is_empty()) {
        refresh.operation_warning_key = Some("playlist-update-incomplete");
    }
    world.commands().trigger(refresh);
}

pub(crate) fn drag_refresh_request(
    playlist_id: MusicListId,
    container_id: Entity,
    generation: u64,
    success: bool,
) -> RefreshPlaylistView {
    mutation_refresh_request(
        playlist_id,
        container_id,
        generation,
        None,
        None,
        (!success).then_some("playlist-move-failed"),
    )
}

pub(crate) fn on_playlist_drag_handle_end(
    ev: On<PointerDragEnd>,
    mut drag_state: ResMut<PlaylistDragState>,
    rows: MusicRows,
) {
    if drag_state
        .session
        .as_ref()
        .is_some_and(|session| playlist_pointer_drag_matches(session, &ev.pointer, ev.button, ev.entity, &rows))
    {
        drag_state.session = None;
    }
}

pub(crate) fn on_playlist_drag_cancel(ev: On<PointerCancel>, mut drag_state: ResMut<PlaylistDragState>) {
    // Cancel is emitted on the current hover, which may be unrelated to the source.
    // Submitted moves remain owned by drop_in_flight and settle through their receipt.
    if drag_state
        .session
        .as_ref()
        .is_some_and(|session| session.pointer == ev.pointer.id && session.target == ev.pointer.target)
    {
        drag_state.session = None;
    }
}
