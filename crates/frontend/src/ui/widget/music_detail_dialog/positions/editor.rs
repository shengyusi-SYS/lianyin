//! One modal per detail. The picker stays mounted below its review page so the
//! actual editor, scroll position, results and keyboard target survive Back.
use super::*;
use crate::ui::popup::{self, OrdinaryModal};
use bevy::{
    a11y::AccessibilityNode,
    input_focus::{FocusCause, InputFocus},
};

#[derive(Component)]
#[relationship(relationship_target = Editing)]
pub(super) struct Owner(Entity);

#[derive(Component)]
#[relationship_target(relationship = Owner, linked_spawn)]
pub(super) struct Editing(Entity);

impl Editing {
    pub(super) fn root(&self) -> Entity {
        self.0
    }
}

pub(in crate::ui::widget::music_detail_dialog) fn cancel_edit(world: &mut World, owner: Entity) {
    if let Some(&Editing(root)) = world.get::<Editing>(owner) {
        let restore_focus = ui_widget::focus::contains_focus(world, root);
        world.entity_mut(root).despawn();
        if restore_focus && let Some(detail) = live_detail(world, owner) {
            let close = detail.view.close;
            world.resource_mut::<InputFocus>().set(close, FocusCause::Navigated);
        }
    }
}

fn open(
    world: &mut World,
    owner: Entity,
    opener: Entity,
    title: &str,
    description: Option<String>,
) -> Option<OrdinaryModal> {
    clear_resource_deletion_confirmation(world, owner);
    let title = world.resource::<I18n>().t(title);
    let dialog = popup::ordinary_modal(world, owner, opener, "catalog-correction", title, description)?;
    let panel = world.get::<ds::ModalParts>(dialog.root)?.dialog;
    world.entity_mut(panel).insert(ClassList::new(
        "dialog ly-standard-dialog ordinary-action-dialog version-editor",
    ));
    world
        .entity_mut(dialog.root)
        .insert(Owner(owner))
        .observe(ds::choice_navigation);
    Some(dialog)
}

pub(super) fn picker(world: &mut World, owner: Entity, opener: Entity, entry: &Entry) -> Option<Picker> {
    let i18n = world.resource::<I18n>().clone();
    let caption = join(&[&entry.basis.title, &entry.basis.artist, &edition_facts(&i18n, entry)]);
    let dialog = open(world, owner, opener, "catalog-position-choose", Some(caption))?;
    dialog.close_button(world);
    let shell = world.get::<ChildOf>(dialog.slots.body)?.parent();
    let search_bar = world.spawn((Node::default(), ClassList::new("version-query"))).id();
    world.entity_mut(shell).insert_children(1, &[search_bar]);
    let label = i18n.t("catalog-position-query");
    let mut props = crate::ui::widget::user_text_input::search();
    props.placeholder = label.clone();
    let input = world
        .spawn((
            ChildOf(search_bar),
            ds::ChoiceItem,
            crate::ui::widget::track_filter::editor(label, props),
        ))
        .id();
    let [previous, next] = ["catalog-position-prev", "catalog-position-next"].map(|key| {
        world
            .spawn((
                ChildOf(dialog.slots.footer),
                Control(owner),
                ds::labelled_button(i18n.t(key), ButtonKind::Secondary, None),
            ))
            .id()
    });
    let picker = Picker {
        input,
        source: entry.selection.clone(),
        results: result_list(world, dialog.slots.body),
        footer: dialog.slots.footer,
        previous,
        next,
    };
    world
        .entity_mut(input)
        .insert((
            search::Field::new(owner, picker.clone()),
            crate::ui::widget::track_filter::SearchDebounceTimer::default(),
        ))
        .observe(ds::choice_search_keys(picker.results));
    world.entity_mut(dialog.root).insert(ds::ModalInitialFocus(input));
    ui_widget::focus::set_display(world, picker.footer, Display::None, input);
    Some(picker)
}

pub(super) fn restore_title(world: &mut World, owner: Entity) {
    if let Some(panel) = world
        .get::<Editing>(owner)
        .and_then(|e| world.get::<ds::ModalParts>(e.0))
        .map(|p| p.dialog)
    {
        let title = world.resource::<I18n>().t("catalog-position-choose");
        if let Some(mut node) = world.get_mut::<AccessibilityNode>(panel) {
            node.set_label(title);
        }
    }
}

fn review_page(world: &mut World, owner: Entity, focus: Entity) -> Option<ds::DialogShell> {
    let root = world.get::<Editing>(owner)?.0;
    let panel = world.get::<ds::ModalParts>(root)?.dialog;
    let previous = world.get::<Children>(panel)?.first().copied()?;
    let page = match world.spawn_scene(ds::dialog_shell((), (), ())) {
        Ok(mut page) => page.insert(ChildOf(panel)).id(),
        Err(error) => {
            error!(?error, "could not mount version review");
            warn_user(world, "catalog-position-failed");
            return None;
        }
    };
    let slots = world.get::<ds::DialogShell>(page)?.clone();
    let i18n = world.resource::<I18n>();
    let label = i18n.t("musiclist-detail-back");
    let title = i18n.t("catalog-position-merge-title");
    let icon = world
        .resource::<crate::plugin::svg_icon::ResSvgIcons>()
        .icons
        .arrow_left();
    if let Some(mut node) = world.get_mut::<AccessibilityNode>(panel) {
        node.set_label(title.clone());
    }
    let back = world
        .spawn((
            ChildOf(slots.header),
            Control(owner),
            Node::default(),
            Name::new("version-back"),
            Action::Back {
                previous,
                current: page,
                focus,
            },
            ds::icon_button_root(label, ButtonKind::Ghost),
            children![ds::button_icon(icon)],
        ))
        .id();
    popup::style_dialog_page(world, &slots, title, None);
    ui_widget::focus::set_display(world, previous, Display::None, back);
    if let Some(mut input) = world.get_resource_mut::<InputFocus>() {
        input.set(back, FocusCause::Navigated);
    }
    Some(slots)
}

fn group<'a>(
    world: &mut World,
    owner: Entity,
    parent: Entity,
    i18n: &I18n,
    key: &str,
    entries: impl IntoIterator<Item = &'a Entry>,
    shared: bool,
) {
    let body = world
        .spawn((ChildOf(parent), column(), ClassList::new("version-group")))
        .id();
    let label = note(world, body, i18n.t(key));
    world.entity_mut(label).insert(ClassList::new("version-heading"));
    for entry in entries {
        version::review_entry(world, owner, body, i18n, entry, shared);
    }
}

pub(super) fn review(
    world: &mut World,
    owner: Entity,
    focus: Entity,
    current: &Group,
    selected: &Entry,
    target: Option<&Group>,
) {
    let source = selected.selection.clone();
    let remaining = || current.entries.iter().filter(|e| e.selection != source);
    let Some(slots) = (if target.is_some() {
        review_page(world, owner, focus)
    } else {
        open(world, owner, focus, "catalog-position-split-title", None).map(|dialog| dialog.slots)
    }) else {
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let kept: Vec<_> = target.map_or_else(|| remaining().collect(), |g| g.entries.iter().collect());
    let label = release(selected);
    let shared = !label.is_empty() && kept.iter().all(|e| release(e) == label);
    if shared {
        version::song(world, owner, slots.body, selected);
    }
    let comparison = world
        .spawn((
            ChildOf(slots.body),
            Node::default(),
            ClassList::new(if shared {
                "version-comparison same-release"
            } else {
                "version-comparison"
            }),
        ))
        .id();
    group(
        world,
        owner,
        comparison,
        &i18n,
        if target.is_some() {
            "music-detail-moving"
        } else {
            "music-detail-splitting"
        },
        [selected],
        shared,
    );
    if target.is_some() && !shared {
        let arrow = world
            .resource::<crate::plugin::svg_icon::ResSvgIcons>()
            .icons
            .arrow_left();
        world
            .spawn((
                ChildOf(comparison),
                UiTransform::from_rotation(Rot2::radians(std::f32::consts::PI)),
                ds::button_icon(arrow),
            ))
            .insert(ClassList::new("version-direction"));
    }
    group(
        world,
        owner,
        comparison,
        &i18n,
        "music-detail-keep-target",
        kept,
        shared,
    );
    if target.is_some() && current.entries.len() > 1 {
        group(
            world,
            owner,
            slots.body,
            &i18n,
            "music-detail-remaining",
            remaining(),
            shared && remaining().all(|e| release(e) == label),
        );
    }
    let (key, edit, explanation) = if let Some(first) = target.and_then(|t| t.entries.first()) {
        (
            "catalog-position-confirm-merge",
            Correction::Merge {
                source,
                target: first.selection.clone(),
            },
            if shared {
                "music-detail-merge-note"
            } else {
                "music-detail-association-only"
            },
        )
    } else {
        (
            "catalog-position-confirm-split",
            Correction::Split { source },
            "music-detail-split-note",
        )
    };
    let footer = world
        .spawn((
            ChildOf(slots.footer),
            Node::default(),
            ClassList::new("version-review-footer"),
        ))
        .id();
    note(world, footer, i18n.t(explanation));
    let actions = row(world, footer);
    button(world, owner, actions, "cancel", Action::Cancel);
    button(world, owner, actions, key, Action::Confirm(edit));
}
