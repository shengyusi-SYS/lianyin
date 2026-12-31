//! Native presentation slots; the parent module owns targets and submission.
use super::*;
use crate::ui::widget::queue_options;
use bevy::a11y::AccessibilityNode;
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{self as ds, ButtonKind};

use crate::plugin::svg_icon::ResSvgIcons;

const DIALOG_CLASS: &str = "ordinary-queue-target-dialog";

#[derive(Component)]
struct Controls {
    grid: Entity,
    loading: Entity,
    remaining: usize,
    selected: Option<Entity>,
    summary: Entity,
    message: Entity,
    confirm: Entity,
    cancel: Entity,
    inputs: Vec<Entity>,
}

/// A click changes only the previous and next option, even across different regions.
pub(super) fn select(world: &mut World, overlay: Entity, row: Entity, summary: String) {
    let Some(mut controls) = world.get_mut::<Controls>(overlay) else {
        return;
    };
    let (status, confirm, message) = (controls.summary, controls.confirm, controls.message);
    if controls.selected != Some(row) {
        if let Some(previous) = controls.selected.replace(row) {
            ds::set_checked(world, previous, false);
        } else {
            ds::set_disabled(world, confirm, false);
        }
        ds::set_checked(world, row, true);
        if let Some(mut text) = world.get_mut::<Text>(status) {
            text.0 = summary;
        }
    }
    if ds::set_flex_visible(world, message, false) {
        let label = world.resource::<crate::i18n::I18n>().t("confirm");
        ds::set_button_caption(world, confirm, label);
    }
}

/// Only a write changes availability of all inputs. An unsuccessful write
/// leaves the selection, scroll position and controller entities intact.
pub(super) fn submitting(world: &mut World, overlay: Entity, busy: bool) {
    let Some(controls) = world.get::<Controls>(overlay) else {
        return;
    };
    let (confirm, cancel, message) = (controls.confirm, controls.cancel, controls.message);
    let inputs = controls.inputs.clone();
    let label = world.resource::<crate::i18n::I18n>().t(if busy {
        "search-playlist-target-submitting"
    } else {
        "playlist-copy-retry"
    });
    ds::set_button_caption(world, confirm, label);
    ds::set_flex_visible(world, message, !busy);
    for control in inputs.into_iter().chain([confirm, cancel]) {
        ds::set_disabled(world, control, busy);
    }
}

pub(super) fn mount(world: &mut World, overlay: Entity, generation: u64, position: QueueInsertPosition) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let Some(shell) = super::super::picker_dialog::mount(
        world,
        overlay,
        "SearchPlaylistTargetDialog",
        i18n.t("search-playlist-target-picker-title"),
        DIALOG_CLASS,
    ) else {
        return;
    };
    crate::ui::popup::dialog_slot(world, shell.header, "ordinary-queue-target-header");
    crate::ui::popup::dialog_slot(world, shell.body, "ordinary-queue-target-body")
        .insert((
            Name::new("SearchPlaylistTargetScrollBody"),
            SearchPlaylistTargetScrollBody,
        ))
        .observe(ds::choice_navigation);
    crate::ui::popup::dialog_slot(world, shell.footer, "ordinary-queue-target-footer");

    let mut inputs = Vec::new();
    mount_position(world, shell.header, generation, position, &i18n, &mut inputs);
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
    let loading = world
        .spawn((
            ChildOf(shell.body),
            SearchPlaylistTargetLoading,
            Text(i18n.t("search-playlist-target-loading")),
            ClassList::new("ordinary-queue-target-empty"),
        ))
        .id();
    let mut summary_accessibility = accesskit::Node::new(accesskit::Role::Status);
    summary_accessibility.set_live(accesskit::Live::Polite);
    let summary = world
        .spawn((
            ChildOf(shell.footer),
            SearchPlaylistTargetSummary,
            AccessibilityNode(summary_accessibility),
            Text(summary_text(&i18n, None)),
            ClassList::new("ordinary-queue-target-summary"),
        ))
        .id();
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
            InteractionDisabled,
        ))
        .id();
    world.entity_mut(overlay).insert(Controls {
        grid,
        loading,
        remaining: 1,
        selected: None,
        summary,
        message,
        confirm,
        cancel,
        inputs,
    });
}

pub(super) fn append(
    world: &mut World,
    session: &SearchPlaylistTargetSession,
    zones: Vec<ZonePlaylistTargets>,
    additional: usize,
) {
    let overlay = session.overlay;
    let selected = session.selected.as_ref();
    let Some(controls) = world.get::<Controls>(overlay) else {
        return;
    };
    let (grid, loading) = (controls.grid, controls.loading);
    let check_icon = world.resource::<ResSvgIcons>().icons.check();
    let mut inputs = Vec::new();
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
            let target = SelectedPlaylistTarget {
                zone_target: zone.zone_target.clone(),
                remote: zone.remote,
                zone_name: zone.zone_name.clone(),
                queue_id: queue.id,
                queue_name: queue.name,
            };
            let is_selected = selected.is_some_and(|selected| {
                selected.zone_target == target.zone_target && selected.queue_id == target.queue_id
            });
            let mut row = world.spawn((
                ChildOf(rows),
                ds::choice_option(
                    target.queue_name.clone(),
                    ds::button_label(target.queue_name.clone()),
                    check_icon.clone(),
                ),
                SearchPlaylistTargetChoice {
                    generation: session.generation,
                    target,
                },
            ));
            if session.submitting {
                row.insert(InteractionDisabled);
            }
            let id = row.id();
            inputs.push(id);
            if is_selected {
                let summary = summary_text(world.resource::<crate::i18n::I18n>(), selected);
                select(world, overlay, id, summary);
            }
        }
    }

    let Some(mut controls) = world.get_mut::<Controls>(overlay) else {
        return;
    };
    controls.inputs.extend(inputs);
    controls.remaining = controls.remaining - 1 + additional;
    if controls.remaining == 0 {
        if world.get::<Children>(grid).is_some() {
            world.despawn(loading);
        } else {
            let empty = world.resource::<crate::i18n::I18n>().t("search-playlist-target-empty");
            world
                .entity_mut(loading)
                .remove::<SearchPlaylistTargetLoading>()
                .insert(Text(empty));
        }
    }
}

fn mount_position(
    world: &mut World,
    header: Entity,
    generation: u64,
    initial_position: QueueInsertPosition,
    i18n: &crate::i18n::I18n,
    inputs: &mut Vec<Entity>,
) {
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
        inputs.push(queue_options::option(
            world,
            group,
            i18n.t(key),
            initial_position == position,
            SearchPlaylistPositionChoice { generation, position },
        ));
    }
}
