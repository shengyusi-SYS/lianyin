//! Shared radio rows for queue insertion and playback handoff.
use bevy::{
    a11y::AccessibilityNode,
    input_focus::tab_navigation::TabIndex,
    prelude::*,
    ui::Checked,
    ui_widgets::{RadioGroup, observe, radio_self_update},
};
use bevy_flair::prelude::ClassList;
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
    let mut radio = world.spawn((
        ChildOf(group),
        ui_widget::radio(
            (AccessibilityNode(accessibility), marker),
            Spawn((Text(label), Pickable::IGNORE)),
        ),
    ));
    if checked {
        radio.insert(Checked);
    }
    radio.id()
}
