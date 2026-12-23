//! Collected versions use the same keyset query and filtering as Songs.
//! Keep cursors on the pager, scoped to one keyword and open dialog.
use super::*;
use crate::{
    invoke_sender::InvokeSender,
    ui::widget::track_filter::{SearchDebounceTimer, SearchLoadingContent},
};
use lianyin_share::structs::{
    invoke::GetLibraryMusicsInvoke,
    music_list::{SortField, SortOrder},
    query::{GetLibraryMusicsQuery, MusicCursor},
};

#[derive(Clone, Default)]
pub(in crate::ui::widget::music_detail_dialog) struct Page {
    keyword: String,
    history: Vec<MusicCursor>,
}

impl Page {
    pub(super) async fn fetch(&self, sender: &InvokeSender) -> anyhow::Result<PaginatedMusics> {
        let page = sender
            .get_library_musics(GetLibraryMusicsInvoke {
                query: GetLibraryMusicsQuery {
                    personal: false,
                    library_id: String::new(),
                    cursor: self.history.last().cloned(),
                    limit: PAGE,
                    sort_by: SortField::Title,
                    sort_order: SortOrder::Asc,
                    has_file: false,
                    include_total: false,
                },
                filter: self.keyword.clone(),
            })
            .await?;
        anyhow::ensure!(
            !page.has_more || page.next_cursor.is_some() && page.next_cursor.as_ref() != self.history.last(),
            "catalog page did not advance"
        );
        Ok(page)
    }
}

#[derive(Component)]
pub(super) struct Field {
    owner: Entity,
    picker: Picker,
    keyword: String,
}

impl Field {
    pub(super) fn new(owner: Entity, picker: Picker) -> Self {
        Self {
            owner,
            picker,
            keyword: String::new(),
        }
    }
}

pub(super) fn watch(
    mut fields: Query<(Ref<ui_widget::TextInputValue>, &mut Field, &mut SearchDebounceTimer)>,
    details: Query<&MusicDetailState>,
    demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
    mut commands: Commands,
) {
    let Some(mut demand) = demand else { return };
    for (value, mut field, mut timer) in &mut fields {
        if value.is_changed()
            && let Ok(keyword) = lianyin_share::user_text::normalize_search(&value.0)
            && keyword != field.keyword
        {
            field.keyword = keyword;
            timer.schedule();
            let picker = field.picker.clone();
            commands.queue(move |world: &mut World| {
                if world.get::<Field>(picker.input).is_some() && !SearchLoadingContent::shown(world, picker.results) {
                    clear_results(world, &picker);
                    ui_widget::focus::set_display(world, picker.footer, Display::None, picker.results);
                    let label = note(world, picker.results, world.resource::<I18n>().t("search-loading"));
                    world.entity_mut(label).insert(SearchLoadingContent);
                }
            });
        }
        if timer.pending() && details.get(field.owner).is_ok_and(|s| !s.busy) && timer.ready(&mut demand) {
            let query = Page {
                keyword: field.keyword.clone(),
                history: vec![],
            };
            let picker = field.picker.clone();
            let owner = field.owner;
            commands.queue(move |world: &mut World| {
                if world.get::<Field>(picker.input).is_some() {
                    request(world, owner, Request::Search(picker, query));
                }
            });
        }
    }
}

fn clear_results(world: &mut World, picker: &Picker) {
    if world.get_entity(picker.results).is_err() {
        return;
    }
    if let Some(parent) = world.get::<ChildOf>(picker.results).map(ChildOf::parent)
        && let Some(preview) = world
            .get::<Children>(parent)
            .and_then(|children| children.iter().find(|e| world.get::<PreviewFooter>(*e).is_some()))
    {
        ui_widget::focus::set_display(world, picker.results, Display::Flex, picker.results);
        ui_widget::focus::leave_subtree(world, preview, picker.results);
        world.entity_mut(preview).despawn();
    }
    ui_widget::focus::leave_subtree(world, picker.results, picker.results);
    world.entity_mut(picker.results).despawn_children();
}

pub(super) fn render(
    world: &mut World,
    owner: Entity,
    picker: Picker,
    query: Page,
    page: anyhow::Result<PaginatedMusics>,
) {
    if world
        .get::<Field>(picker.input)
        .is_none_or(|field| field.keyword != query.keyword)
    {
        return;
    }
    if let Some(root) = world.get::<Editing>(owner).map(Editing::root) {
        world.entity_mut(root).remove::<version::Preview>();
    }
    clear_results(world, &picker);
    if let Some(parent) = world.get::<ChildOf>(picker.results).map(ChildOf::parent) {
        world.entity_mut(parent).insert(ScrollPosition::default());
    }
    let Ok(mut page) = page else {
        note(world, picker.results, world.resource::<I18n>().t("search-failed"));
        let footer = picker.footer;
        let retry = button(
            world,
            owner,
            picker.results,
            "search-retry",
            Action::Page { picker, query },
        );
        ui_widget::focus::set_display(world, footer, Display::None, retry);
        return;
    };
    let Some(state) = live_detail(world, owner) else { return };
    // Two releases may share one file. Only members of the source group are excluded.
    if let Some(group) = state
        .detail
        .positions
        .iter()
        .find(|group| group.entries.iter().any(|entry| entry.selection == picker.source))
    {
        page.items.retain(|item| {
            !item.selection.as_ref().is_some_and(|selection| {
                group
                    .entries
                    .iter()
                    .any(|entry| entry.selection.member_id == selection.member_id)
            })
        });
        if query.keyword.is_empty()
            && let Some(source) = group.entries.iter().find(|entry| entry.selection == picker.source)
        {
            page.items
                .sort_by_key(|item| item.title != source.basis.title || item.artist != source.basis.artist);
        }
    }
    if page.items.is_empty() {
        note(world, picker.results, world.resource::<I18n>().t("search-no-results"));
    } else {
        let grid = world.spawn((ChildOf(picker.results), ds::choice_group())).id();
        for item in page.items {
            result_row(
                world,
                owner,
                grid,
                item.title,
                join(&[&item.artist, &item.album, &item.quality]),
                item.cover_hash,
                Action::Preview {
                    music: item.id,
                    picker: picker.clone(),
                },
            );
        }
    }
    update_pager(world, &picker, query, page.next_cursor.filter(|_| page.has_more));
}

// Keep the focused button alive across replies. At either end show its
// replacement before handing it focus, even when there are only two pages.
fn update_pager(world: &mut World, picker: &Picker, mut query: Page, next: Option<MusicCursor>) {
    let has_previous = !query.history.is_empty();
    if !has_previous && next.is_none() {
        ui_widget::focus::set_display(world, picker.footer, Display::None, picker.results);
        return;
    }
    ui_widget::focus::set_display(world, picker.footer, Display::Flex, picker.results);
    if has_previous {
        let mut previous = query.clone();
        previous.history.pop();
        world.entity_mut(picker.previous).insert(Action::Page {
            picker: picker.clone(),
            query: previous,
        });
        ui_widget::focus::set_display(world, picker.previous, Display::Flex, picker.results);
    }
    if let Some(cursor) = next {
        query.history.push(cursor);
        world.entity_mut(picker.next).insert(Action::Page {
            picker: picker.clone(),
            query,
        });
        ui_widget::focus::set_display(world, picker.next, Display::Flex, picker.results);
    } else {
        ui_widget::focus::set_display(world, picker.next, Display::None, picker.previous);
    }
    if !has_previous {
        ui_widget::focus::set_display(world, picker.previous, Display::None, picker.next);
    }
}
