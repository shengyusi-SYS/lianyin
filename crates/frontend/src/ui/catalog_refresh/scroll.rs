//! Router owns history positions. Catalogs only supply enough data/geometry
//! before releasing that intent; normal request/retry owners keep all reads.
use super::*;
use bevy::ecs::system::SystemState;
use bevy_ui_router::prelude::{
    RouteQueries, RouteScroll, RouteScrollCommandsExt, RouteScrollRestorations, RouteScrollRestorePolicy,
};

#[derive(Component)]
pub(super) struct CatalogScrollOwner(Entity);

pub(crate) fn catalog_scroll(owner: Entity) -> impl Bundle {
    (
        CatalogScrollOwner(owner),
        crate::ui::layout::ShellScrollEnd(16.0),
        RouteScroll::new("body").with_restore_policy(RouteScrollRestorePolicy::Explicit),
    )
}

pub(super) fn restore_catalog_scroll(
    slots: Query<(Entity, &CatalogScrollOwner, &RouteScroll, &ComputedNode)>,
    pages: Query<(&CatalogQueryState, &CatalogBrowse)>,
    errors: Query<&ChildOf, With<CatalogDetailError>>,
    lists: Query<(
        Entity,
        &ui_widget::PooledList,
        &ui_widget::PooledListBinding,
        &ComputedNode,
    )>,
    nodes: Query<&Node>,
    parents: Query<&ChildOf>,
    mut redraw: MessageWriter<bevy::window::RequestRedraw>,
    restores: RouteQueries,
    mut commands: Commands,
) {
    let restores = restores.read();
    for (entity, owner, marker, computed) in &slots {
        let Some(restore) = restores.pending(entity, marker.key()) else {
            continue;
        };
        let Ok((query, browse)) = pages.get(owner.0) else {
            continue;
        };
        if query.running || computed.size().y <= 0.0 || errors.iter().any(|parent| parent.parent() == owner.0) {
            continue;
        }
        // Managed extent and data readiness are separate. A late-created list
        // must reach native layout before consuming the router's one-shot intent.
        let waiting_for_extent = lists.iter().any(|(list, config, binding, geometry)| {
            let owner = match binding {
                ui_widget::PooledListBinding::SelfOwned => list,
                ui_widget::PooledListBinding::External { scroll_owner, .. } => *scroll_owner,
            };
            if owner != entity {
                return false;
            }
            let hidden = std::iter::once(list)
                .chain(parents.iter_ancestors(list))
                .any(|ancestor| nodes.get(ancestor).is_ok_and(|node| node.display == Display::None));
            !hidden && !ui_widget::list_extent_is_ready(config, binding, geometry)
        });
        if waiting_for_extent {
            continue;
        }
        let requested = restore.position();
        let reachable = ui_widget::effective_scroll_position(requested, computed).y;
        if !browse.has_more || reachable + computed.inverse_scale_factor() >= requested.y {
            commands.ready_route_scroll(restore.id());
            redraw.write(bevy::window::RequestRedraw);
        } else if !query.pending {
            // Reuse one append request at a time, including its failure/retry path.
            // A pending scope refresh gets precedence over continuing an old prefix.
            commands.trigger(AppendCatalog { entity: owner.0 });
        }
    }
}

pub(super) fn cancel_restore(world: &mut World, entity: Entity) {
    let Some(key) = world.get::<RouteScroll>(entity).map(|marker| marker.key().to_owned()) else {
        return;
    };
    let mut system = SystemState::<(RouteScrollRestorations, Commands)>::new(world);
    if let Ok((restores, mut commands)) = system.get_mut(world)
        && let Some(restore) = restores.pending(entity, &key)
    {
        commands.cancel_route_scroll(restore.id());
    }
    system.apply(world);
}
