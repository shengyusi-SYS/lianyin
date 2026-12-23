use super::*;

pub(crate) fn current_playlist_route_guard(
    owner: &surface::QueueSurfaceOwner,
    container_id: Entity,
    current_zone_id: Option<&str>,
    playlist_id: &str,
    root_request: Option<(Entity, u64)>,
) -> Option<PlaylistApplyGuard> {
    let mut guard = match &owner.selection {
        surface::QueueSurfaceSelection::FollowZoneBrowse => {
            let (_, request_generation) = root_request?;
            PlaylistApplyGuard::root_for_queue(
                current_zone_id.map(str::to_string),
                container_id,
                request_generation,
                playlist_id.to_string(),
            )
        }
        surface::QueueSurfaceSelection::PinnedQueue(queue) if queue == playlist_id => current_zone_id
            .map(|zone| PlaylistApplyGuard::detail(playlist_id.to_string(), Some(zone.to_string())))
            .unwrap_or_else(|| PlaylistApplyGuard::detail_fail_closed(playlist_id.to_string())),
        _ => return None,
    };
    guard.page_container_id = Some(container_id);
    guard.host_page = Some(owner.host_page);
    Some(guard)
}

pub(crate) fn capture_playlist_move_authority_guard(
    current: &PlaylistCurrentSort,
) -> Option<PlaylistMoveAuthorityGuard> {
    if current
        .working_order
        .as_ref()
        .is_some_and(|summary| summary.state != WorkingOrderAuthorityState::Ready)
    {
        return None;
    }
    current
        .editable_authority
        .as_ref()
        .map(PlaylistEditableAuthoritySnapshot::authority_guard)
        .filter(PlaylistMoveAuthorityGuard::is_ready_move_authority_binding_valid)
}

pub(crate) fn root_zone_guard_matches(
    current_zone_id: Option<&str>,
    target_zone_id: Option<&str>,
    previous_zone_id: Option<&str>,
) -> bool {
    match target_zone_id {
        None => true,
        Some(target_zone_id) if current_zone_id == Some(target_zone_id) => true,
        Some(_) if previous_zone_id == current_zone_id => true,
        Some(_) if current_zone_id.is_none() && previous_zone_id.is_none() => true,
        Some(_) => false,
    }
}

pub(crate) fn playlist_apply_guard_matches_state(
    selection: &surface::QueueSurfaceSelection,
    current_zone_id: Option<&str>,
    active_root_request_generation: Option<u64>,
    guard: &PlaylistApplyGuard,
) -> bool {
    if selection != &guard.selection {
        return false;
    }
    if guard.requires_no_current_zone && current_zone_id.is_some() {
        return false;
    }
    if matches!(guard.selection, surface::QueueSurfaceSelection::PinnedQueue(_))
        && guard.zone_id.is_some()
        && current_zone_id.is_none()
    {
        return false;
    }
    if !root_zone_guard_matches(
        current_zone_id,
        guard.zone_id.as_deref(),
        guard.previous_zone_id.as_deref(),
    ) {
        return false;
    }
    if let Some(request_generation) = guard.request_generation
        && active_root_request_generation != Some(request_generation)
    {
        return false;
    }
    true
}

pub(crate) fn active_playlist_request_generation(world: &World, guard: &PlaylistApplyGuard) -> Option<u64> {
    let container_id = guard.page_container_id?;
    world
        .get::<PlaylistPageRequest>(container_id)
        .map(|request| request.generation)
}

#[cfg(test)]
pub(crate) fn playlist_route_follows_current_zone_change(route_id: &str) -> bool {
    route_id == R_PLAYLISTS
}

pub(crate) fn playlist_authority_zone_id(cache: &PlayerStateCache) -> Option<String> {
    match cache.control_authority_snapshot.as_ref() {
        Some(snapshot) if snapshot.control_authority_revision == 0 => None,
        Some(snapshot) => snapshot.active_local_zone_id().cloned(),
        None => None,
    }
}

#[allow(dead_code)]
pub(crate) fn playlist_current_zone_change_target_zone_id(
    cache: &PlayerStateCache,
    fallback_zone_id: &str,
) -> Option<String> {
    if cache.control_authority_snapshot.is_some() {
        playlist_authority_zone_id(cache)
    } else {
        Some(fallback_zone_id.to_string())
    }
}

pub(crate) fn current_playlist_zone_id(world: &World) -> Option<String> {
    world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .and_then(|snapshot| match &snapshot.authority {
            ZoneControlAuthorityState::Active { target } => Some(target.zone_id.clone()),
            _ => None,
        })
}

pub(crate) fn playlist_apply_guard_matches(world: &World, guard: &PlaylistApplyGuard) -> bool {
    if let Some(target) = &guard.target {
        if world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.effective_current_target())
            != Some(target)
        {
            return false;
        }
    }
    let Some(container) = guard.page_container_id else {
        return false;
    };
    if !surface::is_active(world, container) {
        return false;
    }
    let Some(owner) = world.get::<surface::QueueSurfaceOwner>(container) else {
        return false;
    };
    if guard.host_page != Some(owner.host_page) {
        return false;
    }
    let current_zone_id = current_playlist_zone_id(world);
    let active_root_request_generation = active_playlist_request_generation(world, guard);
    if !playlist_apply_guard_matches_state(
        &owner.selection,
        current_zone_id.as_deref(),
        active_root_request_generation,
        guard,
    ) {
        return false;
    }
    if matches!(guard.selection, surface::QueueSurfaceSelection::FollowZoneBrowse)
        && let Some(queue_id) = guard.queue_id.as_deref()
    {
        let Some(owner) = guard.page_container_id else {
            return false;
        };
        if world
            .get::<PlaylistCurrentSort>(owner)
            .is_none_or(|current| current.playlist_id != queue_id)
            || !world
                .get::<PlaylistPageSourceContext>(owner)
                .zip(world.get_resource::<PlayerStateCache>())
                .is_some_and(|(context, cache)| playlist_page_owner_is_current(cache, context))
        {
            return false;
        }
    }
    true
}

/// Editing follows the captured page owner and the current shared capability.
pub(crate) fn playlist_queue_edit_allowed(cache: &PlayerStateCache, context: &PlaylistPageSourceContext) -> bool {
    let Some(authority) = cache.control_authority_snapshot.as_ref() else {
        return false;
    };
    if cache.effective_current_target() != Some(&context.source_target)
        || authority.control_authority_revision != context.authority_revision
    {
        return false;
    }
    if authority.local_endpoint_id == Some(context.source_target.host_endpoint_id) {
        return true;
    }
    cache.current_action_allowed(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT)
}

pub(crate) fn playlist_page_owner_is_current(cache: &PlayerStateCache, context: &PlaylistPageSourceContext) -> bool {
    cache.effective_current_target() == Some(&context.source_target)
        && cache
            .control_authority_snapshot
            .as_ref()
            .is_some_and(|authority| authority.control_authority_revision == context.authority_revision)
}
