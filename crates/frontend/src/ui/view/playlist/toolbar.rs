use super::*;
use bevy::ecs::system::SystemParam;

pub(crate) fn playlist_shuffle_pending(working_order: Option<&QueueWorkingOrderSummary>) -> bool {
    working_order.is_some_and(|summary| summary.state == WorkingOrderAuthorityState::ShufflePending)
}

pub(crate) fn playlist_sort_button_disabled(current_sort: &PlaylistCurrentSort) -> bool {
    !current_sort.write_gate.is_ready()
        || playlist_shuffle_pending(current_sort.working_order.as_ref())
        || current_sort
            .editable_authority
            .as_ref()
            .is_none_or(|authority| authority.guard.order_mode == PlaybackOrderMode::Shuffle)
}

pub(crate) fn playlist_membership_edit_disabled(current_sort: &PlaylistCurrentSort) -> bool {
    !current_sort.write_gate.is_ready() || playlist_shuffle_pending(current_sort.working_order.as_ref())
}

#[derive(SystemParam)]
pub(crate) struct PlaylistToolbarQueries<'w, 's> {
    projection: Option<Res<'w, CurrentZonePlaybackProjection>>,
    selectors: Query<'w, 's, (Entity, &'static PlaylistSelectorBtn, Has<bevy::ui::InteractionDisabled>)>,
    sorts: Query<'w, 's, &'static PlaylistCurrentSort>,
    locate: Query<
        'w,
        's,
        (
            Entity,
            &'static PlaylistLocateButton,
            Has<bevy::ui::InteractionDisabled>,
        ),
    >,
}

pub(crate) fn sync_playlist_toolbar_buttons(world: &mut World) {
    world
        .run_system_cached(sync_playlist_toolbar_buttons_system)
        .expect("toolbar projection has valid cached queries and no recursive callbacks");
}

fn queue_button_disabled(commands: &mut Commands, entity: Entity, current: bool, disabled: bool) {
    if current == disabled {
        return;
    }
    if disabled {
        commands.entity(entity).insert(bevy::ui::InteractionDisabled);
    } else {
        commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
    }
}

// Query access stays component-specific even while retained pages add archetypes.
pub(crate) fn sync_playlist_toolbar_buttons_system(toolbar: PlaylistToolbarQueries, mut commands: Commands) {
    let locate_available = toolbar.projection.as_deref().and_then(locate::playing_queue).is_some();
    for (entity, selector, current) in &toolbar.selectors {
        let disabled = toolbar
            .sorts
            .get(selector.container_id)
            .map(|sort| !sort.write_gate.is_ready())
            .unwrap_or(true);
        queue_button_disabled(&mut commands, entity, current, disabled);
    }
    for (entity, _, current) in &toolbar.locate {
        queue_button_disabled(&mut commands, entity, current, !locate_available);
    }
}
