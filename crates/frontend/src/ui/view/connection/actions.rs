use bevy::{ecs::world::CommandQueue, prelude::*, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::InvokeSenderTrait;
use lianyin_share::structs::zone_control::{ZoneJoinRequest, ZoneJoinStatus, ZoneTarget};
use ui_widget::{
    CollapsibleChanged, CollapsibleChevron, CollapsibleHeader, CollapsiblePanel, TapActivate, ThemeTextColor,
    design_system::{ButtonKind, labelled_button},
    tokens,
};

use crate::ui::view::settings::{SyncRegionCreated, open_create_region};

use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{ui_event::ZoneJoinProgressChanged, widget::zone_members},
};

#[derive(Component)]
struct Setup;

#[derive(Component, Default)]
struct SetupActions(Option<SetupView>);

#[derive(Resource, Default)]
enum SetupProgress {
    #[default]
    Start,
    AddingOutput(ZoneTarget),
    Joining(ZoneJoinRequest),
}

#[derive(Clone, PartialEq, Eq)]
enum SetupView {
    Start,
    AddOutput(ZoneTarget),
    Waiting,
    Configured(ZoneTarget),
}

pub(super) fn setup_entry(icons: &SvgIconsArc, i18n: &I18n) -> impl Bundle + use<> {
    (
        Setup,
        CollapsiblePanel { expanded: false },
        ClassList::new("connection-setup-entry"),
        Node {
            grid_column: GridPlacement::start(1),
            grid_row: GridPlacement::start(2),
            ..super::column()
        },
        children![super::action_row_with_indicator(
            i18n.t("connection-sync-setup"),
            None,
            icons.link_2(),
            (
                icons.chevron_down(),
                super::icon_node(16.0),
                CollapsibleChevron,
                ThemeTextColor(tokens::TEXT_MUTED),
                Pickable::IGNORE,
            ),
            CollapsibleHeader,
        )],
    )
}

pub(super) fn install(app: &mut App) {
    app.init_resource::<SetupProgress>()
        .add_observer(
            |event: On<SyncRegionCreated>, mut progress: ResMut<SetupProgress>, mut commands: Commands| {
                *progress = SetupProgress::AddingOutput(event.0.clone());
                commands.queue(refresh_setup_actions);
            },
        )
        .add_observer(sync_setup)
        .add_observer(on_guided_join)
        .add_observer(on_join_progress)
        .add_observer(|_: On<zone_members::JoinedZoneRosterChanged>, mut commands: Commands| {
            commands.queue(|world: &mut World| {
                if let SetupProgress::Joining(request) = world.resource::<SetupProgress>()
                    && request.status == ZoneJoinStatus::Committed
                    && !zone_members::joined_targets(world)
                        .iter()
                        .any(|entry| entry.target == request.target)
                {
                    *world.resource_mut::<SetupProgress>() = SetupProgress::Start;
                }
                refresh_setup_actions(world);
            });
        });
}

fn sync_setup(
    event: On<CollapsibleChanged>,
    panels: Query<(&Children, &CollapsiblePanel), With<Setup>>,
    actions: Query<(), With<SetupActions>>,
    mut commands: Commands,
) {
    let Ok((children, _)) = panels.get(event.entity) else {
        return;
    };
    if let Some(entity) = children.iter().find(|child| actions.contains(*child)) {
        if !event.expanded {
            commands.entity(entity).despawn();
        }
        return;
    }
    if event.expanded {
        let owner = event.entity;
        commands.queue(move |world: &mut World| open_setup_actions(world, owner));
    }
}

fn open_setup_actions(world: &mut World, panel: Entity) {
    let Some(view) = world.get::<CollapsiblePanel>(panel) else {
        return;
    };
    if !view.expanded {
        return;
    }
    let host = world
        .spawn((
            ChildOf(panel),
            SetupActions::default(),
            ClassList::new("connection-setup-actions"),
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Start,
                row_gap: Val::Px(6.0),
                ..default()
            },
        ))
        .id();
    render_setup_actions(world, host);
}

fn on_guided_join(
    event: On<zone_members::GuidedZoneJoinStarted>,
    mut progress: ResMut<SetupProgress>,
    mut commands: Commands,
) {
    *progress = SetupProgress::Joining(event.0.clone());
    commands.queue(refresh_setup_actions);
}

fn on_join_progress(event: On<ZoneJoinProgressChanged>, mut progress: ResMut<SetupProgress>, mut commands: Commands) {
    if let SetupProgress::Joining(request) = &mut *progress
        && request.request_id == event.request.request_id
        && request.target == event.request.target
        && *request != event.request
    {
        *request = event.request.clone();
        commands.queue(refresh_setup_actions);
    }
}

pub(super) fn refresh_setup_actions(world: &mut World) {
    let hosts = world
        .query_filtered::<Entity, With<SetupActions>>()
        .iter(world)
        .collect::<Vec<_>>();
    for host in hosts {
        render_setup_actions(world, host);
    }
}

fn render_setup_actions(world: &mut World, host: Entity) {
    let view = match world.resource::<SetupProgress>() {
        SetupProgress::Start => SetupView::Start,
        SetupProgress::AddingOutput(target) => {
            let has_outputs =
                std::iter::successors(Some(host), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent))
                    .find_map(|entity| world.get::<super::Overview>(entity))
                    .and_then(|overview| overview.zones.iter().find(|zone| zone.id == target.zone_id))
                    .is_some_and(|zone| !zone.devices.is_empty());
            if has_outputs {
                SetupView::Configured(target.clone())
            } else {
                SetupView::AddOutput(target.clone())
            }
        }
        SetupProgress::Joining(request) => {
            if request.status == ZoneJoinStatus::Committed
                || zone_members::joined_targets(world)
                    .iter()
                    .any(|entry| entry.target == request.target)
            {
                SetupView::Configured(request.target.clone())
            } else {
                SetupView::Waiting
            }
        }
    };
    let Some(mut actions) = world.get_mut::<SetupActions>(host) else {
        return;
    };
    if actions.0.as_ref() == Some(&view) {
        return;
    }
    actions.0 = Some(view.clone());
    if let Some(panel) = world.get::<ChildOf>(host).map(ChildOf::parent) {
        ui_widget::focus::leave_subtree(world, host, panel);
    }
    world.entity_mut(host).despawn_children();
    match view {
        SetupView::Start => {
            if let Some(clients) = crate::emit_handler::current_discovered_clients(world) {
                let eligible = clients.iter().any(zone_members::can_choose_zone_peer);
                render_start_actions(world, host, Some(eligible));
            } else {
                world.commands().trigger(AsyncTask::spawn(async move |sender| {
                    let eligible = sender
                        .get_discovered_clients()
                        .await
                        .ok()
                        .map(|clients| clients.iter().any(zone_members::can_choose_zone_peer));
                    let mut queue = CommandQueue::default();
                    queue.push(move |world: &mut World| {
                        if world
                            .get::<SetupActions>(host)
                            .is_some_and(|actions| actions.0 == Some(SetupView::Start))
                        {
                            render_start_actions(world, host, eligible);
                        }
                    });
                    Ok(queue)
                }));
            }
        }
        SetupView::AddOutput(target) => render_resume_output(world, host, target),
        SetupView::Configured(target) => render_completed(world, host, target),
        SetupView::Waiting => render_join_progress(world, host),
    }
}

fn render_join_progress(world: &mut World, host: Entity) {
    let i18n = world.resource::<I18n>().clone();
    world.entity_mut(host).with_children(|actions| {
        actions.spawn((
            labelled_button(i18n.t("zone-clients-join-progress"), ButtonKind::Primary, None),
            observe(
                |event: On<TapActivate>, progress: Res<SetupProgress>, mut commands: Commands| {
                    if let SetupProgress::Joining(request) = &*progress {
                        commands.trigger(zone_members::OpenZoneJoinProgress {
                            request: request.clone(),
                            source: event.entity,
                        });
                    }
                },
            ),
        ));
        actions.spawn((
            labelled_button(i18n.t("connection-setup-back"), ButtonKind::Ghost, None),
            observe(
                |_: On<TapActivate>, mut progress: ResMut<SetupProgress>, mut commands: Commands| {
                    *progress = SetupProgress::Start;
                    commands.queue(refresh_setup_actions);
                },
            ),
        ));
    });
}

#[cfg(test)]
#[test]
fn join_progress_keeps_the_buttons_and_opens_the_latest_request() {
    #[derive(Resource, Default)]
    struct Opened(Option<ZoneJoinStatus>);

    let mut app = App::new();
    app.insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<Opened>()
        .add_observer(on_join_progress)
        .add_observer(
            |event: On<zone_members::OpenZoneJoinProgress>, mut opened: ResMut<Opened>| {
                opened.0 = Some(event.request.status);
            },
        );
    let mut request = ZoneJoinRequest {
        invitation: false,
        initial_capabilities: Default::default(),
        request_id: uuid::Uuid::nil(),
        target: ZoneTarget {
            zone_id: "shared".into(),
            host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse()
                .unwrap(),
        },
        zone_name: "Living room".into(),
        client_endpoint_id: "0101010101010101010101010101010101010101010101010101010101010101"
            .parse()
            .unwrap(),
        output: None,
        host_consented: false,
        client_consented: true,
        status: ZoneJoinStatus::AwaitingConsent,
        output_result: None,
    };
    let world = app.world_mut();
    world.insert_resource(SetupProgress::Joining(request.clone()));
    let host = world.spawn(SetupActions::default()).id();
    render_setup_actions(world, host);
    let buttons = world.get::<Children>(host).unwrap().to_vec();

    request.status = ZoneJoinStatus::Preparing;
    world.trigger(ZoneJoinProgressChanged { request });
    world.flush();
    assert_eq!(world.get::<Children>(host).unwrap().to_vec(), buttons);
    world.trigger(TapActivate { entity: buttons[0] });
    world.flush();
    assert_eq!(world.resource::<Opened>().0, Some(ZoneJoinStatus::Preparing));
}

fn render_start_actions(world: &mut World, host: Entity, eligible: Option<bool>) {
    use crate::router_setup::{PageArgs, PageLink, R_SETTINGS_NETWORK, page_location};
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let Ok(mut panel) = world.get_entity_mut(host) else {
        return;
    };
    panel.with_children(|children| {
        if eligible == Some(false) {
            children.spawn((
                labelled_button(i18n.t("home-shortcut-pair"), ButtonKind::Primary, Some(icons.link())),
                PageLink::push(page_location(R_SETTINGS_NETWORK, PageArgs::from([("dialog", "add")]))),
                super::SubpageOpener::SetupPairing,
                observe(super::remember_subpage_opener),
            ));
        } else {
            children.spawn((
                super::column(),
                ClassList::new("connection-setup-choices"),
                children![
                    super::action_row(
                        i18n.t("connection-create-for-output"),
                        icons.speaker(),
                        &icons,
                        observe(show_create_dialog(true)),
                    ),
                    super::action_row(
                        i18n.t("connection-join-for-control"),
                        icons.radio(),
                        &icons,
                        observe(zone_members::request_join_picker(true)),
                    )
                ],
            ));
        }
    });
}

fn render_resume_output(world: &mut World, host: Entity, target: ZoneTarget) {
    let i18n = world.resource::<I18n>().clone();
    let Some(mut panel) = world.get_entity_mut(host).ok() else {
        return;
    };
    panel.with_child((
        labelled_button(i18n.t("settings-audio-zone-add-output"), ButtonKind::Primary, None),
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            commands.trigger(super::super::settings::OpenZoneOutputPicker(
                target.clone(),
                Some(event.entity),
            ));
        }),
    ));
}

fn finish_setup(world: &mut World, host: Entity) {
    *world.resource_mut::<SetupProgress>() = SetupProgress::Start;
    let Some(panel) = world.get::<ChildOf>(host).map(ChildOf::parent) else {
        return;
    };
    if let Some(mut state) = world.get_mut::<CollapsiblePanel>(panel) {
        state.expanded = false;
    }
    world.trigger(CollapsibleChanged {
        entity: panel,
        expanded: false,
    });
}

fn render_completed(world: &mut World, host: Entity, target: ZoneTarget) {
    use zone_members::transfer::{self, TransferButton};
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let Some(mut panel) = world.get_entity_mut(host).ok() else {
        return;
    };
    panel.with_children(|children| {
        children.spawn((
            transfer::button(TransferButton::Setup(target.clone()), &i18n, &icons),
            observe(move |_: On<transfer::Completed>, mut commands: Commands| {
                commands.queue(move |world: &mut World| finish_setup(world, host))
            }),
        ));
        children.spawn((
            labelled_button(i18n.t("connection-switch-zone"), ButtonKind::Primary, None),
            TransferButton::SetupSwitch(target.clone()),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                crate::ui::widget::zone_popup::native::select_control_target(&mut commands, target.clone());
                commands.queue(move |world: &mut World| finish_setup(world, host));
            }),
        ));
        children.spawn((
            labelled_button(i18n.t("connection-setup-finish"), ButtonKind::Ghost, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| finish_setup(world, host))
            }),
        ));
    });
}

pub(super) fn create_button(icons: &SvgIconsArc, i18n: &I18n) -> impl Bundle + use<> {
    (
        ui_widget::design_system::labelled_button(
            i18n.t("settings-audio-new-zone"),
            ui_widget::design_system::ButtonKind::Secondary,
            Some(icons.plus()),
        ),
        observe(show_create_dialog(false)),
    )
}

fn show_create_dialog(
    sync: bool,
) -> impl FnMut(On<TapActivate>, Query<&ChildOf>, Query<(), With<super::Overview>>, Commands) {
    move |event, parents, overviews, mut commands| {
        if let Some(owner) = parents
            .iter_ancestors(event.entity)
            .find(|entity| overviews.contains(*entity))
        {
            let opener = event.entity;
            commands.queue(move |world: &mut World| open_create_region(world, owner, opener, sync, None));
        }
    }
}

pub(super) fn open_region_selector(world: &mut World, owner: Entity, opener: Entity) {
    use crate::ui::{player_state_cache::PlayerStateCache, popup::ordinary_modal};
    use bevy_flair::prelude::ClassList;
    use ui_widget::design_system as ds;

    let Some(overview) = world.get::<super::Overview>(owner) else {
        return;
    };
    let cache = world.resource::<PlayerStateCache>();
    let Some(viewer) = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.local_endpoint_id)
    else {
        return;
    };
    let current = cache.effective_current_target().cloned();
    let i18n = world.resource::<I18n>().clone();
    let entries = overview
        .zones
        .iter()
        .map(|zone| {
            let status = (zone.id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID && zone.devices.is_empty())
                .then_some("connection-no-output");
            (
                ZoneTarget {
                    zone_id: zone.id.clone(),
                    host_endpoint_id: viewer,
                },
                zone.name.clone(),
                status,
            )
        })
        .chain(zone_members::joined_targets(world).iter().map(|zone| {
            let status = if cache.shared_observation_stopped(&zone.target) {
                Some("connection-zone-unavailable")
            } else if cache
                .observed_snapshot(&zone.target)
                .is_some_and(|s| s.caller_capabilities.permissions().is_empty())
            {
                Some("connection-view-only")
            } else {
                None
            };
            (zone.target.clone(), zone.name.clone(), status)
        }))
        .collect::<Vec<_>>();
    let clients = crate::emit_handler::current_discovered_clients(world).unwrap_or_default();
    let mut name_counts = std::collections::HashMap::new();
    for (_, name, _) in &entries {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }
    let entries = entries
        .iter()
        .map(|(target, name, status)| {
            let host = (name_counts[name.as_str()] > 1)
                .then(|| {
                    if target.host_endpoint_id == viewer {
                        return Some(i18n.t("connection-zone-local-host"));
                    }
                    let endpoint = target.host_endpoint_id.to_string();
                    clients
                        .iter()
                        .find(|client| client.endpoint_id == endpoint)
                        .map(|client| {
                            if client.nickname.trim().is_empty() {
                                client.display_name.clone()
                            } else {
                                client.nickname.clone()
                            }
                        })
                })
                .flatten();
            let caption = host
                .into_iter()
                .chain(status.map(|key| i18n.t(key)))
                .collect::<Vec<_>>()
                .join(" · ");
            (target.clone(), name.clone(), caption)
        })
        .collect::<Vec<_>>();
    let Some(modal) = ordinary_modal(
        world,
        owner,
        opener,
        "connection-switch-region",
        i18n.t("connection-switch-zone"),
        None,
    ) else {
        return;
    };
    modal.close_button(world);
    world.get_mut::<Node>(modal.slots.footer).unwrap().display = Display::None;
    for (target, name, caption) in entries {
        let row = world
            .spawn((
                ChildOf(modal.slots.body),
                Node::default(),
                ClassList::new("ordinary-action-row ordinary-switch-row"),
                children![(
                    Node::default(),
                    ClassList::new("ordinary-action-copy"),
                    children![(Text::new(name), ClassList::new("ordinary-action-title"))]
                )],
            ))
            .id();
        if !caption.is_empty()
            && let Some(copy) = world
                .get::<Children>(row)
                .and_then(|children| children.first())
                .copied()
        {
            world.spawn((
                ChildOf(copy),
                Text::new(caption),
                ClassList::new("ordinary-action-caption"),
            ));
        }
        if current.as_ref() == Some(&target) {
            world.spawn((
                ChildOf(row),
                Text::new(i18n.t("connection-zone-selected")),
                ClassList::new("ordinary-action-selected"),
            ));
            continue;
        }
        let root = modal.root;
        let label = i18n.t("connection-switch-action");
        world.spawn((
            ChildOf(row),
            ds::labelled_button(label, ds::ButtonKind::Secondary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ds::RequestClose { source: root });
                crate::ui::widget::zone_popup::native::select_control_target(&mut commands, target.clone());
            }),
        ));
    }
}
