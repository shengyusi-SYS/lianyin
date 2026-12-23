//! One Native presentation for Zone details, clients and output candidates.
//! Data reads and request lifetimes remain with their existing consumers.
use super::*;
use crate::router_setup::PageNavigationState;
use bevy::{
    input::{ButtonState, keyboard::KeyboardInput},
    input_focus::{FocusCause, FocusedInput, InputFocus},
    ui_widgets::RequestClose,
};
use bevy_flair::prelude::*;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component, Clone, Copy)]
pub(super) enum HeadingPart {
    Title,
    Subtitle,
}

impl HeadingPart {
    pub(super) fn update(self, mut text: Mut<Text>, title: &str, subtitle: &str) {
        let value = match self {
            Self::Title => title,
            Self::Subtitle => subtitle,
        };
        if text.0 != value {
            value.clone_into(&mut text.0);
        }
    }
}

#[derive(Component)]
pub(crate) struct ZoneDialogSurface {
    inherits_player: bool,
}
#[derive(Component, Clone, Copy)]
pub(super) struct DetailTabsSlot(pub Entity);
pub(crate) struct Context {
    pub host: Entity,
    pub opener: Entity,
}

/// Preserve native keyboard dismissal when a successful refresh retires its
/// focused row. This belongs to the retained dialog, before removing children.
pub(crate) fn prepare_subtree_removal(world: &mut World, subtree: Entity) {
    let Some(focused) = world.get_resource::<InputFocus>().and_then(InputFocus::get) else {
        return;
    };
    let ancestors =
        |start| std::iter::successors(Some(start), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent));
    if !ancestors(focused).any(|entity| entity == subtree) {
        return;
    }
    let dialog = ancestors(subtree).find_map(|entity| world.get::<ds::ModalParts>(entity).map(|parts| parts.dialog));
    if let Some(dialog) = dialog {
        world
            .resource_mut::<InputFocus>()
            .set(dialog, bevy::input_focus::FocusCause::Navigated);
    }
}
pub(crate) fn context(world: &World, fallback: Entity, source: Option<Entity>) -> Context {
    let source = source
        .or_else(|| world.get_resource::<InputFocus>().and_then(InputFocus::get))
        .unwrap_or(fallback);
    let chain = || {
        std::iter::successors(Some(source), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
    };
    let opener = chain()
        .find_map(|entity| {
            world
                .get::<ds::DismissiblePopover>(entity)
                .map(|panel| panel.return_focus)
                .or_else(|| world.get::<ds::Popup>(entity).map(|popup| popup.trigger))
        })
        .unwrap_or(source);
    // A nested picker/confirmation stays under its dialog; replacing a Quick
    // surface stays under the retained Player palette owner instead of its item.
    let host = chain()
        .find(|entity| world.get::<ZoneDialogSurface>(*entity).is_some())
        .or_else(|| {
            chain().find(|entity| {
                world
                    .get::<crate::ui::view::player::PlayerAppearance>(*entity)
                    .is_some()
            })
        })
        .unwrap_or(fallback);
    Context { host, opener }
}
pub(super) fn register(app: &mut App) {
    app.add_observer(close_legacy_request).add_systems(Update, sync_theme);
}
fn close_legacy_request(
    mut event: On<ui_widget::RequestDialogClose>,
    surfaces: Query<(), With<ZoneDialogSurface>>,
    mut commands: Commands,
) {
    if surfaces.contains(event.entity) {
        event.propagate(false);
        commands.trigger(RequestClose { source: event.entity });
    }
}
fn close_button(event: On<TapActivate>, mut commands: Commands) {
    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity });
}
#[derive(Component, PartialEq)]
pub(super) struct NativeMemberAction {
    pub target: ZoneTarget,
    pub command: MemberCommand,
}
pub(super) fn member_action(event: On<TapActivate>, actions: Query<&NativeMemberAction>, mut commands: Commands) {
    let Ok(binding) = actions.get(event.entity) else { return };
    let action = MemberAction {
        target: binding.target.clone(),
        command: binding.command.clone(),
    };
    if matches!(&action.command, MemberCommand::Leave(_) | MemberCommand::Remove { .. }) {
        commands.trigger(ConfirmMemberAction(action, Some(event.entity)));
    } else {
        commands.trigger(action);
    }
}
pub(crate) struct Shell {
    pub root: Entity,
    pub header: Entity,
    pub body: Entity,
    pub footer: Entity,
}
pub(crate) fn spawn(world: &mut World, context: Context, title: String, subtitle: String, id: &str) -> Option<Shell> {
    // A deferred handoff may run after Back retired its page. Validate before
    // creating a Modal: ChildOf does not dispose children of a missing host.
    if !world.entities().contains(context.host)
        || (world
            .get::<crate::ui::view::player::PlayerAppearance>(context.host)
            .is_some()
            && !world.get_resource::<PageNavigationState>().is_some_and(|navigation| {
                !navigation.has_pending() && navigation.current().and_then(|page| page.instance()) == Some(context.host)
            }))
    {
        return None;
    }
    let focus_heading = matches!(
        id,
        "zone-details" | "zone-invite" | "zone-invitation-progress" | "player-audio-path"
    );
    let autofocus = || bsn! { template(|_| Ok(bevy::input_focus::AutoFocus)) };
    let title_focus = focus_heading.then(autofocus);
    let close_focus = (!focus_heading).then(autofocus);
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let root=match world.spawn_scene(ds::modal(id.into(),context.opener,bsn_list! {
        @ds::dialog_shell(bsn_list! {
            Node::default() ClassList::new("zone-dialog-heading") Children [
                Node::default() ClassList::new("zone-dialog-identity") Children [
                    Text(title) template(|_| Ok(HeadingPart::Title)) ClassList::new("zone-dialog-title") @{title_focus}
                    -- Text(subtitle) template(|_| Ok(HeadingPart::Subtitle)) ClassList::new("zone-dialog-subtitle")
                ]
                -- @ds::icon_button(i18n.t("close"),bsn_list!{@ds::svg_icon(icons.x())},ButtonKind::Ghost)
                   @{close_focus} on(close_button)
            ]
        },(),())
    })) {Ok(entity)=>entity.id(),Err(error)=>{error!(?error,"could not mount Zone dialog");return None}};
    let Some(dialog) = world.get::<ds::ModalParts>(root).map(|parts| parts.dialog) else {
        return None;
    };
    let Some(shell) = world
        .get::<Children>(dialog)
        .and_then(|children| children.iter().find_map(|entity| world.get::<ds::DialogShell>(entity)))
        .cloned()
    else {
        return None;
    };
    let inherits_player = std::iter::successors(Some(context.host), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .any(|entity| world.get::<crate::ui::view::player::PlayerAppearance>(entity).is_some());
    let stylesheet = crate::ui::view::player::stylesheet(world);
    // DismissibleModal already registered this root. DialogOverlay is only the
    // targeted legacy protocol; Back's legacy adapter therefore skips it.
    world.entity_mut(root).insert((
        ChildOf(context.host),
        ZoneDialogSurface { inherits_player },
        ui_widget::DialogOverlay,
        ui_widget::ManagedDialogClose,
        ClassList::new("barrier player zone-dialog-barrier"),
        Styled::new(stylesheet),
    ));
    world
        .entity_mut(dialog)
        .insert((ui_widget::DialogContainer, ClassList::new("dialog zone-dialog")));
    world
        .entity_mut(shell.header)
        .insert(ClassList::new("ly-dialog-header zone-dialog-header"));
    world
        .entity_mut(shell.body)
        .insert(ClassList::new("ly-dialog-body zone-dialog-body"));
    world.entity_mut(shell.footer).insert((
        ui_widget::DialogFooter,
        ClassList::new("ly-dialog-footer zone-dialog-footer"),
    ));
    if matches!(id, "zone-invite" | "zone-invitation-progress") {
        world
            .entity_mut(dialog)
            .insert(ClassList::new("dialog zone-dialog zone-collaboration-dialog"));
        world.get_mut::<ClassList>(root)?.add("zone-collaboration-barrier");
        if world.get::<ZoneDialogSurface>(context.host).is_some() {
            world.get_mut::<ClassList>(root)?.add("zone-nested");
        }
    }
    if !inherits_player {
        if let Some(theme) = world.get_resource::<ui_widget::UiTheme>() {
            let style = standalone_theme_style(theme);
            world.entity_mut(root).insert(style);
        }
    }
    Some(Shell {
        root,
        header: shell.header,
        body: shell.body,
        footer: shell.footer,
    })
}

pub(super) fn spawn_join_progress(world: &mut World, context: Context, title: String, request: ZoneJoinRequest) {
    let body = if request.invitation {
        let Some(shell) = spawn(world, context, title, String::new(), "zone-invitation-progress") else {
            return;
        };
        world.entity_mut(shell.footer).insert(Node {
            display: Display::None,
            ..default()
        });
        shell.body
    } else if world
        .get_resource::<crate::ui::viewport::ViewportSize>()
        .is_some_and(|size| *size < crate::ui::viewport::ViewportSize::Medium)
        && let Some(page) = inline_page(world, &context, &title, None)
    {
        page.body
    } else if let Some(shell) = spawn(world, context, title, String::new(), "zone-join-progress") {
        shell.body
    } else {
        return;
    };
    let loading = world.resource::<I18n>().t("zone-clients-loading");
    let status = world
        .spawn((Text::new(loading), ClassList::new("zone-detail-status"), ChildOf(body)))
        .id();
    world.spawn((
        Node::default(),
        ClassList::new("zone-detail-content"),
        ChildOf(body),
        ZoneClientDialogBody {
            view: DialogView::Join(request),
            generation: Uuid::new_v4(),
            status,
        },
    ));
}

// Use the same resolved local identity as the actions, even before a playback snapshot exists.
pub(super) fn invitation_heading(
    world: &mut World,
    content: Entity,
    request: &ZoneJoinRequest,
    host: bool,
    i18n: &I18n,
) {
    let Some(header) = std::iter::successors(Some(content), |id| world.get::<ChildOf>(*id).map(ChildOf::parent))
        .find_map(|entity| world.get::<ds::DialogShell>(entity).map(|s| s.header))
    else {
        return;
    };
    let name = invitation::peer_name(
        world,
        if host {
            request.client_endpoint_id
        } else {
            request.target.host_endpoint_id
        },
    );
    let subtitle = if host {
        format!("{} · {name}", request.zone_name)
    } else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("peer", name);
        args.set("zone", request.zone_name.as_str());
        i18n.t_args("zone-invite-pending", &args)
    };
    let title = i18n.t(if host { "zone-invite-sent" } else { "zone-invite-title" });

    let mut children = world.query::<&Children>();
    let ids = children
        .query(world)
        .iter_descendants::<Children>(header)
        .collect::<Vec<_>>();
    for id in ids {
        if let Some(part) = world.get::<HeadingPart>(id).copied()
            && let Some(label) = world.get_mut::<Text>(id)
        {
            part.update(label, &title, &subtitle);
        }
    }
}

/// Keep the details tree mounted, including its selected tab and scroll position.
pub(super) fn inline_page(
    world: &mut World,
    context: &Context,
    title: &str,
    zone: Option<(ZoneTarget, String)>,
) -> Option<Shell> {
    let dialog = world.get::<ds::ModalParts>(context.host)?.dialog;
    let details = world.get::<Children>(dialog)?.iter().find(|entity| {
        world.get::<ds::DialogShell>(*entity).is_some()
            && world
                .get::<Node>(*entity)
                .is_some_and(|node| node.display != Display::None)
    })?;
    let label = world.resource::<I18n>().t("zone-clients-back-to-details");
    let arrow = world.resource::<ResSvgIcons>().icons.arrow_left();
    let pane = world.spawn_scene(ds::dialog_shell((), (), ())).ok()?.id();
    let parts = world.get::<ds::DialogShell>(pane)?.clone();
    let path = zone.is_some();
    world.entity_mut(pane).insert((
        Name::new(if path {
            "zone-audio-path-pane"
        } else {
            "zone-join-progress-pane"
        }),
        ChildOf(dialog),
        ClassList::new("ly-dialog-shell zone-detail-subpage"),
        ds::ForeignOverlay {
            return_focus: Some(context.opener),
            backdrop: None,
        },
    ));
    world.entity_mut(pane).observe(
        move |mut event: On<RequestClose>,
              mut shells: Query<&mut Node, With<ds::DialogShell>>,
              mut commands: Commands| {
            event.propagate(false);
            if let Ok([mut previous, mut current]) = shells.get_many_mut([details, pane]) {
                previous.display = Display::Flex;
                current.display = Display::None;
            }
            commands.trigger(DeferredTask::next(move |commands| {
                commands.entity(pane).try_despawn();
            }));
        },
    );
    world.entity_mut(pane).observe(
        move |mut event: On<FocusedInput<KeyboardInput>>, mut commands: Commands| {
            if event.input.key_code == KeyCode::Escape && event.input.state == ButtonState::Pressed {
                event.propagate(false);
                commands.trigger(RequestClose { source: pane });
            }
        },
    );
    world
        .entity_mut(parts.body)
        .insert(ClassList::new("ly-dialog-body zone-dialog-body"));
    let back = world
        .spawn((
            Name::new(if path {
                "zone-audio-path-back"
            } else {
                "zone-join-progress-back"
            }),
            ChildOf(parts.header),
            Node::default(),
            ds::icon_button_root(label, ButtonKind::Ghost),
            children![ds::button_icon(arrow)],
            observe(move |_: On<TapActivate>, mut commands: Commands| commands.trigger(RequestClose { source: pane })),
        ))
        .id();
    let identity = world
        .spawn((
            Node::default(),
            ClassList::new("zone-dialog-identity"),
            ChildOf(parts.header),
        ))
        .id();
    world.spawn((Text::new(title), ClassList::new("zone-dialog-title"), ChildOf(identity)));
    if let Some((target, name)) = zone {
        world
            .entity_mut(pane)
            .insert(crate::ui::zone_view_interests::ZoneViewTarget(target.clone()));
        world.spawn((
            Text::new(name),
            ZoneTargetName {
                target,
                suffix: String::new(),
            },
            ClassList::new("zone-dialog-subtitle"),
            ChildOf(identity),
        ));
    }
    world.get_mut::<Node>(parts.footer)?.display = Display::None;
    // Only the visible shell contributes its intrinsic height to the dialog.
    world.get_mut::<Node>(details)?.display = Display::None;
    if let Some(mut focus) = world.get_resource_mut::<InputFocus>() {
        focus.set(back, FocusCause::Navigated);
    }
    Some(Shell {
        root: pane,
        header: parts.header,
        body: parts.body,
        footer: parts.footer,
    })
}
pub(super) fn spawn_details(world: &mut World, context: Context, title: String, view: DialogView) {
    let i18n = world.resource::<I18n>().clone();
    let initial_name = title.clone();
    let target = match &view {
        DialogView::Details(target) | DialogView::Clients(target) => target.clone(),
        _ => return,
    };
    let Some(shell) = spawn(world, context, title, i18n.t("settings-audio-zones"), "zone-details") else {
        return;
    };
    world.entity_mut(shell.root).insert(ClassList::new(
        "barrier player zone-dialog-barrier zone-details-barrier",
    ));
    let tabs = world
        .spawn((
            Node::default(),
            ClassList::new("zone-detail-tabs-slot"),
            ChildOf(shell.header),
        ))
        .id();
    let status = world
        .spawn((
            Text::new(i18n.t("zone-clients-loading")),
            Node::default(),
            ClassList::new("zone-detail-status"),
            ChildOf(shell.body),
        ))
        .id();
    let content = world
        .spawn((
            Node::default(),
            ClassList::new("zone-detail-content"),
            DetailTabsSlot(tabs),
            ChildOf(shell.body),
        ))
        .id();
    super::live_details::mount_tabs(
        world,
        content,
        usize::from(matches!(&view, DialogView::Clients(_))),
        false,
        &i18n,
    );
    let refresh = world
        .spawn_scene(ds::button(i18n.t("zone-clients-refresh"), ButtonKind::Ghost))
        .map(|entity| entity.id());
    if let Ok(refresh) = refresh {
        world
            .entity_mut(refresh)
            .insert((
                ChildOf(shell.body),
                ZoneDetailRefresh(status),
                Node {
                    display: Display::None,
                    ..default()
                },
            ))
            .observe(move |_: On<TapActivate>, mut commands: Commands| commands.trigger(RefreshDialog(content)));
    }
    super::live_details::mount_detail_controls(world, &shell, content, target, initial_name, &i18n);
    world.entity_mut(shell.footer).insert(Node {
        display: Display::None,
        ..default()
    });
    world.entity_mut(content).insert(ZoneClientDialogBody {
        view,
        generation: Uuid::new_v4(),
        status,
    });
}
fn standalone_theme_style(theme: &ui_widget::UiTheme) -> InlineStyle {
    let mut style = crate::ui::layout::ordinary_theme_style(theme);
    // Shared player controls use these bounds; this shell adds its own tighter
    // width and viewport padding without depending on a mounted player page.
    style.set("--player-unit", "1px");
    style.set("--player-panel-maxwidth", "100vw");
    style.set("--player-panel-maxheight", "100vh");
    style
}
fn sync_theme(
    theme: Option<Res<ui_widget::UiTheme>>,
    surfaces: Query<(Entity, &ZoneDialogSurface)>,
    mut commands: Commands,
) {
    let Some(theme) = theme.filter(|theme| theme.is_changed()) else {
        return;
    };
    for (entity, surface) in &surfaces {
        if !surface.inherits_player {
            commands.entity(entity).insert(standalone_theme_style(&theme));
        }
    }
}
