//! Snapshot of a copy task. Render only loaded covers and retain the full source count.
use super::*;
use crate::ui::{
    source_label::SourceLabel,
    view::playlist::{MusicListDataSource, selector},
    widget::catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback},
};
use crate::{plugin::svg_icon::ResSvgIcons, ui::popup::PopupLayer};
use bevy::ecs::relationship::RelatedSpawner;
use bevy::{
    input_focus::{AutoFocus, tab_navigation::TabNavigationDisabled},
    picking::Pickable,
};
use bevy::{ui::InteractionDisabled, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use ui_widget::design_system as ds;
use ui_widget::{ThemeTextColor, tokens};

fn source_art(source: Option<&MusicListDataSource>, fallback: UiSvg) -> impl Bundle + use<> {
    let mut covers = Vec::with_capacity(4);
    if let Some(source) = source {
        for item in &source.items {
            let hash = &item.music.cover_hash;
            if !hash.is_empty() && !covers.contains(hash) {
                covers.push(hash.clone());
            }
            if covers.len() == 4 {
                break;
            }
        }
    }
    if covers.len() < 4 {
        covers.truncate(1);
    }
    let endpoint = source.and_then(|source| source.cover_endpoint_id.clone());
    let size = if covers.len() == 4 { 24. } else { 48. };
    if covers.is_empty() {
        covers.push(String::new());
    }
    (
        Node::default(),
        ClassList::new("ordinary-copy-art"),
        Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            for cover in covers {
                parent.spawn((
                    CatalogCover::new(cover, endpoint.clone()),
                    CatalogCoverCrop::default(),
                    Node {
                        width: px(size),
                        height: px(size),
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::Center,
                        ..default()
                    },
                    children![(
                        CatalogCoverFallback,
                        fallback.clone(),
                        Node {
                            width: px(18),
                            height: px(18),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_MUTED)
                    )],
                ));
            }
        })),
    )
}

#[derive(Component)]
struct Choices {
    error: Entity,
    summary: Entity,
    hint: Entity,
    count: String,
    loading: u8,
    failed: bool,
    available: Entity,
    unavailable: Entity,
}

#[derive(Component)]
struct Caption {
    label: Entity,
    icon: Entity,
}

pub(super) fn present(world: &mut World, dialog: CopyPlaylistToZoneDialogOverlay) {
    let Ok(popup_layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
        world.trigger(warning_event("playlist-copy-to-zone-failed"));
        return;
    };
    let icons = &world.resource::<ResSvgIcons>().icons;
    let i18n = world.resource::<crate::i18n::I18n>();
    let title = i18n.t("playlist-copy-to-zone");
    let source = world.get::<MusicListDataSource>(dialog.owner);
    let count = source.map_or(0, |source| source.total_count.max(source.items.len()));
    let artwork = source_art(source, icons.list_music());
    let count = selector::queue_count(Some(i18n), count);
    let zone = world
        .resource::<PlayerStateCache>()
        .zone_display_name(&dialog.source.target);
    let summary = zone.map_or_else(|| count.clone(), |zone| format!("{zone} · {count}"));
    let loading = i18n.t("zone-clients-loading");
    let unavailable_title = i18n.t("playlist-copy-unavailable");
    let close_icon = icons.x();
    let close_label = i18n.t("close");
    let local = dialog.local;
    let mut commands = world.commands();
    let (root, panel, slots) = ui_widget::spawn_dialog_slots(&mut commands, popup_layer, 480.0);
    commands.entity(panel).insert((
        Name::new("CopyPlaylistToZoneDialogContainer"),
        ClassList::new("dialog ly-standard-dialog ly-choice-list"),
    ));
    commands
        .entity(slots.header)
        .insert(ds::dialog_heading(title, close_label, close_icon));
    commands.entity(slots.body).observe(ds::choice_navigation);
    let source = commands
        .spawn((
            Node::default(),
            ClassList::new("ordinary-copy-source"),
            ChildOf(slots.body),
        ))
        .id();
    let header = commands
        .spawn((
            Node::default(),
            ClassList::new("ordinary-copy-summary"),
            ChildOf(source),
        ))
        .id();
    commands.spawn((artwork, ChildOf(header)));
    let labels = commands
        .spawn((
            Node::default(),
            Pickable::IGNORE,
            ClassList::new("ly-choice-copy"),
            ChildOf(header),
        ))
        .id();
    commands.spawn((
        Text::new(dialog.name.clone()),
        ClassList::new("ly-choice-title"),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        Pickable::IGNORE,
        ChildOf(labels),
    ));
    let summary = commands
        .spawn((
            Text::new(summary),
            ClassList::new("ly-choice-detail"),
            Pickable::IGNORE,
            ChildOf(labels),
            zone_members::ZoneTargetName {
                target: dialog.source.target.clone(),
                suffix: format!(" · {count}"),
            },
        ))
        .id();
    let hint = commands
        .spawn((
            ds::wrapping_label(loading, "ly-choice-detail"),
            ClassList::new("ordinary-copy-hint"),
            ChildOf(source),
        ))
        .id();
    let error = commands
        .spawn((
            Text::default(),
            ui_widget::ui_text_font(13.0),
            ThemeTextColor(tokens::COLOR_DANGER),
            Node {
                display: Display::None,
                ..default()
            },
            ChildOf(slots.body),
        ))
        .id();
    let available = commands
        .spawn((
            Node::default(),
            ClassList::new("ly-choice-grid ordinary-copy-available ordinary-copy-empty"),
            ChildOf(slots.body),
        ))
        .id();
    let unavailable = commands
        .spawn((
            Node::default(),
            ClassList::new("ly-choice-grid ordinary-copy-empty"),
            ChildOf(slots.body),
            children![(Text::new(unavailable_title), ClassList::new("ly-choice-heading"))],
        ))
        .id();
    commands.entity(root).insert((
        Name::new("CopyPlaylistToZoneDialogOverlay"),
        dialog,
        Choices {
            error,
            summary,
            count,
            hint,
            loading: 2,
            failed: false,
            available,
            unavailable,
        },
    ));
    commands.entity(slots.footer).insert(Node {
        display: Display::None,
        ..default()
    });
    commands.queue(move |world: &mut World| populate(world, root, local));
}

pub(super) fn append(world: &mut World, root: Entity, result: anyhow::Result<Destinations>, initial: bool) {
    let Some(dialog) = world.get::<CopyPlaylistToZoneDialogOverlay>(root) else {
        return;
    };
    let local = dialog.local;
    let source = dialog.source.target.clone();
    let mut choices = world.get_mut::<Choices>(root).unwrap();
    choices.loading -= 1;
    choices.failed |= result.is_err();
    let (summary, available, unavailable) = (choices.summary, choices.available, choices.unavailable);
    let mut autofocus = initial && world.get::<Children>(available).is_none();
    let zones = result.unwrap_or_else(|error| {
        warn!(%error, "Failed to read copy destinations");
        Vec::new()
    });
    for (target, name) in zones {
        let cache = world.resource::<PlayerStateCache>();
        if target == source {
            if cache.zone_display_name(&target).is_none() {
                let count = &world.get::<Choices>(root).unwrap().count;
                let text = format!("{name} · {count}");
                world.entity_mut(summary).insert(Text::new(text));
            }
            continue;
        }
        let access = Access::cached(cache, &target, local);
        let row = CopyTarget {
            dialog: root,
            target,
            name,
        };
        let button = spawn_row(world, &row, local, access);
        if autofocus && access == Access::Ready {
            world.entity_mut(button).insert(AutoFocus);
            autofocus = false;
        }
        if access == Access::Checking {
            check_access(world, button, row.target);
        }
    }
    let choices = world.get::<Choices>(root).unwrap();
    let hint = choices.hint;
    let key = if choices.failed {
        "playlist-copy-directory-incomplete"
    } else if world.get::<Children>(available).is_some()
        || world
            .get::<Children>(unavailable)
            .is_some_and(|children| children.len() > 1)
    {
        "playlist-copy-description"
    } else if choices.loading > 0 {
        "zone-clients-loading"
    } else {
        "playlist-copy-empty"
    };
    let hint_text = world.resource::<crate::i18n::I18n>().t(key);
    ds::set_wrapping_label(world, hint, &hint_text);
}

fn spawn_row(world: &mut World, row: &CopyTarget, local: EndpointId, access: Access) -> Entity {
    let icons = &world.resource::<ResSvgIcons>().icons;
    let (host, icon) = if row.target.host_endpoint_id == local {
        let label = world.resource::<crate::i18n::I18n>().t("zone-quick-local");
        (SourceLabel::new("", &label), icons.monitor_speaker())
    } else {
        (
            SourceLabel::new(&row.target.host_endpoint_id.to_string(), ""),
            icons.radio(),
        )
    };
    let button = world
        .spawn((
            ds::choice_button(),
            row.clone(),
            observe(submit::activate),
            children![
                ds::choice_icon(icon),
                (
                    Node::default(),
                    Pickable::IGNORE,
                    ClassList::new("ly-choice-copy"),
                    children![
                        (
                            zone_members::ZoneTargetName {
                                target: row.target.clone(),
                                suffix: String::new()
                            },
                            Text::new(row.name.clone()),
                            Pickable::IGNORE,
                            ClassList::new("ly-choice-title"),
                            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                        ),
                        (
                            Text::new(host.initial_text()),
                            host,
                            Pickable::IGNORE,
                            ClassList::new("ly-choice-detail"),
                            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter)
                        )
                    ]
                )
            ],
        ))
        .id();
    let end = world
        .spawn((
            Node::default(),
            ClassList::new("ordinary-copy-caption"),
            Pickable::IGNORE,
            ChildOf(button),
        ))
        .id();
    let icon = world.resource::<ResSvgIcons>().icons.copy();
    let icon = world
        .spawn((ds::button_icon(icon), Name::new("queue-copy-icon"), ChildOf(end)))
        .id();
    let label = world
        .spawn((ds::wrapping_label(String::new(), "ly-choice-detail"), ChildOf(end)))
        .id();
    world.entity_mut(button).insert(Caption { label, icon });
    resolve(world, button, access);
    button
}

pub(super) fn error(world: &mut World, root: Entity, message: Option<String>) {
    let label = world.get::<Choices>(root).unwrap().error;
    world.get_mut::<Node>(label).unwrap().display = if message.is_some() {
        Display::Flex
    } else {
        Display::None
    };
    if let Some(message) = message {
        world.get_mut::<Text>(label).unwrap().0 = message;
    }
}

pub(super) fn caption(world: &mut World, button: Entity, key: &str) {
    let label = world.get::<Caption>(button).unwrap().label;
    let text = world.resource::<crate::i18n::I18n>().t(key);
    ds::set_wrapping_label(world, label, &text);
}

pub(super) fn resolve(world: &mut World, button: Entity, access: Access) {
    let root = world.get::<CopyTarget>(button).unwrap().dialog;
    let choices = world.get::<Choices>(root).unwrap();
    let (available, unavailable) = (choices.available, choices.unavailable);
    let key = match access {
        Access::Ready => "playlist-copy-action",
        Access::Checking => "playlist-copy-preparing",
        Access::Denied => "playlist-copy-no-access",
        Access::Offline => "status-offline",
    };
    caption(world, button, key);
    // Incoming checks stay below the actionable rows. Resolving another peer
    // must not shift an already enabled button under the pointer.
    let ready = access == Access::Ready;
    let group = if ready { available } else { unavailable };
    let previous = world.get::<ChildOf>(button).map(ChildOf::parent);
    if previous != Some(group) {
        world.entity_mut(button).insert(ChildOf(group));
        world.get_mut::<ClassList>(group).unwrap().remove("ordinary-copy-empty");
        if let Some(old) = previous {
            let heading = usize::from(old == unavailable);
            if world.get::<Children>(old).map_or(0, |children| children.len()) == heading {
                world.get_mut::<ClassList>(old).unwrap().add("ordinary-copy-empty");
            }
        }
    }
    let icon = world.get::<Caption>(button).unwrap().icon;
    world.get_mut::<Node>(icon).unwrap().display = if ready { Display::Flex } else { Display::None };
    let busy = world.get::<ui_widget::ManagedDialogClose>(root).is_some();
    if ready {
        world.entity_mut(button).remove::<TabNavigationDisabled>();
    } else {
        world.entity_mut(button).insert(TabNavigationDisabled(true));
    }
    set_disabled(world, button, busy || !ready);
}

fn set_disabled(world: &mut World, button: Entity, disabled: bool) {
    if disabled {
        world.entity_mut(button).insert(InteractionDisabled);
    } else {
        world.entity_mut(button).remove::<InteractionDisabled>();
    }
}

/// Keep the default close behavior during reads. Only an actual write is modal.
pub(super) fn submitting(world: &mut World, root: Entity, busy: bool) {
    if busy {
        world.entity_mut(root).insert(ui_widget::ManagedDialogClose);
    } else {
        world.entity_mut(root).remove::<ui_widget::ManagedDialogClose>();
    }
    let controls: Vec<_> = world
        .query::<&Children>()
        .query(world)
        .iter_descendants::<Children>(root)
        .filter(|&entity| {
            world.get::<ds::DesignButton>(entity).is_some() && world.get::<TabNavigationDisabled>(entity).is_none()
        })
        .collect();
    for button in controls {
        set_disabled(world, button, busy);
    }
}
