//! One native dialog on all four entry points. Retain rows and focus when
//! another host replies, and update only the progress label during playback.
use super::*;
use crate::ui::widget::{
    catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback},
    control_bar::format_time_ms,
    queue_options,
};
use bevy::{picking::Pickable, ui_widgets::RequestClose};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use ui_widget::{
    CollapsibleChevron, CollapsibleContent, CollapsibleHeader, CollapsiblePanel, SelectChanged, SelectOption,
    SelectProps,
};

pub(super) fn count(i18n: &I18n, total: u64) -> String {
    let mut args = FluentArgs::new();
    args.set("count", total.to_string());
    i18n.t_args("player-queue-track-count", &args)
}
pub(super) fn blocked(reason: TransferUnavailable) -> &'static str {
    match reason {
        TransferUnavailable::Transport => "transfer-no-play",
        TransferUnavailable::Queue => "playlist-copy-no-access",
        TransferUnavailable::Seek => "transfer-no-seek",
        TransferUnavailable::Frozen => "zone-sync-frozen",
        TransferUnavailable::Output => "transfer-no-output",
        TransferUnavailable::Preparing => "zone-quick-preparing",
    }
}
fn argument(i18n: &I18n, key: &str, value: &str) -> String {
    let mut args = FluentArgs::new();
    args.set("name", value);
    i18n.t_args(key, &args)
}

#[derive(Component, PartialEq)]
pub(super) struct Progress {
    owner: Entity,
    playing: bool,
    seconds: Option<u64>,
}

impl Progress {
    fn new(owner: Entity, player: &PlayerState) -> Self {
        Self {
            owner,
            playing: player.playback_state == Some(PlaybackState::Playing),
            seconds: seekable(player).then(|| player.playback_position.as_ref().map_or(0, |p| p.current_ms / 1000)),
        }
    }

    fn caption(&self, i18n: &I18n) -> String {
        let status = i18n.t(if self.playing {
            "player-playing"
        } else {
            "player-paused"
        });
        let time = self
            .seconds
            .map_or_else(|| i18n.t("player-live-status"), |s| format_time_ms(s * 1000));
        format!("{status} · {time}")
    }
}

pub(super) fn sync_progress(
    mut labels: Query<(&mut Progress, &mut Text)>,
    tasks: Query<&Draft>,
    cache: Option<Res<PlayerStateCache>>,
    i18n: Option<Res<I18n>>,
) {
    if labels.is_empty() {
        return;
    }
    let (Some(cache), Some(i18n)) = (cache, i18n) else {
        return;
    };
    if !cache.is_changed() {
        return;
    }
    let Some(player) = cache.effective_current_state() else {
        return;
    };
    for (mut shown, mut text) in &mut labels {
        let Ok(draft) = tasks.get(shown.owner) else { continue };
        if cache.effective_current_target() == Some(&draft.source.cursor.queue.target)
            && player.transferable_entry() == Some(&draft.source.cursor.entry_id)
        {
            let next = Progress::new(shown.owner, player);
            if *shown != next {
                text.0 = next.caption(&i18n);
                *shown = next;
            }
        }
    }
}
fn label(world: &mut World, parent: Entity, caption: String, classes: &'static str) -> Entity {
    world
        .spawn((
            ChildOf(parent),
            Text::new(caption),
            ClassList::new(classes),
            Pickable::IGNORE,
        ))
        .id()
}
fn block(world: &mut World, parent: Entity, classes: &'static str) -> Entity {
    world
        .spawn((ChildOf(parent), Node::default(), ClassList::new(classes)))
        .id()
}
fn text(world: &mut World, entity: Entity, value: String) {
    if let Some(mut current) = world.get_mut::<Text>(entity)
        && current.0 != value
    {
        current.0 = value;
    }
}
fn visible(world: &mut World, entity: Entity, show: bool) {
    let display = if show { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != display
    {
        node.display = display;
    }
}
fn disable(world: &mut World, entity: Entity, disabled: bool) {
    if world.get::<InteractionDisabled>(entity).is_some() != disabled {
        if disabled {
            world.entity_mut(entity).insert(InteractionDisabled);
        } else {
            world.entity_mut(entity).remove::<InteractionDisabled>();
        }
    }
}

fn cancel(world: &mut World, root: Entity, parent: Entity) -> Entity {
    let caption = world.resource::<I18n>().t("cancel");
    world
        .spawn((
            ChildOf(parent),
            ds::labelled_button(caption, ButtonKind::Secondary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| commands.trigger(RequestClose { source: root })),
        ))
        .id()
}
fn clear_slots(world: &mut World, slots: &ds::DialogShell) {
    for parent in [slots.body, slots.footer] {
        super::super::dialog_surface::prepare_subtree_removal(world, parent);
        world.entity_mut(parent).despawn_children();
    }
}

pub(super) fn loading(world: &mut World, root: Entity, retry: Option<ZoneTarget>) {
    world.entity_mut(root).remove::<(Draft, Parts)>();
    let slots = world.get::<Task>(root).unwrap().slots.clone();
    if let Some(parts) = world.get::<ds::ModalParts>(root) {
        let panel = parts.dialog;
        // The loading button is replaced when the source snapshot arrives.
        world.entity_mut(root).insert(ds::ModalInitialFocus(panel));
        world.get_mut::<ClassList>(panel).unwrap().add("transfer-dialog");
    }
    let i18n = world.resource::<I18n>().clone();
    clear_slots(world, &slots);
    label(
        world,
        slots.body,
        i18n.t(if retry.is_some() {
            "transfer-changed"
        } else {
            "zone-quick-preparing"
        }),
        "ordinary-queue-target-empty",
    );
    cancel(world, root, slots.footer);
    if let Some(origin) = retry {
        world.spawn((
            ChildOf(slots.footer),
            ds::labelled_button(i18n.t("player-queue-retry"), ButtonKind::Primary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                let origin = origin.clone();
                commands.queue(move |world: &mut World| load(world, root, origin))
            }),
        ));
    }
}

#[derive(Component, Clone, Copy)]
pub(super) struct Parts {
    pub(super) rows: Entity,
    loading: Entity,
    blocked: Entity,
    blocked_label: Entity,
    blocked_rows: Entity,
    options: Entity,
    mode: Entity,
    queue: Entity,
    summary: Entity,
    hint: Entity,
    picker: Entity,
    message: Entity,
    cancel: Entity,
    confirm: Entity,
    caption: Entity,
}

fn fold(world: &mut World, parent: Entity, caption: String, icons: &SvgIconsArc) -> (Entity, Entity, Entity, Entity) {
    let panel = block(world, parent, "transfer-fold");
    world.entity_mut(panel).insert(CollapsiblePanel { expanded: false });
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("transfer-toggle");
    let header = world
        .spawn((
            ChildOf(panel),
            button,
            hovered,
            tab,
            classes,
            Node::default(),
            CollapsibleHeader,
        ))
        .id();
    let title = label(world, header, caption, "button-label");
    let summary = label(world, header, String::new(), "transfer-summary");
    world.spawn((
        ChildOf(header),
        ds::button_icon(icons.chevron_up()),
        CollapsibleChevron,
        ui_widget::controls::collapsible::CollapsibleChevronWhenClosed(Rot2::radians(std::f32::consts::PI)),
    ));
    let rows = block(world, panel, "ordinary-queue-target-choices");
    world.entity_mut(rows).insert(CollapsibleContent);
    (panel, title, summary, rows)
}

fn radio_change(root: Entity) -> impl Fn(On<ValueChange<Entity>>, Query<&Choice>, Commands) {
    move |ev, choices, mut commands| {
        let Ok(&choice) = choices.get(ev.value) else { return };
        commands.queue(move |world: &mut World| change(world, root, choice));
    }
}

pub(super) fn mount(world: &mut World, root: Entity, player: &PlayerState) -> Entity {
    let slots = world.get::<Task>(root).unwrap().slots.clone();
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let source = &world.get::<Draft>(root).unwrap().source;
    let endpoint = source.cursor.queue.target.host_endpoint_id;
    let remote = (roster::joined_viewer(world) != Some(endpoint)).then(|| endpoint.to_string());
    let art = CatalogCover::new(source.cover.clone(), remote);
    let (title, detail, can_move) = (source.title.clone(), source.summary.clone(), source.can_move);
    clear_slots(world, &slots);
    let summary = block(world, slots.body, "transfer-source");
    world.spawn((
        ChildOf(summary),
        Node::default(),
        art,
        CatalogCoverCrop::default(),
        ClassList::new("transfer-art"),
        children![(CatalogCoverFallback, ds::button_icon(icons.music()))],
    ));
    let info = block(world, summary, "transfer-info");
    let copy = block(world, info, "transfer-copy");
    for (caption, classes) in [(title, "transfer-title"), (detail, "transfer-detail")] {
        let item = label(world, copy, caption, classes);
        world.entity_mut(item).insert(TextLayout::no_wrap());
    }
    let progress = Progress::new(root, player);
    let elapsed = label(world, info, progress.caption(&i18n), "transfer-detail");
    world.entity_mut(elapsed).insert(progress);
    let rows = block(world, slots.body, "ordinary-queue-target-choices");
    let loading = label(
        world,
        slots.body,
        i18n.t("zone-quick-preparing"),
        "ordinary-queue-target-empty",
    );
    let (blocked, blocked_label, _, blocked_rows) = fold(world, slots.body, String::new(), &icons);
    let (options, _, summary, controls) = fold(world, slots.body, i18n.t("transfer-options"), &icons);
    visible(world, blocked, false);
    visible(world, options, false);
    let mode = queue_options::group(world, controls, "TransferMode", i18n.t("transfer-mode"));
    world.entity_mut(mode).observe(radio_change(root));
    for (value, key) in [
        (TransferMode::Move, "transfer-move"),
        (TransferMode::Copy, "transfer-copy"),
    ] {
        queue_options::option(
            world,
            mode,
            i18n.t(key),
            can_move == (value == TransferMode::Move),
            Choice::Mode(value),
        );
    }
    let hint = label(world, mode, String::new(), "transfer-hint");
    let queue = queue_options::group(world, controls, "TransferQueue", i18n.t("transfer-queue"));
    world.entity_mut(queue).observe(radio_change(root));
    for (value, key) in [
        (Write::New, "transfer-new"),
        (Write::Replace, "transfer-replace"),
        (Write::Append, "transfer-append"),
    ] {
        queue_options::option(world, queue, i18n.t(key), value == Write::New, Choice::Queue(value));
    }
    let picker = block(world, controls, "transfer-picker");
    let message = label(world, slots.footer, String::new(), "ordinary-queue-target-summary");
    let actions = block(world, slots.footer, "ordinary-queue-target-actions");
    let cancel = cancel(world, root, actions);
    let confirm = world
        .spawn((
            ChildOf(actions),
            ds::labelled_button(i18n.t("transfer-confirm"), ButtonKind::Primary, None),
            Name::new("transfer-confirm"),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| submit(world, root))
            }),
        ))
        .id();
    let caption = world
        .get::<Children>(confirm)
        .unwrap()
        .iter()
        .find(|e| world.get::<Text>(*e).is_some())
        .unwrap();
    world.entity_mut(root).insert(Parts {
        rows,
        loading,
        blocked,
        blocked_label,
        blocked_rows,
        options,
        mode,
        queue,
        summary,
        hint,
        picker,
        message,
        cancel,
        confirm,
        caption,
    });
    update(world, root);
    rows
}

pub(super) fn add_target(world: &mut World, root: Entity, index: usize) {
    let parts = *world.get::<Parts>(root).unwrap();
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let draft = world.get::<Draft>(root).unwrap();
    let loaded = draft.receivers.iter().filter(|r| r.state.is_some()).count();
    let available = draft.receivers.iter().filter(|r| r.available().is_some()).count();
    let complete = loaded == draft.receivers.len();
    let blocked = loaded - available;
    // Place each reply once in roster order, regardless of network latency.
    let receiver = &draft.receivers[index];
    let Some(result) = receiver.state.as_ref() else { return };
    let enabled = result.is_ok();
    let parent = if enabled { parts.rows } else { parts.blocked_rows };
    let rank = draft.receivers[..index]
        .iter()
        .filter(|row| row.state.as_ref().is_some_and(|state| state.is_ok() == enabled))
        .count();
    let same_name = draft.source.name == receiver.name
        || draft
            .receivers
            .iter()
            .any(|other| other.target != receiver.target && other.name == receiver.name);
    let name = if same_name {
        format!("{} · {}", receiver.name, receiver.host)
    } else {
        receiver.name.clone()
    };
    let detail = match result {
        Err(key) => i18n.t(key),
        Ok(dest) => match &dest.playing {
            Some(track) => format!("{} · {track}", i18n.t("player-playing")),
            None if same_name => i18n.t("transfer-idle"),
            None => receiver.host.clone(),
        },
    };
    let (button, hovered, tab, _) = ds::button_root(ButtonKind::Ghost);
    let row = world
        .spawn((
            button,
            hovered,
            tab,
            Node::default(),
            Choice::Destination(index),
            Name::new(format!("transfer-zone-{index}")),
            queue_options::choice_classes(false),
            queue_options::choice_accessibility(name.clone(), false),
            children![
                ds::choice_copy(name, detail),
                (ds::button_icon(icons.check()), Visibility::Hidden)
            ],
        ))
        .id();
    world.entity_mut(parent).insert_child(rank, row);
    if enabled {
        world
            .entity_mut(row)
            .observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| change(world, root, Choice::Destination(index)));
            });
    } else {
        disable(world, row, true);
    }
    visible(world, parts.rows, available > 0);
    visible(world, parts.loading, !complete);
    visible(world, parts.blocked, blocked > 0);
    if blocked > 0 {
        let mut args = FluentArgs::new();
        args.set("count", blocked.to_string());
        text(world, parts.blocked_label, i18n.t_args("transfer-unavailable", &args));
        if complete && available == 0 {
            world.get_mut::<CollapsiblePanel>(parts.blocked).unwrap().expanded = true;
        }
    }
    visible(world, parts.options, available > 0);
}

#[derive(Component)]
struct MountedPicker(usize);
fn picker(world: &mut World, root: Entity, slot: Entity) {
    let draft = world.get::<Draft>(root).unwrap();
    let selected = draft.selected;
    let dest = draft.destination().map(|(_, d)| d);
    let show = draft.write != Write::New && dest.is_some_and(|d| d.queues.len() > 1 && d.versions.is_some());
    if !show {
        if world.get::<MountedPicker>(slot).is_some_and(|p| Some(p.0) != selected) {
            world.entity_mut(slot).despawn_children().remove::<MountedPicker>();
        }
        visible(world, slot, false);
        return;
    }
    let index = selected.unwrap();
    let pending = draft.pending;
    if world.get::<MountedPicker>(slot).is_none_or(|p| p.0 != index) {
        let dest = dest.unwrap();
        let i18n = world.resource::<I18n>();
        let props = SelectProps {
            options: dest
                .queues
                .iter()
                .zip(dest.versions.as_ref().unwrap())
                .map(|(queue, (_, total))| {
                    SelectOption::new(queue.id.clone(), format!("{} · {}", queue.name, count(i18n, *total)))
                })
                .collect(),
            selected: Some(dest.queues[draft.queue_index].id.clone()),
            dropdown_max_height: Some(240.0),
            chevron: Some(world.resource::<ResSvgIcons>().icons.chevron_down().0),
            ..default()
        };
        world.entity_mut(slot).despawn_children().insert(MountedPicker(index));
        world.spawn((
            ChildOf(slot),
            ui_widget::select(props, ()),
            observe(
                move |event: On<SelectChanged>, mut tasks: Query<&mut Draft>, mut commands: Commands| {
                    let Ok(mut draft) = tasks.get_mut(root) else { return };
                    if draft.pending || draft.selected != Some(index) {
                        return;
                    }
                    if let Some(i) = draft
                        .destination()
                        .and_then(|(_, d)| d.queues.iter().position(|q| q.id == event.value))
                    {
                        if i != draft.queue_index {
                            draft.prepared = None;
                        }
                        draft.queue_index = i;
                        draft.error = None;
                        commands.queue(move |world: &mut World| update(world, root));
                    }
                },
            ),
        ));
    }
    visible(world, slot, true);
    if let Some(select) = world.get::<Children>(slot).and_then(|c| c.first()).copied() {
        disable(world, select, pending);
    }
}

pub(super) fn update(world: &mut World, root: Entity) {
    let Some(&parts) = world.get::<Parts>(root) else { return };
    let i18n = world.resource::<I18n>();
    let draft = world.get::<Draft>(root).unwrap();
    let pending = draft.pending;
    let error = draft.error;
    let selected = draft.selected;
    let can_move = draft.source.can_move;
    let moving = draft.mode == TransferMode::Move;
    let dest = draft.destination();
    let existing = dest.is_some_and(|(_, d)| !d.queues.is_empty());
    let reuse = dest.and_then(|(_, d)| d.reuse.as_ref());
    let initial = i18n.t(if reuse.is_some() {
        "transfer-reuse"
    } else {
        "transfer-new"
    });
    let write = match draft.write {
        Write::New => initial.clone(),
        Write::Replace => i18n.t("transfer-replace"),
        Write::Append => i18n.t("transfer-append-to"),
    };
    let specific = if draft.write == Write::New {
        reuse.map(|(i, _)| *i)
    } else {
        Some(draft.queue_index)
    };
    let queue = specific.and_then(|index| dest?.1.queues.get(index)).map_or_else(
        || i18n.t("transfer-queue"),
        |q| argument(i18n, "transfer-quoted", &q.name),
    );
    let mode = i18n.t(if moving { "transfer-move" } else { "transfer-copy" });
    let summary = format!("{mode} · {write}{queue}");
    let hint = i18n.t(if moving {
        "transfer-source-pause"
    } else {
        "transfer-source-keep"
    });
    let message = if let Some(key) = error {
        i18n.t(key)
    } else if let Some(title) = dest.and_then(|(_, d)| d.playing.as_ref()) {
        argument(i18n, "transfer-interrupt", title)
    } else {
        String::new()
    };
    let caption = if pending {
        i18n.t(if moving { "transfer-moving" } else { "transfer-copying" })
    } else if error.is_some() {
        i18n.t("player-queue-retry")
    } else if let Some((receiver, _)) = dest {
        argument(
            i18n,
            if moving { "transfer-move-to" } else { "transfer-copy-to" },
            &receiver.name,
        )
    } else {
        i18n.t(if moving {
            "transfer-confirm"
        } else {
            "transfer-confirm-copy"
        })
    };
    let disabled = pending
        || error == Some("transfer-edit-unknown")
        || (draft.request().is_none() && error != Some("transfer-read-failed"));
    text(world, parts.summary, summary);
    text(world, parts.hint, hint);
    visible(world, parts.message, !message.is_empty());
    text(world, parts.message, message);
    if let Some(mut class) = world.get_mut::<ClassList>(parts.message) {
        if error.is_some() {
            class.add("transfer-error");
        } else {
            class.remove("transfer-error");
        }
    }
    disable(world, parts.confirm, disabled);
    disable(world, parts.cancel, pending);
    text(world, parts.caption, caption.clone());
    if let Some(mut a11y) = world.get_mut::<bevy::a11y::AccessibilityNode>(parts.confirm) {
        a11y.set_label(caption);
    }
    let controls: Vec<_> = [parts.rows, parts.mode, parts.queue]
        .into_iter()
        .filter_map(|group| world.get::<Children>(group))
        .flat_map(|children| children.iter())
        .collect();
    for entity in controls {
        let Some(&choice) = world.get::<Choice>(entity) else {
            continue;
        };
        match choice {
            Choice::Destination(i) => {
                disable(world, entity, pending);
                let on = Some(i) == selected;
                if on == world.get::<Checked>(entity).is_some() {
                    continue;
                }
                let check = world.get::<Children>(entity).unwrap()[1];
                world
                    .entity_mut(check)
                    .insert(if on { Visibility::Inherited } else { Visibility::Hidden });
                if on {
                    world.entity_mut(entity).insert(Checked);
                } else {
                    world.entity_mut(entity).remove::<Checked>();
                }
                world.entity_mut(entity).insert(queue_options::choice_classes(on));
                if let Some(mut node) = world.get_mut::<bevy::a11y::AccessibilityNode>(entity) {
                    node.set_toggled(if on {
                        accesskit::Toggled::True
                    } else {
                        accesskit::Toggled::False
                    });
                }
            }
            Choice::Mode(mode) => disable(world, entity, pending || (!can_move && mode == TransferMode::Move)),
            Choice::Queue(write) => {
                disable(world, entity, pending || (!existing && write != Write::New));
                if write == Write::New
                    && let Some(label) = world
                        .get::<Children>(entity)
                        .and_then(|children| children.last())
                        .copied()
                {
                    text(world, label, initial.clone());
                }
                let active = world.get::<Draft>(root).is_some_and(|draft| draft.write == write);
                if active != world.get::<Checked>(entity).is_some() {
                    if active {
                        world.entity_mut(entity).insert(Checked);
                    } else {
                        world.entity_mut(entity).remove::<Checked>();
                    }
                }
            }
        }
    }
    picker(world, root, parts.picker);
}

pub(super) fn success(
    world: &mut World,
    origin: &str,
    target: &str,
    mode: TransferMode,
    paused: bool,
    pause_failed: bool,
    selection_failed: bool,
) {
    use ui_widget::controls::toast::{ShowToast, ToastContainer, ToastLevel, toast_item_bundle};
    let i18n = world.resource::<I18n>().clone();
    let mut args = FluentArgs::new();
    args.set("name", target);
    args.set("source", origin);
    if pause_failed || selection_failed {
        let message = i18n.t_args(
            if pause_failed {
                "transfer-pause-failed"
            } else {
                "transfer-select-failed"
            },
            &args,
        );
        if let Ok(container) = world.query_filtered::<Entity, With<ToastContainer>>().single(world) {
            world
                .spawn((
                    toast_item_bundle(&message, &ToastLevel::Warning, 6000),
                    ChildOf(container),
                    crate::ui::layout::OrdinarySkinScope,
                ))
                .with_child((
                    ds::labelled_button(i18n.t("transfer-view"), ButtonKind::Ghost, None),
                    observe(|_: On<TapActivate>, mut commands: Commands| {
                        commands.queue(crate::ui::view::player::open_visible_zone_panel)
                    }),
                ));
        } else {
            world.trigger(ShowToast::warning(message));
        }
    } else {
        let key = match (mode, paused) {
            (TransferMode::Move, false) => "transfer-moved",
            (TransferMode::Move, true) => "transfer-moved-paused",
            (TransferMode::Copy, false) => "transfer-copied",
            (TransferMode::Copy, true) => "transfer-copied-paused",
        };
        world.trigger(ShowToast::success(i18n.t_args(key, &args)));
    }
}
