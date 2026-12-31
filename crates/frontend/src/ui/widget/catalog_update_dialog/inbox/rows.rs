//! Stable controls for the metadata inbox. Only a new operation needs a new row.
use super::*;
use crate::ui::source_label::SourceLabel;
use bevy::ui::Val::Px;
use ui_widget::retained;

#[derive(Component)]
pub(super) struct InboxRow {
    pub(super) operation: String,
    pub(super) checkbox: Entity,
    pub(super) kind: Entity,
    pub(super) title: Entity,
    pub(super) detail: Entity,
    pub(super) action: Entity,
    caption: Entity,
    chevron: Entity,
    revision: Option<u64>,
}

pub(super) fn sync(
    world: &mut World,
    owner: Entity,
    parent: Entity,
    views: Vec<(String, bool)>,
    fallback: Entity,
    i18n: &I18n,
) {
    let mut existing = retained::by_key(world, parent, |row: &InboxRow| row.operation.clone());
    let mut ordered = Vec::with_capacity(views.len());
    let busy = world.get::<Inbox>(owner).unwrap().busy;
    for (index, (id, reviewing)) in views.iter().enumerate() {
        let row = existing.remove(id).unwrap_or_else(|| mount(world, owner, id));
        let parts = world.get::<InboxRow>(row).unwrap();
        let item = &world.get::<Inbox>(owner).unwrap().views[id];
        let (checkbox, action, selected) = (parts.checkbox, parts.action, item.selected);
        if parts.revision != Some(item.revision) {
            let item = item.clone();
            update(world, row, item, fallback, i18n);
        }
        ds::set_checked(world, checkbox, selected);
        ds::set_disabled(world, checkbox, busy || !reviewing);
        ds::set_disabled(world, action, busy);

        let first_work = !reviewing && (index == 0 || views[index - 1].1);
        let same_group = views.get(index + 1).is_some_and(|(_, next)| next == reviewing);
        let mut node = world.get_mut::<Node>(row).unwrap();
        let border = if same_group { px(1) } else { px(0) };
        let top = if first_work { px(1) } else { px(0) };
        let margin = if first_work { px(8) } else { px(0) };
        if (node.border.bottom, node.border.top, node.margin.top) != (border, top, margin) {
            node.border.bottom = border;
            node.border.top = top;
            node.margin.top = margin;
        }
        ordered.push(row);
    }
    retained::sync(world, parent, &ordered, fallback);
}

pub(super) fn sync_checks(world: &mut World, owner: Entity) {
    let inbox = world.get::<Inbox>(owner).unwrap();
    let checks: Vec<_> = retained::rows::<InboxRow>(world, inbox.rows)
        .map(|(_, row)| (row.checkbox, inbox.views[&row.operation].selected))
        .collect();
    for (checkbox, checked) in checks {
        ds::set_checked(world, checkbox, checked);
    }
}

fn mount(world: &mut World, owner: Entity, id: &str) -> Entity {
    let row = world
        .spawn((
            Node {
                align_items: AlignItems::Center,
                row_gap: Px(12.0),
                column_gap: Px(12.0),
                width: Val::Percent(100.0),
                padding: UiRect::vertical(Px(14.0)),
                ..default()
            },
            crate::ui::viewport::WidthLayout(|node, viewport| {
                node.padding = UiRect::vertical(if viewport >= crate::ui::viewport::ViewportSize::Medium {
                    Px(16.0)
                } else {
                    Px(14.0)
                });
            }),
            ui_widget::ThemeBorderColor(tokens::BORDER),
        ))
        .id();
    let checkbox = world
        .spawn((
            ChildOf(row),
            ui_widget::checkbox(
                observe(
                    move |event: On<bevy::ui_widgets::ValueChange<bool>>, mut commands: Commands| {
                        let checked = event.value;
                        commands.queue(move |world: &mut World| {
                            let Some(parts) = world.get::<InboxRow>(row) else {
                                return;
                            };
                            let (id, checkbox) = (parts.operation.clone(), parts.checkbox);
                            let Some(mut inbox) = world.get_mut::<Inbox>(owner) else {
                                return;
                            };
                            if inbox.busy {
                                return;
                            }
                            let Some(item) = inbox.views.get_mut(&id).filter(|item| item.reviewable()) else {
                                return;
                            };
                            item.selected = checked;
                            ds::set_checked(world, checkbox, checked);
                            sync_selection(world, owner);
                        });
                    },
                ),
                (),
            ),
        ))
        .id();
    let text = world
        .spawn((
            ChildOf(row),
            Node {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                min_width: Val::Px(0.0),
                row_gap: Val::Px(5.0),
                column_gap: Val::Px(5.0),
                ..default()
            },
        ))
        .id();
    let heading = world
        .spawn((
            ChildOf(text),
            Node {
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::Center,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                min_width: Val::Px(0.0),
                ..default()
            },
        ))
        .id();
    let kind = world
        .spawn((
            ChildOf(heading),
            presentation::text(String::new(), 12.0, tokens::TEXT_SECONDARY),
            LineHeight::Px(21.7),
        ))
        .id();
    let title = world
        .spawn((
            ChildOf(heading),
            presentation::text(String::new(), 14.0, tokens::TEXT_PRIMARY),
            LineHeight::Px(21.7),
        ))
        .id();
    let detail = world
        .spawn((
            ChildOf(text),
            presentation::text(String::new(), 12.0, tokens::TEXT_SECONDARY),
            LineHeight::Px(18.6),
        ))
        .id();

    let (button, hovered, tab, mut classes) = ds::labelled_button_root(ds::ButtonKind::Ghost);
    classes.add("touch-target");
    let action = world
        .spawn((
            button,
            hovered,
            tab,
            classes,
            ChildOf(row),
            Node {
                flex_shrink: 0.0,
                ..default()
            },
            observe(
                move |_: On<TapActivate>, mut commands: Commands, inboxes: Query<&Inbox>, rows: Query<&InboxRow>| {
                    let (Ok(inbox), Ok(row)) = (inboxes.get(owner), rows.get(row)) else {
                        return;
                    };
                    let Some(item) = inbox.views.get(&row.operation) else {
                        return;
                    };
                    if inbox.busy || Some(item.revision) != row.revision {
                        return;
                    }
                    match item.state {
                        ItemState::Fetching => {
                            commands.trigger(cancel_task(row.operation.clone(), item.target.clone()))
                        }
                        ItemState::Partial { retryable: true } => {
                            let id = row.operation.clone();
                            let revision = item.revision;
                            commands.queue(move |world: &mut World| retry(world, owner, id, revision));
                        }
                        ItemState::Closed => {}
                        _ => commands.trigger(OpenCatalogUpdate {
                            target: item.target.clone(),
                            opener: row.action,
                        }),
                    }
                },
            ),
        ))
        .id();
    let caption = world.spawn((ChildOf(action), ds::button_label(String::new()))).id();
    let icon = world.resource::<ResSvgIcons>().icons.chevron_right();
    let chevron = world.spawn((ChildOf(action), ds::button_icon(icon))).id();
    world.entity_mut(row).insert(InboxRow {
        operation: id.to_owned(),
        checkbox,
        kind,
        title,
        detail,
        action,
        caption,
        chevron,
        revision: None,
    });
    row
}

fn update(world: &mut World, row: Entity, item: Item, fallback: Entity, i18n: &I18n) {
    let mut parts = world.get_mut::<InboxRow>(row).unwrap();
    parts.revision = Some(item.revision);
    let InboxRow {
        checkbox,
        kind,
        title,
        detail,
        caption,
        chevron,
        ..
    } = *parts;
    let reviewable = item.reviewable();
    focus::set_flex(world, checkbox, reviewable, fallback);
    ds::set_flex_visible(world, kind, reviewable);
    if reviewable {
        set_text(
            world,
            kind,
            i18n.t(match &item.target {
                CatalogUpdateTarget::Library(_) => "metadata-updates-library",
                CatalogUpdateTarget::Musiclist(_) => "metadata-updates-musiclist",
                CatalogUpdateTarget::ZoneExact { .. } => "metadata-updates-zone",
            }),
        );
    }
    let (label, opens) = match item.state {
        ItemState::Fetching => ("catalog-update-stop-short", false),
        ItemState::Partial { retryable: true } => ("catalog-update-retry", false),
        _ => ("metadata-updates-view", true),
    };
    set_text(world, caption, i18n.t(label));
    ds::set_flex_visible(world, chevron, opens);
    set_text(world, title, item.display_name);
    let mut args = fluent_bundle::FluentArgs::new();
    let message = match item.state {
        ItemState::Fetching => i18n.t("catalog-update-fetching"),
        ItemState::Reviewing(0) => i18n.t("catalog-update-background"),
        ItemState::Reviewing(count) => {
            args.set("count", count as i64);
            if let CatalogUpdateSource::Peer { endpoint_id } = &item.source {
                let status = i18n.t_args("metadata-updates-review-count", &args);
                let label = SourceLabel::new(endpoint_id, "")
                    .prefix(format!("{} ", i18n.t_args("metadata-updates-source", &args)))
                    .suffix(format!(" · {status}"));
                set_text(world, detail, label.text(world));
                if world.get::<SourceLabel>(detail) != Some(&label) {
                    world.entity_mut(detail).insert(label);
                }
                return;
            }
            args.set("source", i18n.t("metadata-updates-external"));
            i18n.t_args("metadata-updates-item-summary", &args)
        }
        _ => i18n.t("catalog-update-partial"),
    };
    world.entity_mut(detail).remove::<SourceLabel>();
    set_text(world, detail, message);
}
