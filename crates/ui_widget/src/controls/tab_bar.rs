//! Indexed tabs for page owners, backed by Bevy TabList and the shared tab skin.

use bevy::{
    a11y::AccessibilityNode,
    app::{App, Plugin, Update},
    ecs::{
        bundle::Bundle,
        component::Component,
        entity::Entity,
        event::Event,
        hierarchy::{ChildOf, Children},
        observer::On,
        query::{Changed, Or},
        spawn::{SpawnRelated, SpawnWith},
        system::{Commands, Query},
        world::World,
    },
    picking::{Pickable, hover::Hovered},
    prelude::{Name, Text},
    ui::{Node, Overflow, OverflowAxis, Val},
    ui_widgets::{SelectedTab, Tab, TabList, ValueChange},
};
use bevy_resvg::prelude::UiSvg;

use crate::TapActivate;

#[derive(Component)]
pub struct TabBar {
    pub active_index: usize,
}

#[derive(Component)]
pub struct TabButton {
    pub index: usize,
}

#[derive(Event)]
pub struct TabChanged {
    pub tab_bar_entity: Entity,
    pub index: usize,
}

pub fn tab_bar(labels: &[&str], active: usize) -> impl Bundle + use<> {
    pill_tab_bar(labels, active, false)
}

pub fn compact_tab_bar(labels: &[&str], active: usize) -> impl Bundle + use<> {
    pill_tab_bar(labels, active, true)
}

pub fn compact_icon_tab_bar(entries: Vec<(String, Option<UiSvg>)>, active: usize) -> impl Bundle {
    indexed_tabs(entries, active, TabStyle::Pill { compact: true })
}

/// Update the labels of an existing indexed bar whose tab identities are unchanged.
/// The page owns membership, order and the selected index.
pub fn update_tab_labels(world: &mut World, bar: Entity, labels: &[String], active: usize) -> bool {
    if world.get::<TabBar>(bar).is_none() {
        return false;
    }
    let Some(children) = world.get::<Children>(bar) else {
        return false;
    };
    let mut tabs = vec![None; labels.len()];
    for button in children.iter().copied() {
        let Some(tab) = world.get::<TabButton>(button) else {
            continue;
        };
        let Some(slot) = tabs.get_mut(tab.index).filter(|slot| slot.is_none()) else {
            return false;
        };
        let Some(text) = world.get::<Children>(button).and_then(|children| {
            children
                .iter()
                .copied()
                .find(|&child| world.get::<Text>(child).is_some())
        }) else {
            return false;
        };
        *slot = Some((button, text));
    }
    if tabs.iter().any(Option::is_none) {
        return false;
    }
    for ((button, text), label) in tabs.into_iter().flatten().zip(labels) {
        if let Some(mut text) = world.get_mut::<Text>(text)
            && text.0 != *label
        {
            text.0.clone_from(label);
        }
        if let Some(mut a11y) = world.get_mut::<AccessibilityNode>(button)
            && a11y.label() != Some(label.as_str())
        {
            a11y.set_label(label.clone());
        }
    }
    if let Some(mut bar) = world.get_mut::<TabBar>(bar)
        && bar.active_index != active
    {
        bar.active_index = active;
    }
    true
}

fn pill_tab_bar(labels: &[&str], active: usize, compact: bool) -> impl Bundle + use<> {
    indexed_tabs(
        labels.iter().map(|label| ((*label).to_owned(), None)).collect(),
        active,
        TabStyle::Pill { compact },
    )
}

pub fn underline_tab_bar(tabs: Vec<(String, Option<UiSvg>)>, active: usize) -> impl Bundle {
    indexed_tabs(tabs, active, TabStyle::Underline)
}

enum TabStyle {
    Pill { compact: bool },
    Underline,
}

fn indexed_tabs(entries: Vec<(String, Option<UiSvg>)>, active: usize, style: TabStyle) -> impl Bundle {
    let (width, gap, _skin) = match style {
        TabStyle::Pill { compact: true } => (Val::Auto, Val::Px(4.0), "ly-tab ly-tab-pill"),
        TabStyle::Pill { compact: false } => (Val::Percent(100.0), Val::Px(10.0), "ly-tab ly-tab-pill"),
        TabStyle::Underline => (Val::Percent(100.0), Val::Px(16.0), "ly-tab ly-tab-line"),
    };
    (
        Name::new("TabBar"),
        crate::EnhancedScroll,
        crate::RevealFocusedChild,
        TabList::default(),
        TabBar { active_index: active },
        Node {
            width,
            min_width: Val::ZERO,
            column_gap: gap,
            overflow: Overflow {
                x: OverflowAxis::Scroll,
                y: OverflowAxis::Visible,
            },
            ..Default::default()
        },
        Children::spawn(SpawnWith(move |spawner: &mut bevy::ecs::hierarchy::ChildSpawner| {
            for (index, (label, icon)) in entries.into_iter().enumerate() {
                let mut a11y = accesskit::Node::new(accesskit::Role::Tab);
                a11y.set_label(label.clone());
                let mut tab = spawner.spawn((
                    Name::new("TabButton"),
                    TabButton { index },
                    Tab,
                    AccessibilityNode(a11y),
                    Hovered::default(),
                    Node::default(),
                ));
                #[cfg(feature = "design-system")]
                tab.insert(bevy_flair::prelude::ClassList::new(_skin));
                tab.with_children(move |content| {
                    if let Some(icon) = icon {
                        #[cfg(feature = "design-system")]
                        content.spawn(crate::design_system::button_icon(icon));
                        #[cfg(not(feature = "design-system"))]
                        content.spawn((icon, Pickable::IGNORE));
                    }
                    content.spawn((Text::new(label), Pickable::IGNORE));
                });
            }
        })),
    )
}

fn native_tab_changed(
    event: On<ValueChange<Option<Entity>>>,
    buttons: Query<(&TabButton, &ChildOf)>,
    mut bars: Query<&mut TabBar>,
    mut commands: Commands,
) {
    let Some(tab) = event.value else { return };
    let Ok((button, parent)) = buttons.get(tab) else { return };
    if parent.parent() == event.source
        && let Ok(mut bar) = bars.get_mut(event.source)
    {
        select_tab(event.source, button.index, &mut bar, &mut commands);
    }
}

// Programmatic activations still use the same numeric contract as the page owners.
fn tab_on_click(
    ev: On<TapActivate>,
    mut commands: Commands,
    tab_buttons: Query<(&TabButton, &ChildOf)>,
    mut tab_bars: Query<(Entity, &mut TabBar)>,
) {
    let Ok((tab_btn, child_of)) = tab_buttons.get(ev.entity) else {
        return;
    };
    let parent = child_of.parent();
    let Ok((tab_bar_entity, mut tab_bar)) = tab_bars.get_mut(parent) else {
        return;
    };

    select_tab(tab_bar_entity, tab_btn.index, &mut tab_bar, &mut commands);
}

fn select_tab(entity: Entity, index: usize, bar: &mut TabBar, commands: &mut Commands) {
    if bar.active_index != index {
        bar.active_index = index;
        commands.trigger(TabChanged {
            tab_bar_entity: entity,
            index,
        });
    }
}

// Numeric selection remains the page contract. Bevy owns roving focus and the
// selected state used by the shared stylesheet.
fn sync_native_selection(
    bars: Query<(Entity, &TabBar, &Children, &SelectedTab), Or<(Changed<TabBar>, Changed<Children>)>>,
    buttons: Query<&TabButton>,
    mut commands: Commands,
) {
    for (entity, bar, children, current) in &bars {
        let selected = children
            .iter()
            .copied()
            .find(|&child| buttons.get(child).is_ok_and(|button| button.index == bar.active_index));
        if current.0 != selected {
            commands.entity(entity).insert(SelectedTab(selected));
        }
    }
}

pub struct TabBarPlugin;
impl Plugin for TabBarPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(native_tab_changed)
            .add_observer(tab_on_click)
            .add_systems(Update, sync_native_selection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::App;

    #[test]
    fn tap_activate_updates_active_tab_index() {
        let mut app = App::new();
        app.add_observer(tab_on_click);

        let tab_bar_entity = app.world_mut().spawn(tab_bar(&["A", "B", "C"], 0)).id();
        let children = app
            .world()
            .entity(tab_bar_entity)
            .get::<Children>()
            .expect("tab bar should spawn children")
            .iter()
            .collect::<Vec<_>>();

        let second_tab = *children[1];

        app.world_mut().trigger(TapActivate { entity: second_tab });
        app.update();

        let tab_bar = app
            .world()
            .entity(tab_bar_entity)
            .get::<TabBar>()
            .expect("tab bar component should exist");
        assert_eq!(tab_bar.active_index, 1);
    }
}
