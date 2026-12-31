//! Controlled selection controls: Bevy owns input, consumers own selection.
use bevy::{
    a11y::AccessibilityNode,
    input_focus::tab_navigation::TabIndex,
    picking::hover::Hovered,
    prelude::*,
    ui::{Checked, InteractionDisabled, LayoutConfig},
    ui_widgets::{Checkbox, RadioButton, RadioGroup, TabList},
};
use bevy_flair::prelude::*;

/// Patch an already mounted option without resending Bevy's accessibility
/// and Flair state notifications for an unchanged value.
pub fn set_checked(world: &mut World, entity: Entity, checked: bool) {
    set_marker(world, entity, Checked, checked);
}

/// Keep the control's own disabled state independent of focus and visibility.
pub fn set_disabled(world: &mut World, entity: Entity, disabled: bool) {
    set_marker(world, entity, InteractionDisabled, disabled);
}

fn set_marker<T: Component>(world: &mut World, entity: Entity, marker: T, enabled: bool) {
    let Ok(mut control) = world.get_entity_mut(entity) else {
        return;
    };
    if control.contains::<T>() == enabled {
        return;
    }
    if enabled {
        control.insert(marker);
    } else {
        control.remove::<T>();
    }
}

fn switch_root(label: String) -> (Checkbox, AccessibilityNode, TabIndex, LayoutConfig, Hovered, ClassList) {
    let mut accessibility = accesskit::Node::new(accesskit::Role::Switch);
    accessibility.set_label(label);
    (
        Checkbox,
        AccessibilityNode(accessibility),
        TabIndex(0),
        LayoutConfig { use_rounding: false },
        Hovered::default(),
        ClassList::new("ly-switch"),
    )
}

/// Bundle form for settings rows with existing business observers.
pub fn switch_control(label: String, overrides: impl Bundle) -> impl Bundle {
    (
        switch_root(label),
        Name::new("Toggle Switch"),
        Node::default(),
        overrides,
        children![(
            Node::default(),
            ClassList::new("ly-switch-track"),
            Pickable::IGNORE,
            children![(Node::default(), ClassList::new("ly-switch-thumb"), Pickable::IGNORE)],
        )],
    )
}

/// A native checkbox styled as a switch, with a Switch accessibility role.
/// Subpixel layout keeps the thumb circular and centered at fractional scales.
/// Patch `Checked` / `InteractionDisabled` from the current authority projection.
/// Emits `ValueChange<bool>`; deliberately does not self-commit business state.
pub fn switch(label: String) -> impl Scene {
    let (checkbox, accessibility, tab, layout, hover, classes) = switch_root(label);
    bsn! {
        checkbox accessibility tab layout hover classes Node::default()
        Children [
            Node::default() ClassList::new("ly-switch-track") Pickable::IGNORE
            Children [Node::default() ClassList::new("ly-switch-thumb") Pickable::IGNORE]
        ]
    }
}

/// A mutually exclusive native radio group. Its direct children are
/// `segmented_item` scenes; callers map their own value markers to `Checked`.
/// Native `ValueChange<Entity>` on the group requests selection. Patch Node and
/// classes for layout; disable both group and items when disabling the control.
pub fn segmented(label: String, items: impl SceneList) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::RadioGroup);
    accessibility.set_label(label);
    bsn! {
        RadioGroup AccessibilityNode(accessibility) TabIndex(0)
        Node::default() ClassList::new("ly-segmented")
        Children [{items}]
    }
}

/// A segment's content may include registered icons and labels. `Checked` and
/// `InteractionDisabled` belong on this root; children are presentation only.
pub fn segmented_item(label: String, content: impl SceneList) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::RadioButton);
    accessibility.set_label(label);
    bsn! {
        RadioButton AccessibilityNode(accessibility) Hovered::default()
        Node::default() ClassList::new("ly-segment")
        Children [{content}]
    }
}

/// Bevy handles focus and activation. The shared TabBar owns the selected
/// index and emits TabChanged for both scene and bundle headers.
pub fn tabs(label: String, active_index: usize, headers: impl SceneList) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::TabList);
    accessibility.set_label(label);
    let bar = crate::TabBar { active_index };
    bsn! {
        bar TabList::default()
        AccessibilityNode(accessibility) Node::default() ClassList::new("ly-tabs ly-tabs-pill")
        Children [{headers}]
    }
}

/// Direct child of a tab list. The index may be sparse.
pub fn tab(index: usize, label: String, leading: impl SceneList) -> impl Scene {
    let (button, tab, accessibility, hover) = crate::tab_bar::tab_header(index, &label);
    bsn! {
        button tab accessibility hover
        Node::default() ClassList::new("ly-tab")
        Children [{leading} -- Text(label) Pickable::IGNORE]
    }
}
