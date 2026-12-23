//! Native presentation slots; the parent module owns targets and submission.
use super::*;
use crate::ui::widget::queue_options;
use bevy::a11y::AccessibilityNode;
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};

use crate::plugin::svg_icon::ResSvgIcons;

const DIALOG_CLASS: &str = "ordinary-queue-target-dialog";

#[derive(Component)]
struct TargetPickerPresentation {
    shell: ds::DialogShell,
    position: Option<Entity>,
}

#[derive(Component)]
struct SubmitFeedback {
    message: Entity,
    caption: Entity,
    cancel: Entity,
}

#[derive(Clone, Copy)]
pub(super) enum Submission {
    Ready,
    Pending,
    Failed,
}

pub(super) fn submission(world: &mut World, overlay: Entity, state: Submission) {
    let Some(&SubmitFeedback {
        message,
        caption,
        cancel,
    }) = world.get::<SubmitFeedback>(overlay)
    else {
        return;
    };
    let label = world.resource::<crate::i18n::I18n>().t(match state {
        Submission::Ready => "confirm",
        Submission::Pending => "search-playlist-target-submitting",
        Submission::Failed => "playlist-copy-retry",
    });
    if let Some(mut text) = world.get_mut::<Text>(caption) {
        text.0 = label;
    }
    if let Some(mut node) = world.get_mut::<Node>(message) {
        node.display = if matches!(state, Submission::Failed) {
            Display::Flex
        } else {
            Display::None
        };
    }
    if let Ok(mut button) = world.get_entity_mut(cancel) {
        if matches!(state, Submission::Pending) {
            button.insert(InteractionDisabled);
        } else {
            button.remove::<InteractionDisabled>();
        }
    }
}

fn mount(world: &mut World, overlay: Entity, title: String) -> Option<ds::DialogShell> {
    if let Some(presentation) = world.get::<TargetPickerPresentation>(overlay) {
        return Some(presentation.shell.clone());
    }
    let shell = super::super::picker_dialog::mount(world, overlay, "SearchPlaylistTargetDialog", title, DIALOG_CLASS)?;
    // DialogShell owns its three direct slots, including header and scroll body.
    if let Some(root) = world.get::<ChildOf>(shell.header).map(ChildOf::parent) {
        world.entity_mut(root).insert(SearchPlaylistTargetDialog);
    }
    world.entity_mut(shell.header).insert(ClassList::new(
        "ly-dialog-header ly-standard-dialog-header ordinary-queue-target-header",
    ));
    world.entity_mut(shell.body).insert((
        Name::new("SearchPlaylistTargetScrollBody"),
        ClassList::new("ly-dialog-body ly-standard-dialog-body ordinary-queue-target-body"),
    ));
    world.entity_mut(shell.footer).insert(ClassList::new(
        "ly-dialog-footer ly-standard-dialog-footer ordinary-queue-target-footer",
    ));
    world.entity_mut(overlay).insert(TargetPickerPresentation {
        shell: shell.clone(),
        position: None,
    });
    Some(shell)
}

pub(super) fn mount_loading(world: &mut World, overlay: Entity, title: String, loading: String) {
    let Some(shell) = mount(world, overlay, title) else {
        return;
    };
    world.spawn((
        ChildOf(shell.body),
        SearchPlaylistTargetLoading,
        Text(loading),
        ClassList::new("ordinary-queue-target-empty"),
    ));
}

pub(super) use queue_options::{choice_accessibility, choice_classes};

pub(super) fn mount_choices(
    world: &mut World,
    overlay: Entity,
    generation: u64,
    zones: Vec<ZonePlaylistTargets>,
    selected: Option<SelectedPlaylistTarget>,
    initial_position: QueueInsertPosition,
) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let Some(shell) = mount(world, overlay, i18n.t("search-playlist-target-picker-title")) else {
        return;
    };
    // Keep the modal panel and slots alive as the asynchronous load completes.
    // This also preserves the native modal group and its current focus target.
    world.entity_mut(shell.body).despawn_children();
    world.entity_mut(shell.footer).despawn_children();
    let previous_position = world
        .get_mut::<TargetPickerPresentation>(overlay)
        .and_then(|mut presentation| presentation.position.take());
    if let Some(previous_position) = previous_position {
        if let Ok(entity) = world.get_entity_mut(previous_position) {
            entity.despawn();
        }
    }
    let position = mount_position(world, shell.header, generation, initial_position, &i18n);
    if let Some(mut presentation) = world.get_mut::<TargetPickerPresentation>(overlay) {
        presentation.position = Some(position);
    }
    world.entity_mut(shell.body).insert(SearchPlaylistTargetScrollBody);
    let message = world
        .spawn((
            ChildOf(shell.body),
            Text(i18n.t("search-playlist-target-failed")),
            ui_widget::ui_text_font(13.0),
            ui_widget::ThemeTextColor(ui_widget::tokens::COLOR_DANGER),
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();
    let grid = world
        .spawn((
            ChildOf(shell.body),
            Node::default(),
            ClassList::new("ordinary-queue-target-grid"),
        ))
        .id();
    if zones.iter().all(|zone| zone.queues.is_empty()) {
        world.spawn((
            ChildOf(grid),
            Text(i18n.t("search-playlist-target-empty")),
            ClassList::new("ordinary-queue-target-empty"),
        ));
    }
    let check_icon = world.resource::<ResSvgIcons>().icons.check();
    for zone in zones.into_iter().filter(|zone| !zone.queues.is_empty()) {
        let column = world
            .spawn((
                ChildOf(grid),
                Name::new("SearchPlaylistZoneColumn"),
                Node::default(),
                ClassList::new("ordinary-queue-target-zone"),
            ))
            .id();
        world.spawn((
            ChildOf(column),
            crate::ui::widget::zone_members::ZoneTargetName {
                target: zone.zone_target.clone(),
                suffix: String::new(),
            },
            Text(zone.zone_name.clone()),
            ClassList::new("ordinary-queue-target-zone-title"),
        ));
        let rows = world
            .spawn((
                ChildOf(column),
                Node::default(),
                ClassList::new("ordinary-queue-target-choices"),
            ))
            .id();
        for queue in zone.queues {
            let choice = SearchPlaylistTargetChoice {
                generation,
                zone_target: zone.zone_target.clone(),
                remote: zone.remote,
                zone_name: zone.zone_name.clone(),
                queue_id: queue.id,
                queue_name: queue.name,
            };
            let is_selected = selected.as_ref().is_some_and(|selected| {
                selected.zone_target == choice.zone_target && selected.queue_id == choice.queue_id
            });
            let (button, hovered, tab, _) = ds::button_root(ButtonKind::Ghost);
            let row = world
                .spawn((
                    ChildOf(rows),
                    button,
                    hovered,
                    tab,
                    Node::default(),
                    choice_classes(is_selected),
                    choice_accessibility(choice.queue_name.clone(), is_selected),
                    choice.clone(),
                ))
                .id();
            if is_selected {
                world.entity_mut(row).insert(Checked);
            }
            world.spawn((ChildOf(row), ds::button_label(choice.queue_name)));
            world.spawn((
                ChildOf(row),
                ds::button_icon(check_icon.clone()),
                SearchPlaylistTargetCheck {
                    generation,
                    zone_target: choice.zone_target,
                    queue_id: choice.queue_id,
                },
                if is_selected {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                },
            ));
        }
    }
    let mut summary_accessibility = accesskit::Node::new(accesskit::Role::Status);
    summary_accessibility.set_live(accesskit::Live::Polite);
    world.spawn((
        ChildOf(shell.footer),
        SearchPlaylistTargetSummary,
        AccessibilityNode(summary_accessibility),
        Text(summary_text(&i18n, selected.as_ref())),
        ClassList::new("ordinary-queue-target-summary"),
    ));
    let actions = world
        .spawn((
            ChildOf(shell.footer),
            Node::default(),
            ClassList::new("ordinary-queue-target-actions"),
        ))
        .id();
    let cancel = world
        .spawn((
            ChildOf(actions),
            ds::labelled_button(i18n.t("cancel"), ButtonKind::Secondary, None),
            SearchPlaylistTargetCancel { generation },
        ))
        .id();
    let confirm = world
        .spawn((
            ChildOf(actions),
            ds::labelled_button(i18n.t("confirm"), ButtonKind::Primary, None),
            SearchPlaylistTargetConfirm { generation },
        ))
        .id();
    if let Some(caption) = world
        .get::<Children>(confirm)
        .and_then(|children| children.iter().find(|&entity| world.get::<Text>(entity).is_some()))
    {
        world.entity_mut(overlay).insert(SubmitFeedback {
            message,
            caption,
            cancel,
        });
    }
    if selected.is_none() {
        world.entity_mut(confirm).insert(InteractionDisabled);
    }
}

fn mount_position(
    world: &mut World,
    header: Entity,
    generation: u64,
    initial_position: QueueInsertPosition,
    i18n: &crate::i18n::I18n,
) -> Entity {
    let group = queue_options::group(
        world,
        header,
        "SearchPlaylistPositionRow",
        i18n.t("search-playlist-position-label"),
    );
    for (position, key) in [
        (QueueInsertPosition::Next, "search-playlist-position-next"),
        (QueueInsertPosition::End, "search-playlist-position-end"),
    ] {
        queue_options::option(
            world,
            group,
            i18n.t(key),
            initial_position == position,
            SearchPlaylistPositionChoice { generation, position },
        );
    }
    group
}
