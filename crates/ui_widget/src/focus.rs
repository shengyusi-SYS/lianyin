//! Local display/navigation ownership and focus handoff for retained UI subtrees.
use bevy::{
    input_focus::{FocusCause, InputFocus, tab_navigation::TabNavigationDisabled},
    prelude::*,
    window::RequestRedraw,
};

/// Whether the current native focus belongs to this root or a descendant.
pub fn contains_focus(world: &World, subtree: Entity) -> bool {
    let Some(focused) = world.get_resource::<InputFocus>().and_then(InputFocus::get) else {
        return false;
    };
    std::iter::successors(Some(focused), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .any(|entity| entity == subtree)
}

/// Hand off focus only if it belongs to the subtree being hidden or removed.
/// The caller supplies the surviving header, selected tab or containing surface.
/// A hidden/missing destination clears focus; another control's focus is preserved.
pub fn leave_subtree(world: &mut World, subtree: Entity, destination: Entity) {
    if !contains_focus(world, subtree) {
        return;
    }
    let shown = is_displayed(world, destination);
    let mut focus = world.resource_mut::<InputFocus>();
    if shown {
        focus.set(destination, FocusCause::Navigated);
    } else {
        focus.clear();
    }
}

/// Inspect the locally applied visibility, including ancestors. This also works
/// before Bevy propagates the new layout for the frame.
pub fn is_displayed(world: &World, entity: Entity) -> bool {
    world.get_entity(entity).is_ok()
        && std::iter::successors(Some(entity), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .all(|entity| {
            world
                .get::<Node>(entity)
                .is_none_or(|node| node.display != Display::None)
                && world.get::<Visibility>(entity) != Some(&Visibility::Hidden)
        })
}

fn flex_display(visible: bool) -> Display {
    if visible { Display::Flex } else { Display::None }
}

/// Initial layout and keyboard visibility for a retained group of controls.
/// A hidden layout alone does not exclude descendants from Tab navigation.
pub fn flex_node(mut node: Node, visible: bool) -> impl Bundle {
    node.display = flex_display(visible);
    (node, TabNavigationDisabled(!visible))
}

/// Update a retained flex group or control. Hiding hands focus to a surviving
/// control, showing restores keyboard navigation without taking focus.
pub fn set_flex(world: &mut World, root: Entity, visible: bool, destination: Entity) {
    set_display(world, root, flex_display(visible), destination);
}

/// Query-based counterpart for roots initialized with `flex_node` or `set_flex`.
/// Do not enqueue a world command when the group already has the requested state.
pub fn sync_flex(commands: &mut Commands, root: Entity, node: &Node, visible: bool, destination: Entity) {
    if node.display != flex_display(visible) {
        commands.queue(move |world: &mut World| set_flex(world, root, visible, destination));
    }
}

/// Set a locally owned display state and its matching sequential-navigation gate.
/// Callers own both `Node.display` and `TabNavigationDisabled` on this root.
/// Hiding also hands off focus; showing never steals it. This does not submit or
/// cancel business input, whose owner must separately end any pending gesture.
pub fn set_display(world: &mut World, root: Entity, display: Display, destination: Entity) {
    let Some(mut node) = world.get_mut::<Node>(root) else {
        return;
    };
    if node.display != display {
        node.display = display;
    }
    let hidden = display == Display::None;
    if world
        .get::<TabNavigationDisabled>(root)
        .is_some_and(|disabled| disabled.0)
        != hidden
    {
        world.entity_mut(root).insert(TabNavigationDisabled(hidden));
    }
    if hidden {
        leave_subtree(world, root, destination);
    }
}

/// Show one panel and hide its siblings. The owner provides the current panels
/// and the corresponding focus target. Retained descendants keep their identity.
pub fn show_panel(world: &mut World, panels: &[Entity], active: Entity, focus: Entity) {
    let mut changed = world
        .get::<Node>(active)
        .is_some_and(|node| node.display == Display::None);
    if changed {
        set_display(world, active, Display::Flex, focus);
    }
    for &panel in panels {
        if panel != active
            && world
                .get::<Node>(panel)
                .is_some_and(|node| node.display != Display::None)
        {
            set_display(world, panel, Display::None, focus);
            changed = true;
        }
    }
    if changed && let Some(mut redraw) = world.get_resource_mut::<Messages<RequestRedraw>>() {
        redraw.write(RequestRedraw);
    }
}
