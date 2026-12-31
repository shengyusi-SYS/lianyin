//! Indexed tabs for page owners, backed by Bevy TabList and the shared tab skin.

use bevy::{
    a11y::AccessibilityNode,
    app::{App, Plugin, Update},
    ecs::{
        bundle::Bundle,
        component::Component,
        entity::Entity,
        event::EntityEvent,
        hierarchy::{ChildOf, Children},
        observer::On,
        query::{Changed, Or},
        spawn::{SpawnRelated, SpawnWith},
        system::{Commands, Query},
        world::World,
    },
    picking::{Pickable, hover::Hovered},
    prelude::{Mut, Name, Text},
    ui::{Node, Overflow, OverflowAxis, Val},
    ui_widgets::{SelectedTab, Tab, TabList, ValueChange},
};
use bevy_resvg::prelude::UiSvg;

use crate::TapActivate;

mod panels;
pub use panels::*;

#[derive(Component, Clone)]
pub struct TabBar {
    pub active_index: usize,
}

#[derive(Component, Clone)]
pub struct TabButton {
    pub index: usize,
}

/// A change initiated by a header, targeted at its own bar.
#[derive(EntityEvent)]
pub struct TabChanged {
    #[event_target]
    pub tab_bar_entity: Entity,
    pub index: usize,
}

/// Indices stay stable even if a control omits a tab in the current mode.
pub fn tab_button(world: &World, bar: Entity, index: usize) -> Option<Entity> {
    crate::retained::rows::<TabButton>(world, bar)
        .find_map(|(entity, button)| (button.index == index).then_some(entity))
}

pub fn tab_focus(world: &World, bar: Entity, index: usize) -> Entity {
    tab_button(world, bar, index).unwrap_or(bar)
}

pub(crate) fn tab_header(index: usize, label: &str) -> (TabButton, Tab, AccessibilityNode, Hovered) {
    let mut node = accesskit::Node::new(accesskit::Role::Tab);
    node.set_label(label.to_owned());
    (TabButton { index }, Tab, AccessibilityNode(node), Hovered::default())
}

pub fn tab_bar(labels: &[&str], active: usize) -> impl Bundle + use<> {
    (
        text_tabs(labels, active, TabStyle::Pill),
        bevy_flair::prelude::ClassList::new("ly-tabs ly-tabs-pill"),
    )
}

pub fn compact_tab_bar(labels: &[&str], active: usize) -> impl Bundle + use<> {
    text_tabs(labels, active, TabStyle::Compact)
}

pub fn compact_icon_tab_bar(entries: Vec<(String, Option<UiSvg>)>, active: usize) -> impl Bundle {
    indexed_tabs(entries, active, TabStyle::Compact)
}

/// Counts and other label changes never change selection or tab identities.
pub fn update_tab_labels(world: &mut World, bar: Entity, labels: &[String]) {
    let Some(children) = world.get::<Children>(bar) else {
        return;
    };
    for position in 0..children.len() {
        let button = world.get::<Children>(bar).unwrap()[position];
        if let Some(label) = world.get::<TabButton>(button).and_then(|tab| labels.get(tab.index)) {
            set_label(world, button, label);
        }
    }
}

fn set_label(world: &mut World, button: Entity, label: &str) {
    let text = crate::retained::rows::<Text>(world, button)
        .next()
        .map(|(text, _)| text);
    if let Some(text) = text
        && let Some(mut text) = world.get_mut::<Text>(text)
        && text.0 != label
    {
        label.clone_into(&mut text.0);
    }
    if let Some(mut node) = world.get_mut::<AccessibilityNode>(button)
        && node.label() != Some(label)
    {
        node.set_label(label.to_owned());
    }
}

#[derive(Component)]
struct TabKey(String);

/// Reconcile a changing suffix after the bar's fixed tabs. Keys are unique
/// within this bar. The owner resolves the active index in the new order.
pub fn sync_compact_tab_tail<'a>(
    world: &mut World,
    bar: Entity,
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    active: usize,
) {
    let Some(mut state) = world.get_mut::<TabBar>(bar) else {
        return;
    };
    if state.active_index != active {
        state.active_index = active;
    }
    let mut order = Vec::new();
    let mut existing = std::collections::HashMap::new();
    for (button, _) in crate::retained::rows::<TabButton>(world, bar) {
        if let Some(key) = world.get::<TabKey>(button) {
            existing.insert(key.0.clone(), button);
        } else {
            order.push(button);
        }
    }
    for (key, label) in entries {
        let index = order.len();
        let button = if let Some(button) = existing.remove(key) {
            if let Some(mut tab) = world.get_mut::<TabButton>(button)
                && tab.index != index
            {
                tab.index = index;
            }
            set_label(world, button, label);
            button
        } else {
            world
                .spawn((
                    TabKey(key.to_owned()),
                    tab_item(index, label.to_owned(), None, COMPACT_SKIN),
                ))
                .id()
        };
        order.push(button);
    }
    let fallback = order.get(active).copied().unwrap_or(bar);
    crate::retained::sync(world, bar, &order, fallback);
}

fn text_tabs(labels: &[&str], active: usize, style: TabStyle) -> impl Bundle + use<> {
    indexed_tabs(
        labels.iter().map(|label| ((*label).to_owned(), None)).collect(),
        active,
        style,
    )
}

pub fn underline_tab_bar(tabs: Vec<(String, Option<UiSvg>)>, active: usize) -> impl Bundle {
    indexed_tabs(tabs, active, TabStyle::Underline)
}

enum TabStyle {
    Pill,
    Compact,
    Underline,
}

const COMPACT_SKIN: &str = "ly-tab ly-tab-pill";

fn tab_item(index: usize, label: String, icon: Option<UiSvg>, skin: &'static str) -> impl Bundle {
    (
        Name::new("TabButton"),
        tab_header(index, &label),
        Node::default(),
        bevy_flair::prelude::ClassList::new(skin),
        Children::spawn(SpawnWith(move |content: &mut bevy::ecs::hierarchy::ChildSpawner| {
            if let Some(icon) = icon {
                content.spawn(crate::design_system::button_icon(icon));
            }
            content.spawn((Text::new(label), Pickable::IGNORE));
        })),
    )
}

fn indexed_tabs(entries: Vec<(String, Option<UiSvg>)>, active: usize, style: TabStyle) -> impl Bundle {
    let (width, gap, skin) = match style {
        TabStyle::Compact => (Val::Auto, Val::Px(4.0), COMPACT_SKIN),
        TabStyle::Pill => (Val::Percent(100.0), Val::Px(4.0), "ly-tab"),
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
                spawner.spawn(tab_item(index, label, icon, skin));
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
        && let Ok(bar) = bars.get_mut(event.source)
    {
        select_tab(event.source, button.index, bar, &mut commands);
    }
}

// Programmatic activations still use the same numeric contract as the page owners.
fn tab_on_click(
    ev: On<TapActivate>,
    mut commands: Commands,
    tab_buttons: Query<(&TabButton, &ChildOf)>,
    mut tab_bars: Query<&mut TabBar>,
) {
    let Ok((button, parent)) = tab_buttons.get(ev.entity) else {
        return;
    };
    if let Ok(bar) = tab_bars.get_mut(parent.parent()) {
        select_tab(parent.parent(), button.index, bar, &mut commands);
    }
}

fn select_tab(entity: Entity, index: usize, mut bar: Mut<TabBar>, commands: &mut Commands) {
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
    mut bars: Query<(&TabBar, &Children, &mut SelectedTab), Or<(Changed<TabBar>, Changed<Children>)>>,
    buttons: Query<&TabButton>,
) {
    for (bar, children, mut current) in &mut bars {
        let selected = children
            .iter()
            .copied()
            .find(|&child| buttons.get(child).is_ok_and(|button| button.index == bar.active_index));
        if current.0 != selected {
            current.0 = selected;
        }
    }
}

pub struct TabBarPlugin;
impl Plugin for TabBarPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(native_tab_changed)
            .add_observer(tab_on_click)
            .add_observer(panels::change_tab)
            .add_systems(Update, sync_native_selection);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::prelude::App;

    #[test]
    fn refreshing_tab_counts_preserves_selection_and_updates_the_accessible_label() {
        let mut app = App::new();
        app.add_plugins(TabBarPlugin);
        let world = app.world_mut();
        let bar = world.spawn(compact_tab_bar(&["Mine", "Guests"], 0)).id();
        let guests = tab_button(world, bar, 1).unwrap();
        world.trigger(TapActivate { entity: guests });
        update_tab_labels(world, bar, &["Mine".into(), "Guests 2".into()]);
        app.update();

        let world = app.world();
        assert_eq!(world.get::<TabBar>(bar).unwrap().active_index, 1);
        assert_eq!(world.get::<SelectedTab>(bar).unwrap().0, Some(guests));
        let (_, text) = crate::retained::rows::<Text>(world, guests).next().unwrap();
        assert_eq!(text.0, "Guests 2");
        assert_eq!(
            world.get::<AccessibilityNode>(guests).unwrap().label(),
            Some(text.0.as_str())
        );
    }
}
