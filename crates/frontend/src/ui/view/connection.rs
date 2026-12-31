mod actions;

use super::pending_requests::PendingReads;
use super::settings::open_create_region;

use bevy::{
    ecs::world::CommandQueue,
    input_focus::{FocusCause, InputFocus},
    prelude::*,
    text::FontWeight,
    ui_widgets::observe,
};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use bevy_ui_router::prelude::{
    RouteScroll, RouteScrollCommandsExt, RouteScrollRestorations, RouteScrollRestorePolicy, RouterInputGate,
};
use lianyin_share::{
    EndpointId,
    structs::{
        identity::{PeerRelationViewKind, peer_display_name},
        invoke::{DiscoveredClientInfo, InvokeSenderTrait, PendingCounterpartyDisplay, PendingRequestKind},
        player_state::{DEFAULT_ZONE_ID, DeviceStatus, PlaybackState, ZoneInfo},
        zone_control::ZoneTarget,
    },
};
use ui_widget::{
    EnhancedScroll, TapActivate, ThemeTextColor,
    design_system::{ButtonKind, button_root, labelled_button},
    tokens,
};

use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    router_setup::{
        PageArgs, PageLink, PageNavigationSet, PageNavigationState, R_CONNECTION, R_CONNECTION_OUTPUTS,
        R_SETTINGS_NETWORK, page_location,
    },
    ui::{
        playback_projection::outputs::OutputSummary,
        player_state_cache::PlayerStateCache,
        ui_event::{
            AssistedActivationChanged, ControlAuthorityChanged, DevicesChanged, NetworkRelationshipsRefreshed,
            PendingHwOccupyClaimsChanged, PendingRequestsChanged, PlayerStateChange, ZoneListChanged,
            ZoneSharedStateChanged,
        },
        widget::{
            zone_members::{self, IncomingZoneRequestsChanged, JoinedZoneRosterChanged, OpenZoneMemberDetails},
            zone_popup::ZonePopupRoster,
        },
    },
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct IncomingDeviceRequests {
    pairing: usize,
    access: usize,
}

impl IncomingDeviceRequests {
    fn count(self) -> usize {
        self.pairing + self.access
    }

    fn label(self, assist: bool, i18n: &I18n) -> String {
        match (self.pairing, self.access, assist) {
            (1, 0, false) => i18n.t("connection-pending-pairing"),
            (0, 1, false) => i18n.t("connection-pending-access"),
            (0, 0, true) => i18n.t("connection-pending-activation"),
            _ => {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("count", (self.count() + usize::from(assist)) as i64);
                i18n.t_args("connection-pending-device-count", &args)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceRequests {
    Available(IncomingDeviceRequests),
    Unavailable,
}

impl DeviceRequests {
    fn counts(self) -> IncomingDeviceRequests {
        match self {
            Self::Available(counts) => counts,
            Self::Unavailable => IncomingDeviceRequests::default(),
        }
    }
}

// The router retains the view. Only a published overview observes changes
// and owns new reads, never a hidden page or an uncommitted swipe preview.
#[derive(Component)]
struct ActiveOverview;

type ActiveOverviews<'w, 's> = Query<'w, 's, &'static Overview, With<ActiveOverview>>;

#[derive(Component)]
struct Overview {
    root: Entity,
    current: Entity,
    regions: Entity,
    outputs: Entity,
    output_read: u64,
    unavailable_outputs: Vec<String>,
    peers: Option<PeerSections>,
    current_rendered: Option<CurrentRegion>,
    regions_viewer: Option<EndpointId>,
    local_selection: Option<ZoneTarget>,
    zones: Vec<ZoneInfo>,
    pending_requests: Option<DeviceRequests>,
    assist_pending: bool,
    claims_count: Option<usize>,
    incoming_join_count: usize,
    paired_devices: usize,
    pairing_pending: Option<String>,
}

#[derive(Clone, Copy)]
struct PeerSections {
    pending: Entity,
    pending_heading: Entity,
    pending_devices: Entity,
    pending_claims: Entity,
    pending_joins: Entity,
    joined: Entity,
    progress: Entity,
    devices: Entity,
    device_list: Entity,
}

impl Overview {
    fn local_outputs(&self, cache: &PlayerStateCache, zone: &ZoneInfo) -> OutputSummary {
        let sync = cache.zone_sync_snapshot(&zone.id);
        // A local inventory can arrive before the first Zone snapshot.
        if sync.is_none()
            && !zone.devices.is_empty()
            && zone.devices.iter().all(|id| self.unavailable_outputs.contains(id))
        {
            return OutputSummary::Unavailable;
        }
        OutputSummary::new(&zone.id, &zone.devices, sync)
    }

    fn pending_title(&self, i18n: &I18n) -> String {
        let (Some(DeviceRequests::Available(requests)), Some(claims)) = (self.pending_requests, self.claims_count)
        else {
            return i18n.t("connection-pending");
        };
        let total = requests.count() + usize::from(self.assist_pending) + claims + self.incoming_join_count;
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", total as i64);
        i18n.t_args("connection-pending-total", &args)
    }

    fn pending_display(&self) -> Display {
        if self.assist_pending
            || self
                .pending_requests
                .is_some_and(|requests| requests == DeviceRequests::Unavailable || requests.counts().count() > 0)
            || self.claims_count.unwrap_or_default() > 0
            || self.incoming_join_count > 0
        {
            Display::Flex
        } else {
            Display::None
        }
    }
}

#[derive(Component)]
struct LocalOverviewRow(ZoneTarget);

#[derive(PartialEq, Eq)]
struct CurrentRegion {
    target: ZoneTarget,
    name: String,
    outputs: String,
    status: Option<&'static str>,
}

pub(crate) struct ConnectionPlugin;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum SubpageOpener {
    Devices,
    AddDevice,
    PendingRequests,
    SetupPairing,
    Outputs,
}

#[derive(Resource, Default)]
struct ReturnFocus(Option<(SubpageOpener, usize)>);

fn remember_subpage_opener(
    event: On<TapActivate>,
    openers: Query<&SubpageOpener>,
    navigation: Res<PageNavigationState>,
    mut restore: ResMut<ReturnFocus>,
) {
    let Ok(opener) = openers.get(event.entity) else { return };
    if navigation.current().is_some_and(|page| page.route_id == R_CONNECTION) {
        restore.0 = Some((*opener, navigation.depth()));
    }
}

fn restore_subpage_opener(
    navigation: Res<PageNavigationState>,
    openers: Query<(Entity, &SubpageOpener)>,
    overviews: Query<&Overview>,
    gate: Res<RouterInputGate>,
    mut restore: ResMut<ReturnFocus>,
    mut focus: ResMut<InputFocus>,
) {
    let Some((anchor, depth)) = restore.0 else {
        return;
    };
    if navigation.has_pending() || navigation.depth() > depth {
        return;
    }
    let Some(page) = navigation.current() else { return };
    if navigation.depth() < depth || page.route_id != R_CONNECTION {
        restore.0 = None;
        return;
    }
    let find = |anchor| {
        openers
            .iter()
            .find_map(|(entity, opener)| (*opener == anchor && gate.allows_keyboard(entity)).then_some(entity))
    };
    let target = find(anchor).or_else(|| {
        let overview = overviews.get(page.instance()?).ok()?;
        let requests_cleared = matches!(overview.pending_requests, Some(DeviceRequests::Available(requests)) if requests.count() == 0)
            && !overview.assist_pending;
        (anchor == SubpageOpener::SetupPairing
            || (anchor == SubpageOpener::PendingRequests && requests_cleared))
        .then(|| find(SubpageOpener::Devices))
        .flatten()
    });
    if let Some(target) = target {
        focus.set(target, FocusCause::Navigated);
        restore.0 = None;
    }
}

fn ready_overview_scroll(
    overviews: Query<(Entity, &Overview, &RouteScroll, &ComputedNode)>,
    restores: RouteScrollRestorations,
    mut commands: Commands,
) {
    for (entity, overview, marker, geometry) in &overviews {
        let Some(restore) = restores.pending(entity, marker.key()) else {
            continue;
        };
        let wanted = restore.position();
        let reachable = ui_widget::effective_scroll_position(wanted, geometry).y;
        let populated = overview.regions_viewer.is_some()
            && (overview.peers.is_none() || (overview.pending_requests.is_some() && overview.claims_count.is_some()));
        if geometry.size().y > 0.0 && (populated || reachable + geometry.inverse_scale_factor() >= wanted.y) {
            commands.ready_route_scroll(restore.id());
        }
    }
}

impl Plugin for ConnectionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ReturnFocus>()
            .add_systems(
                Update,
                (sync_overview, restore_subpage_opener)
                    .chain()
                    .after(PageNavigationSet::Published),
            )
            .add_systems(PostUpdate, ready_overview_scroll.after(bevy::ui::UiSystems::Layout))
            .add_systems(Update, network_status_changed)
            .add_observer(zone_list_changed)
            .add_observer(control_target_changed)
            .add_observer(playback_status_changed)
            .add_observer(joined_zones_changed)
            .add_observer(shared_state_changed)
            .add_observer(output_status_changed)
            .add_observer(pending_requests_changed)
            .add_observer(assisted_activation_changed)
            .add_observer(devices_changed)
            .add_observer(outputs_changed)
            .add_observer(incoming_zone_requests_changed)
            .add_observer(output_claims_changed);
        actions::install(app);
    }
}

pub(crate) fn build_category(world: &mut World, parent: Entity, args: &PageArgs) -> Entity {
    let i18n = world.resource::<I18n>();
    let title = i18n.t(match (args.raw("tab"), args.raw("section")) {
        (Some("network"), _) => "connection-devices",
        (_, Some("outputs")) => "connection-outputs",
        _ => "connection-regions",
    });
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let root = world
        .spawn((
            Name::new("connection-category"),
            ClassList::new("connection-frame"),
            ChildOf(parent),
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                min_height: Val::ZERO,
                flex_direction: FlexDirection::Column,
                overflow: Overflow::clip(),
                ..default()
            },
            children![(
                ClassList::new("connection-category-header"),
                Node {
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    ..default()
                },
                children![
                    (
                        ui_widget::design_system::icon_button_bundle(
                            i18n.t("connection-back"),
                            icons.arrow_left(),
                            ButtonKind::Ghost
                        ),
                        PageLink::back(),
                    ),
                    (
                        Text::new(title),
                        ClassList::new("connection-category-title"),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                ],
            )],
        ))
        .id();
    super::settings::build(world, root, args);
    root
}

pub(crate) fn build(world: &mut World, parent: Entity, _args: &PageArgs) -> Entity {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let root = world
        .spawn((
            Name::new("connection-overview"),
            ClassList::new("connection-frame"),
            crate::ui::layout::ShellScrollStart,
            crate::ui::layout::ShellScrollEnd(24.0),
            ChildOf(parent),
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                align_items: AlignItems::Center,
                flex_direction: FlexDirection::Column,
                padding: UiRect::new(Val::Px(16.0), Val::Px(16.0), Val::Px(8.0), Val::ZERO),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            crate::ui::layout::ordinary_page_padding(),
            EnhancedScroll,
            RouteScroll::new("body").with_restore_policy(RouteScrollRestorePolicy::Explicit),
        ))
        .id();
    // The same two groups stack on narrow screens and sit side by side on desktop.
    let columns = world
        .spawn((
            ChildOf(root),
            ClassList::new("connection-overview-grid"),
            Node {
                flex_shrink: 0.0,
                align_items: AlignItems::Start,
                grid_template_columns: vec![
                    GridTrack::flex(1.3),
                    GridTrack::minmax(MinTrackSizingFunction::Px(316.0), MaxTrackSizingFunction::Fraction(1.0)),
                ],
                ..column()
            },
        ))
        .id();
    let main = world
        .spawn((ChildOf(columns), column(), ClassList::new("connection-main-column")))
        .id();
    let current = world
        .spawn((
            ChildOf(main),
            Name::new("connection_current_region"),
            Node::default(),
            ClassList::new("connection-current-region"),
        ))
        .id();
    let local_preview = crate::local_preview(world);
    let join = (!local_preview).then(|| zone_members::join_button(i18n.t("zone-clients-request-join"), icons.clone()));
    let section = world
        .spawn((
            ChildOf(columns),
            column(),
            ClassList::new("connection-regions"),
            children![(
                Node {
                    align_items: AlignItems::Center,
                    flex_wrap: FlexWrap::Wrap,
                    column_gap: Val::Px(6.0),
                    ..default()
                },
                children![
                    heading(i18n.t("connection-regions")),
                    (Node {
                        flex_grow: 1.0,
                        ..default()
                    },),
                    (
                        Node::default(),
                        ClassList::new("connection-section-actions"),
                        Children::spawn((
                            SpawnIter(join.into_iter()),
                            Spawn(actions::create_button(&icons, &i18n))
                        )),
                    ),
                ],
            )],
        ))
        .id();
    let local_group = zone_group(world, section, i18n.t("settings-audio-zones-local"), Display::Flex);
    let regions = world.spawn((ChildOf(local_group), section_list())).id();
    let peers = (!local_preview).then(|| build_peer_sections(world, root, main, section, &icons, &i18n));
    let output_list = peers
        .map(|peer| peer.device_list)
        .unwrap_or_else(|| world.spawn((ChildOf(main), section_list())).id());
    let outputs = world
        .spawn((
            ChildOf(output_list),
            Name::new("connection-outputs-entry"),
            route_row(
                R_CONNECTION_OUTPUTS,
                i18n.t("connection-outputs"),
                icons.speaker(),
                &icons,
            ),
        ))
        .id();
    world.entity_mut(root).insert(Overview {
        root,
        current,
        regions,
        outputs,
        output_read: 0,
        unavailable_outputs: Vec::new(),
        peers,
        current_rendered: None,
        regions_viewer: None,
        local_selection: None,
        zones: Vec::new(),
        pending_requests: None,
        assist_pending: false,
        claims_count: None,
        incoming_join_count: 0,
        paired_devices: 0,
        pairing_pending: None,
    });
    project_overview(world, root);
    root
}

fn project_overview(world: &mut World, root: Entity) {
    let paired_devices = crate::emit_handler::current_discovered_clients(world).map(bound_device_count);
    update_devices(world, root, paired_devices, None);
    if let Some(zones) = world
        .get_resource::<ZonePopupRoster>()
        .filter(|roster| roster.revision > 0)
        .map(|roster| roster.zones.clone())
    {
        apply_zones(world, root, zones);
    } else {
        render_current(world, root);
    }
    render_pending(world, root, None, None);
}

fn build_peer_sections(
    world: &mut World,
    root: Entity,
    main: Entity,
    section: Entity,
    icons: &SvgIconsArc,
    i18n: &I18n,
) -> PeerSections {
    world.entity_mut(root).insert(PendingReads::default());
    let pending = world
        .spawn((
            ChildOf(main),
            Name::new("connection-pending"),
            Node {
                display: Display::None,
                ..column()
            },
            ClassList::new("connection-section-box"),
        ))
        .id();
    let pending_heading = world
        .spawn((ChildOf(pending), heading(i18n.t("connection-pending"))))
        .id();
    let pending_list = world.spawn((ChildOf(pending), section_list())).id();
    let pending_devices = world.spawn((ChildOf(pending_list), pending_rows())).id();
    let pending_joins = world.spawn((ChildOf(pending_list), pending_rows())).id();
    let pending_claims = world.spawn((ChildOf(pending_list), pending_rows())).id();
    world.spawn((ChildOf(main), actions::setup_entry(icons, i18n)));
    let device_section = world
        .spawn((
            ChildOf(main),
            column(),
            ClassList::new("connection-section-box"),
            children![(
                Node {
                    align_items: AlignItems::Center,
                    flex_wrap: FlexWrap::Wrap,
                    column_gap: Val::Px(6.0),
                    ..default()
                },
                children![
                    heading(i18n.t("connection-devices-and-outputs")),
                    (Node {
                        flex_grow: 1.0,
                        ..default()
                    },),
                    (
                        Node::default(),
                        ClassList::new("connection-section-actions"),
                        children![
                            super::settings::connection_device_qr(root, icons, i18n),
                            (
                                labelled_button(
                                    i18n.t("connection-add-device"),
                                    ButtonKind::Secondary,
                                    Some(icons.plus()),
                                ),
                                PageLink::push(page_location(R_SETTINGS_NETWORK, PageArgs::from([("dialog", "add")]),)),
                                SubpageOpener::AddDevice,
                                observe(remember_subpage_opener),
                            ),
                        ],
                    ),
                ],
            ),],
        ))
        .id();
    let device_list = world.spawn((ChildOf(device_section), section_list())).id();
    let devices = world
        .spawn((
            ChildOf(device_list),
            action_row(
                i18n.t("connection-device-list"),
                icons.monitor(),
                icons,
                (
                    PageLink::push(page_location(R_SETTINGS_NETWORK, PageArgs::new())),
                    SubpageOpener::Devices,
                    observe(remember_subpage_opener),
                ),
            ),
        ))
        .id();
    let joined_group = zone_group(world, section, i18n.t("settings-audio-zones-joined"), Display::None);
    let progress_group = zone_group(world, section, i18n.t("zone-clients-join-progress"), Display::None);
    let progress = world.spawn((ChildOf(progress_group), section_list())).id();
    let joined = world.spawn((ChildOf(joined_group), section_list())).id();
    PeerSections {
        pending,
        pending_heading,
        pending_devices,
        pending_claims,
        pending_joins,
        joined,
        progress,
        devices,
        device_list,
    }
}

fn sync_overview(
    navigation: Res<PageNavigationState>,
    overviews: Query<(Ref<Overview>, Has<ActiveOverview>)>,
    mut commands: Commands,
) {
    if !navigation.is_changed() {
        return;
    }
    for (overview, active) in &overviews {
        let root = overview.root;
        let page = navigation.current().filter(|page| page.instance() == Some(root));
        if active == page.is_some() {
            continue;
        }
        let Some(page) = page else {
            commands.entity(root).remove::<ActiveOverview>();
            if let Some(peers) = overview.peers {
                commands
                    .entity(peers.joined)
                    .remove::<zone_members::JoinedZoneManagement>();
            }
            continue;
        };
        commands.entity(root).insert(ActiveOverview);
        if let Some(peers) = overview.peers {
            commands
                .entity(peers.joined)
                .insert(zone_members::JoinedZoneManagement {
                    overview: root,
                    incoming_requests: peers.pending_joins,
                    progress: peers.progress,
                });
        }
        if !overview.is_added() {
            commands.queue(move |world: &mut World| project_overview(world, root));
        }
        let create = page.params.raw("action") == Some("create-region");
        commands.queue(move |world: &mut World| activate_overview(world, root, create));
    }
}

fn activate_overview(world: &mut World, root: Entity, create: bool) {
    read_outputs(world, root);
    if world
        .get_resource::<ZonePopupRoster>()
        .is_none_or(|roster| roster.revision == 0)
    {
        world.commands().trigger(AsyncTask::spawn(async move |sender| {
            let zones = sender.get_all_zones().await?;
            let mut commands = CommandQueue::default();
            commands.push(move |world: &mut World| {
                if world
                    .get_resource::<ZonePopupRoster>()
                    .is_none_or(|roster| roster.revision == 0)
                {
                    apply_zones(world, root, zones);
                }
            });
            Ok(commands)
        }));
    }
    if !world
        .get::<Overview>(root)
        .is_some_and(|overview| overview.peers.is_some())
    {
        return;
    }
    if crate::emit_handler::current_discovered_clients(world).is_none() {
        crate::emit_handler::request_client_snapshot(&mut world.commands());
    }
    read_pending_requests(world, root);
    world.commands().trigger(AsyncTask::spawn(async move |sender| {
        let claims = sender.list_pending_hw_occupy_claims().await?;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| render_pending(world, root, None, Some(claims.len())));
        Ok(commands)
    }));
    if create {
        open_create_region(world, root, root, false, None);
    }
}

fn zone_list_changed(event: On<ZoneListChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let entity = overview.root;
        let zones = event.zones.clone();
        commands.queue(move |world: &mut World| apply_zones(world, entity, zones));
    }
}

fn control_target_changed(_: On<ControlAuthorityChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let entity = overview.root;
        commands.queue(move |world: &mut World| {
            if selection_changed(world, entity) {
                render_local_regions(world, entity);
            }
            render_current(world, entity);
        });
    }
}

fn selection_changed(world: &World, entity: Entity) -> bool {
    let cache = world.resource::<PlayerStateCache>();
    let viewer = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.local_endpoint_id);
    let local_selection = cache
        .effective_current_target()
        .filter(|target| Some(target.host_endpoint_id) == viewer);
    world.get::<Overview>(entity).is_some_and(|overview| {
        overview.regions_viewer != viewer || overview.local_selection.as_ref() != local_selection
    })
}

fn playback_status_changed(event: On<PlayerStateChange>, overviews: ActiveOverviews, mut commands: Commands) {
    let Some(state) = event.state.playback_state else {
        return;
    };
    for overview in &overviews {
        if overview.zones.iter().any(|zone| {
            zone.id == event.state.zone_id
                && (zone.playback_state == PlaybackState::Playing) != (state == PlaybackState::Playing)
        }) {
            let entity = overview.root;
            let zone_id = event.state.zone_id.clone();
            commands.queue(move |world: &mut World| {
                let Some(state) = world
                    .resource::<PlayerStateCache>()
                    .states_by_zone
                    .get(&zone_id)
                    .and_then(|state| state.playback_state)
                else {
                    return;
                };
                if let Some(mut overview) = world.get_mut::<Overview>(entity)
                    && let Some(zone) = overview.zones.iter_mut().find(|zone| zone.id == zone_id)
                    && zone.playback_state != state
                {
                    zone.playback_state = state;
                    render_local_regions(world, entity);
                }
            });
        }
        if overview.current_rendered.as_ref().is_some_and(|current| {
            current.target.zone_id == event.state.zone_id
                && matches!(current.status, None | Some("player-playing"))
                && (current.status == Some("player-playing")) != (state == PlaybackState::Playing)
        }) {
            let entity = overview.root;
            commands.queue(move |world: &mut World| render_current(world, entity));
        }
    }
}

fn network_status_changed(
    network: Option<Res<crate::lifecycle::NetworkStatusResource>>,
    overviews: ActiveOverviews,
    mut commands: Commands,
) {
    if network.is_some_and(|status| status.is_changed()) {
        for overview in &overviews {
            let entity = overview.root;
            commands.queue(move |world: &mut World| render_current(world, entity));
        }
        if !overviews.is_empty() {
            commands.queue(zone_members::refresh_joined_overview);
        }
    }
}

fn joined_zones_changed(_: On<JoinedZoneRosterChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let entity = overview.root;
        commands.queue(move |world: &mut World| render_current(world, entity));
    }
}

fn output_status_changed(
    event: On<crate::ui::ui_event::ZoneSyncChanged>,
    overviews: ActiveOverviews,
    rows: Query<(Entity, &ChildOf, &LocalOverviewRow)>,
    mut commands: Commands,
) {
    for overview in &overviews {
        let Some((row, _, _)) = rows
            .iter()
            .find(|(_, parent, item)| parent.parent() == overview.regions && item.0.zone_id == event.snapshot.zone_id)
        else {
            continue;
        };
        let root = overview.root;
        // An old raw event must not overwrite a newer accepted snapshot.
        commands.queue(move |world: &mut World| {
            let Some(overview) = world.get::<Overview>(root) else {
                return;
            };
            let Some(LocalOverviewRow(target)) = world.get::<LocalOverviewRow>(row) else {
                return;
            };
            let Some(zone) = overview.zones.iter().find(|zone| zone.id == target.zone_id) else {
                return;
            };
            let selected = overview.local_selection.as_ref() == Some(target);
            let status = overview
                .local_outputs(world.resource(), zone)
                .region_status(zone.playback_state == PlaybackState::Playing);
            update_local_region_status(world, row, selected, status);
            if selected {
                render_current(world, root);
            }
        });
    }
}

fn shared_state_changed(
    event: On<ZoneSharedStateChanged>,
    cache: Res<PlayerStateCache>,
    overviews: ActiveOverviews,
    mut commands: Commands,
) {
    if cache.effective_current_target() == Some(&event.target) {
        for overview in &overviews {
            let entity = overview.root;
            commands.queue(move |world: &mut World| render_current(world, entity));
        }
    }
}

fn output_claims_changed(event: On<PendingHwOccupyClaimsChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let entity = overview.root;
        let count = event.count;
        commands.queue(move |world: &mut World| render_pending(world, entity, None, Some(count)));
    }
}

fn assisted_activation_changed(
    _: On<AssistedActivationChanged>,
    overviews: Query<Entity, With<ActiveOverview>>,
    mut commands: Commands,
) {
    for entity in &overviews {
        commands.queue(move |world: &mut World| render_pending(world, entity, None, None));
    }
}

fn pending_requests_changed(event: On<PendingRequestsChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let entity = overview.root;
        let count = event.count;
        commands.queue(move |world: &mut World| {
            if count == 0 {
                render_pending(
                    world,
                    entity,
                    Some(DeviceRequests::Available(IncomingDeviceRequests::default())),
                    None,
                );
                if let Some(mut reads) = world.get_mut::<PendingReads>(entity) {
                    reads.advance(entity);
                }
                update_devices(world, entity, None, Some(None));
            } else {
                read_pending_requests(world, entity);
            }
        });
    }
}

fn read_pending_requests(world: &mut World, entity: Entity) {
    let Some(mut reads) = world.get_mut::<PendingReads>(entity) else {
        return;
    };
    let read = reads.advance(entity);
    world.commands().trigger(read.task(move |world, requests| {
        let Some(requests) = requests else {
            render_pending(world, entity, Some(DeviceRequests::Unavailable), None);
            update_devices(world, entity, None, Some(None));
            return;
        };
        let mut incoming = IncomingDeviceRequests::default();
        let mut pairing = None;
        for request in requests {
            match request.kind {
                PendingRequestKind::PairingResponder { comparison, .. }
                    if comparison.status == lianyin_share::structs::invoke::PairingStatus::CompareCodes
                        && !comparison.locally_confirmed =>
                {
                    incoming.pairing += 1
                }
                PendingRequestKind::AccessRequestIncoming { .. } => incoming.access += 1,
                PendingRequestKind::PairingInitiator { comparison, .. } => {
                    if comparison.status == lianyin_share::structs::invoke::PairingStatus::CompareCodes
                        && !comparison.locally_confirmed
                    {
                        incoming.pairing += 1;
                    }
                    pairing.get_or_insert_with(|| match request.counterparty_display {
                        PendingCounterpartyDisplay::Resolved { display_name, .. } => display_name,
                        _ => request.endpoint_id.chars().take(12).collect(),
                    });
                }
                _ => {}
            }
        }
        render_pending(world, entity, Some(DeviceRequests::Available(incoming)), None);
        update_devices(world, entity, None, Some(pairing));
    }));
}

fn bound_device_count(clients: &[DiscoveredClientInfo]) -> usize {
    clients
        .iter()
        .filter(|client| {
            client
                .relationship_view
                .facts
                .kinds
                .contains(&PeerRelationViewKind::BoundDevice)
        })
        .count()
}

fn devices_changed(event: On<NetworkRelationshipsRefreshed>, overviews: ActiveOverviews, mut commands: Commands) {
    if overviews.is_empty() || !event.read.is_current() {
        return;
    }
    let count = bound_device_count(&event.clients);
    for overview in &overviews {
        let entity = overview.root;
        let read = event.read.clone();
        commands.queue(move |world: &mut World| {
            if read.is_current() {
                update_devices(world, entity, Some(count), None);
                render_current(world, entity);
            }
        });
    }
}

fn update_devices(world: &mut World, entity: Entity, paired: Option<usize>, pending: Option<Option<String>>) {
    let Some(mut overview) = world.get_mut::<Overview>(entity) else {
        return;
    };
    let paired = paired.unwrap_or(overview.paired_devices);
    let pending = pending.unwrap_or_else(|| overview.pairing_pending.clone());
    let Some(PeerSections { devices: host, .. }) = overview.peers else {
        return;
    };
    let changed = paired != overview.paired_devices || pending != overview.pairing_pending;
    overview.paired_devices = paired;
    overview.pairing_pending.clone_from(&pending);
    if !changed {
        return;
    }
    let i18n = world.resource::<I18n>();
    let status = if let Some(name) = pending {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("name", name);
        Some(i18n.t_args("connection-device-pairing-pending", &args))
    } else if paired > 0 {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", paired as i64);
        Some(i18n.t_args("connection-paired-device-count", &args))
    } else {
        None
    };
    let label = i18n.t("connection-device-list");
    update_action_row(world, host, label, status);
}

fn outputs_changed(_: On<DevicesChanged>, overviews: ActiveOverviews, mut commands: Commands) {
    for overview in &overviews {
        let root = overview.root;
        commands.queue(move |world: &mut World| read_outputs(world, root));
    }
}

fn read_outputs(world: &mut World, root: Entity) {
    let Some(mut overview) = world.get_mut::<Overview>(root) else {
        return;
    };
    overview.output_read += 1;
    let read = overview.output_read;
    let source = crate::display_invalidation::DisplayRead::devices(world);
    world.commands().trigger(AsyncTask::spawn(async move |sender| {
        let devices = sender.get_output_devices().await?;
        let count = devices.len();
        let unavailable = devices
            .into_iter()
            .filter(|device| matches!(device.status, DeviceStatus::Disconnected | DeviceStatus::Error))
            .map(|device| device.id)
            .collect::<Vec<_>>();
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if !source.is_current() {
                return;
            }
            let Some(mut overview) = world.get_mut::<Overview>(root).filter(|o| o.output_read == read) else {
                return;
            };
            let row = overview.outputs;
            let changed = overview.unavailable_outputs != unavailable;
            overview.unavailable_outputs = unavailable;
            let i18n = world.resource::<I18n>();
            let label = i18n.t("connection-outputs");
            let status = output_count(i18n, count);
            update_action_row(world, row, label, Some(status));
            if changed {
                render_local_regions(world, root);
            }
            render_current(world, root);
        });
        Ok(commands)
    }));
}

fn output_count(i18n: &I18n, count: usize) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", count as i64);
    i18n.t_args("connection-output-count", &args)
}

fn incoming_zone_requests_changed(
    event: On<IncomingZoneRequestsChanged>,
    i18n: Res<I18n>,
    mut titles: Query<&mut Text>,
    mut overviews: Query<&mut Overview, With<ActiveOverview>>,
    mut nodes: Query<&mut Node>,
) {
    for mut overview in &mut overviews {
        if let Some(peers) = overview.peers
            && peers.pending_joins == event.list
            && overview.incoming_join_count != event.count
        {
            overview.incoming_join_count = event.count;
            if let Ok(mut title) = titles.get_mut(peers.pending_heading) {
                title.0 = overview.pending_title(&i18n);
            }
            if let Ok(mut node) = nodes.get_mut(peers.pending) {
                update_pending_visibility(&mut node, overview.pending_display());
            }
        }
    }
}

fn update_pending_visibility(node: &mut Mut<Node>, display: Display) {
    if node.display != display {
        node.display = display;
    }
}

fn render_pending(world: &mut World, entity: Entity, requests: Option<DeviceRequests>, claims: Option<usize>) {
    let assist = crate::ui::assisted_activation::incoming_needs_decision(world);
    let i18n = world.resource::<I18n>().clone();
    let Some(mut overview) = world.get_mut::<Overview>(entity) else {
        return;
    };
    let Some(peers) = overview.peers else { return };
    let previous = (overview.pending_requests, overview.claims_count);
    let counts = (requests.or(previous.0), claims.or(previous.1));
    let assist_changed = assist != overview.assist_pending;
    if counts == previous && !assist_changed {
        return;
    }
    overview.assist_pending = assist;
    (overview.pending_requests, overview.claims_count) = counts;
    let requests = counts.0.map(DeviceRequests::counts).unwrap_or_default();
    let read_failed = counts.0 == Some(DeviceRequests::Unavailable);
    let claims = counts.1.unwrap_or_default();
    let pending = peers.pending;
    let devices = peers.pending_devices;
    let output_claims = peers.pending_claims;
    let display = overview.pending_display();
    let title = overview.pending_title(&i18n);
    if let Some(mut text) = world.get_mut::<Text>(peers.pending_heading) {
        text.0 = title;
    }
    if let Some(mut node) = world.get_mut::<Node>(pending) {
        update_pending_visibility(&mut node, display);
    }
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    if counts.0 != previous.0 || assist_changed {
        let visible = read_failed || requests.count() > 0 || assist;
        if visible {
            let label = if read_failed {
                i18n.t("connection-pending-devices")
            } else {
                requests.label(assist, &i18n)
            };
            let status = read_failed.then(|| i18n.t("settings-network-pending-read-failed"));
            if let Some(row) = first_action_row(world, devices) {
                update_action_row(world, row, label, status);
            } else {
                world.entity_mut(devices).with_child(action_row_with_status(
                    label,
                    status,
                    icons.monitor(),
                    &icons,
                    (
                        PageLink::push(page_location(R_SETTINGS_NETWORK, PageArgs::new())),
                        SubpageOpener::PendingRequests,
                        observe(remember_subpage_opener),
                    ),
                ));
            }
        }
        ui_widget::focus::set_display(
            world,
            devices,
            if visible { Display::Flex } else { Display::None },
            entity,
        );
    }
    if counts.1 != previous.1 {
        if claims > 0 {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", claims as i64);
            let label = i18n.t("connection-pending-output-claims");
            let status = (claims > 1).then(|| i18n.t_args("connection-pending-count", &args));
            if let Some(row) = first_action_row(world, output_claims) {
                update_action_row(world, row, label, status);
            } else {
                world.entity_mut(output_claims).with_child(action_row_with_status(
                    label,
                    status,
                    icons.speaker(),
                    &icons,
                    super::settings::open_output_claims_button(),
                ));
            }
        }
        ui_widget::focus::set_display(
            world,
            output_claims,
            if claims > 0 { Display::Flex } else { Display::None },
            entity,
        );
    }
}

fn apply_zones(world: &mut World, entity: Entity, zones: Vec<ZoneInfo>) {
    let Some(mut overview) = world.get_mut::<Overview>(entity) else {
        return;
    };
    let roster_changed = !overview
        .zones
        .iter()
        .map(local_region_row)
        .eq(zones.iter().map(local_region_row));
    overview.zones = zones;
    if roster_changed || selection_changed(world, entity) {
        render_local_regions(world, entity);
    }
    actions::refresh_setup_actions(world);
    render_current(world, entity);
}

fn local_region_row(zone: &ZoneInfo) -> (&str, &str, &[String], bool) {
    (
        &zone.id,
        &zone.name,
        &zone.devices,
        zone.playback_state == PlaybackState::Playing,
    )
}

fn update_local_region_status(world: &mut World, row: Entity, selected: bool, status: Option<&'static str>) {
    let i18n = world.resource::<I18n>();
    let label = status.map(|key| i18n.t(key)).unwrap_or_default();
    let (description, tail) = if selected {
        (label, i18n.t("connection-zone-selected"))
    } else {
        (String::new(), label)
    };
    zone_members::update_overview_row(world, row, description, tail, selected);
}

fn render_local_regions(world: &mut World, entity: Entity) {
    let Some(overview) = world.get::<Overview>(entity) else {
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
    let selection = cache
        .effective_current_target()
        .filter(|target| target.host_endpoint_id == viewer)
        .cloned();
    let zones = overview
        .zones
        .iter()
        .map(|zone| {
            (
                ZoneTarget {
                    zone_id: zone.id.clone(),
                    host_endpoint_id: viewer,
                },
                zone.name.clone(),
                overview
                    .local_outputs(cache, zone)
                    .region_status(zone.playback_state == PlaybackState::Playing),
            )
        })
        .collect::<Vec<_>>();
    let host = overview.regions;
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let mut existing = ui_widget::retained::by_key(world, host, |row: &LocalOverviewRow| row.0.clone());
    let mut order = Vec::with_capacity(zones.len());
    for (target, name, status) in zones {
        let selected = selection.as_ref() == Some(&target);
        let row = if let Some(row) = existing.remove(&target) {
            zone_members::update_overview_row_label(world, row, name);
            row
        } else {
            let action_target = target.clone();
            let row = zone_members::spawn_overview_row(
                world,
                host,
                name,
                &icons,
                observe(move |event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(OpenZoneMemberDetails {
                        target: action_target.clone(),
                        above: false,
                        source: Some(event.entity),
                    });
                }),
            );
            world.entity_mut(row).insert(LocalOverviewRow(target));
            row
        };
        update_local_region_status(world, row, selected, status);
        order.push(row);
    }
    ui_widget::retained::sync(world, host, &order, host);
    if let Some(mut overview) = world.get_mut::<Overview>(entity) {
        overview.regions_viewer = Some(viewer);
        overview.local_selection = selection;
    }
}

fn render_current(world: &mut World, entity: Entity) {
    let Some(overview) = world.get::<Overview>(entity) else {
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let cache = world.resource::<PlayerStateCache>();
    let Some(target) = cache.effective_current_target().cloned() else {
        let host = overview.current;
        if overview.current_rendered.is_some() || world.get::<Children>(host).is_none() {
            world.entity_mut(host).despawn_children().with_child((
                Node {
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    flex_wrap: FlexWrap::Wrap,
                    column_gap: Val::Px(12.0),
                    row_gap: Val::Px(10.0),
                    ..default()
                },
                children![
                    heading(i18n.t("connection-no-current-region")),
                    switch_region_button(entity, &i18n),
                ],
            ));
            if let Some(mut overview) = world.get_mut::<Overview>(entity) {
                overview.current_rendered = None;
            }
        }
        return;
    };
    let is_local = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.local_endpoint_id)
        == Some(target.host_endpoint_id);
    let local = is_local
        .then(|| overview.zones.iter().find(|zone| zone.id == target.zone_id))
        .flatten();
    // Local roster and sync events drive both this summary and the local rows.
    // A previously opened details dialog may still own an older observation.
    let shared = cache.observed_snapshot(&target);
    let joined = zone_members::joined_targets(world)
        .iter()
        .find(|entry| entry.target == target);
    let host_id = target.host_endpoint_id.to_string();
    let client = (!is_local)
        .then(|| {
            crate::emit_handler::current_discovered_clients(world)?
                .iter()
                .find(|client| client.endpoint_id == host_id)
        })
        .flatten();
    let name = local
        .map(|zone| zone.name.clone())
        .or_else(|| shared.map(|zone| zone.name.clone()))
        .or_else(|| joined.map(|entry| entry.name.clone()))
        .or_else(|| cache.zone_display_name(&target).map(str::to_owned))
        .unwrap_or_else(|| i18n.t("zone-default-label"));
    let devices = local
        .map(|zone| (&zone.devices, &zone.output_device_names))
        .or_else(|| shared.map(|zone| (&zone.devices, &zone.output_device_names)));
    let summary = local
        .map(|zone| overview.local_outputs(cache, zone))
        .or_else(|| shared.map(OutputSummary::from_shared));
    let mut outputs = if target.zone_id == DEFAULT_ZONE_ID {
        OutputSummary::System.label(&i18n)
    } else if let Some((devices, names)) = devices {
        if devices.is_empty() {
            String::new()
        } else if devices.iter().all(|id| names.contains_key(id)) {
            devices
                .iter()
                .map(|id| names[id].as_str())
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            output_count(&i18n, devices.len())
        }
    } else {
        String::new()
    };
    let offline = !is_local
        && (cache.shared_observation_stopped(&target)
            || cache.shared_observation_error(&target).is_some()
            || matches!(client, Some(client) if !client.is_reachable && !cache.shared_target_available(&target)));
    let disabled = !is_local && zone_members::network_disabled(world);
    if !is_local {
        let host = client
            .map(zone_members::discovered_client_name)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| peer_display_name(None, &host_id));
        outputs = if outputs.is_empty() || offline || disabled {
            host
        } else {
            format!("{host} · {outputs}")
        };
    }
    if !offline
        && !disabled
        && let Some(key) = summary.and_then(OutputSummary::status_key)
    {
        if !outputs.is_empty() {
            outputs.push_str(" · ");
        }
        outputs.push_str(&i18n.t(key));
    }
    let status = if disabled {
        Some("connection-network-unavailable")
    } else if offline {
        Some("connection-zone-unavailable")
    } else if shared.is_some_and(|zone| zone.caller_capabilities.permissions().is_empty()) {
        Some("connection-view-only")
    } else if cache
        .effective_current_state()
        .is_some_and(|state| state.playback_state == Some(PlaybackState::Playing))
    {
        Some("player-playing")
    } else {
        None
    };
    let current = CurrentRegion {
        target,
        name,
        outputs,
        status,
    };
    if overview.current_rendered.as_ref() == Some(&current) {
        return;
    }
    let host = overview.current;
    let mut title = i18n.t("connection-current-region");
    if let Some(status) = current.status {
        title.push_str(" · ");
        title.push_str(&i18n.t(status));
    }
    if overview.current_rendered.is_some() {
        for child in crate::ui::catalog_refresh::descendants(world, host) {
            let value = match world.get::<CurrentRegionText>(child) {
                Some(CurrentRegionText::Caption) => &title,
                Some(CurrentRegionText::Name) => &current.name,
                Some(CurrentRegionText::Outputs) => &current.outputs,
                None => continue,
            };
            if let Some(mut text) = world.get_mut::<Text>(child)
                && text.0 != *value
            {
                text.0.clone_from(value);
            }
        }
    } else {
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        world.entity_mut(host).despawn_children().with_children(|parent| {
            parent.spawn((
                Node::default(),
                ClassList::new("connection-region-copy"),
                children![
                    (
                        Node::default(),
                        ClassList::new("connection-region-icon"),
                        children![(
                            icons.radio(),
                            icon_node(20.0),
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                            Pickable::IGNORE,
                        )],
                    ),
                    (
                        Node::default(),
                        ClassList::new("connection-region-description"),
                        children![
                            (
                                CurrentRegionText::Caption,
                                Text::new(title),
                                ClassList::new("connection-region-caption")
                            ),
                            (
                                CurrentRegionText::Name,
                                Text::new(current.name.clone()),
                                ClassList::new("connection-region-title")
                            ),
                            (
                                CurrentRegionText::Outputs,
                                Text::new(current.outputs.clone()),
                                ClassList::new("connection-region-caption")
                            ),
                        ],
                    ),
                ],
            ));
            parent.spawn((
                Node::default(),
                ClassList::new("connection-region-actions"),
                children![
                    (
                        labelled_button(i18n.t("connection-zone-details"), ButtonKind::Ghost, None),
                        observe(
                            move |event: On<TapActivate>, overviews: Query<&Overview>, mut commands: Commands| {
                                let Ok(overview) = overviews.get(entity) else { return };
                                let Some(current) = &overview.current_rendered else {
                                    return;
                                };
                                commands.trigger(OpenZoneMemberDetails {
                                    target: current.target.clone(),
                                    above: false,
                                    source: Some(event.entity),
                                });
                            }
                        ),
                    ),
                    zone_members::transfer::button(zone_members::transfer::TransferButton::Overview, &i18n, &icons),
                    switch_region_button(entity, &i18n),
                ],
            ));
        });
    }
    if let Some(mut overview) = world.get_mut::<Overview>(entity) {
        overview.current_rendered = Some(current);
    }
}

#[derive(Component)]
enum CurrentRegionText {
    Caption,
    Name,
    Outputs,
}

fn switch_region_button(owner: Entity, i18n: &I18n) -> impl Bundle + use<> {
    (
        labelled_button(i18n.t("connection-switch-zone"), ButtonKind::Primary, None),
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            let opener = event.entity;
            commands.queue(move |world: &mut World| actions::open_region_selector(world, owner, opener));
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::{AssetApp, AssetPlugin};
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

    fn overview_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .init_resource::<PlayerStateCache>()
            .insert_resource(crate::i18n::build_i18n("en"));
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app
    }

    #[test]
    fn local_preview_mounts_outputs_without_pairing_or_pending_requests() {
        let mut app = overview_app();
        app.insert_resource(crate::FrontendStartupOptions {
            local_preview: true,
            ..default()
        });
        let world = app.world_mut();
        let parent = world.spawn(Node::default()).id();
        let root = build(world, parent, &PageArgs::from([("action", "create-region")]));
        world.flush();
        assert!(world.get::<PendingReads>(root).is_none());
        let openers = world.query::<&SubpageOpener>().iter(world).copied().collect::<Vec<_>>();
        assert!(openers == [SubpageOpener::Outputs]);
    }

    #[test]
    fn current_region_replaces_revoked_target_and_restores_the_new_selection() {
        let mut app = overview_app();
        let world = app.world_mut();
        let parent = world.spawn(Node::default()).id();
        let root = build(world, parent, &PageArgs::new());
        let host = world.get::<Overview>(root).unwrap().current;
        let first = crate::zone_test_support::target("first-region");
        let second = ZoneTarget {
            zone_id: "second-region".into(),
            host_endpoint_id: first.host_endpoint_id,
        };
        for (index, selection) in [Some(first.clone()), None, Some(second.clone())]
            .into_iter()
            .enumerate()
        {
            let authority = selection
                .clone()
                .map_or(ZoneControlAuthorityState::Frozen { last_target: None }, |target| {
                    ZoneControlAuthorityState::Active { target }
                });
            assert!(
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                        local_endpoint_id: Some(first.host_endpoint_id),
                        control_authority_revision: index as u64 + 1,
                        authority,
                        ..default()
                    },)
            );

            render_current(world, root);

            if index == 0 {
                let controls = crate::ui::catalog_refresh::descendants(world, host);
                world.resource_mut::<PlayerStateCache>().apply_zone_roster(&[ZoneInfo {
                    id: first.zone_id.clone(),
                    name: "Renamed".into(),
                    playback_state: PlaybackState::Stopped,
                    current_track: None,
                    volume: 1.0,
                    devices: Vec::new(),
                    output_device_names: Default::default(),
                    sort_order: 0,
                }]);
                render_current(world, root);
                let updated = crate::ui::catalog_refresh::descendants(world, host);
                assert_eq!(controls, updated);
                assert!(
                    updated
                        .into_iter()
                        .any(|entity| { world.get::<Text>(entity).is_some_and(|text| text.as_str() == "Renamed") })
                );
            }
            let rendered = world.get::<Overview>(root).unwrap().current_rendered.as_ref();
            assert_eq!(rendered.map(|current| &current.target), selection.as_ref());
            let entities = crate::ui::catalog_refresh::descendants(world, host);
            let keys = [
                "connection-zone-details",
                "connection-no-current-region",
                "connection-switch-zone",
            ];
            for (key, expected) in keys.into_iter().zip([selection.is_some(), selection.is_none(), true]) {
                let label = world.resource::<I18n>().t(key);
                assert_eq!(
                    entities
                        .iter()
                        .any(|entity| world.get::<Text>(*entity).is_some_and(|text| **text == label)),
                    expected,
                    "{key}",
                );
            }
        }
    }
}

fn heading(title: String) -> impl Bundle {
    (
        Text::new(title),
        ui_widget::ui_text_font(16.0).with_font_weight(FontWeight(650)),
        bevy::text::LineHeight::RelativeToFont(1.35),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

fn column() -> Node {
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        flex_direction: FlexDirection::Column,
        row_gap: Val::Px(12.0),
        ..default()
    }
}

fn zone_group(world: &mut World, parent: Entity, title: String, display: Display) -> Entity {
    world
        .spawn((
            ChildOf(parent),
            Node { display, ..column() },
            ClassList::new("connection-zone-group"),
            children![zone_members::overview_group_heading(title)],
        ))
        .id()
}

fn section_list() -> impl Bundle {
    (column(), ClassList::new("connection-section-list"))
}

fn pending_rows() -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        row_gap: Val::Px(4.0),
        ..default()
    }
}

fn icon_node(size: f32) -> Node {
    Node {
        width: Val::Px(size),
        height: Val::Px(size),
        flex_shrink: 0.0,
        ..default()
    }
}

fn route_row(route: &str, label: String, icon: UiSvg, icons: &SvgIconsArc) -> impl Bundle + use<> {
    action_row(
        label,
        icon,
        icons,
        (
            PageLink::push(page_location(route, PageArgs::new())),
            SubpageOpener::Outputs,
            observe(remember_subpage_opener),
        ),
    )
}

pub(crate) fn action_row<B: Bundle>(
    label: String,
    icon: UiSvg,
    icons: &SvgIconsArc,
    action: B,
) -> impl Bundle + use<B> {
    action_row_with_status(label, None, icon, icons, action)
}

pub(crate) fn action_row_with_status<B: Bundle>(
    label: String,
    status: Option<String>,
    icon: UiSvg,
    icons: &SvgIconsArc,
    action: B,
) -> impl Bundle + use<B> {
    action_row_with_indicator(
        label,
        status,
        icon,
        (
            icons.chevron_right(),
            icon_node(16.0),
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE,
        ),
        action,
    )
}

fn action_row_with_indicator<B: Bundle>(
    label: String,
    status: Option<String>,
    icon: UiSvg,
    indicator: impl Bundle,
    action: B,
) -> impl Bundle {
    let has_status = status.is_some();
    let (button, hovered, tab, mut classes) = button_root(ButtonKind::Ghost);
    classes.add("connection-action-row");
    (
        button,
        hovered,
        tab,
        classes,
        action,
        Node::default(),
        children![
            (
                icon,
                icon_node(16.0),
                ThemeTextColor(tokens::TEXT_MUTED),
                Pickable::IGNORE
            ),
            (
                ActionRowText::Label,
                Text::new(label),
                ClassList::new("connection-action-label"),
                Pickable::IGNORE,
            ),
            (
                ActionRowText::Status,
                Text::new(status.unwrap_or_default()),
                Node {
                    display: if has_status { Display::Flex } else { Display::None },
                    ..default()
                },
                ClassList::new("connection-action-status"),
                Pickable::IGNORE,
            ),
            indicator,
        ],
    )
}

#[derive(Component)]
enum ActionRowText {
    Label,
    Status,
}

fn first_action_row(world: &World, host: Entity) -> Option<Entity> {
    world.get::<Children>(host)?.first().copied()
}

pub(crate) fn update_action_row(world: &mut World, row: Entity, label: String, status: Option<String>) {
    let parts: Vec<_> = world
        .get::<Children>(row)
        .into_iter()
        .flat_map(|children| children.iter())
        .collect();
    for part in parts {
        let value = match world.get::<ActionRowText>(part) {
            Some(ActionRowText::Label) => label.as_str(),
            Some(ActionRowText::Status) => {
                ui_widget::design_system::set_flex_visible(world, part, status.is_some());
                status.as_deref().unwrap_or_default()
            }
            None => continue,
        };
        if let Some(mut text) = world.get_mut::<Text>(part)
            && text.0 != value
        {
            value.clone_into(&mut text.0);
        }
    }
}
