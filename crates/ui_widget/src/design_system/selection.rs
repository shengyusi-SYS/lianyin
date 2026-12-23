//! Controlled selection controls: Bevy owns input, consumers own selection.
use bevy::{
    a11y::AccessibilityNode,
    input_focus::tab_navigation::TabIndex,
    picking::hover::Hovered,
    prelude::*,
    ui::LayoutConfig,
    ui_widgets::{Checkbox, RadioButton, RadioGroup, Tab, TabActivation, TabList},
};
use bevy_flair::prelude::*;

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
        children![(Node::default(), ClassList::new("ly-switch-thumb"), Pickable::IGNORE)],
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
        Children [Node::default() ClassList::new("ly-switch-thumb") Pickable::IGNORE]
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

/// Native manual-activation tabs: arrows move focus; Enter/Space selects.
/// The caller owns `SelectedTab` and handles `ValueChange<Option<Entity>>` (or
/// explicitly attaches native `tablist_self_update` for local-only selection).
/// Only headers belong here; panels remain consumer-owned sibling containers.
pub fn tabs(label: String, headers: impl SceneList) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::TabList);
    accessibility.set_label(label);
    bsn! {
        TabList { activation: TabActivation::Manual }
        AccessibilityNode(accessibility) Node::default() ClassList::new("ly-tabs")
        Children [{headers}]
    }
}

/// A direct child of `tabs`. Bevy derives `Selected` and its roving `TabIndex`;
/// callers may patch `InteractionDisabled`, Node, classes and accessibility.
pub fn tab(label: String, content: impl SceneList) -> impl Scene {
    let mut accessibility = accesskit::Node::new(accesskit::Role::Tab);
    accessibility.set_label(label);
    bsn! {
        Tab AccessibilityNode(accessibility) Hovered::default()
        Node::default() ClassList::new("ly-tab")
        Children [{content}]
    }
}
