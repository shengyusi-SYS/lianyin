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
    let shell_root = match world.spawn_scene(ds::dialog_shell((), (), ())) {
        Ok(entity) => entity.id(),
        Err(error) => {
            tracing::error!(?error, name, "could not mount target picker");
            return None;
        }
    };
    let shell = world
        .get::<ds::DialogShell>(shell_root)
        .expect("target picker shell")
        .clone();
    let mut classes = ClassList::new("dialog ly-standard-dialog");
    classes.add(class);
    let panel = world
        .spawn((
            ChildOf(overlay),
            Name::new(name),
            ds::modal_surface(title.clone()),
            Node::default(),
            classes,
        ))
        .id();
    world.entity_mut(shell_root).insert(ChildOf(panel));
    world
        .entity_mut(overlay)
        .insert((ds::ModalParts { dialog: panel }, ds::ModalFocusScope));
    world
        .entity_mut(shell.header)
        .insert(ClassList::new("ly-dialog-header ly-standard-dialog-header"));
    world.spawn((ChildOf(shell.header), Text(title), ClassList::new("ly-dialog-title")));
    world
        .entity_mut(shell.body)
        .insert(ClassList::new("ly-dialog-body ly-standard-dialog-body"));
    world
        .entity_mut(shell.footer)
        .insert(ClassList::new("ly-dialog-footer ly-standard-dialog-footer"));
    Some(shell)
}
