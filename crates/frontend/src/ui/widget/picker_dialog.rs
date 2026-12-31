use bevy::prelude::*;
use bevy_flair::prelude::ClassList;
use ui_widget::design_system as ds;

pub(super) fn overlay_skin() -> impl Bundle {
    (
        Node::default(),
        crate::ui::layout::OrdinarySkinScope,
        ClassList::new("barrier ly-standard-dialog-overlay"),
    )
}

/// Attach the shared shell when a managed picker has loaded its choices.
pub(super) fn mount(
    world: &mut World,
    overlay: Entity,
    name: &'static str,
    title: String,
    class: &'static str,
) -> Option<ds::DialogShell> {
    let ds::MountedDialog { slots, .. } = mount_panel(world, overlay, name, title.clone(), class)?;
    world.spawn((ChildOf(slots.header), Text(title), ClassList::new("ly-dialog-title")));
    Some(slots)
}

/// These overlays own their close policy even before their data arrives.
pub(super) fn mount_panel(
    world: &mut World,
    overlay: Entity,
    name: &'static str,
    title: String,
    class: &'static str,
) -> Option<ds::MountedDialog> {
    let (shell_root, shell) = ds::mount_dialog_page(world)?;
    crate::ui::popup::style_standard_page(world, shell);
    let panel = world
        .spawn((
            ChildOf(overlay),
            Name::new(name),
            ds::modal_surface(title),
            Node::default(),
            ClassList::new_with_classes(["dialog", "ly-standard-dialog", class]),
        ))
        .id();
    world.entity_mut(shell_root).insert(ChildOf(panel));
    world
        .entity_mut(overlay)
        .insert((ds::ModalParts { dialog: panel }, ds::ModalFocusScope));
    Some(ds::MountedDialog {
        root: overlay,
        panel,
        slots: shell,
    })
}
