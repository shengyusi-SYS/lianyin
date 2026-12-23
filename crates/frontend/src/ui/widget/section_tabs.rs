//! Bind existing tab bars to stable sibling panels; changing tabs keeps child state.
use bevy::prelude::*;

#[derive(Component)]
pub(crate) struct SectionTabs(pub Entity);

#[derive(Component)]
pub(crate) struct SectionTabPanel {
    pub owner: Entity,
    pub index: usize,
}

/// A lazily mounted section of a shared viewport. Keys belong to the page and
/// must express its source identity, independently of tab order or display name.
#[derive(Component)]
pub(crate) struct RetainedSection<K: Send + Sync + 'static>(pub K);

pub(crate) fn find_retained_section<K: Eq + Send + Sync + 'static>(
    world: &World,
    viewport: Entity,
    key: &K,
) -> Option<Entity> {
    world.get::<Children>(viewport)?.iter().find(|entity| {
        world
            .get::<RetainedSection<K>>(*entity)
            .is_some_and(|section| &section.0 == key)
    })
}

pub(crate) fn show_retained_section<K: Eq + Send + Sync + 'static>(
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
    let panels: Vec<_> = world
        .get::<Children>(viewport)
        .into_iter()
        .flatten()
        .copied()
        .filter(|entity| world.get::<RetainedSection<K>>(*entity).is_some())
        .collect();
    ui_widget::focus::show_panel(world, &panels, active, focus);
    (active, existing.is_none())
}

pub(crate) fn prune_retained_sections<K: Send + Sync + 'static>(
    world: &mut World,
    viewport: Entity,
    keep: impl Fn(&K) -> bool,
    focus: Entity,
) {
    let removed: Vec<_> = world
        .get::<Children>(viewport)
        .into_iter()
        .flatten()
        .copied()
        .filter(|entity| {
            world
                .get::<RetainedSection<K>>(*entity)
                .is_some_and(|section| !keep(&section.0))
        })
        .collect();
    for entity in removed {
        ui_widget::focus::leave_subtree(world, entity, focus);
        world.despawn(entity);
    }
}

pub(crate) fn indexed_tab_focus(world: &World, bar: Entity, index: usize) -> Entity {
    world
        .get::<Children>(bar)
        .and_then(|children| {
            children.iter().find(|entity| {
                world
                    .get::<ui_widget::TabButton>(*entity)
                    .is_some_and(|button| button.index == index)
            })
        })
        .unwrap_or(bar)
}

pub(super) fn register(app: &mut App) {
    app.add_observer(initialize_panel)
        .add_observer(change_tab)
        .add_observer(native_tab);
}

fn initialize_panel(event: On<Add<SectionTabPanel>>, mut commands: Commands) {
    let entity = event.entity;
    commands.queue(move |world: &mut World| {
        if let Some(display) = world.get::<Node>(entity).map(|node| node.display) {
            ui_widget::focus::set_display(world, entity, display, entity);
        }
    });
}

fn change_tab(
    event: On<ui_widget::TabChanged>,
    tabs: Query<&SectionTabs>,
    panels: Query<(Entity, &SectionTabPanel)>,
    headers: Query<
        (
            Entity,
            &ChildOf,
            Option<&NativeSectionTab>,
            Option<&ui_widget::TabButton>,
        ),
        Or<(With<NativeSectionTab>, With<ui_widget::TabButton>)>,
    >,
    mut commands: Commands,
) {
    let Ok(tabs) = tabs.get(event.tab_bar_entity) else {
        return;
    };
    let destination = headers
        .iter()
        .find_map(|(entity, parent, native, legacy)| {
            (parent.parent() == event.tab_bar_entity
                && native.map(|tab| tab.0).or_else(|| legacy.map(|tab| tab.index)) == Some(event.index))
            .then_some(entity)
        })
        .unwrap_or(event.tab_bar_entity);
    let panels: Vec<_> = panels.iter().filter(|(_, panel)| panel.owner == tabs.0).collect();
    if let Some((active, _)) = panels.iter().copied().find(|(_, panel)| panel.index == event.index) {
        let panels: Vec<_> = panels.into_iter().map(|(entity, _)| entity).collect();
        commands.queue(move |world: &mut World| ui_widget::focus::show_panel(world, &panels, active, destination));
    }
}

/// Thin mapping from native TabList selection to the existing sibling panels.
#[derive(Component, Default, Clone)]
pub(crate) struct NativeSectionTab(pub usize);
fn native_tab(
    event: On<bevy::ui_widgets::ValueChange<Option<Entity>>>,
    tabs: Query<&SectionTabs, With<bevy::ui_widgets::TabList>>,
    headers: Query<(&NativeSectionTab, &ChildOf)>,
    mut commands: Commands,
) {
    if !tabs.contains(event.source) {
        return;
    }
    let Some(selected) = event.value else { return };
    let Ok((header, parent)) = headers.get(selected) else {
        return;
    };
    if parent.parent() != event.source {
        return;
    }
    commands
        .entity(event.source)
        .insert(bevy::ui_widgets::SelectedTab(Some(selected)));
    commands.trigger(ui_widget::TabChanged {
        tab_bar_entity: event.source,
        index: header.0,
    });
}
pub(crate) fn active_index(world: &mut World, owner: Entity) -> Option<usize> {
    world
        .query::<(&SectionTabs, &bevy::ui_widgets::SelectedTab)>()
        .iter(world)
        .find(|(tabs, _)| tabs.0 == owner)
        .and_then(|(_, selected)| selected.0)
        .and_then(|entity| world.get::<NativeSectionTab>(entity).map(|tab| tab.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        ecs::system::SystemState,
        input_focus::{
            FocusCause, InputFocus,
            tab_navigation::{NavAction, TabGroup, TabIndex, TabNavigation},
        },
    };

    // T2: native/legacy selection adapters -> retained sibling panels -> native Tab navigation.
    #[test]
    fn section_tabs_exclude_inactive_content_and_handoff_hidden_focus() {
        for native in [false, true] {
            let mut app = App::new();
            app.init_resource::<InputFocus>();
            register(&mut app);
            let group = app.world_mut().spawn((Node::default(), TabGroup::default())).id();
            let owner = app.world_mut().spawn(Node::default()).id();
            let bar = app
                .world_mut()
                .spawn((
                    Node::default(),
                    InheritedVisibility::VISIBLE,
                    SectionTabs(owner),
                    ChildOf(group),
                ))
                .id();
            if native {
                app.world_mut()
                    .entity_mut(bar)
                    .insert(bevy::ui_widgets::TabList::default());
            }
            let mut headers = Vec::new();
            let mut fields = Vec::new();
            for index in 0..2 {
                let header = app
                    .world_mut()
                    .spawn((Node::default(), TabIndex(0), InheritedVisibility::VISIBLE, ChildOf(bar)))
                    .id();
                if native {
                    app.world_mut().entity_mut(header).insert(NativeSectionTab(index));
                } else {
                    app.world_mut()
                        .entity_mut(header)
                        .insert(ui_widget::TabButton { index });
                }
                headers.push(header);
                let panel = app
                    .world_mut()
                    .spawn((
                        Node {
                            display: if index == 0 { Display::Flex } else { Display::None },
                            ..default()
                        },
                        SectionTabPanel { owner, index },
                        InheritedVisibility::VISIBLE,
                        ChildOf(group),
                    ))
                    .id();
                fields.push(
                    app.world_mut()
                        .spawn((
                            Node::default(),
                            TabIndex(0),
                            InheritedVisibility::VISIBLE,
                            ChildOf(panel),
                        ))
                        .id(),
                );
            }
            app.world_mut().flush();
            let mut navigation = SystemState::<TabNavigation>::new(app.world_mut());
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(fields[0], FocusCause::Navigated);
            assert_eq!(
                navigation
                    .get(app.world())
                    .unwrap()
                    .navigate(app.world().resource::<InputFocus>(), NavAction::Next),
                Ok(headers[0]),
                "initially hidden panel must not enter Tab order"
            );
            if native {
                app.world_mut().trigger(bevy::ui_widgets::ValueChange {
                    source: bar,
                    value: Some(headers[1]),
                    is_final: true,
                });
            } else {
                app.world_mut().trigger(ui_widget::TabChanged {
                    tab_bar_entity: bar,
                    index: 1,
                });
            }
            app.world_mut().flush();
            assert_eq!(app.world().resource::<InputFocus>().get(), Some(headers[1]));
            assert_eq!(
                navigation
                    .get(app.world())
                    .unwrap()
                    .navigate(app.world().resource::<InputFocus>(), NavAction::Next),
                Ok(fields[1])
            );
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(headers[0], FocusCause::Navigated);
            app.world_mut().trigger(ui_widget::TabChanged {
                tab_bar_entity: bar,
                index: 0,
            });
            app.world_mut().flush();
            assert_eq!(
                app.world().resource::<InputFocus>().get(),
                Some(headers[0]),
                "selection must not steal outside focus"
            );
        }
    }
}
