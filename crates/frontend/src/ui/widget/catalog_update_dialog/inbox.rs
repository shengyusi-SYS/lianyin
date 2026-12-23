//! One user-opened list of the existing local catalog operations.
use super::*;
use bevy::text::LineHeight;
use bevy::ui::{Checked, InteractionDisabled};
use std::collections::BTreeMap;
use ui_widget::design_system as ds;

#[derive(Event)]
pub(crate) struct OpenMetadataUpdates;

#[derive(Component)]
struct Inbox {
    generation: uuid::Uuid,
    views: BTreeMap<String, CatalogUpdateView>,
    selected: HashSet<String>,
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

#[derive(Component)]
struct InboxRow {
    operation: String,
    checkbox: Entity,
    kind: Entity,
    title: Entity,
    detail: Entity,
    action: Entity,
    rendered: CatalogUpdateView,
}

#[derive(Event)]
struct BatchDecision {
    owner: Entity,
    accept: bool,
}

fn pending(view: &CatalogUpdateView) -> bool {
    matches!(view.phase, CatalogUpdatePhase::Fetching | CatalogUpdatePhase::Reviewing)
        || view.phase == CatalogUpdatePhase::Finished
            && (!view.failed_scopes.is_empty() || view.counts.failed > 0 || !view.enumeration_complete)
}

fn reviewable(view: &CatalogUpdateView) -> bool {
    view.phase == CatalogUpdatePhase::Reviewing && !view.differences.is_empty()
}

pub(super) fn register(app: &mut App) {
    app.add_observer(open)
        .add_observer(reload)
        .add_observer(changed)
        .add_observer(presented)
        .add_observer(batch);
}

pub(crate) fn menu_button(icons: crate::plugin::svg_icon::SvgIconsArc, i18n: &I18n, first: impl Scene) -> impl Bundle {
    use bevy_flair::prelude::ClassList;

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
    let (root, parts) = presentation::window(&mut commands, layer, 600.0);
    commands
        .entity(root)
        .insert(ui_widget::ThemeBackgroundColor(tokens::ZONE_OVERLAY));
    let owner = parts.body;
    let title = i18n.t("metadata-updates-title");
    let header_icons = icons.icons.clone();
    let close = i18n.t("close");
    commands
        .entity(parts.header)
        .insert(Children::spawn(SpawnWith(move |header: &mut ChildSpawner| {
            presentation::inbox_header(header, title, header_icons, close)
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
            ui_widget::ThemeTextColor(tokens::ZONE_MUTED),
        ))
        .id();
    let status = commands
        .spawn((
            ChildOf(status_box),
            presentation::text(i18n.t("zone-clients-loading"), 15.0, tokens::ZONE_SECONDARY),
            TextLayout::justify(Justify::Center),
            LineHeight::Px(21.0),
        ))
        .id();
    let list_head = commands
        .spawn((
            ChildOf(parts.body),
            presentation::MetadataInboxPart::ListHead,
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
            ui_widget::ThemeBorderColor(tokens::ZONE_BORDER),
        ))
        .id();
    let all_label = i18n.t("metadata-updates-select-all");
    let all = commands
        .spawn((
            ChildOf(list_head),
            presentation::MetadataInboxPart::SelectAll,
            ui_widget::checkbox(
                (
                    tokens::ControlPalette::Zone,
                    observe(
                        move |event: On<bevy::ui_widgets::ValueChange<bool>>, mut commands: Commands| {
                            let checked = event.value;
                            commands.queue(move |world: &mut World| {
                                if let Some(mut inbox) = world.get_mut::<Inbox>(owner)
                                    && !inbox.busy
                                {
                                    inbox.selected = if checked {
                                        inbox
                                            .views
                                            .values()
                                            .filter(|view| reviewable(view))
                                            .map(|view| view.operation_id.clone())
                                            .collect()
                                    } else {
                                        HashSet::new()
                                    };
                                }
                                reconcile(world, owner);
                            });
                        },
                    ),
                ),
                Spawn((Text::new(all_label), ThemeTextColor(tokens::ZONE_SECONDARY))),
            ),
        ))
        .id();
    let pending_count = commands
        .spawn((
            ChildOf(list_head),
            presentation::text(String::new(), 12.0, tokens::ZONE_SECONDARY),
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
            presentation::MetadataInboxPart::Selection,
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
            presentation::text(String::new(), 13.0, tokens::ZONE_TEXT),
        ))
        .id();
    commands.spawn((
        ChildOf(selection),
        presentation::text(i18n.t("metadata-updates-preserve-manual"), 12.0, tokens::ZONE_SECONDARY),
    ));
    let action_group = commands
        .spawn((
            ChildOf(parts.footer),
            presentation::MetadataInboxPart::Actions,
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
                    presentation::MetadataInboxPart::BatchAction,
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
    commands.queue(move |world: &mut World| {
        if let Some(panel) = world.get::<ChildOf>(parts.body).map(ChildOf::parent) {
            world.entity_mut(panel).insert((
                ui_widget::ThemeBackgroundColor(tokens::ZONE_SURFACE),
                ui_widget::ThemeBorderColor(tokens::ZONE_BORDER),
                ui_widget::ThemeBoxShadow(ui_widget::Elevation::SoftOverlay),
            ));
        }
        if let Some(mut node) = world.get_mut::<Node>(parts.header) {
            node.border = UiRect::ZERO;
        }
        world
            .entity_mut(parts.footer)
            .insert(ui_widget::ThemeBorderColor(tokens::ZONE_BORDER));
        if let Some(mut node) = world.get_mut::<Node>(parts.footer) {
            node.justify_content = JustifyContent::FlexEnd;
        }
    });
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
    commands.entity(owner).insert((
        presentation::MetadataInboxBody,
        Inbox {
            all,
            list_head,
            pending_count,
            done,
            reload,
            generation,
            views: BTreeMap::new(),
            selected: HashSet::new(),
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
        },
    ));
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
                        merge_current(world, owner, view);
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
        let Inbox { views, selected, .. } = &mut *inbox;
        let before = views.len();
        views.retain(|operation_id, view| {
            let keep = !matches!(&view.target, CatalogUpdateTarget::Library(id) if library_ids.contains(id));
            if !keep {
                selected.remove(operation_id);
            }
            keep
        });
        if views.len() != before {
            changed.push(owner);
        }
    }
    for owner in changed {
        reconcile(world, owner);
    }
}

fn merge_current(world: &mut World, owner: Entity, view: CatalogUpdateView) -> bool {
    if world.resource::<CatalogUpdateUi>().target_removed(&view.target) {
        return false;
    }
    world
        .get_mut::<Inbox>(owner)
        .is_some_and(|mut inbox| merge(&mut inbox, view))
}

fn merge(inbox: &mut Inbox, view: CatalogUpdateView) -> bool {
    if inbox
        .views
        .get(&view.operation_id)
        .is_some_and(|old| old.revision >= view.revision)
    {
        return false;
    }
    if inbox
        .views
        .values()
        .any(|old| old.target == view.target && old.operation_id > view.operation_id)
    {
        return false;
    }
    inbox
        .views
        .retain(|_, old| old.target != view.target || old.operation_id == view.operation_id);
    let was_reviewing = inbox.views.get(&view.operation_id).is_some_and(reviewable);
    if !was_reviewing && reviewable(&view) {
        inbox.selected.insert(view.operation_id.clone());
    }
    if !reviewable(&view) {
        inbox.selected.remove(&view.operation_id);
    }
    inbox.views.insert(view.operation_id.clone(), view);
    true
}

fn presented(event: On<PresentCatalogUpdate>, mut commands: Commands, roots: Query<Entity, With<Inbox>>) {
    deliver(event.0.clone(), &mut commands, &roots);
}
fn changed(event: On<CatalogUpdateChanged>, mut commands: Commands, roots: Query<Entity, With<Inbox>>) {
    deliver(event.0.clone(), &mut commands, &roots);
}
fn deliver(view: CatalogUpdateView, commands: &mut Commands, roots: &Query<Entity, With<Inbox>>) {
    for owner in roots.iter() {
        let view = view.clone();
        commands.queue(move |world: &mut World| {
            if merge_current(world, owner, view) {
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
    let views = inbox
        .views
        .values()
        .filter(|view| inbox.selected.contains(&view.operation_id) && reviewable(view))
        .cloned()
        .collect::<Vec<_>>();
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
        for view in views {
            let result = ivk
                .decide_catalog_update(DecideCatalogUpdateInvoke {
                    operation_id: view.operation_id,
                    view_revision: view.revision,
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
                    merge_current(world, owner, view);
                }
            }
            reconcile(world, owner);
        });
        Ok(queue)
    }));
}

fn target_kind(view: &CatalogUpdateView, i18n: &I18n) -> String {
    i18n.t(match &view.target {
        CatalogUpdateTarget::Library(_) => "metadata-updates-library",
        CatalogUpdateTarget::Musiclist(_) => "metadata-updates-musiclist",
        CatalogUpdateTarget::ZoneExact { .. } => "metadata-updates-zone",
    })
}

fn detail_label(view: &CatalogUpdateView, i18n: &I18n) -> String {
    let source = match &view.source {
        lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer { endpoint_id } => {
            lianyin_share::structs::identity::peer_display_name(None, endpoint_id)
        }
        lianyin_share::structs::catalog_metadata::CatalogUpdateSource::External { .. } => {
            i18n.t("metadata-updates-external")
        }
    };
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("source", source);
    args.set("count", view.differences.len() as i64);
    i18n.t_args(
        if view.phase == CatalogUpdatePhase::Reviewing {
            "metadata-updates-item-summary"
        } else if view.phase == CatalogUpdatePhase::Fetching {
            "metadata-updates-item-fetching"
        } else {
            "metadata-updates-item-failed"
        },
        &args,
    )
}

fn reconcile(world: &mut World, owner: Entity) {
    let Some(inbox) = world.get::<Inbox>(owner) else { return };
    let (rows, status, status_box, empty_icon, selection, actions, busy, loading, failed) = (
        inbox.rows,
        inbox.status,
        inbox.status_box,
        inbox.empty_icon,
        inbox.selection,
        inbox.actions,
        inbox.busy,
        inbox.loading,
        inbox.failed,
    );
    let mut views = inbox
        .views
        .values()
        .filter(|view| pending(view))
        .cloned()
        .collect::<Vec<_>>();
    views.sort_by_key(|view| !reviewable(view));
    let selected = inbox.selected.clone();
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let status_text = if failed {
        i18n.t("metadata-updates-failed")
    } else if loading {
        i18n.t("zone-clients-loading")
    } else if views.is_empty() {
        i18n.t("metadata-updates-empty")
    } else {
        String::new()
    };
    let pending_len = views.iter().filter(|view| reviewable(view)).count();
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
    set_visible(world, status_box, !status_text.is_empty());
    set_visible(world, empty_icon, !has_items && !loading && !failed);
    set_visible(world, rows, has_items);
    set_text(world, status, status_text);
    let previous = world
        .get::<Children>(rows)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut existing = previous
        .iter()
        .filter_map(|entity| Some((world.get::<InboxRow>(*entity)?.operation.clone(), *entity)))
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::new();
    for view in views {
        let id = view.operation_id.clone();
        let row = if let Some(row) = existing.remove(&id) {
            let Some(parts) = world.get::<InboxRow>(row) else {
                continue;
            };
            let (checkbox, kind, title, detail, action, old) = (
                parts.checkbox,
                parts.kind,
                parts.title,
                parts.detail,
                parts.action,
                parts.rendered.clone(),
            );
            set_checked(world, checkbox, selected.contains(&id));
            set_visible(world, checkbox, reviewable(&view));
            set_visible(world, kind, reviewable(&view));
            set_disabled(world, checkbox, busy || !reviewable(&view));
            set_text(world, kind, target_kind(&view, &i18n));
            set_text(world, title, view.display_name.clone());
            set_detail(world, detail, &view, &i18n);
            if old.phase != view.phase || old.revision != view.revision {
                world.entity_mut(action).despawn_children();
                world.entity_mut(action).with_children(|parent| {
                    parent.spawn(item_action(owner, view.clone(), &i18n, icons.clone()));
                });
                world
                    .entity_mut(row)
                    .get_mut::<InboxRow>()
                    .map(|mut parts| parts.rendered = view.clone());
            }
            row
        } else {
            let row = world
                .spawn((
                    (
                        bevy::ui::Node {
                            align_items: bevy::ui::AlignItems::Center,
                            row_gap: bevy::ui::Val::Px(12.0),
                            column_gap: bevy::ui::Val::Px(12.0),
                            width: bevy::ui::Val::Percent(100.0),
                            padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(14.0)),
                            border: bevy::ui::UiRect::bottom(bevy::ui::Val::Px(1.0)),
                            ..Default::default()
                        },
                        crate::ui::viewport::WidthLayout(|node, viewport| {
                            node.padding.bottom = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                bevy::ui::Val::Px(16.0)
                            } else {
                                bevy::ui::Val::Px(14.0)
                            };
                            node.padding.top = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                bevy::ui::Val::Px(16.0)
                            } else {
                                bevy::ui::Val::Px(14.0)
                            };
                        }),
                    ),
                    ui_widget::ThemeBorderColor(tokens::ZONE_BORDER),
                ))
                .id();
            let operation = id.clone();
            let checkbox = world
                .spawn((
                    ChildOf(row),
                    ui_widget::checkbox(
                        (
                            tokens::ControlPalette::Zone,
                            observe(
                                move |event: On<bevy::ui_widgets::ValueChange<bool>>, mut commands: Commands| {
                                    let operation = operation.clone();
                                    let checked = event.value;
                                    commands.queue(move |world: &mut World| {
                                        if let Some(mut inbox) = world.get_mut::<Inbox>(owner)
                                            && !inbox.busy
                                        {
                                            if checked && inbox.views.get(&operation).is_some_and(reviewable) {
                                                inbox.selected.insert(operation);
                                            } else {
                                                inbox.selected.remove(&operation);
                                            }
                                        }
                                        reconcile(world, owner);
                                    });
                                },
                            ),
                        ),
                        (),
                    ),
                ))
                .id();
            set_checked(world, checkbox, selected.contains(&id));
            set_visible(world, checkbox, reviewable(&view));
            set_disabled(world, checkbox, busy || !reviewable(&view));
            let text = world
                .spawn((
                    ChildOf(row),
                    bevy::ui::Node {
                        flex_direction: bevy::ui::FlexDirection::Column,
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: bevy::ui::Val::Percent(0.0),
                        min_width: bevy::ui::Val::Px(0.0),
                        row_gap: bevy::ui::Val::Px(5.0),
                        column_gap: bevy::ui::Val::Px(5.0),
                        ..Default::default()
                    },
                ))
                .id();
            let heading = world
                .spawn((
                    ChildOf(text),
                    bevy::ui::Node {
                        flex_wrap: bevy::ui::FlexWrap::Wrap,
                        align_items: bevy::ui::AlignItems::Center,
                        row_gap: bevy::ui::Val::Px(8.0),
                        column_gap: bevy::ui::Val::Px(8.0),
                        min_width: bevy::ui::Val::Px(0.0),
                        ..Default::default()
                    },
                ))
                .id();
            let kind = world
                .spawn((
                    ChildOf(heading),
                    presentation::text(target_kind(&view, &i18n), 12.0, tokens::ZONE_SECONDARY),
                    LineHeight::Px(21.7),
                ))
                .id();
            set_visible(world, kind, reviewable(&view));
            let title = world
                .spawn((
                    ChildOf(heading),
                    presentation::text(view.display_name.clone(), 14.0, tokens::ZONE_TEXT),
                    LineHeight::Px(21.7),
                ))
                .id();
            let detail = world
                .spawn((
                    ChildOf(text),
                    presentation::text(String::new(), 12.0, tokens::ZONE_SECONDARY),
                    LineHeight::Px(18.6),
                ))
                .id();
            set_detail(world, detail, &view, &i18n);
            let action = world
                .spawn((
                    ChildOf(row),
                    bevy::ui::Node {
                        flex_shrink: 0.0,
                        ..Default::default()
                    },
                ))
                .with_children(|parent| {
                    parent.spawn(item_action(owner, view.clone(), &i18n, icons.clone()));
                })
                .id();
            world.entity_mut(row).insert(InboxRow {
                operation: id,
                checkbox,
                kind,
                title,
                detail,
                action,
                rendered: view,
            });
            row
        };
        ordered.push(row);
    }
    for row in existing.into_values() {
        world.despawn(row);
    }
    for (index, row) in ordered.iter().enumerate() {
        let reviewing = world.get::<InboxRow>(*row).is_some_and(|row| reviewable(&row.rendered));
        let previous_reviewing = index
            .checked_sub(1)
            .and_then(|i| ordered.get(i))
            .and_then(|row| world.get::<InboxRow>(*row))
            .is_some_and(|row| reviewable(&row.rendered));
        let next_reviewing = ordered
            .get(index + 1)
            .and_then(|row| world.get::<InboxRow>(*row))
            .is_some_and(|row| reviewable(&row.rendered));
        let first_work = !reviewing && (index == 0 || previous_reviewing);
        if let Some(mut node) = world.get_mut::<Node>(*row) {
            let border = if index + 1 < ordered.len() && reviewing == next_reviewing {
                px(1)
            } else {
                px(0)
            };
            if node.border.bottom != border {
                node.border.bottom = border;
            }
            let top = if first_work { px(1) } else { px(0) };
            let margin = if first_work { px(8) } else { px(0) };
            if node.border.top != top {
                node.border.top = top;
            }
            if node.margin.top != margin {
                node.margin.top = margin;
            }
        }
    }
    if previous != ordered {
        world.entity_mut(rows).replace_children(&ordered);
    }
    let selected_count = world.get::<Inbox>(owner).map_or(0, |inbox| {
        inbox
            .views
            .values()
            .filter(|view| reviewable(view) && inbox.selected.contains(&view.operation_id))
            .count()
    });
    let Some(inbox) = world.get::<Inbox>(owner) else { return };
    let (all, list_head, pending_count, selection_label, done, reload) = (
        inbox.all,
        inbox.list_head,
        inbox.pending_count,
        inbox.selection_label,
        inbox.done,
        inbox.reload,
    );
    let count = inbox.views.values().filter(|view| reviewable(view)).count();
    set_checked(world, all, count > 0 && selected_count == count);
    let indeterminate = selected_count > 0 && selected_count < count;
    if world.get::<ui_widget::CheckboxIndeterminate>(all).is_some() != indeterminate {
        if indeterminate {
            world.entity_mut(all).insert(ui_widget::CheckboxIndeterminate);
        } else {
            world.entity_mut(all).remove::<ui_widget::CheckboxIndeterminate>();
        }
    }
    set_disabled(world, all, busy || loading || count == 0);
    set_visible(world, all, count > 0);
    set_visible(world, list_head, count > 0);
    let mut pending_args = fluent_bundle::FluentArgs::new();
    pending_args.set("count", pending_len as i64);
    set_text(
        world,
        pending_count,
        i18n.t_args("metadata-updates-pending", &pending_args),
    );
    set_visible(world, done, count == 0 && !busy);
    set_visible(world, reload, failed);
    set_disabled(world, reload, busy || loading);
    for action in actions {
        set_visible(world, action, count > 0);
    }
    set_visible(world, selection, count > 0);
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", selected_count as i64);
    set_text(world, selection_label, i18n.t_args("metadata-updates-selected", &args));
    for action in actions {
        set_disabled(world, action, busy || selected_count == 0);
    }
}

fn item_action(
    owner: Entity,
    view: CatalogUpdateView,
    i18n: &I18n,
    icons: crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle {
    let fetching = view.phase == CatalogUpdatePhase::Fetching;
    let retryable = view.phase == CatalogUpdatePhase::Finished && !view.failed_scopes.is_empty();
    let label = i18n.t(if fetching {
        "catalog-update-stop-short"
    } else if retryable {
        "catalog-update-retry"
    } else {
        "metadata-updates-view"
    });
    let (button, hovered, tab, mut classes) = ds::button_root(ds::ButtonKind::Ghost);
    classes.add("touch-target");
    (
        button,
        hovered,
        tab,
        classes,
        children![
            ds::button_label(label),
            (
                ds::button_icon(icons.chevron_right()),
                if fetching || retryable {
                    Visibility::Hidden
                } else {
                    Visibility::Inherited
                }
            ),
        ],
        observe(
            move |_: On<TapActivate>, mut commands: Commands, inboxes: Query<&Inbox>| {
                if !inboxes.get(owner).is_ok_and(|inbox| !inbox.busy) {
                    return;
                }
                if fetching {
                    commands.trigger(cancel_task(view.operation_id.clone(), view.target.clone()));
                } else if retryable {
                    commands.queue({
                        let view = view.clone();
                        move |world: &mut World| retry(world, owner, view)
                    });
                } else {
                    commands.trigger(OpenCatalogUpdate(view.target.clone()));
                }
            },
        ),
    )
}

fn retry(world: &mut World, owner: Entity, view: CatalogUpdateView) {
    let Some(mut inbox) = world.get_mut::<Inbox>(owner) else {
        return;
    };
    if inbox.busy
        || inbox.loading
        || !inbox.views.get(&view.operation_id).is_some_and(|current| {
            current.revision == view.revision
                && current.phase == CatalogUpdatePhase::Finished
                && !current.failed_scopes.is_empty()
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
                operation_id: view.operation_id,
                request_id: uuid::Uuid::now_v7().to_string(),
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(mut inbox) = world.get_mut::<Inbox>(owner)
                && inbox.generation == generation
            {
                inbox.busy = false;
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
            reconcile(world, owner);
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
fn set_checked(world: &mut World, entity: Entity, value: bool) {
    let old = world.get::<Checked>(entity).is_some();
    if old != value {
        if value {
            world.entity_mut(entity).insert(Checked);
        } else {
            world.entity_mut(entity).remove::<Checked>();
        }
    }
}
fn set_disabled(world: &mut World, entity: Entity, value: bool) {
    let old = world.get::<InteractionDisabled>(entity).is_some();
    if old != value {
        if value {
            world.entity_mut(entity).insert(InteractionDisabled);
        } else {
            world.entity_mut(entity).remove::<InteractionDisabled>();
        }
    }
}

fn set_visible(world: &mut World, entity: Entity, visible: bool) {
    let next = if visible { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != next
    {
        node.display = next;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Tasks, app, view};
    use super::*;
    use lianyin_share::structs::invoke::Ivk;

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
        let panel = app.world().get::<ChildOf>(owner).unwrap().parent();
        let parts = *app.world().get::<presentation::WindowParts>(panel).unwrap();
        assert_eq!(
            app.world().get::<Node>(parts.body).unwrap().padding,
            UiRect::new(px(24), px(24), px(8), px(24))
        );
        let title_font = app
            .world_mut()
            .query_filtered::<&TextFont, With<presentation::InboxHeaderTitle>>()
            .single(app.world())
            .unwrap();
        assert_eq!(title_font.font_size, bevy::text::FontSize::Px(22.0));
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        let rows = inbox.rows;
        let all = inbox.all;
        let done = inbox.done;
        let selection = inbox.selection;
        let actions = inbox.actions;
        assert_eq!(app.world().get::<Text>(inbox.selection_label).unwrap().0, "1 selected");
        assert_eq!(inbox.selected.len(), 1);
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
        app.insert_resource(crate::ui::viewport::ViewportSize::Compact);
        app.update();
        assert_eq!(
            app.world().get::<Node>(parts.footer).unwrap().flex_direction,
            FlexDirection::Column
        );
        assert_eq!(
            app.world().get::<Node>(selection).unwrap().flex_direction,
            FlexDirection::Row
        );
        assert_eq!(app.world().get::<Node>(all).unwrap().min_height, px(44));
        assert!(
            actions
                .iter()
                .all(|entity| app.world().get::<Node>(*entity).unwrap().flex_grow == 1.0)
        );
        second.revision = 2;
        second.phase = CatalogUpdatePhase::Reviewing;
        app.world_mut().trigger(CatalogUpdateChanged(second.clone()));
        app.world_mut().flush();
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        assert_eq!(app.world().get::<Text>(inbox.selection_label).unwrap().0, "2 selected");
        assert_eq!(inbox.selected.len(), 2);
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
        assert_eq!(app.world().get::<Inbox>(owner).unwrap().selected.len(), 2);
        app.world_mut().trigger(bevy::ui_widgets::ToggleChecked { entity: all });
        app.world_mut().flush();
        app.update();
        assert!(app.world().get::<Inbox>(owner).unwrap().selected.is_empty());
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
        assert!(
            !app.world()
                .get::<Inbox>(owner)
                .unwrap()
                .selected
                .contains(&first.operation_id)
        );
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
            merge(&mut inbox, failed.clone());
        }
        reconcile(app.world_mut(), owner);
        let inbox = app.world().get::<Inbox>(owner).unwrap();
        assert_eq!(app.world().get::<Node>(inbox.list_head).unwrap().display, Display::None);
        assert!(inbox.selected.is_empty());
        let row = app.world().get::<Children>(inbox.rows).unwrap()[0];
        let row = app.world().get::<InboxRow>(row).unwrap();
        assert_eq!(app.world().get::<Node>(row.checkbox).unwrap().display, Display::None);
        let button = app.world().get::<Children>(row.action).unwrap()[0];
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
        assert!(
            inbox
                .views
                .values()
                .any(|view| view.phase == CatalogUpdatePhase::Fetching)
        );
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

fn set_detail(world: &mut World, entity: Entity, view: &CatalogUpdateView, i18n: &I18n) {
    use crate::ui::source_label::SourceLabel;
    if !reviewable(view) {
        if let Ok(mut entity) = world.get_entity_mut(entity) {
            entity.remove::<SourceLabel>();
        }
        set_text(
            world,
            entity,
            i18n.t(match view.phase {
                CatalogUpdatePhase::Fetching => "catalog-update-fetching",
                CatalogUpdatePhase::Reviewing => "catalog-update-background",
                _ => "catalog-update-partial",
            }),
        );
        return;
    }
    if let lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer { endpoint_id } = &view.source {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", view.differences.len() as i64);
        let status = i18n.t_args(
            if view.phase == CatalogUpdatePhase::Reviewing {
                "metadata-updates-review-count"
            } else if view.phase == CatalogUpdatePhase::Fetching {
                "catalog-update-fetching"
            } else {
                "catalog-update-partial"
            },
            &args,
        );
        let label = SourceLabel::new(endpoint_id, "")
            .prefix(format!("{} ", i18n.t_args("metadata-updates-source", &args)))
            .suffix(format!(" · {status}"));
        let text = label.text(world);
        set_text(world, entity, text);
        if world.get::<SourceLabel>(entity) != Some(&label) {
            world.entity_mut(entity).insert(label);
        }
    } else {
        if let Ok(mut entity) = world.get_entity_mut(entity) {
            entity.remove::<SourceLabel>();
        }
        set_text(world, entity, detail_label(view, i18n));
    }
}
