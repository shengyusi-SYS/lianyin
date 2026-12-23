//! The file detail owns the data and revision. The correction dialog only
//! selects a target and previews the entries before submitting that revision.
use super::*;
use crate::{i18n::I18n, ui::source_label::SourceLabel};
use bevy::text::LineBreak;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{
        CatalogEditOutcome, CatalogPositionDetail as Group, CatalogPositionEntry as Entry,
        CatalogPositionLocation as Location, CatalogPositionSelection as Selection,
        CorrectCatalogPositionInvoke as Correction,
    },
    query::PaginatedMusics,
};
use ui_widget::design_system::ButtonKind;

const PAGE: u32 = 6;

#[derive(Component)]
struct Control(Entity);

mod editor;
mod search;
mod version;
use editor::Editing;
use version::{edition_facts, join, release};

#[derive(Component)]
struct PreviewFooter(Option<Entity>);

#[derive(Component, Clone)]
pub(super) enum Action {
    Merge(Selection),
    Split(Selection),
    Save(Selection),
    Page {
        picker: Picker,
        query: search::Page,
    },
    Preview {
        music: MusicId,
        picker: Picker,
    },
    Keep {
        source: Selection,
        group: Group,
    },
    Confirm(Correction),
    Back {
        previous: Entity,
        current: Entity,
        focus: Entity,
    },
    Cancel,
}

#[derive(Clone)]
pub(super) struct Picker {
    input: Entity,
    source: Selection,
    results: Entity,
    footer: Entity,
    previous: Entity,
    next: Entity,
}

pub(super) fn install(app: &mut App) {
    app.add_systems(Update, search::watch)
        .add_observer(activate)
        .add_observer(
            |ev: On<crate::ui::ui_event::CatalogPositionsChanged>,
             open: Query<(), With<MusicDetailState>>,
             mut commands: Commands| {
                if open.is_empty() {
                    return;
                }
                let ids = ev.0.clone();
                commands.queue(move |world: &mut World| reload_affected(world, |id| ids.contains(id)));
            },
        );
}

pub(super) fn column() -> Node {
    Node {
        min_width: Val::ZERO,
        flex_direction: FlexDirection::Column,
        row_gap: px(10),
        flex_shrink: 0.,
        ..default()
    }
}

fn note(world: &mut World, parent: Entity, value: String) -> Entity {
    world
        .spawn((
            ChildOf(parent),
            Text::new(value),
            TextLayout::linebreak(LineBreak::WordOrCharacter),
            ClassList::new("ordinary-track-notice"),
        ))
        .id()
}

fn row(world: &mut World, parent: Entity) -> Entity {
    world
        .spawn((
            ChildOf(parent),
            Node::default(),
            ClassList::new("ordinary-track-file-actions"),
        ))
        .id()
}

fn button(world: &mut World, owner: Entity, parent: Entity, key: &str, action: Action) -> Entity {
    let kind = match action {
        Action::Confirm(_) => ButtonKind::Primary,
        Action::Cancel | Action::Split(_) => ButtonKind::Ghost,
        _ => ButtonKind::Secondary,
    };
    let label = world.resource::<I18n>().t(key);
    world
        .spawn((
            ChildOf(parent),
            Control(owner),
            action,
            ds::labelled_button(label, kind, None),
        ))
        .id()
}

pub(super) fn sync_controls(world: &mut World, owner: Entity, busy: bool) {
    let controls: Vec<_> = world
        .query::<(Entity, &Control)>()
        .iter(world)
        .filter_map(|(id, ctrl)| (ctrl.0 == owner).then_some(id))
        .collect();
    for id in controls {
        presentation::set_disabled(world, id, busy);
    }
}

fn clear(world: &mut World, owner: Entity, container: Entity) {
    let Some(close) = live_detail(world, owner).map(|state| state.view.close) else {
        return;
    };
    ui_widget::focus::leave_subtree(world, container, close);
    world.entity_mut(container).despawn_children();
}

pub(super) use editor::cancel_edit;

pub(super) fn render(world: &mut World, owner: Entity) {
    cancel_edit(world, owner);
    let Some(mut state) = world.get_mut::<MusicDetailState>(owner) else {
        return;
    };
    state.position_preview.clear();
    let view = state.view;
    let body = view.position_body;
    let groups = state.detail.positions.clone();
    let visible = !state.unmaterialized_remote && groups.iter().any(|group| !group.entries.is_empty());
    clear(world, owner, body);
    ui_widget::focus::set_display(
        world,
        view.positions,
        if visible { Display::Flex } else { Display::None },
        view.close,
    );
    if !visible {
        return;
    }
    let i18n = world.resource::<I18n>().clone();
    let mut first = true;
    for group in groups {
        let shared = version::common_release(&group.entries);
        if shared {
            note(world, body, release(&group.entries[0]));
        }
        for entry in &group.entries {
            let panel = world
                .spawn((
                    ChildOf(body),
                    Node::default(),
                    ClassList::new(if first {
                        "version-summary"
                    } else {
                        "version-summary version-separated"
                    }),
                ))
                .id();
            first = false;
            version::summary(world, panel, &i18n, entry, shared);
            let actions = row(world, panel);
            button(
                world,
                owner,
                actions,
                "catalog-position-merge",
                Action::Merge(entry.selection.clone()),
            );
            if group.entries.len() > 1 {
                button(
                    world,
                    owner,
                    actions,
                    "catalog-position-split",
                    Action::Split(entry.selection.clone()),
                );
            }
            if entry.save_to_library.is_some() {
                button(
                    world,
                    owner,
                    actions,
                    if matches!(entry.save_to_library, Some(SaveToLibraryInvoke::Existing { .. })) {
                        "music-detail-link-existing"
                    } else {
                        "audio-cache-save"
                    },
                    Action::Save(entry.selection.clone()),
                );
            }
        }
    }
}

fn activate(ev: On<TapActivate>, controls: Query<&Control, With<Action>>, mut commands: Commands) {
    let id = ev.entity;
    let Ok(&Control(owner)) = controls.get(id) else { return };
    commands.queue(move |world: &mut World| {
        let Some(state) = live_detail(world, owner).filter(|s| !s.busy && !s.unmaterialized_remote) else {
            return;
        };
        if !ui_widget::focus::is_displayed(world, id) {
            return;
        }
        let Some(action) = world.get::<Action>(id).cloned() else {
            return;
        };
        match action {
            Action::Cancel => world.trigger(ds::RequestClose { source: id }),
            Action::Back {
                previous,
                current,
                focus,
            } => {
                if world.get_entity(previous).is_err() || world.get_entity(current).is_err() {
                    return;
                }
                if world.get::<ds::DialogShell>(previous).is_some() {
                    editor::restore_title(world, owner);
                }
                if let Some(&PreviewFooter(Some(footer))) = world.get::<PreviewFooter>(current) {
                    ui_widget::focus::set_display(world, footer, Display::Flex, focus);
                }
                ui_widget::focus::set_display(world, previous, Display::Flex, focus);
                ui_widget::focus::leave_subtree(world, current, focus);
                world.entity_mut(current).despawn();
                if let Some(mut input) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                    input.set(focus, bevy::input_focus::FocusCause::Navigated);
                }
            }
            Action::Save(source) => {
                if let Some(request) = state
                    .detail
                    .positions
                    .iter()
                    .flat_map(|g| &g.entries)
                    .find(|e| e.selection == source)
                    .and_then(|e| e.save_to_library.clone())
                {
                    save_detail(world, owner, request);
                }
            }
            Action::Merge(source) => choose(world, owner, source, id),
            Action::Split(source) => confirm(world, owner, source, None, id),
            Action::Keep { source, group } => confirm(world, owner, source, Some(group), id),
            Action::Page { picker, query } => request(world, owner, Request::Search(picker, query)),
            Action::Preview { music, picker } => {
                if let Some(mut state) = world.get_mut::<MusicDetailState>(owner) {
                    state.position_preview = vec![music.clone()];
                }
                request(world, owner, Request::Preview(picker, music, id));
            }
            Action::Confirm(edit) => request(world, owner, Request::Correct(edit)),
        }
    });
}

fn choose(world: &mut World, owner: Entity, source: Selection, opener: Entity) {
    let Some(state) = live_detail(world, owner) else { return };
    let groups = state.detail.positions.clone();
    let Some(entry) = groups
        .iter()
        .flat_map(|g| &g.entries)
        .find(|e| e.selection == source)
        .cloned()
    else {
        return;
    };
    let Some(picker) = editor::picker(world, owner, opener, &entry) else {
        return;
    };
    // Alternate releases of the same file can be absent from the catalog page.
    if !targets(world, owner, &picker, groups, false) {
        request(world, owner, Request::Search(picker, search::Page::default()));
    }
}

fn result_list(world: &mut World, parent: Entity) -> Entity {
    world.spawn((ChildOf(parent), column())).id()
}

fn result_row(
    world: &mut World,
    owner: Entity,
    grid: Entity,
    title: String,
    detail: String,
    cover: String,
    action: Action,
) {
    use crate::ui::widget::catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback};
    let icons = &world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons;
    let fallback = icons.music();
    let arrow = icons.chevron_right();
    world.spawn((
        ChildOf(grid),
        Control(owner),
        action,
        ds::choice_button(),
        Name::new("version-choice"),
        children![
            (
                CatalogCover::new(cover, None),
                CatalogCoverCrop::default(),
                Node::default(),
                ClassList::new("ly-choice-icon"),
                bevy::picking::Pickable::IGNORE,
                children![(CatalogCoverFallback, ds::button_icon(fallback))]
            ),
            ds::choice_copy(title, detail),
            ds::button_icon(arrow),
        ],
    ));
}

fn targets(world: &mut World, owner: Entity, picker: &Picker, mut groups: Vec<Group>, searched: bool) -> bool {
    if let Some(source) = live_detail(world, owner).and_then(|s| {
        s.detail
            .positions
            .iter()
            .flat_map(|group| &group.entries)
            .find(|e| e.selection == picker.source)
    }) {
        groups.sort_by_key(|group| {
            !group
                .entries
                .iter()
                .any(|e| e.basis.title == source.basis.title && e.basis.artist == source.basis.artist)
        });
    }
    let i18n = world.resource::<I18n>().clone();
    let mut grid = None;
    for group in groups {
        let Some(first) = group.entries.first() else { continue };
        if group
            .entries
            .iter()
            .any(|e| e.selection.member_id == picker.source.member_id)
        {
            continue;
        }
        let grid = *grid.get_or_insert_with(|| world.spawn((ChildOf(picker.results), ds::choice_group())).id());
        let title = release(first);
        let detail = group
            .entries
            .iter()
            .map(|entry| {
                let mut facts = edition_facts(&i18n, entry);
                if release(entry) != title {
                    facts = join(&[&release(entry), &facts]);
                }
                facts
            })
            .collect::<Vec<_>>()
            .join("\n");
        result_row(
            world,
            owner,
            grid,
            title,
            detail,
            version::cover(world, owner, first),
            Action::Keep {
                source: picker.source.clone(),
                group,
            },
        );
    }
    if grid.is_none() && searched {
        note(world, picker.results, i18n.t("catalog-position-no-target"));
    }
    grid.is_some()
}

fn confirm(world: &mut World, owner: Entity, source: Selection, target: Option<Group>, focus: Entity) {
    let Some(state) = live_detail(world, owner) else { return };
    let Some(current) = state
        .detail
        .positions
        .iter()
        .find(|g| g.entries.iter().any(|e| e.selection == source))
        .cloned()
    else {
        return;
    };
    let Some(selected) = current.entries.iter().find(|e| e.selection == source) else {
        return;
    };
    editor::review(world, owner, focus, &current, selected, target.as_ref());
}

enum Request {
    Search(Picker, search::Page),
    Preview(Picker, MusicId, Entity),
    Correct(Correction),
}

enum Reply {
    Search(Picker, search::Page, anyhow::Result<PaginatedMusics>),
    Preview(Picker, MusicId, Entity, anyhow::Result<Box<MusicFileDetail>>),
    Correct(anyhow::Result<CatalogEditOutcome>),
}

fn request(world: &mut World, owner: Entity, request: Request) {
    let Some(mut state) = world.get_mut::<MusicDetailState>(owner) else {
        return;
    };
    state.generation += 1;
    state.busy = true;
    let generation = state.generation;
    presentation::sync_controls(world, owner);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match request {
            Request::Search(picker, query) => {
                let page = query.fetch(&ivk).await;
                Reply::Search(picker, query, page)
            }
            Request::Preview(picker, music, id) => {
                let detail = ivk
                    .get_music_file_detail(GetMusicFileDetailInvoke {
                        target: MusicFileDetailTarget::Music(music.clone()),
                        original_id: None,
                    })
                    .await;
                Reply::Preview(picker, music, id, detail.map(Box::new))
            }
            Request::Correct(edit) => Reply::Correct(ivk.correct_catalog_position(edit).await),
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| finish(world, owner, generation, result));
        Ok(queue)
    }));
}

fn warn_user(world: &mut World, key: &str) {
    let message = world.resource::<I18n>().t(key);
    world.commands().trigger(ui_widget::ShowToast::warning(message));
}

fn finish(world: &mut World, owner: Entity, generation: u64, result: Reply) {
    if live_detail(world, owner).is_none_or(|state| state.generation != generation) {
        return;
    }
    let editing = world.get::<Editing>(owner).is_some();
    let stale_preview = matches!(&result, Reply::Preview(_, _, id, _) if world.get::<Action>(*id).is_none());
    let Some(mut state) = world.get_mut::<MusicDetailState>(owner) else {
        return;
    };
    state.busy = false;
    let mut reload = std::mem::take(&mut state.pending_reload);
    let target = detail_target(&state);
    match result {
        Reply::Correct(Ok(outcome)) => {
            reload = true;
            if outcome == CatalogEditOutcome::Stale {
                warn_user(world, "catalog-position-stale");
            } else {
                let message = world.resource::<I18n>().t("catalog-position-updated");
                world.commands().trigger(ui_widget::ShowToast::success(message));
            }
        }
        Reply::Correct(Err(_)) => warn_user(world, "catalog-position-failed"),
        _ if reload || !editing => {}
        Reply::Search(picker, query, page) => {
            state.position_preview.clear();
            search::render(world, owner, picker, query, page);
        }
        // Changing the query retires the old rows while their read is in flight.
        Reply::Preview(..) if stale_preview => state.position_preview.clear(),
        Reply::Preview(_, _, _, Err(_)) => warn_user(world, "catalog-position-failed"),
        Reply::Preview(picker, music, id, Ok(mut detail)) => {
            let groups = std::mem::take(&mut detail.positions);
            state.position_preview = std::iter::once(music)
                .chain(groups.iter().flat_map(|g| &g.entries).map(|e| e.music_id.clone()))
                .collect();
            if let Some(root) = world.get::<Editing>(owner).map(Editing::root) {
                world.entity_mut(root).insert(version::Preview(detail));
            }
            let Some(parent) = world.get::<ChildOf>(picker.results).map(ChildOf::parent) else {
                presentation::sync_controls(world, owner);
                return;
            };
            let mut groups = groups;
            groups.retain(|group| {
                !group.entries.is_empty()
                    && group
                        .entries
                        .iter()
                        .all(|e| e.selection.member_id != picker.source.member_id)
            });
            if groups.len() == 1 {
                confirm(world, owner, picker.source, groups.pop(), id);
                presentation::sync_controls(world, owner);
                return;
            }
            let preview = result_list(world, parent);
            let choices = Picker {
                results: preview,
                ..picker.clone()
            };
            targets(world, owner, &choices, groups, true);
            let actions = row(world, preview);
            let back = button(
                world,
                owner,
                actions,
                "musiclist-detail-back",
                Action::Back {
                    previous: picker.results,
                    current: preview,
                    focus: id,
                },
            );
            ui_widget::focus::set_display(world, picker.results, Display::None, back);
            let footer = ui_widget::focus::is_displayed(world, picker.footer).then_some(picker.footer);
            ui_widget::focus::set_display(world, picker.footer, Display::None, back);
            world.entity_mut(preview).insert(PreviewFooter(footer));
        }
    }
    if reload {
        start_detail_request(world, owner, target, None);
    } else {
        presentation::sync_controls(world, owner);
    }
}
