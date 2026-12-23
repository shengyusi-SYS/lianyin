//! A materialized collection still needs its managed list extent laid out.
use bevy::{prelude::*, window::RequestRedraw};
use bevy_ui_router::prelude::{RouteQueries, RouteScroll, RouteScrollCommandsExt};
use ui_widget::PooledList;

use super::UiMusiclistContainer;

pub(crate) fn ready(
    viewports: Query<(&RouteScroll, &ComputedNode), With<UiMusiclistContainer>>,
    lists: Query<(&ChildOf, &ComputedNode, &PooledList, &ui_widget::PooledListBinding)>,
    restores: RouteQueries,
    mut commands: Commands,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let restores = restores.read();
    for (parent, computed, list, binding) in &lists {
        let entity = parent.parent();
        let Ok((marker, viewport)) = viewports.get(entity) else {
            continue;
        };
        let Some(restore) = restores.pending(entity, marker.key()) else {
            continue;
        };
        if viewport.size().y > 0.0 && ui_widget::list_extent_is_ready(list, binding, computed) {
            commands.ready_route_scroll(restore.id());
            // Ready is released after Layout; the router consumes it before the
            // next Layout, including in normal reactive windows.
            redraw.write(RequestRedraw);
        }
    }
}
