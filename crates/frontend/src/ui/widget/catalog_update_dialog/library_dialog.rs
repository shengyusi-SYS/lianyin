//! One management surface for local libraries and both shared-library entry points.
use std::collections::HashSet;

use bevy::{
    a11y::AccessibilityNode,
    ecs::world::CommandQueue,
    input_focus::{AutoFocus, FocusCause, InputFocus},
    picking::Pickable,
    prelude::*,
    ui_widgets::{Activate, RequestClose, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{GetLibraryInvoke, InvokeSenderTrait},
    library::{Library, LibraryMeta},
    sharing::SharedContentMode,
};
use ui_widget::design_system::{self as ds, ButtonKind};

use super::super::external_library_dialog::LibraryAuthenticationBackdrop;
use super::library_actions::{AcquireCatalogLibrary, SubscribeLibraryRequested};
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{
        layout::OrdinarySkinScope,
        popup::PopupLayer,
        source_label::SourceLabel,
        ui_event::{ConfirmDeleteLibrary, OpenDeleteLibraryDialog, OpenLocalLibraryActionsDialog},
        uses::scan_count::{RootStatKind, use_root_stat_value},
        widget::catalog_cover::{CatalogCover, CatalogCoverFallback},
    },
};

#[derive(Clone)]
enum Location {
    Local(String),
    Remote {
        endpoint: String,
        meta: LibraryMeta,
        music_count: u64,
        folders: u64,
    },
}

#[derive(Component)]
pub(super) struct LibraryWindow {
    location: Location,
    parts: LibraryParts,
}
#[derive(Clone, Copy)]
struct LibraryParts {
    panel: Entity,
    cover: Entity,
    title: Entity,
    subtitle: Entity,
    body: Entity,
    footer: Entity,
}

#[derive(Component)]
pub(super) struct LibraryMemberCounts {
    id: String,
    songs: Entity,
    folders: Entity,
}

#[derive(Component)]
pub(super) struct ReadLibraryWindow;
#[derive(Component)]
pub(super) struct LibraryActionOwner(Entity);

/// Keep management controls mounted while a comparison or authentication form covers them.
pub(super) fn sync_visibility(
    reviews: Query<(), With<super::CatalogUpdateDialogState>>,
    mut windows: Query<(Entity, &mut Node, Option<&LibraryAuthenticationBackdrop>), With<LibraryWindow>>,
    visibility: Query<&Visibility>,
    overlays: Option<Res<ds::OpenOverlays>>,
    mut focus: Option<ResMut<InputFocus>>,
    mut commands: Commands,
) {
    for (window, mut node, authentication) in &mut windows {
        let authenticating = authentication.is_some_and(|auth| {
            visibility
                .get(auth.overlay)
                .is_ok_and(|visibility| *visibility != Visibility::Hidden)
        });
        let covered = !reviews.is_empty() || authenticating;
        let display = if covered { Display::None } else { Display::Flex };
        if node.display != display {
            node.display = display;
        }
        if let Some(auth) = authentication.filter(|_| !authenticating) {
            commands.entity(window).try_remove::<LibraryAuthenticationBackdrop>();
            if !covered
                && overlays.as_ref().and_then(|overlays| overlays.top()) == Some(window)
                && visibility.contains(auth.opener)
                && let Some(focus) = focus.as_deref_mut()
                && focus.get().is_none()
            {
                focus.set(auth.opener, FocusCause::Navigated);
            }
        }
    }
}

pub(crate) fn local(commands: &mut Commands, event: &OpenLocalLibraryActionsDialog) {
    open(
        commands,
        event.opener,
        event.library_name.clone(),
        Location::Local(event.library_id.clone()),
    );
}

pub(super) fn remote(
    commands: &mut Commands,
    opener: Entity,
    endpoint: String,
    meta: LibraryMeta,
    music_count: u64,
    folders: u64,
) {
    open(
        commands,
        opener,
        meta.name.clone(),
        Location::Remote {
            endpoint,
            meta,
            music_count,
            folders,
        },
    );
}

fn open(commands: &mut Commands, opener: Entity, title: String, location: Location) {
    commands.queue(move |world: &mut World| {
        let Ok(layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
            return;
        };
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let close_label = world.resource::<I18n>().t("close");
        let close_icon = icons.x();
        let root = match world.spawn_scene(ds::modal(
            "catalog-library".into(),
            opener,
            bsn_list! { @ds::dialog_shell((), (), ()) },
        )) {
            Ok(root) => root.id(),
            Err(error) => {
                tracing::error!(?error, "could not mount library details");
                return;
            }
        };
        let panel = world.get::<ds::ModalParts>(root).expect("modal panel").dialog;
        let shell = world
            .get::<Children>(panel)
            .and_then(|children| children.iter().find_map(|child| world.get::<ds::DialogShell>(child)))
            .cloned()
            .expect("library dialog shell");
        world
            .entity_mut(panel)
            .insert(ClassList::new("dialog ly-standard-dialog ordinary-library-info"));
        world
            .entity_mut(shell.header)
            .insert(ClassList::new("ly-dialog-header ly-standard-dialog-header"));
        world.entity_mut(shell.body).insert((
            Name::new("catalog_library_body"),
            ClassList::new("ly-dialog-body ly-standard-dialog-body ordinary-library-info-body"),
        ));
        world.entity_mut(shell.footer).insert((
            Name::new("catalog_library_footer"),
            ClassList::new("ly-dialog-footer ly-standard-dialog-footer ordinary-library-info-footer"),
        ));

        let cover = world
            .spawn((
                ChildOf(shell.header),
                Node::default(),
                Pickable::IGNORE,
                ClassList::new("ordinary-library-info-mark"),
                children![(CatalogCoverFallback, ds::button_icon(icons.library_big()))],
            ))
            .id();
        let heading = world
            .spawn((
                ChildOf(shell.header),
                Node::default(),
                ClassList::new("ordinary-library-info-heading"),
            ))
            .id();
        let title_node = world
            .spawn((
                ChildOf(heading),
                Text::default(),
                ClassList::new("ly-dialog-title"),
                AutoFocus,
            ))
            .id();
        let subtitle = world
            .spawn((
                ChildOf(heading),
                Text::default(),
                ClassList::new("ly-dialog-description"),
            ))
            .id();
        world.spawn((
            ChildOf(shell.header),
            Name::new("catalog_library_close"),
            ds::icon_button_root(close_label, ButtonKind::Ghost),
            Node::default(),
            children![ds::button_icon(close_icon)],
            observe(|event: On<Activate>, mut commands: Commands| {
                commands.trigger(RequestClose { source: event.entity });
            }),
        ));
        let parts = LibraryParts {
            panel,
            cover,
            title: title_node,
            subtitle,
            body: shell.body,
            footer: shell.footer,
        };
        let (hash, endpoint) = match &location {
            Location::Local(_) => (String::new(), None),
            Location::Remote { endpoint, meta, .. } => (meta.cover_hash.clone(), Some(endpoint.clone())),
        };
        set_header(world, parts, title, String::new(), None, hash, endpoint);
        world.entity_mut(root).insert((
            ChildOf(layer),
            OrdinarySkinScope,
            ClassList::new("barrier ly-standard-dialog-overlay"),
            LibraryWindow { location, parts },
            ReadLibraryWindow,
        ));
    });
}

pub(super) fn subscription_saved(world: &mut World, button: Entity, local_id: String) {
    let Some(owner) = world.get::<LibraryActionOwner>(button).map(|owner| owner.0) else {
        return;
    };
    let Some(mut window) = world.get_mut::<LibraryWindow>(owner) else {
        return;
    };
    window.location = Location::Local(local_id);
    world.entity_mut(owner).insert(ReadLibraryWindow);
}

pub(super) fn initialize(windows: Query<(Entity, &LibraryWindow), With<ReadLibraryWindow>>, mut commands: Commands) {
    for (root, window) in &windows {
        let location = window.location.clone();
        commands.entity(root).remove::<ReadLibraryWindow>();
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = match &location {
                Location::Local(id) => ivk
                    .get_library(GetLibraryInvoke {
                        ids: Some(vec![id.clone()]),
                        ..default()
                    })
                    .await
                    .map(|libraries| libraries.into_iter().find(|library| library.meta.id == *id)),
                Location::Remote { endpoint, meta, .. } => {
                    ivk.get_library(GetLibraryInvoke::default()).await.map(|libraries| {
                        libraries.into_iter().find(|library| {
                            library.private.source.as_ref().is_some_and(|source| {
                                source.mode == SharedContentMode::Favorited
                                    && source.origin_endpoint_id == *endpoint
                                    && source.origin_id == meta.id
                            })
                        })
                    })
                }
            };
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let Some(parts) = world
                    .get::<LibraryWindow>(root)
                    .filter(|_| world.get::<Visibility>(root) != Some(&Visibility::Hidden))
                    .map(|window| window.parts)
                else {
                    return;
                };
                match result {
                    Ok(Some(library)) => {
                        if let Some(mut window) = world.get_mut::<LibraryWindow>(root) {
                            window.location = Location::Local(library.meta.id.clone());
                        }
                        render(world, root, parts, library);
                    }
                    Ok(None) => {
                        if let Location::Remote {
                            endpoint,
                            meta,
                            music_count,
                            folders,
                        } = location
                        {
                            render_unsubscribed(world, root, parts, endpoint, meta, music_count, folders);
                        } else {
                            if let Location::Local(id) = &location {
                                super::forget_library_targets(world, &HashSet::from([id.clone()]));
                            }
                            retire(world, root);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "library dialog could not read current library");
                        read_failed(world, root, parts);
                    }
                }
            });
            Ok(queue)
        }));
    }
}

pub(super) fn on_scope_changed(
    event: On<crate::ui::ui_event::CatalogScopeChanged>,
    windows: Query<(Entity, &LibraryWindow)>,
    mut commands: Commands,
) {
    let removed: HashSet<&str> = event.0.removed_library_ids.iter().map(String::as_str).collect();
    if removed.is_empty() {
        return;
    }
    for (root, window) in &windows {
        let Location::Local(id) = &window.location else {
            continue;
        };
        if !removed.contains(id.as_str()) {
            continue;
        }
        commands.queue(move |world: &mut World| retire(world, root));
    }
}

fn retire(world: &mut World, root: Entity) {
    let Ok(mut entity) = world.get_entity_mut(root) else {
        return;
    };
    entity.remove::<(LibraryWindow, ReadLibraryWindow)>();
    if entity.get::<Visibility>() == Some(&Visibility::Hidden) {
        return;
    }
    if world.resource::<ds::OpenOverlays>().top() == Some(root) {
        world.trigger(RequestClose { source: root });
    } else {
        world.despawn(root);
    }
}

/// Operation settlement updates current member totals once. Frequent member
/// scope notifications retain the existing list/progress consumers only.
pub(super) fn on_update_settled(
    event: On<crate::ui::ui_event::CatalogUpdateChanged>,
    counters: Query<&LibraryMemberCounts>,
    mut commands: Commands,
) {
    use lianyin_share::structs::catalog_metadata::CatalogUpdateTarget;
    let CatalogUpdateTarget::Library(id) = &event.0.target else {
        return;
    };
    if !super::ended(event.0.phase) || !counters.iter().any(|counter| counter.id == *id) {
        return;
    }
    let id = id.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let libraries = ivk
            .get_library(GetLibraryInvoke {
                ids: Some(vec![id.clone()]),
                ..default()
            })
            .await?;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Some(library) = libraries.iter().find(|library| library.meta.id == id) else {
                return;
            };
            let counters: Vec<_> = world
                .query::<&LibraryMemberCounts>()
                .iter(world)
                .filter(|counts| counts.id == id)
                .flat_map(|counts| {
                    [
                        (counts.songs, library.stats.music_count),
                        (counts.folders, library.stats.children_count),
                    ]
                })
                .collect();
            for (entity, count) in counters {
                if let Some(mut text) = world.get_mut::<Text>(entity) {
                    let value = count.to_string();
                    if text.0 != value {
                        text.0 = value;
                    }
                }
            }
        });
        Ok(queue)
    }));
}

fn clear(world: &mut World, parts: LibraryParts) {
    for entity in [parts.body, parts.footer] {
        world.entity_mut(entity).despawn_children();
    }
}

fn read_failed(world: &mut World, root: Entity, parts: LibraryParts) {
    let i18n = world.resource::<I18n>().clone();
    clear(world, parts);
    world.entity_mut(parts.body).with_children(|parent| {
        parent.spawn(caption(i18n.t("library-dialog-load-failed")));
    });
    world.entity_mut(parts.footer).with_children(|parent| {
        parent.spawn((
            ds::labelled_button(i18n.t("library-dialog-retry"), ButtonKind::Secondary, None),
            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                commands.entity(root).insert(ReadLibraryWindow);
            }),
        ));
    });
}

fn set_header(
    world: &mut World,
    parts: LibraryParts,
    title: String,
    subtitle: String,
    source: Option<SourceLabel>,
    cover: String,
    cover_endpoint: Option<String>,
) {
    if let Some(mut accessible) = world.get_mut::<AccessibilityNode>(parts.panel) {
        accessible.set_label(title.clone());
    }
    world.entity_mut(parts.title).insert(Text::new(title));
    let mut caption = world.entity_mut(parts.subtitle);
    caption.insert(Text::new(subtitle));
    if let Some(source) = source {
        caption.insert(source);
    } else {
        caption.remove::<SourceLabel>();
    }
    CatalogCover::bind(world, parts.cover, cover, cover_endpoint);
}

fn render_unsubscribed(
    world: &mut World,
    root: Entity,
    parts: LibraryParts,
    endpoint: String,
    meta: LibraryMeta,
    songs: u64,
    folders: u64,
) {
    clear(world, parts);
    let i18n = world.resource::<I18n>().clone();
    let label = SourceLabel::new(&endpoint, "").suffix(format!(" · {}", i18n.t("library-dialog-shared")));
    set_header(
        world,
        parts,
        meta.name,
        label.text(world),
        Some(label),
        meta.cover_hash,
        Some(endpoint.clone()),
    );
    world.entity_mut(parts.body).with_children(|parent| {
        spawn_member_facts(parent, &i18n, songs, folders);
        parent.spawn(caption(meta.path));
    });
    world.entity_mut(parts.footer).with_children(|parent| {
        parent.spawn(footer_actions()).with_children(|actions| {
            actions.spawn(subscribe_button(
                root,
                i18n.t("catalog-update-subscribe"),
                endpoint,
                meta.id,
                None,
            ));
        });
    });
}

fn footer_actions() -> impl Bundle {
    (Node::default(), ClassList::new("ordinary-library-info-actions"))
}

fn caption(value: String) -> impl Bundle {
    (Text::new(value), ClassList::new("ordinary-library-info-caption"))
}

fn fact_grid() -> impl Bundle {
    (
        Name::new("catalog_library_facts"),
        Node {
            display: Display::Grid,
            grid_template_columns: RepeatedGridTrack::minmax(
                2,
                MinTrackSizingFunction::Px(0.0),
                MaxTrackSizingFunction::Fraction(1.0),
            ),
            ..default()
        },
        ClassList::new("ordinary-library-facts"),
    )
}

fn fact(parent: &mut ChildSpawner, label: String, value: impl Bundle) -> Entity {
    let fact = parent
        .spawn((
            Node::default(),
            ClassList::new("ordinary-library-fact"),
            children![(Text::new(label), ClassList::new("ordinary-library-fact-label"))],
        ))
        .id();
    parent
        .world_mut()
        .spawn((ChildOf(fact), ClassList::new("ordinary-library-fact-value"), value))
        .id()
}

fn spawn_member_facts(parent: &mut ChildSpawner, i18n: &I18n, songs: u64, folders: u64) -> (Entity, Entity, Entity) {
    let mut numbers = None;
    let grid = parent
        .spawn(fact_grid())
        .with_children(|tiles| {
            numbers = Some((
                fact(tiles, i18n.t("library-stat-songs"), Text::new(songs.to_string())),
                fact(tiles, i18n.t("library-stat-folders"), Text::new(folders.to_string())),
            ));
        })
        .id();
    let (songs, folders) = numbers.expect("library facts spawn their values");
    (grid, songs, folders)
}

fn subscribe_button(
    root: Entity,
    label: String,
    endpoint: String,
    remote_id: String,
    existing: Option<String>,
) -> impl Bundle {
    (
        Name::new("remote_library_subscribe"),
        ds::labelled_button(label, ButtonKind::Primary, None),
        AcquireCatalogLibrary {
            endpoint_id: endpoint,
            remote_id,
            busy: false,
            existing,
        },
        LibraryActionOwner(root),
        observe(super::library_actions::on_acquire),
        observe(|event: On<ui_widget::TapActivate>, mut commands: Commands| {
            commands.trigger(SubscribeLibraryRequested { entity: event.entity });
        }),
    )
}

fn render(world: &mut World, root: Entity, parts: LibraryParts, library: Library) {
    use crate::ui::{
        uses::scan_count::root_stats_values,
        view::library::{root_scan_controls, settings_controls, tab_handlers::RootLibraryStatsCache},
    };
    use lianyin_share::structs::catalog_metadata::CatalogUpdateTarget;
    clear(world, parts);
    let i18n = world.resource::<I18n>().clone();
    let id = library.meta.id.clone();
    let source = library.private.source.clone();
    let subscribed = source
        .as_ref()
        .is_some_and(|source| source.mode == SharedContentMode::Favorited);
    let external = library.private.external.clone();
    let label = source.as_ref().map(|source| {
        let label = SourceLabel::source(source);
        if subscribed {
            label.suffix(format!(" · {}", i18n.t("library-dialog-subscribed")))
        } else {
            label
        }
    });
    let subtitle = if let Some(label) = &label {
        label.text(world)
    } else if let Some(external) = &external {
        i18n.t(match external.kind {
            lianyin_share::structs::external_source::ExternalSourceKind::WebDav => "external-source-webdav",
            lianyin_share::structs::external_source::ExternalSourceKind::Navidrome => "external-source-navidrome",
        })
    } else {
        i18n.t("external-source-directory")
    };
    set_header(
        world,
        parts,
        crate::ui::display_name::library_display_name(&i18n, &library),
        subtitle,
        label,
        library.meta.cover_hash.clone(),
        None,
    );
    let root_library = library.parent_id.is_none();
    let chevron = world.get_resource::<ResSvgIcons>().map(|svg| svg.icons.chevron_down());
    let stats = world
        .get_resource::<RootLibraryStatsCache>()
        .and_then(|cache| cache.0.get(&id))
        .cloned();
    let values = root_stats_values(stats.as_ref(), library.stats.music_count);
    world.entity_mut(parts.body).with_children(|parent| {
        if subscribed {
            parent.spawn(caption(i18n.t("library-dialog-local-metadata")));
        }
        if root_library && external.is_none() {
            let stats = [
                ("library-root-stat-total", RootStatKind::Total),
                ("library-root-stat-direct", RootStatKind::Direct),
                ("library-root-stat-completed", RootStatKind::Completed),
                ("library-root-stat-failed", RootStatKind::Failed),
            ];
            parent.spawn(fact_grid()).with_children(|tiles| {
                for ((label, kind), value) in stats.into_iter().zip(values) {
                    fact(tiles, i18n.t(label), use_root_stat_value(value, id.clone(), kind, ()));
                }
            });
        } else {
            let (grid, songs, folders) =
                spawn_member_facts(parent, &i18n, library.stats.music_count, library.stats.children_count);
            parent.world_mut().entity_mut(grid).insert(LibraryMemberCounts {
                id: id.clone(),
                songs,
                folders,
            });
        }
        if source.is_none() {
            let path = if library.private.is_default {
                i18n.t("library-default-path")
            } else {
                library.meta.path.clone()
            };
            parent.spawn(caption(path));
        }
        if source.is_some() || root_library && external.is_some() {
            parent.spawn(super::target_panel::summary(
                CatalogUpdateTarget::Library(id.clone()),
                source.clone(),
                i18n.clone(),
            ));
        }
        if root_library {
            if source.is_none() {
                parent
                    .spawn((Node::default(), ClassList::new("ordinary-library-update-row")))
                    .with_children(|row| {
                        row.spawn((
                            Text::new(i18n.t("library-update-action")),
                            ClassList::new("ordinary-library-update-label"),
                        ));
                        if external.is_some() {
                            row.spawn(super::target_panel::start_button(
                                CatalogUpdateTarget::Library(id.clone()),
                                None,
                                &i18n,
                            ));
                        } else {
                            row.spawn(root_scan_controls::button(id.clone(), &i18n));
                        }
                    });
            }
            parent.spawn(settings_controls::controls(
                &library,
                &i18n,
                super::controls::library_auto_update_control(&library, &i18n),
                chevron,
            ));
        }
        if let Some(external) = external.filter(|_| root_library) {
            let library_id = id.clone();
            parent.spawn((
                Node {
                    align_self: AlignSelf::FlexStart,
                    ..default()
                },
                children![(
                    Name::new("catalog_library_auth"),
                    ds::labelled_button(i18n.t("external-source-auth"), ButtonKind::Ghost, None),
                    observe(move |event: On<ui_widget::TapActivate>, mut commands: Commands| {
                        commands.trigger(super::super::external_library_dialog::OpenExternalLibrary {
                            opener: event.entity,
                            kind: external.kind,
                            auth_root: Some(library_id.clone()),
                        });
                    })
                )],
            ));
        }
    });
    world.entity_mut(parts.footer).with_children(|parent| {
        if root_library && library.private.is_default {
            parent.spawn((
                Name::new("library_clean_data"),
                ds::labelled_button(i18n.t("library-dialog-clean-data"), ButtonKind::Ghost, None),
                observe(
                    |event: On<ui_widget::TapActivate>,
                     mut commands: Commands,
                     mut navigation: crate::router_setup::PageNavigator| {
                        use crate::router_setup::{PageArgs, R_SETTINGS_DATA, page_location};
                        if navigation.has_pending() {
                            return;
                        }
                        if let Err(error) = navigation.push(page_location(R_SETTINGS_DATA, PageArgs::new())) {
                            tracing::warn!(?error, "library cleanup navigation rejected");
                            return;
                        }
                        commands.trigger(RequestClose { source: event.entity });
                    },
                ),
            ));
        } else if root_library {
            let remove_id = id.clone();
            let name = library.meta.name.clone();
            let label = i18n.t(if subscribed {
                "library-dialog-unsubscribe"
            } else {
                "library-remove-library"
            });
            parent.spawn((
                ds::labelled_button(label, ButtonKind::Destructive, None),
                observe(move |event: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.trigger(RequestClose { source: event.entity });
                    if subscribed {
                        commands.trigger(ConfirmDeleteLibrary {
                            library_id: remove_id.clone(),
                        });
                    } else {
                        commands.trigger(OpenDeleteLibraryDialog {
                            library_id: remove_id.clone(),
                            library_name: name.clone(),
                        });
                    }
                }),
            ));
        }
        parent.spawn(footer_actions()).with_children(|actions| {
            if source.is_some() {
                actions.spawn(super::target_panel::start_button(
                    CatalogUpdateTarget::Library(id.clone()),
                    source,
                    &i18n,
                ));
            }
            if subscribed {
                actions.spawn(subscribe_button(
                    root,
                    i18n.t("catalog-update-open-local"),
                    String::new(),
                    String::new(),
                    Some(id),
                ));
            } else {
                actions.spawn((
                    Name::new("catalog_library_done"),
                    ds::labelled_button(i18n.t("catalog-update-close"), ButtonKind::Secondary, None),
                    observe(|event: On<ui_widget::TapActivate>, mut commands: Commands| {
                        commands.trigger(RequestClose { source: event.entity });
                    }),
                ));
            }
        });
    });
}
