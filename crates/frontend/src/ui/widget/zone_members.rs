//! Joined-Zone navigation and membership feedback. Selecting a remote card
//! changes only this client's target; membership and playback remain distinct.

pub(crate) mod audio_path;
mod device_policy;
mod device_usage;
pub(crate) mod dialog_surface;
pub(crate) mod invitation;
mod live_details;
mod presentation;
mod roster;
pub(crate) mod transfer;
pub(crate) use device_policy::device_policy_row;
pub(crate) use device_usage::device_usage_row;
pub(crate) use presentation::refresh_joined_overview;
pub(crate) use roster::joined_viewer;

#[cfg(test)]
mod tests;

use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask, DeferredTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{popup::PopupLayer, ui_event::ZoneMembersChanged},
};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use lianyin_share::{
    EndpointId,
    structs::{
        identity::{PeerRelationViewKind, peer_display_name},
        invoke::*,
        permission::Permissions,
        zone_control::*,
    },
};
use std::collections::{HashMap, HashSet};
use ui_widget::{TapActivate, ThemeTextColor, tokens};
use uuid::Uuid;

#[derive(Resource, Default)]
pub(super) struct ZoneClientUiState {
    generation: Uuid,
    in_flight: Option<Uuid>,
    dirty: bool,
    joined: Option<Vec<JoinedZoneTarget>>,
    pending_read: Uuid,
    pending: HashSet<ZoneTarget>,
    joined_names: HashMap<ZoneTarget, String>,
    name_publications: HashMap<ZoneTarget, crate::ui::player_state_cache::SharedViewPublication>,
}

pub(crate) fn network_disabled(world: &World) -> bool {
    world
        .get_resource::<crate::lifecycle::NetworkStatusResource>()
        .is_some_and(|network| {
            matches!(
                network.status,
                lianyin_share::structs::lifecycle::NetworkStatus::Disabled
            )
        })
}

/// An empty published roster is distinct from one that has not loaded or was invalidated.
pub(crate) fn joined_roster(world: &World) -> Option<&[JoinedZoneTarget]> {
    world.get_resource::<ZoneClientUiState>()?.joined.as_deref()
}

pub(crate) fn joined_targets(world: &World) -> &[JoinedZoneTarget] {
    joined_roster(world).unwrap_or_default()
}

#[derive(Component)]
pub(super) struct ZoneClientMembersSection;

#[derive(Component)]
pub(crate) struct JoinedZoneManagement {
    pub progress: Entity,
    pub incoming_requests: Entity,
}

#[derive(Event)]
pub(crate) struct IncomingZoneRequestsChanged {
    pub list: Entity,
    pub count: usize,
}

#[derive(Event)]
pub(crate) struct JoinedZoneRosterChanged;

#[derive(Component)]
struct JoinedRosterStatus;

#[derive(Component)]
pub(crate) struct ZoneOutputNames {
    pub viewer: EndpointId,
    pub names: HashMap<String, String>,
}

/// Last known host-side display names, kept separate from this client's live list.
#[derive(Component, PartialEq, Eq)]
struct ZoneOutputCachedNames {
    target: ZoneTarget,
    names: HashMap<String, String>,
}

/// Provider labels for outputs whose hardware name has not been observed yet.
#[derive(Component)]
struct ZoneOutputFallbackNames {
    target: ZoneTarget,
    names: HashMap<String, String>,
}

fn detail_output_names(
    details: &ZoneMemberDetails,
    providers: &HashMap<EndpointId, String>,
    i18n: &I18n,
) -> (ZoneOutputCachedNames, ZoneOutputFallbackNames) {
    let mut names = HashMap::new();
    let mut fallback = HashMap::new();
    for device in details.info.devices.iter().chain(details.output_device_names.keys()) {
        let (provider, local_id) = live_details::output_provider(&details.target, device);
        if let Some(name) = details
            .output_device_names
            .get(device)
            .filter(|name| !name.trim().is_empty() && name.as_str() != device && name.as_str() != local_id)
        {
            names.insert(device.clone(), name.clone());
        }
        let label = providers
            .get(&provider)
            .filter(|name| !name.trim().is_empty())
            .map(|name| format!("{name} · {}", i18n.t("zone-clients-output")))
            .unwrap_or_else(|| i18n.t("settings-audio-output-unavailable"));
        fallback.insert(device.clone(), label);
    }
    (
        ZoneOutputCachedNames {
            target: details.target.clone(),
            names,
        },
        ZoneOutputFallbackNames {
            target: details.target.clone(),
            names: fallback,
        },
    )
}

pub(crate) fn can_choose_zone_peer(client: &DiscoveredClientInfo) -> bool {
    let kinds = &client.relationship_view.facts.kinds;
    !kinds.contains(&PeerRelationViewKind::Blocked)
        && kinds.iter().any(|kind| {
            matches!(
                kind,
                PeerRelationViewKind::BoundDevice
                    | PeerRelationViewKind::OutboundAuthorized
                    | PeerRelationViewKind::InboundAccessible
            )
        })
}

pub(crate) fn discovered_client_name(client: &DiscoveredClientInfo) -> &str {
    if client.nickname.is_empty() {
        &client.display_name
    } else {
        &client.nickname
    }
}

fn displayed_member_count(target: &ZoneTarget, members: &[ZoneClientMembership]) -> usize {
    1 + members
        .iter()
        .filter(|member| member.endpoint_id != target.host_endpoint_id)
        .count()
}

#[derive(Event)]
pub(crate) struct RefreshZoneClientMembers;

#[derive(Event, Clone)]
pub(crate) struct OpenZoneMemberDetails {
    pub target: ZoneTarget,
    pub above: bool,
    pub source: Option<Entity>,
}

#[derive(Event, Clone)]
pub(crate) struct OpenZoneJoinProgress {
    pub request: ZoneJoinRequest,
    pub source: Entity,
}

#[derive(Event, Clone)]
struct OpenJoinPicker {
    endpoint: Option<EndpointId>,
    guided: bool,
    replaces_from: Option<Entity>,
    opener: Option<Entity>,
}

#[derive(Event)]
pub(crate) struct GuidedZoneJoinStarted(pub ZoneJoinRequest);

#[derive(Clone)]
enum DialogView {
    Details(ZoneTarget),
    Clients(ZoneTarget),
    Join(ZoneJoinRequest),
    Directory(EndpointId, bool),
    Peers(bool),
}

#[derive(Component, Clone)]
#[require(live_details::MemberExpansion)]
pub(crate) struct ZoneClientDialogBody {
    view: DialogView,
    generation: Uuid,
    status: Entity,
}

impl ZoneClientDialogBody {
    pub(crate) fn details_target(&self) -> Option<&ZoneTarget> {
        match &self.view {
            DialogView::Details(target) | DialogView::Clients(target) => Some(target),
            _ => None,
        }
    }
}

#[derive(Event)]
struct RefreshDialog(Entity);

#[derive(Event, Clone)]
struct MemberAction {
    target: ZoneTarget,
    command: MemberCommand,
}

#[derive(Component, Clone)]
pub(crate) struct ZoneTargetName {
    pub target: ZoneTarget,
    pub suffix: String,
}

#[cfg(test)]
pub(crate) fn target_name_label(target: ZoneTarget, label: String) -> impl Bundle {
    (
        ZoneTargetName {
            target,
            suffix: String::new(),
        },
        Text::new(label),
        (
            Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                min_width: Val::Px(0.0),
                overflow: Overflow::hidden(),
                ..default()
            },
            TextFont {
                font_size: bevy::text::FontSize::Px(14.0),
                weight: bevy::text::FontWeight::MEDIUM,
                ..default()
            },
        ),
        TextLayout::no_wrap(),
        ThemeTextColor(tokens::ZONE_TEXT),
    )
}

fn on_shared_name_changed(
    event: On<crate::ui::ui_event::ZoneSharedStateChanged>,
    cache: Res<crate::ui::player_state_cache::PlayerStateCache>,
    mut names: Query<(&ZoneTargetName, &mut Text)>,
    mut state: ResMut<ZoneClientUiState>,
) {
    let Some(snapshot) =
        cache.observed_snapshot_after(&event.target, state.name_publications.get(&event.target).copied())
    else {
        return;
    };
    state.publish_name(&event.target, &snapshot.name, cache.view_publication(snapshot));
    for (binding, text) in &mut names {
        if binding.target == event.target {
            binding.update_text(text, &snapshot.name);
        }
    }
}

impl ZoneTargetName {
    fn update_text(&self, mut text: Mut<'_, Text>, name: &str) {
        let value = format!("{name}{}", self.suffix);
        if text.0 != value {
            text.0 = value;
        }
    }
}

impl ZoneClientUiState {
    fn publish_name(
        &mut self,
        target: &ZoneTarget,
        name: &str,
        publication: crate::ui::player_state_cache::SharedViewPublication,
    ) {
        self.name_publications.insert(target.clone(), publication);
        if self.joined_names.get(target).map(String::as_str) != Some(name) {
            self.joined_names.insert(target.clone(), name.to_owned());
        }
    }
}

#[derive(Clone, PartialEq)]
enum MemberCommand {
    ResendInvite {
        client: EndpointId,
        request_id: Uuid,
    },
    Restart {
        previous: Uuid,
        invite: Option<(EndpointId, ZoneCapabilities)>,
    },
    Join {
        guided: bool,
    },
    Decide {
        editor: Option<Entity>,
        request_id: Uuid,
        accept: bool,
    },
    Cancel(Uuid),
    Grant {
        endpoint: EndpointId,
        membership_id: Uuid,
        action: Permissions,
        enabled: bool,
    },
    Preset {
        endpoint: EndpointId,
        membership_id: Uuid,
        capabilities: ZoneCapabilities,
    },
    Remove {
        endpoint: EndpointId,
        membership_id: Uuid,
    },
    Leave(Uuid),
    RefreshJoin(Uuid),
}

pub(super) fn register(app: &mut App) {
    dialog_surface::register(app);
    transfer::register(app);
    audio_path::register(app);
    app.add_systems(Update, sync_detail_refresh);
    app.init_resource::<ZoneClientUiState>()
        .add_observer(on_shared_name_changed)
        .add_observer(
            |event: On<Add<ZoneTargetName>>,
             names: Query<&ZoneTargetName>,
             cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
             state: Res<ZoneClientUiState>,
             mut commands: Commands| {
                let Ok(binding) = names.get(event.entity) else {
                    return;
                };
                let snapshot = cache.as_ref().and_then(|cache| {
                    cache
                        .observed_snapshot_after(&binding.target, state.name_publications.get(&binding.target).copied())
                });
                let name = snapshot
                    .map(|snapshot| &snapshot.name)
                    .or_else(|| state.joined_names.get(&binding.target));
                if let Some(name) = name {
                    commands
                        .entity(event.entity)
                        .insert(Text::new(format!("{}{}", name, binding.suffix)));
                }
            },
        )
        .add_observer(on_members_changed)
        .add_observer(
            |ev: On<crate::ui::ui_event::ZoneJoinProgressChanged>,
             bodies: Query<(Entity, &ZoneClientDialogBody)>,
             mut commands: Commands| {
                for (entity, body) in &bodies {
                    if let DialogView::Join(previous) = &body.view
                        && previous.target == ev.request.target
                        && previous.request_id == ev.request.request_id
                        && previous != &ev.request
                    {
                        commands.entity(entity).insert(ZoneClientDialogBody {
                            view: DialogView::Join(ev.request.clone()),
                            generation: Uuid::new_v4(),
                            status: body.status,
                        });
                    }
                }
            },
        )
        .add_observer(open_details)
        .add_observer(
            |event: On<OpenClientTab>,
             mut commands: Commands,
             layer: Query<Entity, With<PopupLayer>>,
             icons: Res<ResSvgIcons>,
             i18n: Res<I18n>| {
                let Ok(layer) = layer.single() else { return };
                spawn_client_dialog(
                    &mut commands,
                    layer,
                    i18n.t("zone-clients-details"),
                    DialogView::Clients(event.0.clone()),
                    &icons,
                    &i18n,
                    event.1,
                );
            },
        )
        .add_observer(open_join_progress)
        .add_observer(open_join_picker)
        .add_observer(load_dialog)
        .add_observer(refresh_dialog)
        .add_observer(member_action)
        .add_observer(confirm_member_action);
    app.add_observer(device_policy::load_device_policy)
        .add_observer(device_usage::load_device_usage);
    live_details::register(app);
    presentation::register(app);
    roster::register(app);
    app.add_observer(
        |ev: On<crate::ui::ui_event::NetworkRelationshipsRefreshed>,
         mut state: ResMut<ZoneClientUiState>,
         mut commands: Commands| {
            if !ev.read.is_current() {
                return;
            }
            if roster::relationship_epoch_changed(&state, &ev.clients) {
                roster::invalidate(&mut state);
                commands.trigger(RefreshZoneClientMembers);
            }
            let names = roster::joined_host_directory(&ev.clients);
            let read = ev.read.clone();
            commands.queue(move |world: &mut World| {
                if read.is_current() {
                    presentation::refresh_joined_hosts(world, &names);
                    live_details::refresh_client_names(world, &names);
                }
            });
        },
    );
}

pub(crate) fn section() -> impl Bundle {
    (
        ZoneClientMembersSection,
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            padding: UiRect::top(Val::Px(8.0)),
            ..default()
        },
    )
}

pub(crate) fn overview_section(i18n: &I18n) -> impl Bundle + use<> {
    (
        Node {
            flex_direction: FlexDirection::Column,
            width: percent(100),
            min_width: px(0),
            ..default()
        },
        children![(
            JoinedRosterStatus,
            Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::FlexStart,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                ..default()
            },
            children![caption(i18n.t("zone-clients-loading"))],
        )],
    )
}

#[derive(Component)]
struct OverviewZoneRowParts {
    title: Entity,
    description: Entity,
    status: Entity,
}

pub(crate) fn overview_group_heading(label: String) -> impl Bundle {
    (
        Text::new(label),
        ui_widget::ui_text_font(12.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

pub(crate) fn spawn_overview_row<B: Bundle>(
    world: &mut World,
    parent: Entity,
    label: String,
    icons: &SvgIconsArc,
    action: B,
) -> Entity {
    let (button, hovered, tab_index, mut classes) =
        ui_widget::design_system::button_root(ui_widget::design_system::ButtonKind::Ghost);
    classes.add("connection-action-row");
    let row = world
        .spawn((
            ChildOf(parent),
            (button, hovered, tab_index, classes, action, Node::default()),
        ))
        .id();
    let mut title = Entity::PLACEHOLDER;
    let mut description = Entity::PLACEHOLDER;
    let mut status = Entity::PLACEHOLDER;
    world.entity_mut(row).with_children(|children| {
        children
            .spawn(Node {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::ZERO,
                min_width: Val::ZERO,
                ..default()
            })
            .with_children(|copy| {
                title = copy
                    .spawn((
                        Text::new(label),
                        bevy_flair::prelude::ClassList::new("connection-action-label"),
                        Pickable::IGNORE,
                    ))
                    .id();
                description = copy
                    .spawn((
                        Text::new(""),
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                        Node {
                            display: Display::None,
                            ..default()
                        },
                        bevy_flair::prelude::ClassList::new("connection-action-description"),
                        Pickable::IGNORE,
                    ))
                    .id();
            });
        status = children
            .spawn((
                Text::new(""),
                Node {
                    display: Display::None,
                    ..default()
                },
                bevy_flair::prelude::ClassList::new("connection-action-status"),
                Pickable::IGNORE,
            ))
            .id();
        children.spawn((
            icons.chevron_right(),
            Node {
                width: px(16),
                height: px(16),
                flex_shrink: 0.0,
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE,
        ));
    });
    world.entity_mut(row).insert(OverviewZoneRowParts {
        title,
        description,
        status,
    });
    row
}

pub(crate) fn update_overview_row_label(world: &mut World, row: Entity, label: String) {
    let title = world.get::<OverviewZoneRowParts>(row).map(|parts| parts.title);
    if let Some(mut text) = title.and_then(|title| world.get_mut::<Text>(title))
        && text.0 != label
    {
        text.0 = label;
    }
}

pub(crate) fn update_overview_row(world: &mut World, row: Entity, description: String, status: String, selected: bool) {
    if let Some(mut classes) = world.get_mut::<bevy_flair::prelude::ClassList>(row)
        && classes.contains("selected") != selected
    {
        classes.toggle("selected");
    }
    let Some(parts) = world.get::<OverviewZoneRowParts>(row) else {
        return;
    };
    let (description_entity, status_entity) = (parts.description, parts.status);
    for (entity, value) in [(description_entity, description), (status_entity, status)] {
        let display = if value.is_empty() { Display::None } else { Display::Flex };
        if let Some(mut text) = world.get_mut::<Text>(entity)
            && text.0 != value
        {
            text.0 = value;
        }
        if let Some(mut node) = world.get_mut::<Node>(entity)
            && node.display != display
        {
            node.display = display;
        }
    }
}

pub(crate) fn join_button(label: String, icons: crate::plugin::svg_icon::SvgIconsArc) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button(
            label,
            ui_widget::design_system::ButtonKind::Ghost,
            Some(icons.link_2()),
        ),
        observe(request_join_picker(false)),
    )
}

pub(in crate::ui) fn request_join_picker(guided: bool) -> impl Fn(On<TapActivate>, Commands) {
    move |_, mut commands| {
        commands.trigger(OpenJoinPicker {
            endpoint: None,
            guided,
            replaces_from: None,
            opener: None,
        });
    }
}

pub(in crate::ui) fn request_zone_directory(commands: &mut Commands, endpoint: EndpointId, opener: Entity) {
    commands.trigger(OpenJoinPicker {
        endpoint: Some(endpoint),
        guided: false,
        replaces_from: None,
        opener: Some(opener),
    });
}

#[derive(Event)]
struct OpenClientTab(ZoneTarget, Option<Entity>);

pub(crate) fn details_button(target: ZoneTarget, label: String) -> impl Bundle {
    (
        ui_widget::design_system::touch_button((label).into(), ui_widget::design_system::ButtonKind::Ghost, None),
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            commands.trigger(OpenZoneMemberDetails {
                target: target.clone(),
                above: false,
                source: Some(event.entity),
            });
        }),
    )
}

fn action_button(target: ZoneTarget, command: MemberCommand, label: String) -> impl Bundle {
    use ui_widget::design_system::{ButtonKind, touch_button};
    let kind = match &command {
        MemberCommand::Remove { .. } | MemberCommand::Leave(_) => ButtonKind::Destructive,
        MemberCommand::Preset { .. } | MemberCommand::Decide { accept: false, .. } | MemberCommand::Cancel(_) => {
            ButtonKind::Ghost
        }
        _ => ButtonKind::Secondary,
    };
    (
        touch_button(label, kind, None),
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            let action = MemberAction {
                target: target.clone(),
                command: command.clone(),
            };
            if matches!(&command, MemberCommand::Leave(_) | MemberCommand::Remove { .. }) {
                commands.trigger(ConfirmMemberAction(action, Some(event.entity)));
            } else {
                commands.trigger(action);
            }
        }),
    )
}

#[derive(Event)]
struct ConfirmMemberAction(MemberAction, Option<Entity>);

fn confirm_member_action(
    event: On<ConfirmMemberAction>,
    mut commands: Commands,
    layer: Query<Entity, With<PopupLayer>>,
    roster: Res<ZoneClientUiState>,
    i18n: Res<I18n>,
) {
    let Ok(layer) = layer.single() else { return };
    let action = event.0.clone();
    let source = event.1;
    let (title, explanation) = if let MemberCommand::Leave(membership) = &action.command {
        let Some(entry) = roster.joined.as_ref().and_then(|joined| {
            joined
                .iter()
                .find(|entry| entry.target == action.target && entry.membership_id == *membership)
        }) else {
            return;
        };
        let mut args = fluent_bundle::FluentArgs::new();
        args.set(
            "name",
            roster.joined_names.get(&action.target).unwrap_or(&entry.name).as_str(),
        );
        (
            i18n.t("zone-clients-leave"),
            i18n.t_args("zone-clients-leave-confirmation", &args),
        )
    } else {
        (
            i18n.t("zone-clients-remove"),
            i18n.t("zone-clients-remove-confirmation"),
        )
    };
    let cancel = i18n.t("cancel");
    commands.queue(move |world: &mut World| {
        let context = dialog_surface::context(world, layer, source);
        let Some(shell) = dialog_surface::spawn(world, context, title.clone(), String::new(), "zone-member-confirm")
        else {
            return;
        };
        world.spawn((
            Text::new(explanation),
            Node::default(),
            bevy_flair::prelude::ClassList::new("zone-detail-message"),
            ChildOf(shell.body),
        ));
        use ui_widget::design_system::{self as ds, ButtonKind};
        if let Ok(mut button) = world.spawn_scene(ds::button(cancel, ButtonKind::Secondary)) {
            button
                .insert(ChildOf(shell.footer))
                .observe(|event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity })
                });
        }
        if let Ok(mut button) = world.spawn_scene(ds::button(title, ButtonKind::Destructive)) {
            button
                .insert(ChildOf(shell.footer))
                .observe(move |event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity });
                    commands.trigger(action.clone());
                });
        }
    });
}

fn caption(label: String) -> impl Bundle {
    (
        Text::new(label),
        TextFont {
            font_size: bevy::text::FontSize::Px(12.0),
            ..default()
        },
        ThemeTextColor(tokens::ZONE_SECONDARY),
    )
}

pub(crate) fn zone_access_warning_key(error: &anyhow::Error) -> Option<&'static str> {
    (error.downcast_ref::<ZoneAccessError>() == Some(&ZoneAccessError::Unsupported))
        .then_some("zone-clients-upgrade-required")
}

fn status_label(request: &ZoneJoinRequest, host: bool, i18n: &I18n) -> String {
    i18n.t(match request.status {
        ZoneJoinStatus::AwaitingConsent if host && request.invitation => "zone-invite-wait",
        ZoneJoinStatus::AwaitingConsent if !host && !request.host_consented => "zone-clients-awaiting-host",
        ZoneJoinStatus::AwaitingConsent if host && !request.client_consented => "zone-clients-awaiting-client",
        ZoneJoinStatus::AwaitingConsent => "zone-clients-awaiting",
        ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Cancelled,
        } if request.invitation => "zone-invite-withdrawn",
        ZoneJoinStatus::Preparing if request.invitation && !host => "zone-await-decision-receipt",
        ZoneJoinStatus::Preparing if request.output.is_none() => "zone-invite-joining",
        ZoneJoinStatus::Preparing => "zone-clients-preparing",
        ZoneJoinStatus::Committed if request.output_result == Some(ZoneJoinOutputResult::Unavailable) => {
            "zone-clients-output-unavailable"
        }
        ZoneJoinStatus::Committed if request.output.is_some() && request.output_result.is_none() => {
            "zone-clients-joined-preparing"
        }
        ZoneJoinStatus::Committed => "zone-clients-joined",
        ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Declined,
        } => "zone-clients-declined",
        ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Cancelled,
        } => "zone-clients-cancelled",
        ZoneJoinStatus::Aborted { .. } => "zone-clients-ended",
    })
}

fn update_joined_names(
    world: &mut World,
    joined: &mut [JoinedZoneTarget],
    snapshots: &HashMap<ZoneTarget, ZoneSharedSnapshot>,
) {
    world.try_resource_scope(|world, mut state: Mut<ZoneClientUiState>| {
        let cache = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>();
        for (target, snapshot) in snapshots {
            if state.name_publications.get(target).is_some_and(|previous| {
                previous.epoch == snapshot.host_runtime_epoch && previous.revision > snapshot.snapshot_revision
            }) {
                continue;
            }
            let publication = cache.map(|cache| cache.view_publication(snapshot)).unwrap_or(
                crate::ui::player_state_cache::SharedViewPublication {
                    epoch: snapshot.host_runtime_epoch,
                    revision: snapshot.snapshot_revision,
                    observation_generation: 0,
                },
            );
            state.publish_name(target, &snapshot.name, publication);
        }
        for entry in joined {
            if let Some(name) = state.joined_names.get(&entry.target) {
                entry.name.clone_from(name);
            } else {
                state.joined_names.insert(entry.target.clone(), entry.name.clone());
            }
        }
        let mut labels = world.query::<(&ZoneTargetName, &mut Text)>();
        for (binding, text) in labels.iter_mut(world) {
            if let Some(name) = state.joined_names.get(&binding.target) {
                binding.update_text(text, name);
            }
        }
    });
}

fn on_members_changed(
    ev: On<ZoneMembersChanged>,
    mut commands: Commands,
    dialogs: Query<(Entity, &ZoneClientDialogBody)>,
    mut state: ResMut<ZoneClientUiState>,
) {
    roster::invalidate(&mut state);
    commands.trigger(RefreshZoneClientMembers);
    for (entity, body) in &dialogs {
        if body.details_target() == Some(&ev.target)
            || matches!(&body.view, DialogView::Join(request) if request.target == ev.target && !request.status.is_terminal())
        {
            commands.trigger(RefreshDialog(entity));
        }
    }
}

#[derive(Component)]
struct ZoneDetailRefresh(Entity);

fn refresh_button(content: Entity, label: String) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button((label).into(), ui_widget::design_system::ButtonKind::Ghost, None),
        observe(move |_: On<TapActivate>, mut commands: Commands| {
            commands.trigger(RefreshDialog(content));
        }),
    )
}

fn sync_detail_refresh(
    statuses: Query<&Text, Changed<Text>>,
    mut rows: Query<(&ZoneDetailRefresh, &mut Node)>,
    i18n: Res<I18n>,
) {
    for (binding, mut node) in &mut rows {
        let Ok(status) = statuses.get(binding.0) else { continue };
        let next = if !status.0.is_empty() && status.0 != i18n.t("zone-clients-loading") {
            Display::Flex
        } else {
            Display::None
        };
        if node.display != next {
            node.display = next;
        }
    }
}

fn spawn_client_dialog(
    commands: &mut Commands,
    layer: Entity,
    title: String,
    view: DialogView,
    icons: &ResSvgIcons,
    i18n: &I18n,
    source: Option<Entity>,
) {
    if let DialogView::Join(request) = view {
        commands.queue(move |world: &mut World| {
            let context = dialog_surface::context(world, layer, source);
            world.trigger(super::zone_popup::DismissZonePopupFamily);
            world.trigger(DeferredTask::next(move |commands| {
                commands
                    .queue(move |world: &mut World| dialog_surface::spawn_join_progress(world, context, title, request))
            }));
        });
        return;
    }
    if matches!(&view, DialogView::Details(_) | DialogView::Clients(_)) {
        commands.queue(move |world: &mut World| {
            let context = dialog_surface::context(world, layer, source);
            world.trigger(super::zone_popup::DismissZonePopupFamily);
            world.trigger(DeferredTask::next(move |commands| {
                commands.queue(move |world: &mut World| dialog_surface::spawn_details(world, context, title, view))
            }));
        });
        return;
    }
    let loading = i18n.t("zone-clients-loading");
    let refresh = i18n.t("zone-clients-refresh");
    let close = icons.icons.x();
    commands.trigger(DeferredTask::next(move |commands| {
        ui_widget::spawn_dialog(
            commands,
            layer,
            &title,
            520.,
            close,
            SpawnWith(move |body: &mut ChildSpawner| {
                let status = body.spawn(caption(loading)).id();
                let content = body
                    .spawn((
                        ZoneClientDialogBody {
                            view,
                            generation: Uuid::new_v4(),
                            status,
                        },
                        Node {
                            flex_direction: FlexDirection::Column,
                            row_gap: Val::Px(8.0),
                            column_gap: Val::Px(8.0),
                            width: Val::Percent(100.0),
                            ..default()
                        },
                    ))
                    .id();
                body.spawn((
                    Node {
                        justify_content: JustifyContent::FlexEnd,
                        width: Val::Percent(100.0),
                        ..default()
                    },
                    children![refresh_button(content, refresh)],
                ));
            }),
        );
    }));
}

fn open_details(
    ev: On<OpenZoneMemberDetails>,
    mut commands: Commands,
    layer: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
    state: Res<ZoneClientUiState>,
    overlays: Query<&GlobalZIndex, With<ui_widget::DialogOverlay>>,
    parents: Query<&ChildOf>,
    bodies: Query<(Entity, &ZoneClientDialogBody)>,
) {
    let Ok(layer) = layer.single() else {
        return;
    };
    if ev.above
        && let Some(source) = ev.source
        && let Some(source_z) = parents
            .iter_ancestors(source)
            .find_map(|entity| overlays.get(entity).ok())
        && let Some(previous_z) = overlays.iter().map(|z| z.0).filter(|z| *z < source_z.0).max()
        && bodies.iter().any(|(entity, body)| {
            body.details_target() == Some(&ev.target)
                && parents
                    .iter_ancestors(entity)
                    .find_map(|ancestor| overlays.get(ancestor).ok())
                    .is_some_and(|z| z.0 == previous_z)
        })
    {
        commands.trigger(ui_widget::RequestDialogClose { entity: source });
        return;
    }
    let title = state
        .joined_names
        .get(&ev.target)
        .cloned()
        .or_else(|| {
            cache.as_ref().and_then(|cache| {
                cache
                    .observed_snapshot(&ev.target)
                    .map(|snapshot| snapshot.name.clone())
            })
        })
        .or_else(|| {
            cache.as_ref().and_then(|cache| {
                (cache
                    .control_authority_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.local_endpoint_id)
                    == Some(ev.target.host_endpoint_id))
                .then(|| cache.zone_roster.get(&ev.target.zone_id).cloned())
                .flatten()
            })
        })
        .unwrap_or_else(|| i18n.t("zone-clients-details"));
    spawn_client_dialog(
        &mut commands,
        layer,
        title,
        DialogView::Details(ev.target.clone()),
        &icons,
        &i18n,
        ev.source,
    );
}

fn open_join_picker(
    ev: On<OpenJoinPicker>,
    mut commands: Commands,
    layer: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(layer) = layer.single() else {
        return;
    };
    let view = ev.endpoint.map_or(DialogView::Peers(ev.guided), |endpoint| {
        DialogView::Directory(endpoint, ev.guided)
    });
    if let Some(entity) = ev.replaces_from {
        commands.trigger(ui_widget::RequestDialogClose { entity });
    }
    spawn_client_dialog(
        &mut commands,
        layer,
        i18n.t("zone-clients-request-join"),
        view,
        &icons,
        &i18n,
        ev.opener,
    );
}

fn open_join_progress(
    ev: On<OpenZoneJoinProgress>,
    mut commands: Commands,
    layer: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(layer) = layer.single() else {
        return;
    };
    spawn_client_dialog(
        &mut commands,
        layer,
        i18n.t("zone-clients-join-progress"),
        DialogView::Join(ev.request.clone()),
        &icons,
        &i18n,
        Some(ev.source),
    );
}

fn refresh_dialog(
    ev: On<RefreshDialog>,
    mut commands: Commands,
    bodies: Query<&ZoneClientDialogBody>,
    mut statuses: Query<(&mut Text, Option<&mut Node>)>,
    i18n: Res<I18n>,
) {
    if let Ok(body) = bodies.get(ev.0) {
        if let DialogView::Join(request) = &body.view {
            commands.trigger(MemberAction {
                target: request.target.clone(),
                command: MemberCommand::RefreshJoin(request.request_id),
            });
            return;
        }
        let mut body = body.clone();
        if let Ok((mut status, node)) = statuses.get_mut(body.status) {
            status.0 = i18n.t("zone-clients-loading");
            if let Some(mut node) = node {
                node.display = Display::Flex;
            }
        }
        body.generation = Uuid::new_v4();
        commands.entity(ev.0).insert(body);
    }
}

enum DialogContent {
    Join {
        viewer: EndpointId,
        request: ZoneJoinRequest,
    },
    Details {
        viewer: EndpointId,
        details: ZoneMemberDetails,
        viewer_name: String,
    },
    Directory(ZoneDirectory, bool),
    Peers(Vec<DiscoveredClientInfo>, bool),
}

fn load_dialog(
    ev: On<Insert<ZoneClientDialogBody>>,
    bodies: Query<&ZoneClientDialogBody>,
    cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
    mut commands: Commands,
    i18n: Res<I18n>,
) {
    let entity = ev.entity;
    let Ok(body) = bodies.get(entity) else {
        return;
    };
    let body = body.clone();
    let observation_at_start = body.details_target().and_then(|target| {
        let cache = cache.as_deref()?;
        Some(cache.view_publication(cache.current_observed_snapshot(target)?))
    });
    let i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result: anyhow::Result<DialogContent> = async {
            Ok(match &body.view {
                DialogView::Join(request) => {
                    let viewer = ivk.get_local_identity().await?.public_key.parse()?;
                    // Show the last acknowledged result immediately. Explicit
                    // refresh uses the exact request ID, even before membership.
                    DialogContent::Join {
                        viewer,
                        request: request.clone(),
                    }
                }
                DialogView::Details(target) | DialogView::Clients(target) => {
                    let identity = ivk.get_local_identity().await?;
                    let viewer = identity.public_key.parse()?;
                    let details = ivk
                        .get_zone_member_details(GetZoneMemberDetailsInvoke { target: target.clone() })
                        .await?;
                    DialogContent::Details {
                        viewer,
                        viewer_name: identity.display_name,
                        details,
                    }
                }
                DialogView::Directory(endpoint, guided) => DialogContent::Directory(
                    ivk.get_zone_directory(GetZoneDirectoryInvoke {
                        endpoint_id: Some(*endpoint),
                    })
                    .await?,
                    *guided,
                ),
                DialogView::Peers(guided) => DialogContent::Peers(ivk.get_discovered_clients().await?, *guided),
            })
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world
                .get::<ZoneClientDialogBody>(entity)
                .is_none_or(|current| current.generation != body.generation)
            {
                return;
            }
            if let Ok(DialogContent::Details { details, .. }) = &result
                && (body.details_target() != Some(&details.target)
                    || world
                        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
                        .is_some_and(|cache| cache.shared_observation_closed(&details.target)))
            {
                if let Some(target) = body.details_target() {
                    world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
                }
                return;
            }
            let status = match &result {
                Ok(_) => String::new(),
                Err(error) => i18n.t(zone_access_warning_key(error).unwrap_or("zone-clients-unavailable")),
            };
            if let Ok(mut label) = world.get_entity_mut(body.status) {
                let display = if status.is_empty() {
                    Display::None
                } else {
                    Display::Flex
                };
                if let Some(mut node) = label.get_mut::<Node>() {
                    if node.display != display {
                        node.display = display;
                    }
                }
                label.insert(Text::new(status));
            }
            let Ok(mut content) = result else {
                if let Some(target) = body.details_target() {
                    world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
                }
                return;
            };
            let active_tab = super::section_tabs::active_index(world, entity)
                .unwrap_or(usize::from(matches!(&body.view, DialogView::Clients(_))));
            let mut detail_names = HashMap::new();
            let mut detail_enabled = false;
            if let DialogContent::Details {
                viewer,
                details,
                viewer_name,
            } = &mut content
            {
                if let Some(clients) = crate::emit_handler::current_discovered_clients(world) {
                    detail_names = roster::joined_host_directory(clients)
                        .into_iter()
                        .map(|(endpoint, (name, _))| (endpoint, name))
                        .collect();
                } else {
                    crate::emit_handler::request_client_snapshot(&mut world.commands());
                }
                detail_names.insert(*viewer, viewer_name.clone());
                detail_enabled = *viewer == details.target.host_endpoint_id
                    || world
                        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
                        .is_some_and(|cache| cache.shared_target_available(&details.target));
                // Retain a newer observation while reading the editable roster and approvals.
                let observed = world
                    .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
                    .and_then(|cache| {
                        let baseline = world.get::<live_details::ZoneDetailBaseline>(entity);
                        let snapshot =
                            cache.observed_snapshot_after(&details.target, baseline.map(|value| value.publication))?;
                        Some((cache.view_publication(snapshot), snapshot.clone()))
                    });
                if let Some((publication, snapshot)) = observed {
                    if observation_at_start != Some(publication) {
                        details.info.name.clone_from(&snapshot.name);
                        details.info.devices.clone_from(&snapshot.devices);
                        details.members.clone_from(&snapshot.members);
                        details.output_device_names.clone_from(&snapshot.output_device_names);
                    }
                    world.entity_mut(entity).insert(live_details::ZoneDetailBaseline {
                        publication,
                        snapshot: std::sync::Arc::new(snapshot),
                    });
                }
                live_details::prune_expansion(world, entity, &details.members);
                let (output_names, output_fallbacks) = detail_output_names(details, &detail_names, &i18n);
                world.entity_mut(entity).insert((output_names, output_fallbacks));
                if live_details::apply_loaded_details(
                    world,
                    entity,
                    *viewer,
                    details,
                    &detail_names,
                    &i18n,
                    detail_enabled,
                ) {
                    return;
                }
            }
            if let Ok(mut root) = world.get_entity_mut(entity) {
                root.despawn_children();
                root.insert(Children::spawn(SpawnWith(
                    move |rows: &mut RelatedSpawner<ChildOf>| match content {
                        DialogContent::Join { viewer, request } => {
                            request_row(rows, &request, viewer == request.target.host_endpoint_id, &i18n, None)
                        }
                        DialogContent::Details { viewer, details, .. } => live_details::build_with_tab(
                            rows,
                            entity,
                            viewer,
                            details,
                            &detail_names,
                            &i18n,
                            active_tab,
                            detail_enabled,
                        ),
                        DialogContent::Directory(directory, guided) => {
                            if directory.zones.is_empty() {
                                rows.spawn(caption(i18n.t("zone-clients-no-zones")));
                            }
                            for zone in directory.zones {
                                rows.spawn(action_button(zone.target, MemberCommand::Join { guided }, zone.name));
                            }
                        }
                        DialogContent::Peers(clients, guided) => {
                            for client in clients {
                                if !can_choose_zone_peer(&client) {
                                    continue;
                                }
                                let Ok(endpoint) = client.endpoint_id.parse() else {
                                    continue;
                                };
                                rows.spawn((
                                    ui_widget::design_system::labelled_button(
                                        (discovered_client_name(&client).to_owned()).into(),
                                        ui_widget::design_system::ButtonKind::Secondary,
                                        None,
                                    ),
                                    observe(move |ev: On<TapActivate>, mut commands: Commands| {
                                        commands.trigger(OpenJoinPicker {
                                            endpoint: Some(endpoint),
                                            guided,
                                            replaces_from: Some(ev.entity),
                                            opener: None,
                                        });
                                    }),
                                ));
                            }
                        }
                    },
                )));
            }
            if let Some(target) = body.details_target() {
                world.trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
            }
        });
        Ok(cq)
    }));
}

fn request_row(
    rows: &mut RelatedSpawner<ChildOf>,
    request: &ZoneJoinRequest,
    host: bool,
    i18n: &I18n,
    client_name: Option<&str>,
) {
    if request.invitation {
        use bevy_flair::prelude::ClassList;
        let content = rows.target_entity();
        dialog_surface::invitation_heading(rows.world_mut(), content, request, host, i18n);
        rows.spawn((
            Node::default(),
            ClassList::new("zone-invite-summary"),
            children![
                (
                    Text::new(i18n.t(if host {
                        "zone-invite-given"
                    } else {
                        "zone-invite-received"
                    })),
                    ClassList::new("zone-detail-label")
                ),
                (
                    Node::default(),
                    ClassList::new("zone-invite-grant"),
                    children![Text::new(invitation::permission_name(
                        request.initial_capabilities,
                        i18n
                    ))]
                )
            ],
        ));
        if host || request.status != ZoneJoinStatus::AwaitingConsent {
            let status = if host && request.status == ZoneJoinStatus::AwaitingConsent {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set(
                    "peer",
                    invitation::peer_name(rows.world_mut(), request.client_endpoint_id),
                );
                i18n.t_args("zone-invite-wait-peer", &args)
            } else {
                status_label(request, host, i18n)
            };
            rows.spawn((Text::new(status), ClassList::new("zone-invite-status")));
        }
    } else {
        rows.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                padding: UiRect::all(Val::Px(16.0)),
                border_radius: BorderRadius::all(Val::Px(12.0)),

                width: Val::Percent(100.0),
                min_width: Val::Px(0.0),
                ..default()
            },
            ui_widget::ThemeBackgroundColor(tokens::ZONE_SOFT),
            children![
                (
                    Text::new(request.zone_name.clone()),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(16.0),
                        weight: bevy::text::FontWeight::SEMIBOLD,
                        ..default()
                    },
                    ThemeTextColor(tokens::ZONE_TEXT)
                ),
                caption(status_label(request, host, i18n)),
            ],
        ));
        let peer = if host {
            request.client_endpoint_id
        } else {
            request.target.host_endpoint_id
        };
        let name = client_name
            .filter(|name| host && !name.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| invitation::peer_name(rows.world_mut(), peer));
        rows.spawn(caption(name));
        if request.output.is_none() && request.host_consented {
            rows.spawn(caption(format!(
                "{} · {}",
                i18n.t(if host {
                    "zone-invite-given"
                } else {
                    "zone-invite-received"
                }),
                invitation::permission_name(request.initial_capabilities, i18n)
            )));
        }
        if let Some(output) = &request.output {
            rows.spawn((
                caption(i18n.t("zone-clients-output")),
                live_details::OutputLabel {
                    target: ZoneTarget {
                        host_endpoint_id: request.client_endpoint_id,
                        zone_id: request.target.zone_id.clone(),
                    },
                    device: output.device_id.clone(),
                    cached_name: None,
                    prefix: Some(i18n.t("zone-clients-output")),
                    suffix: None,
                    provider_name: None,
                },
            ));
        }
    }
    if request.status.is_terminal() {
        if request.status == ZoneJoinStatus::Committed {
            if !host && request.output.is_none() {
                let target = request.target.clone();
                rows.spawn((
                    ui_widget::design_system::touch_button(
                        i18n.t("connection-zone-select-here"),
                        ui_widget::design_system::ButtonKind::Primary,
                        None,
                    ),
                    observe(move |ev: On<TapActivate>, mut commands: Commands| {
                        super::zone_popup::native::select_control_target(&mut commands, target.clone());
                        commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                    }),
                ));
            }
            rows.spawn(details_button(request.target.clone(), i18n.t("zone-clients-details")));
            if request.output.is_some() && request.output_result.is_none() {
                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::RefreshJoin(request.request_id),
                    i18n.t("zone-clients-refresh"),
                ));
            }
        }
        if request.output.is_none()
            && matches!(
                request.status,
                ZoneJoinStatus::Aborted {
                    reason: ZoneJoinAbortReason::Cancelled | ZoneJoinAbortReason::Declined
                }
            )
        {
            if host == request.invitation {
                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::Restart {
                        previous: request.request_id,
                        invite: host.then_some((request.client_endpoint_id, request.initial_capabilities)),
                    },
                    i18n.t(if host { "zone-invite-again" } else { "zone-apply-again" }),
                ));
            }
        }
        return;
    }
    let viewer = if host {
        request.target.host_endpoint_id
    } else {
        request.client_endpoint_id
    };
    let needs_consent = request.needs_decision(viewer);
    let editor = if host && needs_consent && request.output.is_none() {
        let editor = rows
            .spawn(Node {
                flex_direction: FlexDirection::Column,
                width: percent(100),
                ..default()
            })
            .id();
        invitation::grant_editor(rows.world_mut(), editor, ZoneCapabilities::default(), i18n);
        Some(editor)
    } else {
        None
    };
    let request = request.clone();
    let i18n = i18n.clone();
    rows.spawn((
        Node {
            justify_content: JustifyContent::FlexEnd,
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            if !host && request.invitation && request.status == ZoneJoinStatus::Preparing {
                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::Decide {
                        request_id: request.request_id,
                        accept: request.client_consented,
                        editor: None,
                    },
                    i18n.t(if request.client_consented {
                        "zone-resend-accept"
                    } else {
                        "zone-resend-decline"
                    }),
                ));
            }
            if needs_consent {
                let target = request.target.clone();
                let request_id = request.request_id;

                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::Decide {
                        request_id: request.request_id,
                        accept: false,
                        editor: None,
                    },
                    i18n.t("zone-clients-decline"),
                ));
                rows.spawn((
                    ui_widget::design_system::labelled_button(
                        i18n.t(if request.invitation {
                            "zone-invite-join"
                        } else {
                            "zone-clients-approve"
                        })
                        .into(),
                        ui_widget::design_system::ButtonKind::Primary,
                        None,
                    ),
                    observe(move |_: On<TapActivate>, mut commands: Commands| {
                        commands.trigger(MemberAction {
                            target: target.clone(),
                            command: MemberCommand::Decide {
                                editor,
                                request_id,
                                accept: true,
                            },
                        });
                    }),
                ));
            }
            if request.can_withdraw(viewer) {
                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::Cancel(request.request_id),
                    i18n.t(if request.invitation {
                        "zone-invite-withdraw"
                    } else {
                        "zone-clients-cancel"
                    }),
                ));
                if host && request.invitation {
                    rows.spawn(action_button(
                        request.target.clone(),
                        MemberCommand::ResendInvite {
                            client: request.client_endpoint_id,
                            request_id: request.request_id,
                        },
                        i18n.t("zone-resend-invite"),
                    ));
                }
            }
            if !request.invitation || !needs_consent {
                rows.spawn(action_button(
                    request.target.clone(),
                    MemberCommand::RefreshJoin(request.request_id),
                    i18n.t("zone-clients-refresh"),
                ));
            }
        })),
    ));
}

fn member_action(
    ev: On<MemberAction>,
    grants: Query<&invitation::Grant>,
    dialogs: Query<&ZoneClientDialogBody>,
    mut state: ResMut<ZoneClientUiState>,
    mut commands: Commands,
    i18n: Res<I18n>,
) {
    let initial_capabilities = if let MemberCommand::Decide {
        editor: Some(editor), ..
    } = ev.command
    {
        let Ok(grant) = grants.get(editor) else { return };
        let Ok(value) = ZoneCapabilities::try_from(grant.0) else {
            return;
        };
        value
    } else {
        ZoneCapabilities::default()
    };
    if !state.pending.insert(ev.target.clone()) {
        return;
    }
    let action = ev.event().clone();
    let decision = match &action.command {
        MemberCommand::Decide {request_id,..} if dialogs.iter().any(|body|matches!(&body.view,DialogView::Join(r) if r.invitation && r.request_id==*request_id && r.target==action.target)) => Some(*request_id),
        _=>None,
    };
    let guided_join = matches!(&action.command, MemberCommand::Join { guided: true });
    let manual_refresh = matches!(&action.command, MemberCommand::RefreshJoin(_));
    let leaving = matches!(&action.command, MemberCommand::Leave(_));
    let removing_member = matches!(&action.command, MemberCommand::Remove { .. });
    if removing_member {
        commands.trigger(ui_widget::ShowToast::info(i18n.t("zone-clients-removing")));
    }
    let removed_message = i18n.t("zone-clients-relations-removed");
    let i18n = i18n.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let restart = match &action.command {
            MemberCommand::Restart { previous, .. } => Some(*previous),
            _ => None,
        };
        let target = action.target.clone();
        let result: anyhow::Result<Option<ZoneJoinRequest>> = async {
            match action.command {
                MemberCommand::ResendInvite { client, request_id } => {
                    return Ok(Some(
                        ivk.invite_zone_client(InviteZoneClientInvoke {
                            target,
                            client_endpoint_id: client,
                            retry_request_id: Some(request_id),
                            initial_capabilities: Default::default(),
                        })
                        .await?,
                    ));
                }
                MemberCommand::Restart {
                    invite: Some((client_endpoint_id, initial_capabilities)),
                    ..
                } => {
                    return Ok(Some(
                        ivk.invite_zone_client(InviteZoneClientInvoke {
                            retry_request_id: None,
                            target,
                            client_endpoint_id,
                            initial_capabilities,
                        })
                        .await?,
                    ));
                }
                MemberCommand::Restart { invite: None, .. } | MemberCommand::Join { .. } => {
                    return Ok(Some(ivk.request_zone_join(RequestZoneJoinInvoke { target }).await?));
                }
                MemberCommand::Decide { request_id, accept, .. } => {
                    return Ok(Some(
                        ivk.respond_zone_join(RespondZoneJoinInvoke {
                            initial_capabilities,
                            target,
                            request_id,
                            accept,
                        })
                        .await?,
                    ));
                }
                MemberCommand::Cancel(request_id) => {
                    return Ok(Some(
                        ivk.cancel_zone_join(CancelZoneJoinInvoke { target, request_id })
                            .await?,
                    ));
                }
                MemberCommand::RefreshJoin(request_id) => {
                    return Ok(Some(
                        ivk.get_zone_join_status(GetZoneJoinStatusInvoke { target, request_id })
                            .await?,
                    ));
                }
                MemberCommand::Grant {
                    endpoint,
                    membership_id,
                    action,
                    enabled,
                } => {
                    let details = ivk
                        .get_zone_member_details(GetZoneMemberDetailsInvoke { target: target.clone() })
                        .await?;
                    let member = details
                        .members
                        .into_iter()
                        .find(|member| member.endpoint_id == endpoint && member.membership_id == membership_id)
                        .ok_or(ZoneAccessError::StaleRevision)?;
                    let mut permissions = member.capabilities.permissions();
                    permissions.set(action, enabled);
                    ivk.set_zone_client_capabilities(SetZoneClientCapabilitiesInvoke {
                        target,
                        client_endpoint_id: endpoint,
                        membership_id,
                        capabilities: ZoneCapabilities::try_from(permissions)?,
                    })
                    .await?;
                }
                MemberCommand::Remove {
                    endpoint,
                    membership_id,
                } => {
                    ivk.remove_zone_client(RemoveZoneClientInvoke {
                        target,
                        client_endpoint_id: endpoint,
                        membership_id,
                    })
                    .await?;
                }
                MemberCommand::Preset {
                    endpoint,
                    membership_id,
                    capabilities,
                } => {
                    ivk.set_zone_client_capabilities(SetZoneClientCapabilitiesInvoke {
                        target,
                        client_endpoint_id: endpoint,
                        membership_id,
                        capabilities,
                    })
                    .await?;
                }
                MemberCommand::Leave(membership_id) => {
                    ivk.leave_shared_zone(LeaveSharedZoneInvoke { target, membership_id })
                        .await?;
                }
            }
            Ok(None)
        }
        .await;
        // A decision may already be saved locally when transport fails.
        let saved = if result.is_err()
            && let Some(id) = decision
        {
            ivk.get_pending_zone_joins().await.ok().and_then(|requests| {
                requests
                    .into_iter()
                    .find(|r| r.request_id == id && r.target == action.target && r.invitation)
            })
        } else {
            None
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(mut state) = world.get_resource_mut::<ZoneClientUiState>() {
                state.pending.remove(&action.target);
            }
            if leaving && result.is_ok() {
                let details = world
                    .query::<(Entity, &ZoneClientDialogBody)>()
                    .iter(world)
                    .filter_map(|(entity, body)| (body.details_target() == Some(&action.target)).then_some(entity))
                    .collect::<Vec<_>>();
                for entity in details {
                    world.trigger(ui_widget::RequestDialogClose { entity });
                }
            } else if removing_member && result.is_ok() {
                world.trigger(ui_widget::ShowToast::info(removed_message));
            }
            if let Ok(Some(request)) = &result {
                if let Some(previous) = restart {
                    let mut dialogs = world.query::<(Entity, &ZoneClientDialogBody)>();
                    if let Some((entity, body)) = dialogs
                        .iter(world)
                        .find(|(_, body)| matches!(&body.view,DialogView::Join(old) if old.request_id==previous))
                    {
                        let status = body.status;
                        world.entity_mut(entity).insert(ZoneClientDialogBody {
                            view: DialogView::Join(request.clone()),
                            generation: Uuid::new_v4(),
                            status,
                        });
                    }
                }
                if guided_join {
                    world.trigger(GuidedZoneJoinStarted(request.clone()));
                }
                world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged {
                    request: request.clone(),
                });
                if !manual_refresh {
                    world.trigger(ui_widget::ShowToast::info(format!(
                        "{} · {}",
                        request.zone_name,
                        status_label(
                            request,
                            roster::joined_viewer(world) == Some(request.target.host_endpoint_id),
                            &i18n
                        )
                    )));
                }
            }
            if !manual_refresh && !leaving && result.is_ok() {
                world.trigger(ZoneMembersChanged {
                    target: action.target.clone(),
                });
            }
            if let Some(request) = saved {
                world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged { request });
            }
            if let Err(error) = result {
                tracing::warn!(%error, "Zone member operation failed");
                world.trigger(crate::ui::ui_event::WarningEvent {
                    i18n_key: if leaving {
                        "zone-clients-leave-failed"
                    } else {
                        zone_access_warning_key(&error).unwrap_or("zone-clients-operation-failed")
                    }
                    .into(),
                    args: HashMap::new(),
                });
            }
        });
        Ok(cq)
    }));
}
