//! Direct children of a small, non-virtual list. The caller owns the row keys
//! and the complete order, including any headings and placeholders.
use bevy::{ecs::entity::EntityHashSet, platform::collections::HashMap, prelude::*};

/// Read only this container's rows, including changes already applied this frame.
pub fn rows<T: Component>(world: &World, parent: Entity) -> impl Iterator<Item = (Entity, &T)> {
    world
        .get::<Children>(parent)
        .into_iter()
        .flat_map(Children::iter)
        .filter_map(|row| Some((row, world.get::<T>(row)?)))
}

/// Index the previously mounted rows by their unique business identity.
/// The index lives only for this reconciliation, never across world changes.
pub fn by_key<T: Component, K: Eq + std::hash::Hash>(
    world: &World,
    parent: Entity,
    key: impl Fn(&T) -> K,
) -> HashMap<K, Entity> {
    let mut index = HashMap::with_capacity(world.get::<Children>(parent).map_or(0, |rows| rows.len()));
    index.extend(rows(world, parent).map(|(entity, row)| (key(row), entity)));
    index
}

/// Retain the given children in order. A focused row keeps focus across moves.
pub fn sync(world: &mut World, parent: Entity, order: &[Entity], fallback: Entity) -> bool {
    sync_with(world, parent, order, |world, row| {
        crate::focus::leave_subtree(world, row, fallback);
    })
}

/// Supply row-specific focus or input cleanup while the retiring row still
/// belongs to its surface. This function owns despawning and reordering.
pub fn sync_with(
    world: &mut World,
    parent: Entity,
    order: &[Entity],
    mut before_remove: impl FnMut(&mut World, Entity),
) -> bool {
    let current = world.get::<Children>(parent).map_or(&[][..], |children| &children[..]);
    if current == order {
        return false;
    }
    if !current.is_empty() {
        let kept: EntityHashSet = order.iter().copied().collect();
        let removed: Vec<_> = current.iter().copied().filter(|row| !kept.contains(row)).collect();
        for row in removed {
            before_remove(world, row);
            world.despawn(row);
        }
    }
    // Deleting a row can already leave the siblings in the right order.
    if world.get::<Children>(parent).map_or(&[][..], |children| &children[..]) != order {
        world.entity_mut(parent).replace_children(order);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::input_focus::{FocusCause, InputFocus};

    #[test]
    fn reorder_keeps_the_editor_and_removal_hands_off_its_focus() {
        let mut world = World::new();
        let list = world.spawn_empty().id();
        let a = world.spawn(ChildOf(list)).id();
        let b = world.spawn(ChildOf(list)).id();
        let editor = world.spawn(ChildOf(a)).id();
        world.init_resource::<InputFocus>();
        world.resource_mut::<InputFocus>().set(editor, FocusCause::Navigated);
        world.clear_trackers();

        assert!(!sync(&mut world, list, &[a, b], list));
        assert!(!world.entity(list).get_ref::<Children>().unwrap().is_changed());
        sync(&mut world, list, &[b, a], list);
        assert!(world.get::<Children>(list).unwrap().iter().eq([b, a]));
        assert_eq!(world.resource::<InputFocus>().get(), Some(editor));

        sync(&mut world, list, &[b], list);
        assert!(world.get_entity(editor).is_err());
        assert_eq!(world.resource::<InputFocus>().get(), Some(list));
    }
}
