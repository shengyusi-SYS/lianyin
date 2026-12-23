use super::*;

pub(crate) fn set_progress_row_display(world: &mut World, zone_id: &str, visibility: Visibility) {
    set_zone_popup_visibility::<ZonePopupProgressRow>(world, zone_id, visibility);
}

pub(super) fn set_zone_popup_visibility<C: Component>(world: &mut World, zone_id: &str, visibility: Visibility) {
    let mut q = world.query_filtered::<(Entity, &UiZoneId, Option<&Visibility>), With<C>>();
    let entities: Vec<Entity> = q
        .iter(world)
        .filter(|(_, id, current)| id.0 == zone_id && *current != Some(&visibility))
        .map(|(entity, _, _)| entity)
        .collect();
    for entity in entities {
        world.entity_mut(entity).insert(visibility);
    }
}

pub(crate) fn set_zone_popup_component_disabled<C: Component>(world: &mut World, zone_id: &str, disabled: bool) {
    let mut query = world.query_filtered::<(Entity, &UiZoneId, Has<InteractionDisabled>), With<C>>();
    let entities: Vec<Entity> = query
        .iter(world)
        .filter(|(_, id, current)| id.0 == zone_id && *current != disabled)
        .map(|(entity, _, _)| entity)
        .collect();
    for entity in entities {
        let mut entity_mut = world.entity_mut(entity);
        if disabled {
            entity_mut.insert(InteractionDisabled);
        } else {
            entity_mut.remove::<InteractionDisabled>();
        }
    }
}
