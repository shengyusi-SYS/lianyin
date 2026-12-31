//! Fixed panels and lazily mounted sections keep their children across tab changes.
use bevy::prelude::*;

/// On a tab bar, identifies the parent of its fixed panels. The bar may live
/// outside the scrolling body, e.g. in a dialog header.
#[derive(Component)]
pub struct TabPanels(pub Entity);

#[derive(Component)]
pub struct TabPanel(pub usize);

/// Fixed flex panel with matching initial layout and keyboard visibility.
pub fn tab_panel(index: usize, active: usize, node: Node) -> impl Bundle {
    (TabPanel(index), crate::focus::flex_node(node, index == active))
}

pub(super) fn change_tab(event: On<super::TabChanged>, tabs: Query<&TabPanels>, mut commands: Commands) {
    let bar = event.tab_bar_entity;
    let Ok(&TabPanels(parent)) = tabs.get(bar) else { return };
    let index = event.index;
    commands.queue(move |world: &mut World| {
        let mut active = None;
        let panels: Vec<_> = crate::retained::rows::<TabPanel>(world, parent)
            .map(|(entity, panel)| {
                if panel.0 == index {
                    active = Some(entity);
                }
                entity
            })
            .collect();
        if let Some(active) = active {
            let destination = super::tab_focus(world, bar, index);
            crate::focus::show_panel(world, &panels, active, destination);
        }
    });
}

/// A lazily mounted section of a shared viewport. Keys belong to the page and
/// must express its source identity, independently of tab order or display name.
#[derive(Component)]
pub struct RetainedSection<K: Send + Sync + 'static>(pub K);

pub fn find_retained_section<K: Eq + Send + Sync + 'static>(
    world: &World,
    viewport: Entity,
    key: &K,
) -> Option<Entity> {
    crate::retained::rows::<RetainedSection<K>>(world, viewport)
        .find_map(|(entity, section)| (&section.0 == key).then_some(entity))
}

pub fn show_retained_section<K: Eq + Send + Sync + 'static>(
    world: &mut World,
    viewport: Entity,
    key: K,
    focus: Entity,
) -> (Entity, bool) {
    let existing = find_retained_section(world, viewport, &key);
    let active = existing.unwrap_or_else(|| {
        world
            .spawn((
                ChildOf(viewport),
                RetainedSection(key),
                Node {
                    display: Display::None,
                    flex_direction: FlexDirection::Column,
                    width: Val::Percent(100.0),
                    min_width: Val::ZERO,
                    flex_shrink: 0.0,
                    ..default()
                },
            ))
            .id()
    });
    let panels: Vec<_> = crate::retained::rows::<RetainedSection<K>>(world, viewport)
        .map(|(entity, _)| entity)
        .collect();
    crate::focus::show_panel(world, &panels, active, focus);
    (active, existing.is_none())
}

pub fn prune_retained_sections<K: Send + Sync + 'static>(
    world: &mut World,
    viewport: Entity,
    keep: impl Fn(&K) -> bool,
    focus: Entity,
) {
    let removed: Vec<_> = crate::retained::rows::<RetainedSection<K>>(world, viewport)
        .filter_map(|(entity, section)| (!keep(&section.0)).then_some(entity))
        .collect();
    for entity in removed {
        crate::focus::leave_subtree(world, entity, focus);
        world.despawn(entity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TabBarPlugin, TapActivate, tab_bar, tab_button};
    use bevy::{
        ecs::system::SystemState,
        input_focus::{
            FocusCause, InputFocus,
            tab_navigation::{NavAction, TabGroup, TabIndex, TabNavigation},
        },
        ui_widgets::ValueChange,
    };

    #[test]
    fn section_tabs_exclude_inactive_content_and_handoff_hidden_focus() {
        let mut app = App::new();
        app.init_resource::<InputFocus>().add_plugins(TabBarPlugin);
        let world = app.world_mut();
        let group = world.spawn((Node::default(), TabGroup::default())).id();
        let bar = world
            .spawn((
                tab_bar(&["A", "B"], 0),
                InheritedVisibility::VISIBLE,
                TabPanels(group),
                ChildOf(group),
            ))
            .id();
        let [first, second] = [0, 1].map(|index| {
            let header = tab_button(world, bar, index).unwrap();
            world
                .entity_mut(header)
                .insert((TabIndex(0), InheritedVisibility::VISIBLE));
            header
        });
        let fields = [0, 1].map(|index| {
            let panel = world
                .spawn((
                    tab_panel(index, 0, Node::default()),
                    InheritedVisibility::VISIBLE,
                    ChildOf(group),
                ))
                .id();
            world
                .spawn((
                    Node::default(),
                    TabIndex(0),
                    InheritedVisibility::VISIBLE,
                    ChildOf(panel),
                ))
                .id()
        });
        let mut navigation = SystemState::<TabNavigation>::new(world);
        world.resource_mut::<InputFocus>().set(fields[0], FocusCause::Navigated);
        assert_eq!(
            navigation
                .get(world)
                .unwrap()
                .navigate(world.resource::<InputFocus>(), NavAction::Next),
            Ok(first),
            "initially hidden panel must not enter Tab order"
        );
        world.trigger(ValueChange {
            source: bar,
            value: Some(second),
            is_final: true,
        });
        world.flush();
        assert_eq!(world.resource::<InputFocus>().get(), Some(second));
        assert_eq!(
            navigation
                .get(world)
                .unwrap()
                .navigate(world.resource::<InputFocus>(), NavAction::Next),
            Ok(fields[1])
        );
        world.resource_mut::<InputFocus>().set(first, FocusCause::Navigated);
        world.trigger(TapActivate { entity: first });
        world.flush();
        assert_eq!(
            world.resource::<InputFocus>().get(),
            Some(first),
            "selection must not steal outside focus"
        );
    }
}
