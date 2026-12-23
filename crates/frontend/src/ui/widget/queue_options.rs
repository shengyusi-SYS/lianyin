//! Shared radio rows for queue insertion and playback handoff.
use bevy::{
    a11y::AccessibilityNode,
    input_focus::tab_navigation::TabIndex,
    picking::hover::Hovered,
    prelude::*,
    ui::Checked,
    ui_widgets::{RadioButton, RadioGroup, observe, radio_self_update},
};
use bevy_flair::prelude::ClassList;
pub(super) fn choice_classes(selected: bool) -> ClassList {
    ClassList::new(if selected {
        "button ghost ordinary-queue-target-choice is-selected"
    } else {
        "button ghost ordinary-queue-target-choice"
    })
}

pub(super) fn choice_accessibility(label: String, selected: bool) -> AccessibilityNode {
    let mut node = accesskit::Node::new(accesskit::Role::Button);
    node.set_label(label);
    node.set_toggled(if selected {
        accesskit::Toggled::True
    } else {
        accesskit::Toggled::False
    });
    AccessibilityNode(node)
}

pub(super) fn group(world: &mut World, header: Entity, name: &'static str, caption: String) -> Entity {
    let mut accessibility = accesskit::Node::new(accesskit::Role::RadioGroup);
    accessibility.set_label(caption.clone());
    let group = world
        .spawn((
            ChildOf(header),
            Name::new(name),
            RadioGroup,
            observe(radio_self_update),
            AccessibilityNode(accessibility),
            TabIndex(0),
            Node::default(),
            ClassList::new("ordinary-queue-insert-position"),
        ))
        .id();
    world.spawn((
        ChildOf(group),
        Text(caption),
        ClassList::new("ordinary-queue-position-caption"),
        Pickable::IGNORE,
    ));
    group
}
pub(super) fn option(world: &mut World, group: Entity, label: String, checked: bool, marker: impl Component) -> Entity {
    let mut accessibility = accesskit::Node::new(accesskit::Role::RadioButton);
    accessibility.set_label(label.clone());
    let radio = world
        .spawn((
            ChildOf(group),
            RadioButton,
            AccessibilityNode(accessibility),
            Hovered::default(),
            TabIndex(0),
            Node::default(),
            ClassList::new("ordinary-queue-position-radio"),
            marker,
        ))
        .id();
    if checked {
        world.entity_mut(radio).insert(Checked);
    }
    let outline = world
        .spawn((
            ChildOf(radio),
            Node::default(),
            ClassList::new("ordinary-queue-position-outline"),
            Pickable::IGNORE,
        ))
        .id();
    world.spawn((
        ChildOf(outline),
        Node::default(),
        ClassList::new("ordinary-queue-position-dot"),
        Pickable::IGNORE,
    ));
    world.spawn((
        ChildOf(radio),
        Text(label),
        ClassList::new("ordinary-queue-position-label"),
        Pickable::IGNORE,
    ));

    radio
}
