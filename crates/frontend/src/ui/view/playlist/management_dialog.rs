//! Page-local queue management. Submitted work outlives the dialog; only its
//! projection is fenced by the page, Zone and authority revision.
use super::{AllPlaylistsMeta, PlaylistCurrentSort, PlaylistPageSourceContext, PlaylistSelectorBtn};
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    router_setup::PageNavigationState,
    ui::player_state_cache::PlayerStateCache,
};
use bevy::{
    picking::events::{PointerDragDrop, PointerDragEnter, PointerDragLeave, PointerDragOver, PointerDragStart},
    prelude::*,
    ui::ComputedUiRenderTargetInfo,
    ui_widgets::{RequestClose, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::*,
    zone_control::{ZoneEditError, ZoneQueueInfo, ZoneTarget},
};
use ui_widget::{
    ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor,
    design_system::{self as ds, ButtonKind, icon_button_bundle, labelled_button},
    tokens,
};

#[derive(Component)]
pub(super) struct QueueSelectButton(Entity);
#[derive(Component, Clone)]
pub(super) struct Management {
    page: Entity,
    host_page: Entity,
    selected: String,
    queue: String,
    target: ZoneTarget,
    remote: Option<RemoteZonePlaybackAuthority>,
    edit_available: bool,
    expected_name: Option<String>,
    conflict_name: Option<String>,
    authority_revision: u64,
    playlists: std::sync::Arc<[ZoneQueueInfo]>,
    playing: Option<String>,
    busy: bool,
    workspace_revision: u64,
    editing: Option<String>,
    drag_revision: Option<u64>,
    pending_removal: Option<Removal>,
}
#[derive(Component, PartialEq, Eq)]
enum FooterPresentation {
    Hidden,
    RemoveOthers,
    ConfirmOthers,
    ConfirmOne { id: String, name: String },
}
/// Only present while this row shows its regular controls. An editor owns
/// its subtree until the rename is committed or cancelled.
#[derive(Component, Clone, Copy)]
struct QueueRowControls {
    mark: Entity,
    label: Entity,
    actions: Option<(Entity, Entity)>,
}
#[derive(Component)]
struct PlaybackMark {
    dialog: Entity,
    id: String,
}
#[derive(Component, Clone)]
struct QueueRow {
    dialog: Entity,
    id: String,
}
#[derive(Component)]
struct QueueDragHandle(QueueRow);
#[derive(Event)]
struct Action {
    dialog: Entity,
    kind: Operation,
}
#[derive(Clone)]
enum Operation {
    Rename {
        id: String,
        name: String,
        expected_name: String,
    },
    Move {
        id: String,
        before: Option<String>,
    },
    Remove(Removal),
}

#[derive(Clone)]
enum Removal {
    One(String),
    Others,
}

pub(super) fn playing_queue<'a>(cache: &'a PlayerStateCache, target: &ZoneTarget) -> Option<&'a String> {
    cache
        .state_for_target(target)
        .filter(|player| player.playback_state == Some(lianyin_share::structs::player_state::PlaybackState::Playing))
        .and_then(|player| player.music_list_id.as_ref())
}

fn request_removal(world: &mut World, dialog: Entity, removal: Removal) {
    let Some(state) = world.get::<Management>(dialog) else {
        return;
    };
    if !state.edit_available || state.busy || state.editing.is_some() {
        return;
    }
    let playing = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| playing_queue(cache, &state.target));
    let interrupts = playing.is_some_and(|playing| match &removal {
        Removal::One(id) => playing == id,
        Removal::Others => playing != &state.selected && state.playlists.iter().any(|q| &q.id == playing),
    });
    if interrupts {
        if let Some(mut state) = world.get_mut::<Management>(dialog) {
            state.pending_removal = Some(removal);
            rebuild_footer(world, dialog);
        }
    } else {
        world.trigger(Action {
            dialog,
            kind: Operation::Remove(removal),
        });
    }
}

pub(super) fn close(commands: &mut Commands, entity: Entity) {
    commands.queue(move |world: &mut World| {
        if world.get::<Visibility>(entity) == Some(&Visibility::Hidden) {
            return;
        }
        if world.resource::<ds::OpenOverlays>().top() == Some(entity) {
            world.trigger(RequestClose { source: entity });
        } else {
            // Authority or navigation can retire a dialog under a newer overlay.
            world.despawn(entity);
        }
    });
}

pub(super) fn open(
    commands: &mut Commands,
    popup: Entity,
    selector: Entity,
    confirm_delete: bool,
    page: Entity,
    host_page: Entity,
    directory: &AllPlaylistsMeta,
    selected: String,
    source: &PlaylistPageSourceContext,
    cache: &PlayerStateCache,
    icons: &SvgIconsArc,
    i18n: &I18n,
) {
    let state = Management {
        page,
        host_page,
        pending_removal: confirm_delete.then(|| Removal::One(selected.clone())),
        selected,
        queue: source.queue_id.clone(),
        target: source.source_target.clone(),
        remote: cache.current_playback_guard().and_then(|guard| guard.remote),
        edit_available: super::route_guard::playlist_queue_edit_allowed(cache, source),
        expected_name: None,
        conflict_name: None,
        authority_revision: source.authority_revision,
        playlists: directory.queues.clone(),
        playing: playing_queue(cache, &source.source_target).cloned(),
        busy: false,
        workspace_revision: directory.revision,
        editing: None,
        drag_revision: None,
    };
    let icons = icons.clone();
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        if !world.entities().contains(popup) || world.get::<PlaylistSelectorBtn>(selector).is_none() {
            return;
        }
        let title = i18n.t("playlist-manage-title");
        let close_label = i18n.t("close");
        let heading = title.clone();
        let close_icon = icons.x();
        let Some(ds::MountedDialog { root, slots: shell, .. }) = crate::ui::popup::mount_standard_dialog(
            world,
            popup,
            selector,
            "queue-management",
            title,
            "ordinary-queue-management",
            bsn_list! {
                Text(heading) ClassList::new("ly-dialog-title") template(|_| Ok(bevy::input_focus::AutoFocus))
                --
                @ds::modal_close_button(close_label, close_icon) Name::new("ordinary-queue-dialog-close")
            },
        ) else {
            return;
        };
        crate::ui::popup::dialog_slot(world, shell.body, "ordinary-queue-management-rows")
            .with_children(|rows| spawn_rows(rows, root, &state, &icons, &i18n));
        if state.edit_available {
            crate::ui::popup::dialog_slot(world, shell.footer, "ordinary-queue-management-footer")
                .insert(ThemeBorderColor(tokens::DIALOG_BORDER));
        }
        world
            .entity_mut(root)
            .insert((super::PlaylistDropdownPanel, state, shell));
        rebuild_footer(world, root);
    });
}

fn spawn_footer(parent: &mut ChildSpawner, dialog: Entity, presentation: &FooterPresentation, i18n: &I18n) {
    let (message, caption, operation) = match presentation {
        FooterPresentation::Hidden => return,
        FooterPresentation::RemoveOthers => {
            parent.spawn((
                Name::new("queue_remove_others"),
                labelled_button(i18n.t("playlist-remove-others"), ButtonKind::Destructive, None),
                observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.queue(move |world: &mut World| request_removal(world, dialog, Removal::Others));
                }),
            ));
            return;
        }
        FooterPresentation::ConfirmOne { id, name } => {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("name", name.as_str());
            (
                i18n.t_args("playlist-delete-playing-confirm", &args),
                i18n.t("delete"),
                Operation::Remove(Removal::One(id.clone())),
            )
        }
        FooterPresentation::ConfirmOthers => (
            i18n.t("playlist-remove-others-confirm"),
            i18n.t("playlist-remove-others"),
            Operation::Remove(Removal::Others),
        ),
    };
    parent.spawn((
        Text::new(message),
        (
            Node {
                margin: UiRect::bottom(Val::Px(8.0)),
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
        ),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    ));
    parent.spawn((
        Node {
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            justify_content: JustifyContent::FlexEnd,
            ..default()
        },
        children![
            (
                labelled_button(i18n.t("cancel"), ButtonKind::Secondary, None),
                observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.queue(move |world: &mut World| {
                        if let Some(mut state) = world.get_mut::<Management>(dialog) {
                            state.pending_removal = None;
                        }
                        rebuild_footer(world, dialog);
                    });
                }),
            ),
            (
                Name::new("queue_remove_confirm"),
                labelled_button(caption, ButtonKind::Destructive, None),
                observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.trigger(Action {
                        dialog,
                        kind: operation.clone(),
                    });
                }),
            ),
        ],
    ));
}

fn rebuild_footer(world: &mut World, dialog: Entity) {
    let Some(state) = world.get::<Management>(dialog) else {
        return;
    };
    let Some(footer) = world.get::<ds::DialogShell>(dialog).map(|shell| shell.footer) else {
        return;
    };
    let presentation = match &state.pending_removal {
        _ if !state.edit_available => FooterPresentation::Hidden,
        Some(Removal::One(id)) => {
            state
                .playlists
                .iter()
                .find(|q| q.id == *id)
                .map_or(FooterPresentation::Hidden, |q| FooterPresentation::ConfirmOne {
                    id: id.clone(),
                    name: q.name.clone(),
                })
        }
        Some(Removal::Others) => FooterPresentation::ConfirmOthers,
        None if state.playlists.len() >= 2 => FooterPresentation::RemoveOthers,
        None => FooterPresentation::Hidden,
    };
    if world.get::<FooterPresentation>(footer) == Some(&presentation) {
        return;
    }
    if let Some(mut node) = world.get_mut::<Node>(footer) {
        node.display = if presentation == FooterPresentation::Hidden {
            Display::None
        } else {
            Display::Flex
        };
    }
    let i18n = world.resource::<I18n>().clone();
    world
        .entity_mut(footer)
        .despawn_children()
        .with_children(|parent| spawn_footer(parent, dialog, &presentation, &i18n))
        .insert(presentation);
}

impl Management {
    fn owns_source(&self, world: &World) -> bool {
        world
            .get::<PlaylistPageSourceContext>(self.page)
            .is_some_and(|context| {
                context.queue_id == self.queue
                    && context.source_target == self.target
                    && context.authority_revision == self.authority_revision
            })
    }

    pub(super) fn blocks_selection(&self, page: Entity) -> bool {
        self.page == page && (self.busy || self.editing.is_some())
    }
}

fn choose(ev: On<ui_widget::TapActivate>, mut commands: Commands) {
    let button = ev.entity;
    commands.queue(move |world: &mut World| {
        let Some(row) = world
            .get::<QueueSelectButton>(button)
            .and_then(|choice| world.get::<QueueRow>(choice.0))
        else {
            return;
        };
        let dialog = row.dialog;
        let Some(state) = world.get::<Management>(dialog) else {
            return;
        };
        // The whole dialog has one current owner, including after the selected
        // queue is deleted and its replacement page adopts the retained rows.
        if !state.owns_source(world)
            || world
                .get::<PlaylistCurrentSort>(state.page)
                .is_none_or(|sort| sort.playlist_id != state.selected)
        {
            return;
        }
        if super::selector::select_queue(world, state.page, row.id.clone()) {
            close(&mut world.commands(), dialog);
        }
    });
}

fn selection_button(parent: &mut ChildSpawner, label: String) -> Entity {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-queue-management-choice");
    let button = parent
        .spawn((
            button,
            hovered,
            tab,
            classes,
            QueueSelectButton(parent.target_entity()),
            Name::new("queue_select"),
            Node {
                align_items: AlignItems::Center,
                padding: UiRect::all(Val::Px(8.0)),
                flex_grow: 1.0,
                flex_basis: Val::Percent(0.0),
                min_width: Val::ZERO,
                min_height: px(44),
                overflow: Overflow::hidden(),
                ..default()
            },
            observe(choose),
        ))
        .id();
    parent
        .world_mut()
        .spawn((
            ChildOf(button),
            Text::new(label),
            Node {
                min_width: Val::ZERO,
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                ..default()
            },
            TextLayout::no_wrap(),
            ThemeTextColor(tokens::TEXT_PRIMARY),
        ))
        .id()
}

fn spawn_row(
    parent: &mut ChildSpawner,
    dialog: Entity,
    state: &Management,
    meta: &ZoneQueueInfo,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> Entity {
    let id = meta.id.clone();
    let row = QueueRow { dialog, id: id.clone() };
    parent
        .spawn((
            row.clone(),
            Name::new(format!("queue_management_row_{}", id)),
            Node {
                align_items: AlignItems::Center,
                row_gap: Val::Px(4.0),
                column_gap: Val::Px(4.0),
                min_width: Val::Px(0.0),
                width: Val::Percent(100.0),
                height: Val::Px(44.0),
                flex_shrink: 0.0,
                border_radius: BorderRadius::all(Val::Px(6.0)),
                border: UiRect::top(Val::Px(2.0)),
                ..default()
            },
            ThemeBorderColor(tokens::BG_TRANSPARENT),
            ThemeBackgroundColor(if id == state.selected {
                tokens::ACCENT_DIM
            } else {
                tokens::BG_TRANSPARENT
            }),
            observe(on_drop),
            observe(on_drag_enter),
            observe(on_drag_over),
            observe(on_drag_leave),
        ))
        .with_children(|r| {
            if state.edit_available {
                r.spawn((
                    icon_button_bundle(
                        i18n.t("playlist-manage-reorder"),
                        icons.grip_vertical(),
                        ButtonKind::Ghost,
                    ),
                    Node {
                        min_width: px(44),
                        min_height: px(44),
                        ..default()
                    },
                    QueueDragHandle(row.clone()),
                    Name::new("queue_drag_handle"),
                    observe(on_drag_start),
                ));
            }
            let selected = id == state.selected;
            let mark = r
                .spawn((
                    icons.check(),
                    ThemeTextColor(tokens::ACCENT),
                    Node {
                        width: px(16),
                        height: px(16),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    if selected {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    },
                ))
                .id();
            let label = selection_button(r, meta.name.clone());
            r.spawn((
                PlaybackMark { dialog, id: id.clone() },
                icons.volume_2(),
                Node {
                    width: Val::Px(16.0),
                    height: Val::Px(16.0),
                    flex_shrink: 0.0,
                    ..default()
                },
                ThemeTextColor(tokens::ACCENT),
                if state.playing.as_ref() == Some(&id) {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                },
            ));
            let actions = state.edit_available.then(|| {
                let owner = r.target_entity();
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("name", meta.name.as_str());
                let rename = r
                    .spawn((
                        icon_button_bundle(
                            i18n.t_args("playlist-manage-rename", &args),
                            icons.pencil(),
                            ButtonKind::Ghost,
                        ),
                        Name::new("queue_rename"),
                        observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                            commands.queue(move |world: &mut World| begin_edit(world, owner));
                        }),
                    ))
                    .id();
                let remove = r
                    .spawn((
                        icon_button_bundle(
                            i18n.t_args("playlist-manage-remove", &args),
                            icons.x(),
                            ButtonKind::Destructive,
                        ),
                        Name::new("queue_remove"),
                        observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                            let id = id.clone();
                            commands.queue(move |world: &mut World| request_removal(world, dialog, Removal::One(id)));
                        }),
                    ))
                    .id();
                (rename, remove)
            });
            let owner = r.target_entity();
            r.world_mut()
                .entity_mut(owner)
                .insert(QueueRowControls { mark, label, actions });
        })
        .id()
}

fn spawn_rows(parent: &mut ChildSpawner, dialog: Entity, state: &Management, icons: &SvgIconsArc, i18n: &I18n) {
    for meta in state.playlists.iter() {
        spawn_row(parent, dialog, state, meta, icons, i18n);
    }
}

/// Pointer payloads retain the original picked child even while the event
/// target bubbles. Resolve only descendants of a real handle, never a row body.
fn drag_source(entity: Entity, handles: &Query<&QueueDragHandle>, parents: &Query<&ChildOf>) -> Option<QueueRow> {
    std::iter::once(entity)
        .chain(parents.iter_ancestors(entity))
        .find_map(|entity| handles.get(entity).ok().map(|handle| handle.0.clone()))
}

fn on_drag_start(
    ev: On<PointerDragStart>,
    handles: Query<&QueueDragHandle>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
    mut dialogs: Query<(&mut Management, &ds::DialogShell)>,
) {
    let Some(handle) = drag_source(ev.original_event_target(), &handles, &parents) else {
        return;
    };
    let Ok((mut state, shell)) = dialogs.get_mut(handle.dialog) else {
        return;
    };
    if state.busy || state.editing.is_some() || !state.edit_available {
        return;
    }
    state.drag_revision = Some(state.workspace_revision);
    commands.trigger(ui_widget::StopScroll { entity: shell.body });
}
fn on_drag_enter(
    ev: On<PointerDragEnter>,
    rows: Query<&QueueRow>,
    handles: Query<&QueueDragHandle>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
) {
    let (Ok(target), Some(source)) = (rows.get(ev.event_target()), drag_source(ev.dragged, &handles, &parents)) else {
        return;
    };
    if target.dialog == source.dialog && target.id != source.id {
        commands
            .entity(ev.event_target())
            .insert(ThemeBorderColor(tokens::ACCENT));
    }
}
fn on_drag_leave(ev: On<PointerDragLeave>, mut rows: Query<&mut Node, With<QueueRow>>, mut commands: Commands) {
    if let Ok(mut node) = rows.get_mut(ev.event_target()) {
        set_drop_border(&mut node, false);
        commands
            .entity(ev.event_target())
            .insert(ThemeBorderColor(tokens::BG_TRANSPARENT));
    }
}

type RowGeometry<'a> = (&'a ComputedNode, &'a UiGlobalTransform, &'a ComputedUiRenderTargetInfo);

fn is_after_row(pointer: &Pointer, (node, transform, target): RowGeometry<'_>, scale: f32) -> bool {
    node.normalize_point(*transform, pointer.position * target.scale_factor() / scale)
        .is_some_and(|point| point.y > 0.0)
}

fn set_drop_border(node: &mut Mut<Node>, after: bool) {
    let line = Val::Px(2.0);
    let border = if after { UiRect::bottom(line) } else { UiRect::top(line) };
    if node.border != border {
        node.border = border;
    }
}

fn on_drag_over(
    ev: On<PointerDragOver>,
    mut rows: Query<(&QueueRow, &mut Node, RowGeometry)>,
    handles: Query<&QueueDragHandle>,
    parents: Query<&ChildOf>,
    scale: Option<Res<UiScale>>,
) {
    let (Ok((target, mut node, geometry)), Some(source)) = (
        rows.get_mut(ev.event_target()),
        drag_source(ev.dragged, &handles, &parents),
    ) else {
        return;
    };
    if target.dialog == source.dialog && target.id != source.id {
        set_drop_border(
            &mut node,
            is_after_row(&ev.pointer, geometry, scale.as_deref().map_or(1.0, |scale| scale.0)),
        );
    }
}

fn on_drop(
    mut ev: On<PointerDragDrop>,
    mut rows: Query<(&QueueRow, &mut Node, RowGeometry)>,
    dialogs: Query<&Management>,
    handles: Query<&QueueDragHandle>,
    parents: Query<&ChildOf>,
    scale: Option<Res<UiScale>>,
    mut commands: Commands,
) {
    let (Ok((target, mut node, geometry)), Some(source)) = (
        rows.get_mut(ev.event_target()),
        drag_source(ev.dropped, &handles, &parents),
    ) else {
        return;
    };
    if target.dialog != source.dialog || target.id == source.id {
        return;
    }
    let Ok(state) = dialogs.get(target.dialog) else { return };
    let before = if is_after_row(&ev.pointer, geometry, scale.as_deref().map_or(1.0, |scale| scale.0)) {
        state
            .playlists
            .iter()
            .skip_while(|item| item.id != target.id)
            .skip(1)
            .find(|item| item.id != source.id)
            .map(|item| item.id.clone())
    } else {
        Some(target.id.clone())
    };
    ev.propagate(false);
    set_drop_border(&mut node, false);
    commands
        .entity(ev.event_target())
        .insert(ThemeBorderColor(tokens::BG_TRANSPARENT));
    commands.trigger(Action {
        dialog: target.dialog,
        kind: Operation::Move {
            id: source.id.clone(),
            before,
        },
    });
}

fn valid(world: &World, state: &Management) -> bool {
    world
        .get::<PlaylistPageSourceContext>(state.page)
        .is_some_and(|context| {
            context.source_target == state.target
                && context.authority_revision == state.authority_revision
                && world
                    .get_resource::<PlayerStateCache>()
                    .is_some_and(|cache| cache.effective_current_target() == Some(&state.target))
        })
        && super::surface::is_active(world, state.page)
        && world
            .get::<super::surface::QueueSurfaceOwner>(state.page)
            .is_some_and(|owner| owner.host_page == state.host_page)
}

fn begin_edit(world: &mut World, row: Entity) {
    let Some(QueueRow { dialog, id }) = world.get::<QueueRow>(row).cloned() else {
        return;
    };
    let Some(state) = world.get::<Management>(dialog) else {
        return;
    };
    if state.busy
        || !state.edit_available
        || state.editing.is_some()
        || !valid(world, state)
        || world
            .get::<PlaylistCurrentSort>(state.page)
            .is_none_or(|current| !current.write_gate.is_ready())
    {
        return;
    }
    let Some(meta) = state.playlists.iter().find(|meta| meta.id == id) else {
        return;
    };
    let name = meta.name.clone();
    if let Some(mut state) = world.get_mut::<Management>(dialog) {
        state.editing = Some(id);
        state.expected_name = Some(name.trim().to_owned());
        state.conflict_name = None;
    }
    let save = world.resource::<I18n>().t("save");
    let cancel = world.resource::<I18n>().t("cancel");
    world.entity_mut(row).remove::<QueueRowControls>().despawn_children();
    world.entity_mut(row).with_children(|r| {
        let input = r
            .spawn(ui_widget::dialog_input(ui_widget::TextInputProps {
                initial_value: name,
                width: Val::Percent(60.0),
                ..crate::ui::widget::user_text_input::required_name()
            }))
            .id();
        r.spawn((
            ui_widget::design_system::touch_button((save).into(), ui_widget::design_system::ButtonKind::Ghost, None),
            (
                Name::new("queue_rename_save"),
                observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.queue(move |world: &mut World| submit_name(world, dialog, input));
                }),
            ),
        ));
        r.spawn((
            ui_widget::design_system::touch_button((cancel).into(), ui_widget::design_system::ButtonKind::Ghost, None),
            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| {
                    if let Some(mut state) = world.get_mut::<Management>(dialog) {
                        if state.busy {
                            return;
                        }
                        state.editing = None;
                    }
                    rebuild(world, dialog);
                });
            }),
        ));
    });
}

fn submit_name(world: &mut World, dialog: Entity, input: Entity) {
    let Some(value) = world.get::<ui_widget::TextInputValue>(input) else {
        return;
    };
    let Ok(name) = lianyin_share::user_text::normalize_required_name(&value.0) else {
        let message = world.resource::<I18n>().t("input-validation-invalid");
        world.trigger(ui_widget::ShowToast::warning(message));
        return;
    };
    let Some(state) = world.get::<Management>(dialog) else {
        return;
    };
    let Some(id) = state.editing.clone() else { return };
    let Some(expected_name) = state.conflict_name.as_ref().or(state.expected_name.as_ref()).cloned() else {
        return;
    };
    world.trigger(Action {
        dialog,
        kind: Operation::Rename {
            id,
            name,
            expected_name,
        },
    });
}

fn rebuild(world: &mut World, dialog: Entity) {
    let Some(mut state) = world.get_mut::<Management>(dialog) else {
        return;
    };
    let editing_removed = state
        .editing
        .as_ref()
        .is_some_and(|id| !state.playlists.iter().any(|meta| meta.id == *id));
    if editing_removed {
        state.editing = None;
        state.expected_name = None;
        state.conflict_name = None;
    }
    let state = state.clone();
    let Some(rows) = world.get::<ds::DialogShell>(dialog).map(|shell| shell.body) else {
        return;
    };
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    if editing_removed {
        world.trigger(super::warning_event("playlist-rename-target-removed"));
    }
    let mut retained = std::collections::HashMap::new();
    let mut tail = None;
    for child in world
        .get::<Children>(rows)
        .into_iter()
        .flat_map(|children| children.iter())
    {
        if let Some(row) = world.get::<QueueRow>(child) {
            retained.insert(row.id.clone(), child);
        } else {
            tail = Some(child);
        }
    }
    let mut order = Vec::with_capacity(state.playlists.len() + 1);
    for meta in state.playlists.iter() {
        let row = match retained.remove(&meta.id) {
            Some(row) if world.get::<QueueRowControls>(row).is_some() || state.editing.as_ref() == Some(&meta.id) => {
                row
            }
            _ => {
                let mut row = Entity::PLACEHOLDER;
                world
                    .entity_mut(rows)
                    .with_children(|parent| row = spawn_row(parent, dialog, &state, meta, &icons, &i18n));
                row
            }
        };
        let selected = meta.id == state.selected;
        let background = if selected {
            tokens::ACCENT_DIM
        } else {
            tokens::BG_TRANSPARENT
        };
        if world
            .get::<ThemeBackgroundColor>(row)
            .is_none_or(|value| value.0 != background)
        {
            world.entity_mut(row).insert(ThemeBackgroundColor(background));
        }
        if let Some(controls) = world.get::<QueueRowControls>(row).copied() {
            if let Some(mut visibility) = world.get_mut::<Visibility>(controls.mark) {
                visibility.set_if_neq(if selected {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if let Some(mut label) = world.get_mut::<Text>(controls.label)
                && label.0 != meta.name
            {
                label.0.clone_from(&meta.name);
                if let Some((rename, remove)) = controls.actions {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("name", meta.name.as_str());
                    for (button, key) in [(rename, "playlist-manage-rename"), (remove, "playlist-manage-remove")] {
                        if let Some(mut accessible) = world.get_mut::<bevy::a11y::AccessibilityNode>(button) {
                            accessible.set_label(i18n.t_args(key, &args));
                        }
                    }
                }
            }
        }
        order.push(row);
    }
    order.extend(tail);
    ui_widget::retained::sync_with(world, rows, &order, ds::leave_dialog_subtree);
    rebuild_footer(world, dialog);
}

fn on_action(ev: On<Action>, mut commands: Commands) {
    let dialog = ev.dialog;
    let kind = ev.kind.clone();
    commands.queue(move |world: &mut World| {
        let Some(state) = world.get::<Management>(dialog).cloned() else {
            return;
        };
        if state.editing.is_some() && !matches!(kind, Operation::Rename { .. }) {
            return;
        }
        let can_edit = world
            .get_resource::<PlayerStateCache>()
            .zip(world.get::<PlaylistPageSourceContext>(state.page))
            .is_some_and(|(cache, context)| super::route_guard::playlist_queue_edit_allowed(cache, context));
        if !can_edit
            || state.busy
            || world.get::<Visibility>(dialog) == Some(&Visibility::Hidden)
            || !valid(world, &state)
            || world
                .get::<PlaylistCurrentSort>(state.page)
                .is_none_or(|s| !s.write_gate.is_ready())
        {
            return;
        }
        let expected_revision = if matches!(kind, Operation::Move { .. }) {
            let Some(revision) = state.drag_revision else {
                return;
            };
            revision
        } else {
            state.workspace_revision
        };
        let Some(generation) = world
            .get_mut::<PlaylistCurrentSort>(state.page)
            .and_then(|mut current| current.write_gate.begin_mutation())
        else {
            return;
        };
        if let Some(mut current) = world.get_mut::<Management>(dialog) {
            current.busy = true;
            if let Operation::Rename { expected_name, .. } = &kind {
                current.expected_name = Some(expected_name.clone());
                current.conflict_name = None;
            }
        }
        super::sync_playlist_toolbar_buttons(world);
        world.commands().trigger(AsyncTask::spawn(async move |ivk| {
            let result: anyhow::Result<(bool, Vec<String>)> = async {
                match kind {
                    Operation::Rename {
                        id,
                        name,
                        expected_name,
                    } => {
                        let outcome = ivk
                            .rename_playlist(RenamePlaylistInvoke {
                                zone_target: state.target.clone(),
                                remote: state.remote,
                                playlist_id: id.clone(),
                                name,
                                expected_name,
                            })
                            .await?;
                        anyhow::ensure!(
                            outcome.receipt.queue.target == state.target && outcome.receipt.queue.queue_id == id,
                            "queue receipt target changed"
                        );
                        outcome.receipt.result?;
                        Ok((!outcome.issues.is_empty(), Vec::new()))
                    }
                    Operation::Move { id, before } => {
                        let outcome = ivk
                            .move_zone_workspace_queue(MoveZoneWorkspaceQueueInvoke {
                                zone_target: state.target.clone(),
                                remote: state.remote,
                                expected_revision,
                                playlist_id: id,
                                before_queue_id: before,
                            })
                            .await?;
                        workspace_result(outcome, &state.target)
                    }
                    Operation::Remove(Removal::One(id)) => {
                        let outcome = ivk
                            .delete_playlist(DeletePlaylistInvoke {
                                zone_target: state.target.clone(),
                                remote: state.remote,
                                expected_revision,
                                playlist_id: id,
                            })
                            .await?;
                        workspace_result(outcome, &state.target)
                    }
                    Operation::Remove(Removal::Others) => {
                        let outcome = ivk
                            .delete_other_zone_queues(DeleteOtherZoneQueuesInvoke {
                                zone_target: state.target.clone(),
                                remote: state.remote,
                                expected_revision,
                                keep_playlist_id: state.selected.clone(),
                            })
                            .await?;
                        workspace_result(outcome, &state.target)
                    }
                }
            }
            .await;
            let mut cq = bevy::ecs::world::CommandQueue::default();
            cq.push(move |world: &mut World| {
                // Settle the original page's write even after close, Back or Zone change.
                // Queue management affects metadata as well as tracks, so reuse the
                // existing deferred canonical reload instead of the track-only refresh.
                let same_owner = state.owns_source(world);
                let refresh = same_owner
                    .then(|| {
                        world
                            .get_mut::<PlaylistCurrentSort>(state.page)
                            .and_then(|mut current| {
                                (current.playlist_id == state.selected)
                                    .then(|| current.write_gate.begin_refresh(generation, None))
                                    .flatten()
                            })
                    })
                    .flatten();
                let Some(refresh) = refresh else {
                    return;
                };
                super::observers::defer_playlist_refresh(world, state.page, refresh, None, None);
                // The original write has a terminal state; stale UI results still
                // cannot update a different page or authority incarnation.
                if !valid(world, &state) {
                    return;
                }
                let visible = world.get::<Management>(dialog).is_some()
                    && world.get::<Visibility>(dialog) != Some(&Visibility::Hidden);
                match result {
                    Ok((incomplete, deleted)) => {
                        if visible {
                            if let Some(mut current) = world.get_mut::<Management>(dialog) {
                                current.busy = false;
                                current.editing = None;
                                current.pending_removal = None;
                                current.drag_revision = None;
                            }
                            rebuild(world, dialog);
                        }
                        if deleted.contains(&state.selected) {
                            super::surface::set_selection(
                                world,
                                state.page,
                                super::surface::QueueSurfaceSelection::FollowZoneBrowse,
                            );
                        }
                        if incomplete {
                            world.trigger(super::warning_event("playlist-update-incomplete"));
                        }
                    }
                    Err(error) => {
                        tracing::warn!(?error, "Queue management failed");
                        if visible {
                            if let Some(mut current) = world.get_mut::<Management>(dialog) {
                                current.busy = false;
                            }
                        }
                        if let Some(ZoneEditError::NameConflict { current_name }) =
                            error.downcast_ref::<ZoneEditError>()
                        {
                            if visible && let Some(mut current) = world.get_mut::<Management>(dialog) {
                                current.conflict_name = Some(current_name.clone());
                            }
                            let mut args = fluent_bundle::FluentArgs::new();
                            args.set("name", current_name.clone());
                            let message = world.resource::<I18n>().t_args("playlist-rename-conflict", &args);
                            world.trigger(ui_widget::ShowToast::warning(message));
                        } else {
                            world.trigger(super::warning_event("playlist-manage-failed"));
                        }
                    }
                }
            });
            Ok(cq)
        }));
    });
}

fn maintain(
    mut dialogs: Query<(Entity, &mut Management, &mut ds::DismissibleModal, &Visibility)>,
    pages: Query<(
        Option<&PlaylistPageSourceContext>,
        Option<&PlaylistCurrentSort>,
        &AllPlaylistsMeta,
        Option<&super::loading::PlaylistLoadState>,
    )>,
    selectors: Query<(Entity, &PlaylistSelectorBtn)>,
    navigation: Res<PageNavigationState>,
    surfaces: super::surface::QueueSurfaces,
    cache: Option<Res<PlayerStateCache>>,
    mut commands: Commands,
) {
    for (dialog, mut state, mut modal, visibility) in &mut dialogs {
        if *visibility == Visibility::Hidden {
            continue;
        }
        let authority_valid = cache.as_deref().is_some_and(|cache| {
            cache
                .effective_current_target()
                .is_some_and(|target| target == &state.target)
                && cache
                    .control_authority_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.control_authority_revision == state.authority_revision)
        });
        if !authority_valid {
            close(&mut commands, dialog);
            continue;
        }
        // Deleting the displayed queue can route to the workspace root. Keep
        // the management overlay and adopt that page once its data is ready.
        if navigation.has_pending() {
            continue;
        }
        let Some(page) = surfaces.active_container() else {
            close(&mut commands, dialog);
            continue;
        };
        let Some(owner) = surfaces.active_owner(page) else {
            continue;
        };
        if page != state.page && (state.page != state.host_page || owner.host_page != page) {
            close(&mut commands, dialog);
            continue;
        }
        if state.busy {
            continue;
        }
        let host_page = owner.host_page;
        let Ok((context, current, all, load)) = pages.get(page) else {
            // Empty workspace has no writable queue. Its empty dialog remains
            // available to close, without inventing a placeholder queue owner.
            continue;
        };
        let (Some(context), Some(current)) = (context, current) else {
            if all.target.as_ref() == Some(&state.target)
                && all.queues.is_empty()
                && load.is_some_and(|load| *load == super::loading::PlaylistLoadState::Ready)
                && (!state.playlists.is_empty() || state.page != page)
            {
                let revision = all.revision;
                commands.queue(move |world: &mut World| {
                    if let Some(mut state) = world.get_mut::<Management>(dialog) {
                        state.page = page;
                        state.host_page = host_page;
                        state.playlists = Default::default();
                        state.selected.clear();
                        state.queue.clear();
                        state.pending_removal = None;
                        state.workspace_revision = revision;
                    }
                    rebuild(world, dialog);
                });
            }
            continue;
        };
        if context.source_target != state.target || context.authority_revision != state.authority_revision {
            continue;
        }
        if !current.write_gate.is_ready() || load.is_some_and(|load| *load != super::loading::PlaylistLoadState::Ready)
        {
            continue;
        }
        // A replacement title button only changes where focus returns.
        if selectors
            .get(modal.return_focus)
            .ok()
            .is_none_or(|(_, s)| s.container_id != page)
            && let Some((selector, _)) = selectors.iter().find(|(_, s)| s.container_id == page)
        {
            modal.return_focus = selector;
        }
        if page != state.page
            || current.playlist_id != state.selected
            || all.revision != state.workspace_revision
            || all.queues != state.playlists
        {
            let playlists = all.queues.clone();
            let workspace_revision = all.revision;
            let selected = current.playlist_id.clone();
            let queue = context.queue_id.clone();
            commands.queue(move |world: &mut World| {
                if let Some(mut current) = world.get_mut::<Management>(dialog) {
                    if current.busy {
                        return;
                    }
                    current.page = page;
                    current.host_page = host_page;
                    current.playlists = playlists;
                    current.workspace_revision = workspace_revision;
                    current.selected = selected;
                    current.queue = queue;
                    current.pending_removal = None;
                }
                rebuild(world, dialog);
            });
        } else if !std::sync::Arc::ptr_eq(&all.queues, &state.playlists) {
            // Reopening the same snapshot need not interrupt editing or repeat a deep comparison.
            state.playlists = all.queues.clone();
        }
    }
}

fn sync_playing(
    cache: Option<Res<PlayerStateCache>>,
    mut dialogs: Query<(Entity, &mut Management, &Visibility)>,
    mut marks: Query<(&PlaybackMark, &mut Visibility), Without<Management>>,
    mut commands: Commands,
) {
    let Some(cache) = cache.filter(|cache| cache.is_changed()) else {
        return;
    };
    for (dialog, mut state, visibility) in &mut dialogs {
        if *visibility == Visibility::Hidden {
            continue;
        }
        let playing = playing_queue(&cache, &state.target);
        if state.playing.as_ref() == playing {
            continue;
        }
        state.playing = playing.cloned();
        if state.pending_removal.is_some() {
            state.pending_removal = None;
            commands.queue(move |world: &mut World| rebuild_footer(world, dialog));
        }
        for (mark, mut visibility) in &mut marks {
            if mark.dialog != dialog {
                continue;
            }
            let next = if Some(&mark.id) == playing {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            if *visibility != next {
                *visibility = next;
            }
        }
    }
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_action).add_systems(
        Update,
        (sync_playing, maintain)
            .chain()
            .after(super::loading::sync_shared_workspace),
    );
}

fn workspace_result(
    outcome: lianyin_share::structs::zone_control::ZoneWorkspaceEditOutcome,
    target: &ZoneTarget,
) -> anyhow::Result<(bool, Vec<String>)> {
    anyhow::ensure!(&outcome.receipt.target == target, "workspace receipt target changed");
    let commit = outcome.receipt.result?;
    Ok((!outcome.issues.is_empty(), commit.deleted_queue_ids))
}
