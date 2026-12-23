//! Adapt the router's published activity to the optional native Tab navigator.
//! The router owns activity; Bevy owns candidate ordering and focus navigation.
use super::PageTabScope;
use bevy::{input_focus::tab_navigation::TabNavigationDisabled, prelude::*};
use bevy_ui_router::prelude::RouteQueries;

pub(super) fn mount(world: &mut World, content: Entity) {
    world.entity_mut(content).insert(PageTabScope);
}

pub(super) fn sync(
    activity: RouteQueries,
    mut scopes: Query<(Entity, &mut TabNavigationDisabled), With<PageTabScope>>,
) {
    let activity = activity.read();
    for (entity, mut disabled) in &mut scopes {
        disabled.set_if_neq(TabNavigationDisabled(!activity.is_active(entity)));
    }
}
