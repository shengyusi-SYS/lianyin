//! One user-opened list of the existing local catalog operations.
use super::*;
mod rows;

use bevy::text::LineHeight;
use bevy::ui::InteractionDisabled;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::catalog_metadata::CatalogUpdateSource;
use std::collections::BTreeMap;
use ui_widget::{design_system as ds, focus};

#[derive(Event)]
pub(crate) struct OpenMetadataUpdates;

#[derive(Component)]
struct Inbox {
    generation: uuid::Uuid,
    views: BTreeMap<String, Item>,
    loading: bool,
    busy: bool,
    failed: bool,
    rows: Entity,
    all: Entity,
    list_head: Entity,
    pending_count: Entity,
    done: Entity,
    reload: Entity,
    status: Entity,
    status_box: Entity,
    empty_icon: Entity,
    selection: Entity,
    selection_label: Entity,
    actions: [Entity; 2],
}

/// The inbox never displays individual differences. The detail dialog reads
/// them from the operation when opened. Keep only the list projection here.
#[derive(Clone)]
struct Item {
    revision: u64,
    target: CatalogUpdateTarget,
    display_name: String,
    source: CatalogUpdateSource,
    state: ItemState,
    selected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemState {
    Fetching,
    Reviewing(usize),
    Partial { retryable: bool },
    // Retain the revision so that a late list response cannot reopen the row.
    Closed,
}

impl Item {
    fn from_view(view: &CatalogUpdateView) -> Self {
        let state = match view.phase {
            CatalogUpdatePhase::Fetching => ItemState::Fetching,
            CatalogUpdatePhase::Reviewing => ItemState::Reviewing(view.differences.len()),
            CatalogUpdatePhase::Finished
                if !view.failed_scopes.is_empty() || view.counts.failed > 0 || !view.enumeration_complete =>
            {
                ItemState::Partial {
                    retryable: !view.failed_scopes.is_empty(),
                }
            }
            _ => ItemState::Closed,
        };
        Self {
            revision: view.revision,
            target: view.target.clone(),
            display_name: view.display_name.clone(),
            source: view.source.clone(),
            state,
            selected: false,
        }
    }

    fn reviewable(&self) -> bool {
        matches!(self.state, ItemState::Reviewing(count) if count > 0)
    }
}

impl Inbox {
    fn selected(&self) -> impl Iterator<Item = (&String, &Item)> {
        self.views.iter().filter(|(_, item)| item.selected)
    }
}

#[derive(Event)]
struct BatchDecision {
    owner: Entity,
    accept: bool,
}

pub(super) fn register(app: &mut App) {
    app.add_observer(open)
        .add_observer(reload)
        .add_observer(changed)
        .add_observer(presented)
        .add_observer(batch);
}

pub(crate) fn menu_button(icons: crate::plugin::svg_icon::SvgIconsArc, i18n: &I18n, first: impl Scene) -> impl Bundle {
    (
        Name::new("library-toolbar-menu"),
        ds::compact_action_menu(
            i18n.t("player-more"),
            icons.more(),
            bsn_list! {
                @{first}
                -- @ds::menu_item(bsn_list! {
                    @ds::svg_icon(icons.refresh_cw()) ClassList::new("button-icon")
                    -- @ds::label(i18n.t("metadata-updates-title"), false) ClassList::new("button-label")
                })
                on(|_: On<bevy::ui_widgets::Activate>, mut commands: Commands| {
                    commands.trigger(OpenMetadataUpdates);
                })
            },
        ),
    )
}

fn open(
    _: On<OpenMetadataUpdates>,
    mut commands: Commands,
    popup: Query<Entity, With<PopupLayer>>,
    existing: Query<(), With<Inbox>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    if !existing.is_empty() {
        return;
    }
    let Ok(layer) = popup.single() else {
        return;
    };
    let (_, parts) = presentation::window(&mut commands, layer, "catalog-update-dialog");
    let owner = parts.body;
    let title = i18n.t("metadata-updates-title");
    let header_icons = icons.icons.clone();
    let close = i18n.t("close");
    commands
        .entity(parts.header)
        .insert(Children::spawn(SpawnWith(move |header: &mut ChildSpawner| {
            presentation::header(header, title, String::new(), None, header_icons, close)
        })));
    let status_box = commands
        .spawn((
            ChildOf(parts.body),
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                align_items: bevy::ui::AlignItems::Center,
                width: bevy::ui::Val::Percent(100.0),
                row_gap: bevy::ui::Val::Px(18.0),
                column_gap: bevy::ui::Val::Px(18.0),
                padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(44.0)),
                ..Default::default()
            },
        ))
        .id();
    let empty_icon = commands
        .spawn((
            ChildOf(status_box),
            icons.icons.check(),
            bevy::ui::Node {
                width: bevy::ui::Val::Px(24.0),
                height: bevy::ui::Val::Px(24.0),
                ..Default::default()
            },
            ui_widget::ThemeTextColor(tokens::TEXT_MUTED),
        ))
        .id();
    let status = commands
        .spawn((
            ChildOf(status_box),
            presentation::text(i18n.t("zone-clients-loading"), 15.0, tokens::TEXT_SECONDARY),
            TextLayout::justify(Justify::Center),
            LineHeight::Px(21.0),
        ))
        .id();
    let list_head = commands
        .spawn((
            ChildOf(parts.body),
            ClassList::new("catalog-update-head"),
            bevy::ui::Node {
                align_items: bevy::ui::AlignItems::Center,
                justify_content: bevy::ui::JustifyContent::SpaceBetween,
                row_gap: bevy::ui::Val::Px(12.0),
                column_gap: bevy::ui::Val::Px(12.0),
                width: bevy::ui::Val::Percent(100.0),
                padding: bevy::ui::UiRect::new(
                    bevy::ui::Val::ZERO,
                    bevy::ui::Val::ZERO,
                    bevy::ui::Val::Px(4.0),
                    bevy::ui::Val::Px(12.0),
                ),
                border: bevy::ui::UiRect::bottom(bevy::ui::Val::Px(1.0)),
                ..Default::default()
            },
            ui_widget::ThemeBorderColor(tokens::BORDER),
        ))
        .id();
    let all_label = i18n.t("metadata-updates-select-all");
    let all = commands
        .spawn((
            ChildOf(list_head),
            ClassList::new("catalog-update-all"),
            ui_widget::checkbox(
                observe(
                    move |event: On<bevy::ui_widgets::ValueChange<bool>>, mut commands: Commands| {
                        let checked = event.value;
                        commands.queue(move |world: &mut World| {
                            let Some(mut inbox) = world.get_mut::<Inbox>(owner) else {
                                return;
                            };
                            if inbox.busy || inbox.loading {
                                return;
                            }
                            for item in inbox.views.values_mut() {
                                item.selected = checked && item.reviewable();
                            }
                            rows::sync_checks(world, owner);
                            sync_selection(world, owner);
                        });
                    },
                ),
                Spawn((Text::new(all_label), ThemeTextColor(tokens::TEXT_SECONDARY))),
            ),
        ))
        .id();
    let pending_count = commands
        .spawn((
            ChildOf(list_head),
            presentation::text(String::new(), 12.0, tokens::TEXT_SECONDARY),
        ))
        .id();
    let rows = commands
        .spawn((
            ChildOf(parts.body),
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                width: bevy::ui::Val::Percent(100.0),
                min_width: bevy::ui::Val::Px(0.0),
                ..Default::default()
            },
        ))
        .id();
    let selection = commands
        .spawn((
            ChildOf(parts.footer),
            ClassList::new("catalog-update-selection"),
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: bevy::ui::Val::Percent(0.0),
                min_width: bevy::ui::Val::Px(0.0),
                row_gap: bevy::ui::Val::Px(4.0),
                column_gap: bevy::ui::Val::Px(4.0),
                ..Default::default()
            },
        ))
        .id();
    let selection_label = commands
        .spawn((
            ChildOf(selection),
            presentation::text(String::new(), 13.0, tokens::TEXT_PRIMARY),
        ))
        .id();
    commands.spawn((
        ChildOf(selection),
        presentation::text(i18n.t("metadata-updates-preserve-manual"), 12.0, tokens::TEXT_SECONDARY),
    ));
    let action_group = commands
        .spawn((
            ChildOf(parts.footer),
            ClassList::new("catalog-update-actions"),
            bevy::ui::Node {
                justify_content: bevy::ui::JustifyContent::FlexEnd,
                row_gap: bevy::ui::Val::Px(8.0),
                column_gap: bevy::ui::Val::Px(8.0),
                flex_wrap: bevy::ui::FlexWrap::Wrap,
                ..Default::default()
            },
        ))
        .id();
    let mut actions = Vec::new();
    for (accept, key) in [(false, "metadata-updates-keep"), (true, "metadata-updates-accept")] {
        let kind = if accept {
            ds::ButtonKind::Primary
        } else {
            ds::ButtonKind::Ghost
        };
        actions.push(
            commands
                .spawn((
                    ChildOf(action_group),
                    ds::labelled_button(i18n.t(key), kind, None),
                    InteractionDisabled,
                    observe(move |_: On<TapActivate>, mut commands: Commands| {
                        commands.trigger(BatchDecision { owner, accept });
                    }),
                ))
                .id(),
        );
    }
    let done = commands
        .spawn((
            ChildOf(action_group),
            (
                ui_widget::design_system::labelled_button(
                    (i18n.t("catalog-update-close")).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(|event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose {
                        entity: event.event_target(),
                    });
                }),
            ),
        ))
        .id();
    let reload = commands
        .spawn((
            ChildOf(parts.body),
            (
                ui_widget::design_system::labelled_button(
                    (i18n.t("zone-clients-refresh")).into(),
                    ui_widget::design_system::ButtonKind::Ghost,
                    None,
                ),
                observe(move |_: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ReloadMetadataUpdates(owner));
                }),
            ),
        ))
        .id();
    let generation = uuid::Uuid::new_v4();
    commands.entity(owner).insert(Inbox {
        all,
        list_head,
        pending_count,
        done,
        reload,
        generation,
        views: BTreeMap::new(),
        loading: true,
        busy: false,
        failed: false,
        rows,
        status,
        status_box,
        empty_icon,
        selection,
        selection_label,
        actions: [actions[0], actions[1]],
    });
    commands.queue(move |world: &mut World| reconcile(world, owner));
    fetch(owner, generation, &mut commands);
}
#[derive(Event)]
struct ReloadMetadataUpdates(Entity);
fn reload(event: On<ReloadMetadataUpdates>, mut roots: Query<&mut Inbox>, mut commands: Commands) {
    let Ok(mut inbox) = roots.get_mut(event.0) else { return };
    if inbox.busy || inbox.loading {
        return;
    }
    inbox.loading = true;
    inbox.failed = false;
    let owner = event.0;
    let generation = inbox.generation;
    commands.queue(move |world: &mut World| reconcile(world, owner));
    fetch(owner, generation, &mut commands);
}
fn fetch(owner: Entity, generation: uuid::Uuid, commands: &mut Commands) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .list_catalog_updates(lianyin_share::structs::invoke::ListCatalogUpdatesInvoke {})
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Some(mut inbox) = world
                .get_mut::<Inbox>(owner)
                .filter(|inbox| inbox.generation == generation)
            else {
                return;
            };
            inbox.loading = false;
            match result {
                Ok(views) => {
                    for view in views {
                        merge_current(world, owner, view.operation_id.clone(), Item::from_view(&view));
                    }
                }
                Err(error) => {
                    tracing::warn!(%error,"metadata operation list unavailable");
                    inbox.failed = true;
                }
            }
            reconcile(world, owner);
        });
        Ok(queue)
    }));
}

pub(super) fn forget_library_targets(world: &mut World, library_ids: &HashSet<String>) {
    let mut changed = Vec::new();
    for (owner, mut inbox) in world.query::<(Entity, &mut Inbox)>().iter_mut(world) {
        let before = inbox.views.len();
        inbox
            .views
            .retain(|_, item| !matches!(&item.target, CatalogUpdateTarget::Library(id) if library_ids.contains(id)));
        if inbox.views.len() != before {
            changed.push(owner);
        }
    }
    for owner in changed {
        reconcile(world, owner);
    }
}

fn merge_current(world: &mut World, owner: Entity, operation: String, item: Item) -> bool {
    if world.resource::<CatalogUpdateUi>().target_removed(&item.target) {
        return false;
    }
    world
        .get_mut::<Inbox>(owner)
        .is_some_and(|mut inbox| merge(&mut inbox, operation, item))
}

fn merge(inbox: &mut Inbox, operation: String, mut item: Item) -> bool {
    item.selected = item.reviewable();
    if let Some(current) = inbox.views.get_mut(&operation) {
        if current.revision >= item.revision {
            return false;
        }
        if current.reviewable() {
            item.selected &= current.selected;
        }
        *current = item;
    } else {
        if let Some((id, _)) = inbox.views.iter().find(|(_, old)| old.target == item.target) {
            if id > &operation {
                return false;
            }
            let previous = id.clone();
            inbox.views.remove(&previous);
        }
        inbox.views.insert(operation, item);
    }
    true
}

fn presented(event: On<PresentCatalogUpdate>, mut commands: Commands, roots: Query<Entity, With<Inbox>>) {
    deliver(&event.0, &mut commands, &roots);
}
fn changed(event: On<CatalogUpdateChanged>, mut commands: Commands, roots: Query<Entity, With<Inbox>>) {
    deliver(&event.0, &mut commands, &roots);
}
fn deliver(view: &CatalogUpdateView, commands: &mut Commands, roots: &Query<Entity, With<Inbox>>) {
    for owner in roots.iter() {
        let item = Item::from_view(view);
        let operation = view.operation_id.clone();
        commands.queue(move |world: &mut World| {
            if merge_current(world, owner, operation, item) {
                reconcile(world, owner);
            }
        });
    }
}

fn batch(event: On<BatchDecision>, mut inboxes: Query<&mut Inbox>, mut commands: Commands) {
    let owner = event.owner;
    let Ok(mut inbox) = inboxes.get_mut(owner) else { return };
    if inbox.busy || inbox.loading {
        return;
    }
    let views: Vec<_> = inbox.selected().map(|(id, item)| (id.clone(), item.revision)).collect();
    if views.is_empty() {
        return;
    }
    inbox.busy = true;
    inbox.failed = false;
    let generation = inbox.generation;
    let accept = event.accept;
    commands.queue(move |world: &mut World| reconcile(world, owner));
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut results = Vec::new();
        let mut failed = false;
        for (operation_id, view_revision) in views {
            let result = ivk
                .decide_catalog_update(DecideCatalogUpdateInvoke {
                    operation_id,
                    view_revision,
                    decision: if accept {
                        CatalogUpdateDecision::AcceptRemaining
                    } else {
                        CatalogUpdateDecision::KeepRemaining
                    },
                })
                .await;
            match result {
                Ok(view) => results.push(view),
                Err(error) => {
                    tracing::warn!(%error,"metadata batch item was not committed");
                    failed = true;
                }
            }
        }
        let latest = ivk
            .list_catalog_updates(lianyin_share::structs::invoke::ListCatalogUpdatesInvoke {})
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(mut inbox) = world.get_mut::<Inbox>(owner)
                && inbox.generation == generation
            {
                inbox.busy = false;
                inbox.failed = failed || latest.is_err();
                for view in results.into_iter().chain(latest.unwrap_or_default()) {
                    merge_current(world, owner, view.operation_id.clone(), Item::from_view(&view));
                }
            }
            reconcile(world, owner);
        });
        Ok(queue)
    }));
}

fn reconcile(world: &mut World, owner: Entity) {
    let Some(inbox) = world.get::<Inbox>(owner) else { return };
    let (rows, status, status_box, empty_icon, loading, failed) = (
        inbox.rows,
        inbox.status,
        inbox.status_box,
        inbox.empty_icon,
        inbox.loading,
        inbox.failed,
    );
    let mut views: Vec<_> = inbox
        .views
        .iter()
        .filter(|(_, item)| item.state != ItemState::Closed)
        .map(|(id, item)| (id.clone(), item.reviewable()))
        .collect();
    views.sort_by_key(|(_, reviewable)| !reviewable);
    let i18n = world.resource::<I18n>().clone();
    let status_text = if failed {
        i18n.t("metadata-updates-failed")
    } else if loading {
        i18n.t("zone-clients-loading")
    } else if views.is_empty() {
        i18n.t("metadata-updates-empty")
    } else {
        String::new()
    };
    let has_items = !views.is_empty();
    if let Some(mut node) = world.get_mut::<Node>(status_box) {
        let padding = if has_items {
            UiRect::vertical(px(12))
        } else {
            UiRect::new(px(0), px(0), px(44), px(48))
        };
        let align = if has_items {
            AlignItems::FlexStart
        } else {
            AlignItems::Center
        };
        if node.padding != padding {
            node.padding = padding;
        }
        if node.align_items != align {
            node.align_items = align;
        }
    }
    if let Some(mut layout) = world.get_mut::<TextLayout>(status) {
        let next = if has_items { Justify::Left } else { Justify::Center };
        if layout.justify != next {
            layout.justify = next;
        }
    }
    ds::set_flex_visible(world, status_box, !status_text.is_empty());
    ds::set_flex_visible(world, empty_icon, !has_items && !loading && !failed);
    let fallback = ds::containing_dialog(world, owner).unwrap_or(owner);
    focus::set_flex(world, rows, has_items, fallback);
    set_text(world, status, status_text);
    rows::sync(world, owner, rows, views, fallback, &i18n);

    let inbox = world.get::<Inbox>(owner).unwrap();
    let (all, list_head, pending_count, selection, done, reload, actions, busy) = (
        inbox.all,
        inbox.list_head,
        inbox.pending_count,
        inbox.selection,
        inbox.done,
        inbox.reload,
        inbox.actions,
        inbox.busy,
    );
    let count = sync_selection(world, owner);
    ds::set_disabled(world, all, busy || loading || count == 0);
    focus::set_flex(world, list_head, count > 0, fallback);
    let mut pending_args = fluent_bundle::FluentArgs::new();
    pending_args.set("count", count as i64);
    set_text(
        world,
        pending_count,
        i18n.t_args("metadata-updates-pending", &pending_args),
    );
    focus::set_flex(world, done, count == 0 && !busy, fallback);
    focus::set_flex(world, reload, failed, fallback);
    ds::set_disabled(world, reload, busy || loading);
    for action in actions {
        focus::set_flex(world, action, count > 0, fallback);
    }
    ds::set_flex_visible(world, selection, count > 0);
}

fn sync_selection(world: &mut World, owner: Entity) -> usize {
    let inbox = world.get::<Inbox>(owner).unwrap();
    let (all, selection_label, actions, busy) = (inbox.all, inbox.selection_label, inbox.actions, inbox.busy);
    let (mut total, mut selected_count) = (0, 0_usize);
    for item in inbox.views.values().filter(|item| item.reviewable()) {
        total += 1;
        selected_count += usize::from(item.selected);
    }
    let complete = total > 0 && selected_count == total;
    ds::set_checked(world, all, complete);
    let indeterminate = selected_count > 0 && !complete;
    if world.get::<ui_widget::CheckboxIndeterminate>(all).is_some() != indeterminate {
        if indeterminate {
            world.entity_mut(all).insert(ui_widget::CheckboxIndeterminate);
        } else {
            world.entity_mut(all).remove::<ui_widget::CheckboxIndeterminate>();
        }
    }
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", selected_count as i64);
    let caption = world.resource::<I18n>().t_args("metadata-updates-selected", &args);
    set_text(world, selection_label, caption);
    for action in actions {
        ds::set_disabled(world, action, busy || selected_count == 0);
    }
    total
}

fn retry(world: &mut World, owner: Entity, operation_id: String, revision: u64) {
    let Some(mut inbox) = world.get_mut::<Inbox>(owner) else {
        return;
    };
    if inbox.busy
        || inbox.loading
        || !inbox.views.get(&operation_id).is_some_and(|current| {
            current.revision == revision && matches!(current.state, ItemState::Partial { retryable: true })
        })
    {
        return;
    }
    inbox.busy = true;
    let generation = inbox.generation;
    reconcile(world, owner);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .retry_catalog_update(RetryCatalogUpdateInvoke {
                operation_id,
                request_id: uuid::Uuid::now_v7().to_string(),
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(mut inbox) = world.get_mut::<Inbox>(owner)
                && inbox.generation == generation
            {
                inbox.busy = false;
                // Publish only after this inbox has consumed the reply. Its own
                // event then deduplicates by revision, just like an earlier Emit.
                if let Ok(view) = &result {
                    merge_current(world, owner, view.operation_id.clone(), Item::from_view(view));
                }
                reconcile(world, owner);
            }
            match result {
                Ok(view) => world.trigger(PresentCatalogUpdate(view)),
                Err(error) => {
                    tracing::debug!(%error, "catalog retry unavailable");
                    world.commands().trigger(WarningEvent {
                        i18n_key: "catalog-update-retry-unavailable".to_string(),
                        args: Default::default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
}

fn set_text(world: &mut World, entity: Entity, value: String) {
    if let Some(mut text) = world.get_mut::<Text>(entity)
        && text.0 != value
    {
        text.0 = value;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Tasks, app, view};
    use super::rows::InboxRow;
    use super::*;
    use bevy::ui::Checked;
    use lianyin_share::structs::{catalog_metadata::CatalogUpdateFailedScope, invoke::Ivk};

    // T2: the actual window reads unseen operations through Invoke, keeps row
    // identity on Emit, then commits its selected batch through the same owner.
    #[tokio::test]
    async fn metadata_inbox_loads_unvisited_scopes_and_keeps_rows_until_batch_commit() {
        let mut app = app();
        app.add_plugins((ui_widget::CheckboxPlugin, bevy::ui_widgets::CheckboxPlugin));
        app.world_mut().trigger(OpenMetadataUpdates);
        app.world_mut().flush();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut first = view("a", 1, CatalogUpdatePhase::Reviewing);
        let mut second = view("b", 1, CatalogUpdatePhase::Fetching);
        for scope in [&mut first, &mut second] {
            let mut current = CatalogMetadata::default();
            current.meta.title = "Original".into();
            let mut incoming = current.clone();
            incoming.meta.title = "Updated".into();
            scope.differences.push(CatalogMetadataDifference {
                music_id: MusicId::new(),
                remote_music_id: MusicId::new(),
                current,
                incoming,
                known_empty_groups: Vec::new(),
                groups: vec![lianyin_share::structs::catalog_metadata::CatalogGroupDifference {
                    group: MetadataGroup::Title,
                    protected: false,
                }],
            });
        }
        let answer = vec![first.clone(), second.clone()];
        let responder = tokio::spawn(async move {
            let Some(Ivk::ListCatalogUpdates(reply, _)) = rx.recv().await else {
                panic!("opening must query the full local operation list")
            };
            reply.send(Ok(answer)).unwrap();
        });
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx: tx })
            .await
            .unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        let owner = app
            .world_mut()
            .query_filtered::<Entity, With<Inbox>>()
            .single(app.world())
            .unwrap();
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        let rows = inbox.rows;
        let all = inbox.all;
        let done = inbox.done;
        assert_eq!(app.world().get::<Text>(inbox.selection_label).unwrap().0, "1 selected");
        assert_eq!(inbox.selected().count(), 1);
        let initial_rows = app.world().get::<Children>(rows).unwrap().iter().collect::<Vec<_>>();
        let work_row = app.world().get::<InboxRow>(initial_rows[1]).unwrap();
        assert_eq!(work_row.operation, second.operation_id);
        assert_eq!(
            app.world().get::<Node>(work_row.checkbox).unwrap().display,
            Display::None
        );
        assert_eq!(app.world().get::<Node>(work_row.kind).unwrap().display, Display::None);
        assert_eq!(
            app.world().get::<Text>(work_row.detail).unwrap().0,
            "Fetching metadata…"
        );
        second.revision = 2;
        second.phase = CatalogUpdatePhase::Reviewing;
        app.world_mut().trigger(CatalogUpdateChanged(second.clone()));
        app.world_mut().flush();
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        assert_eq!(app.world().get::<Text>(inbox.selection_label).unwrap().0, "2 selected");
        assert_eq!(inbox.selected().count(), 2);
        assert!(app.world().get::<Checked>(all).is_some());
        let original = app.world().get::<Children>(rows).unwrap().iter().collect::<Vec<_>>();
        assert_eq!(original.len(), 2);
        let first_row = app.world().get::<InboxRow>(original[0]).unwrap();
        let heading = app.world().get::<ChildOf>(first_row.title).unwrap().parent();
        assert!(
            app.world()
                .get::<Children>(heading)
                .unwrap()
                .iter()
                .any(|child| { app.world().get::<Text>(child).is_some_and(|text| text.0 == "Library") })
        );
        assert!(
            app.world()
                .get::<Text>(first_row.detail)
                .unwrap()
                .0
                .starts_with("From ")
        );
        let first_checkbox = first_row.checkbox;
        let first_action = first_row.action;
        app.world_mut().trigger(bevy::ui_widgets::ValueChange {
            source: first_checkbox,
            value: false,
            is_final: true,
        });
        app.world_mut().flush();

        app.update();
        assert!(app.world().get::<Checked>(all).is_none());
        assert!(app.world().get::<ui_widget::CheckboxIndeterminate>(all).is_some());
        let outline = app.world().get::<Children>(all).unwrap()[0];
        let mark = app.world().get::<Children>(outline).unwrap()[0];
        let node = app.world().get::<Node>(mark).unwrap();
        assert_eq!((node.width, node.height), (px(8), px(0)));
        assert_eq!(*app.world().get::<Visibility>(mark).unwrap(), Visibility::Inherited);
        assert_eq!(
            app.world().get::<bevy::a11y::AccessibilityNode>(all).unwrap().toggled(),
            Some(accesskit::Toggled::Mixed)
        );
        app.world_mut().trigger(bevy::ui_widgets::ToggleChecked { entity: all });
        app.world_mut().flush();
        app.update();
        assert!(app.world().get::<Checked>(all).is_some());
        assert!(app.world().get::<ui_widget::CheckboxIndeterminate>(all).is_none());
        assert_eq!(app.world().get::<Node>(mark).unwrap().height, px(11));
        assert_eq!(
            app.world().get::<bevy::a11y::AccessibilityNode>(all).unwrap().toggled(),
            Some(accesskit::Toggled::True)
        );
        assert_eq!(app.world().get::<Inbox>(owner).unwrap().selected().count(), 2);
        app.world_mut().trigger(bevy::ui_widgets::ToggleChecked { entity: all });
        app.world_mut().flush();
        app.update();
        assert!(app.world().get::<Inbox>(owner).unwrap().selected().next().is_none());
        assert!(app.world().get::<ui_widget::CheckboxIndeterminate>(all).is_none());
        assert_eq!(*app.world().get::<Visibility>(mark).unwrap(), Visibility::Hidden);
        assert_eq!(
            app.world().get::<bevy::a11y::AccessibilityNode>(all).unwrap().toggled(),
            Some(accesskit::Toggled::False)
        );
        app.world_mut().trigger(bevy::ui_widgets::ToggleChecked { entity: all });
        app.world_mut().flush();
        app.world_mut().trigger(bevy::ui_widgets::ValueChange {
            source: first_checkbox,
            value: false,
            is_final: true,
        });
        app.world_mut().flush();

        first.revision = 2;
        first.display_name = "Updated scope".into();
        app.world_mut().trigger(CatalogUpdateChanged(first.clone()));
        app.world_mut().flush();
        let updated = app.world().get::<InboxRow>(original[0]).unwrap();
        assert_eq!(updated.action, first_action);
        assert_eq!(app.world().get::<Text>(updated.title).unwrap().0, first.display_name);
        assert!(!app.world().get::<Inbox>(owner).unwrap().views[&first.operation_id].selected);
        app.world_mut().trigger(bevy::ui_widgets::ValueChange {
            source: first_checkbox,
            value: true,
            is_final: true,
        });
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<Children>(rows).unwrap().iter().collect::<Vec<_>>(),
            original
        );
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Updated scope")
        );

        app.world_mut().trigger(BatchDecision { owner, accept: false });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let mut finished = Vec::new();
            for expected in [first, second] {
                let Some(Ivk::DecideCatalogUpdate(reply, request)) = rx.recv().await else {
                    panic!("selected batch must use the existing decide contract")
                };
                assert_eq!(request.operation_id, expected.operation_id);
                assert_eq!(request.view_revision, expected.revision);
                assert_eq!(request.decision, CatalogUpdateDecision::KeepRemaining);
                let mut next = expected;
                next.revision += 1;
                next.phase = CatalogUpdatePhase::Finished;
                next.enumeration_complete = true;
                reply.send(Ok(next.clone())).unwrap();
                finished.push(next);
            }
            let Some(Ivk::ListCatalogUpdates(reply, _)) = rx.recv().await else {
                panic!("batch completion must refresh related operations")
            };
            reply.send(Ok(finished)).unwrap();
        });
        let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx: tx })
            .await
            .unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world()
                .get::<Children>(rows)
                .is_none_or(|children| children.is_empty())
        );
        assert_eq!(app.world().get::<Node>(done).unwrap().display, Display::Flex);
        assert!(
            app.world().get::<Inbox>(owner).is_some(),
            "completion keeps the window open"
        );
    }

    #[tokio::test]
    async fn failed_work_retries_directly_without_entering_review_selection() {
        let mut app = app();
        app.world_mut().trigger(OpenMetadataUpdates);
        app.world_mut().flush();
        app.world_mut().resource_mut::<Tasks>().0.clear();
        let owner = app
            .world_mut()
            .query_filtered::<Entity, With<Inbox>>()
            .single(app.world())
            .unwrap();
        let mut failed = view("failed", 1, CatalogUpdatePhase::Finished);
        failed.failed_scopes.push(CatalogUpdateFailedScope {
            kind: CatalogUpdateFailedScopeKind::Details,
            display_name: "Failed tracks".into(),
            count: 1,
        });
        {
            let mut inbox = app.world_mut().get_mut::<Inbox>(owner).unwrap();
            inbox.loading = false;
            merge(&mut inbox, failed.operation_id.clone(), Item::from_view(&failed));
        }
        reconcile(app.world_mut(), owner);
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        assert_eq!(app.world().get::<Node>(inbox.list_head).unwrap().display, Display::None);
        assert!(inbox.selected().next().is_none());
        let row = app.world().get::<Children>(inbox.rows).unwrap()[0];
        let row = app.world().get::<InboxRow>(row).unwrap();
        assert_eq!(app.world().get::<Node>(row.checkbox).unwrap().display, Display::None);
        let button = row.action;
        assert!(app.world().get::<Children>(button).unwrap().iter().any(|child| {
            app.world()
                .get::<Text>(child)
                .is_some_and(|text| text.0 == "Retry affected ranges")
        }));
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::RetryCatalogUpdate(reply, request)) = rx.recv().await else {
                panic!("retry must use the existing retry contract")
            };
            assert_eq!(request.operation_id, failed.operation_id);
            let mut next = view("new", 1, CatalogUpdatePhase::Fetching);
            next.target = failed.target;
            reply.send(Ok(next)).unwrap();
        });
        let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx: tx })
            .await
            .unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.world_mut().flush();
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        assert!(!inbox.busy);
        assert!(inbox.views.values().any(|view| view.state == ItemState::Fetching));
    }

    #[tokio::test]
    async fn reopening_inbox_ignores_retained_failed_operation_for_removed_library() {
        let mut app = app();
        let mut removed = view("removed", 1, CatalogUpdatePhase::Finished);
        removed.failed_scopes.push(CatalogUpdateFailedScope {
            kind: CatalogUpdateFailedScopeKind::Details,
            display_name: "Failed tracks".into(),
            count: 1,
        });
        let other = view("other", 1, CatalogUpdatePhase::Fetching);
        app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
            lianyin_share::structs::emit::CatalogScopeChangedMsg {
                removed_library_ids: vec!["removed".into()],
                ..Default::default()
            },
        ));
        app.world_mut().flush();
        app.world_mut().trigger(OpenMetadataUpdates);
        app.world_mut().flush();

        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(Ivk::ListCatalogUpdates(reply, _)) = rx.recv().await else {
                panic!("opening must query the operation list");
            };
            reply.send(Ok(vec![removed, other])).unwrap();
        });
        let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx: tx })
            .await
            .unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.world_mut().flush();

        let inbox = app.world_mut().query::<&Inbox>().single(app.world()).unwrap();
        assert_eq!(inbox.views.keys().map(String::as_str).collect::<Vec<_>>(), ["other"]);
        assert_eq!(app.world().get::<Children>(inbox.rows).unwrap().len(), 1);
    }
}
