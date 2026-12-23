//! Shared details update only the region whose displayed facts changed.
use super::*;
mod native;
use crate::ui::widget::zone_popup::ZoneSyncDetailView;
use crate::ui::{player_state_cache::PlayerStateCache, ui_event::ZoneSharedStateChanged};
use bevy_flair::prelude::*;
use lianyin_share::structs::invoke::RemoteZonePlaybackAuthority;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component, Clone)]
pub(super) struct OutputLabel {
    pub target: ZoneTarget,
    pub device: String,
    pub cached_name: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub provider_name: Option<String>,
}

#[derive(Component, Default)]
pub(super) struct MemberExpansion(HashSet<(EndpointId, Uuid)>);

#[derive(Component)]
struct MemberPermissionPanel {
    owner: Entity,
    endpoint: EndpointId,
    membership_id: Uuid,
}

#[derive(Component)]
struct MemberPermissionSurface;

pub(super) fn prune_expansion(world: &mut World, owner: Entity, members: &[ZoneClientMembership]) {
    if let Some(mut expanded) = world.get_mut::<MemberExpansion>(owner) {
        expanded.0.retain(|(endpoint, membership_id)| {
            members
                .iter()
                .any(|member| member.endpoint_id == *endpoint && member.membership_id == *membership_id)
        });
    }
}

fn remember_expansion(
    event: On<ui_widget::CollapsibleChanged>,
    panels: Query<&MemberPermissionPanel>,
    mut owners: Query<&mut MemberExpansion>,
) {
    let Ok(panel) = panels.get(event.entity) else {
        return;
    };
    let Ok(mut expanded) = owners.get_mut(panel.owner) else {
        return;
    };
    let key = (panel.endpoint, panel.membership_id);
    if event.expanded {
        expanded.0.insert(key);
    } else {
        expanded.0.remove(&key);
    }
}

fn restore_expansion(
    event: On<Add<MemberPermissionPanel>>,
    panels: Query<&MemberPermissionPanel>,
    owners: Query<&MemberExpansion>,
    mut commands: Commands,
) {
    let Ok(panel) = panels.get(event.entity) else {
        return;
    };
    let expanded = owners
        .get(panel.owner)
        .is_ok_and(|state| state.0.contains(&(panel.endpoint, panel.membership_id)));
    commands
        .entity(event.entity)
        .insert(ui_widget::CollapsiblePanel { expanded });
}

#[derive(Component)]
struct DetailName {
    subtitle: String,
    host: bool,
    owner: Entity,
    target: ZoneTarget,
    value: String,
}

#[derive(Component)]
pub(super) struct ZoneDetailBaseline {
    pub(super) publication: crate::ui::player_state_cache::SharedViewPublication,
    pub(super) snapshot: std::sync::Arc<ZoneSharedSnapshot>,
}

#[derive(Component, Clone)]
struct DetailOutputs {
    owner: Entity,
    settings: Entity,
    target: ZoneTarget,
    viewer: EndpointId,
    provider_names: HashMap<EndpointId, String>,
    host: bool,
    items: Vec<String>,
    output_levels: HashMap<String, u8>,
    remote_volume: Option<RemoteZonePlaybackAuthority>,
    cleanup: Vec<ZoneOutputCleanup>,
    sync: ZoneSyncDetailView,
    enabled: bool,
}

#[derive(Component, Clone)]
struct DetailMembers {
    owner: Entity,
    target: ZoneTarget,
    viewer: EndpointId,
    names: HashMap<EndpointId, String>,
    members: Vec<ZoneClientMembership>,
    joins: Vec<ZoneJoinRequest>,
    enabled: bool,
    closed: bool,
    devices: Vec<String>,
}

impl DetailMembers {
    fn displayed_count(&self) -> usize {
        if self.closed {
            0
        } else {
            displayed_member_count(&self.target, &self.members)
        }
    }
}

#[derive(Component)]
struct DetailCountBar {
    owner: Entity,
    pending_join: bool,
}

#[derive(Component)]
struct DetailCountBadge {
    owner: Entity,
    index: usize,
}

#[derive(Component)]
struct DetailControls {
    target: ZoneTarget,
    initial_name: String,
    dialog: Entity,
    footer: Entity,
    select: Entity,
    menu: Entity,
    local_menu: Entity,
}

fn detail_can_select(cache: &PlayerStateCache, roster: &ZoneClientUiState, target: &ZoneTarget) -> bool {
    cache.effective_current_target() != Some(target)
        && (cache
            .control_authority_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.local_endpoint_id)
            == Some(target.host_endpoint_id)
            || roster
                .joined
                .as_ref()
                .is_some_and(|joined| joined.iter().any(|entry| entry.target == *target)))
}

pub(super) fn mount_detail_controls(
    world: &mut World,
    shell: &super::dialog_surface::Shell,
    owner: Entity,
    target: ZoneTarget,
    initial_name: String,
    i18n: &I18n,
) {
    let Some(dialog) = world.get::<ds::ModalParts>(shell.root).map(|parts| parts.dialog) else {
        return;
    };
    let Some(heading) = world
        .get::<Children>(shell.header)
        .and_then(|children| children.iter().next())
    else {
        return;
    };
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let menu = world.spawn(ds::compact_action_menu(
        i18n.t("connection-zone-more"),
        icons.more(),
        bsn_list! {
            @ds::menu_item(bsn_list! {
                @ds::label(i18n.t("zone-clients-leave"), false) ClassList::new("button-label")
            })
            ClassList::new("menu-item button-danger")
            on(move |event: On<bevy::ui_widgets::Activate>, controls: Query<&DetailControls>, roster: Res<ZoneClientUiState>, mut commands: Commands| {
                let Ok(control) = controls.get(owner) else { return };
                let Some(entry) = roster.joined.as_ref().and_then(|joined| joined.iter().find(|entry| entry.target == control.target)) else { return };
                commands.trigger(ConfirmMemberAction(MemberAction {
                    target: entry.target.clone(),
                    command: MemberCommand::Leave(entry.membership_id),
                }, Some(event.entity)));
            })
        },
    )).insert(ChildOf(heading)).id();
    let local_menu = world.spawn(ds::compact_action_menu(
        i18n.t("connection-zone-more"),
        icons.more(),
        bsn_list! {
            @ds::menu_item(bsn_list! {
                @ds::label(i18n.t("settings-audio-zone-rename-title"), false) ClassList::new("button-label")
            })
            on(move |_: On<bevy::ui_widgets::Activate>, controls: Query<&DetailControls>, names: Query<&DetailName>, mut commands: Commands| {
                let Ok(control) = controls.get(owner) else { return };
                let name = names.iter().find(|name| name.owner == owner).map_or_else(|| control.initial_name.clone(), |name| name.value.clone());
                commands.trigger(crate::ui::view::settings::OpenZoneRenameDialog {
                    zone_id: control.target.zone_id.clone(), current_name: name,
                });
            })
            -- @ds::menu_item(bsn_list! {
                @ds::label(i18n.t("settings-audio-zone-delete"), false) ClassList::new("button-label")
            })
            ClassList::new("menu-item button-danger")
            on(move |_: On<bevy::ui_widgets::Activate>, controls: Query<&DetailControls>, names: Query<&DetailName>, mut commands: Commands| {
                let Ok(control) = controls.get(owner) else { return };
                let name = names.iter().find(|name| name.owner == owner).map_or_else(|| control.initial_name.clone(), |name| name.value.clone());
                commands.trigger(crate::ui::view::settings::OpenZoneDeleteDialog {
                    id: control.target.zone_id.clone(), name,
                });
            })
        },
    )).insert(ChildOf(heading)).id();
    let mut children = world
        .get::<Children>(heading)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    // Keep the shared close control last; the menu is an ordinary header action.
    children.retain(|child| *child != menu && *child != local_menu);
    let index = children.len().saturating_sub(1);
    children.insert(index, menu);
    children.insert(index, local_menu);
    world.entity_mut(heading).replace_children(&children);
    world.spawn((
        ChildOf(shell.footer),
        transfer::button(transfer::TransferButton::Detail(target.clone()), &i18n, &icons),
    ));
    let select = world
        .spawn((
            ChildOf(shell.footer),
            ds::labelled_button(i18n.t("connection-zone-select-here"), ButtonKind::Primary, None),
        ))
        .observe(
            move |_: On<TapActivate>,
                  controls: Query<&DetailControls>,
                  cache: Res<PlayerStateCache>,
                  roster: Res<ZoneClientUiState>,
                  mut commands: Commands| {
                let Ok(control) = controls.get(owner) else { return };
                if detail_can_select(&cache, &roster, &control.target) {
                    crate::ui::widget::zone_popup::native::select_control_target(&mut commands, control.target.clone());
                }
            },
        )
        .id();
    world.entity_mut(owner).insert(DetailControls {
        target,
        initial_name,
        dialog,
        footer: shell.footer,
        select,
        menu,
        local_menu,
    });
}

fn sync_detail_controls(
    controls: Query<Ref<DetailControls>>,
    cache: Option<Res<PlayerStateCache>>,
    roster: Option<Res<ZoneClientUiState>>,
    nodes: Query<&Node>,
    mut commands: Commands,
    mut authority: Local<(Option<ZoneTarget>, Option<EndpointId>)>,
) {
    let (Some(cache), Some(roster)) = (cache, roster) else {
        return;
    };
    let current = cache.effective_current_target();
    let local_endpoint = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.local_endpoint_id);
    let authority_changed = authority.0.as_ref() != current || authority.1 != local_endpoint;
    if authority_changed {
        *authority = (current.cloned(), local_endpoint);
    }
    let roster_changed = roster.is_changed();
    for control in &controls {
        if !control.is_added() && !authority_changed && !roster_changed && !cache.is_changed() {
            continue;
        }
        let entry = roster
            .joined
            .as_ref()
            .and_then(|joined| joined.iter().find(|entry| entry.target == control.target));
        let local = local_endpoint == Some(control.target.host_endpoint_id);
        let custom = control.target.zone_id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID;
        let select = detail_can_select(&cache, &roster, &control.target);
        for (entity, visible) in [
            (
                control.footer,
                select || (current == Some(&control.target) && transfer::can_offer(&cache, &roster)),
            ),
            (control.select, select),
            (control.menu, !local && entry.is_some()),
            (control.local_menu, local && custom),
        ] {
            let display = if visible { Display::Flex } else { Display::None };
            if nodes.get(entity).is_ok_and(|node| node.display != display) {
                let dialog = control.dialog;
                commands.queue(move |world: &mut World| {
                    ui_widget::focus::set_display(world, entity, display, dialog);
                });
            }
        }
    }
}

#[derive(Component)]
struct DetailJoinDot(Entity);

struct DetailContent {
    target: ZoneTarget,
    name: String,
    devices: Vec<String>,
    output_levels: HashMap<String, u8>,
    remote_volume: Option<RemoteZonePlaybackAuthority>,
    members: Vec<ZoneClientMembership>,
    joins: Vec<ZoneJoinRequest>,
    cleanup: Vec<ZoneOutputCleanup>,
    enabled: bool,
}

#[cfg(test)]
pub(super) fn build(
    rows: &mut RelatedSpawner<ChildOf>,
    owner: Entity,
    viewer: EndpointId,
    details: ZoneMemberDetails,
    names: &HashMap<EndpointId, String>,
    i18n: &I18n,
) {
    build_with_tab(rows, owner, viewer, details, names, i18n, 0, true);
}

pub(super) fn build_with_tab(
    rows: &mut RelatedSpawner<ChildOf>,
    owner: Entity,
    viewer: EndpointId,
    details: ZoneMemberDetails,
    names: &HashMap<EndpointId, String>,
    i18n: &I18n,
    active_tab: usize,
    enabled: bool,
) {
    let snapshot = rows
        .world()
        .get::<ZoneDetailBaseline>(owner)
        .map(|baseline| baseline.snapshot.as_ref());
    let cleanup = snapshot.map(|snapshot| snapshot.cleanup.clone()).unwrap_or_default();
    let remote_volume = snapshot.and_then(|snapshot| output_volume_authority(snapshot, viewer));
    let output_levels = snapshot
        .map(|snapshot| snapshot.output_levels.clone())
        .unwrap_or(details.output_levels);
    build_content(
        rows,
        owner,
        viewer,
        DetailContent {
            target: details.target,
            name: details.info.name,
            devices: details.info.devices,
            output_levels,
            remote_volume,
            members: details.members,
            joins: details.joins,
            cleanup,
            enabled,
        },
        names,
        i18n,
        active_tab,
    );
}

fn build_content(
    rows: &mut RelatedSpawner<ChildOf>,
    owner: Entity,
    viewer: EndpointId,
    content: DetailContent,
    names: &HashMap<EndpointId, String>,
    i18n: &I18n,
    active_tab: usize,
) {
    let active_tab = super::super::section_tabs::active_index(rows.world_mut(), owner).unwrap_or(active_tab);
    let host = viewer == content.target.host_endpoint_id;
    let host_label = if host {
        i18n.t("connection-zone-local-host")
    } else {
        format!(
            "{} {}",
            i18n.t("connection-zone-host"),
            names
                .get(&content.target.host_endpoint_id)
                .cloned()
                .unwrap_or_else(|| peer_display_name(None, &content.target.host_endpoint_id.to_string()))
        )
    };
    let subtitle = host_label;
    rows.spawn((
        Text::new(content.name.clone()),
        Node {
            display: Display::None,
            ..default()
        },
        DetailName {
            subtitle,
            host,
            owner,
            target: content.target.clone(),
            value: content.name,
        },
    ));
    mount_tabs(
        rows.world_mut(),
        owner,
        active_tab,
        content.joins.iter().any(ZoneJoinRequest::is_pending),
        i18n,
    );
    let local_preview = crate::local_preview(rows.world_mut());
    let mut panel = |index| {
        rows.spawn((
            Node {
                display: if active_tab == index {
                    Display::Flex
                } else {
                    Display::None
                },
                flex_direction: FlexDirection::Column,
                width: percent(100),
                ..default()
            },
            super::super::section_tabs::SectionTabPanel { owner, index },
        ))
        .id()
    };
    let outputs_root = panel(0);
    let members_root = (!local_preview).then(|| panel(1));
    let settings = panel(2);
    let world = rows.world_mut();
    world.entity_mut(outputs_root).insert(DetailOutputs {
        owner,
        settings,
        target: content.target.clone(),
        viewer,
        provider_names: names.clone(),
        host,
        items: content.devices.clone(),
        output_levels: content.output_levels,
        remote_volume: content.remote_volume,
        cleanup: content.cleanup,
        sync: ZoneSyncDetailView::new(&content.devices, None),
        enabled: content.enabled,
    });
    let Some(members_root) = members_root else { return };
    let members = DetailMembers {
        owner,
        target: content.target.clone(),
        viewer,
        names: names.clone(),
        members: content.members,
        joins: content.joins,
        devices: content.devices,
        enabled: content.enabled,
        closed: false,
    };
    let member_content = member_content(&members, i18n);
    world
        .entity_mut(members_root)
        .insert((members, ClassList::new("zone-detail-members-panel"), member_content));
}

fn member_content(_state: &DetailMembers, i18n: &I18n) -> impl Bundle + use<> {
    let i18n = i18n.clone();
    Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
        let root = rows.target_entity();
        native::sync_members(rows.world_mut(), root, &i18n);
    }))
}

fn output_volume_authority(snapshot: &ZoneSharedSnapshot, viewer: EndpointId) -> Option<RemoteZonePlaybackAuthority> {
    if viewer == snapshot.target.host_endpoint_id || !snapshot.caller_capabilities.allows(Permissions::ZONE_VOLUME) {
        return None;
    }
    let member = snapshot.members.iter().find(|member| member.endpoint_id == viewer)?;
    Some(RemoteZonePlaybackAuthority {
        host_runtime_epoch: snapshot.host_runtime_epoch,
        membership_id: member.membership_id,
    })
}
pub(super) fn mount_tabs(world: &mut World, owner: Entity, active: usize, pending_join: bool, i18n: &I18n) {
    if world
        .query::<&super::super::section_tabs::SectionTabs>()
        .iter(world)
        .any(|tabs| tabs.0 == owner)
    {
        return;
    }
    let slot = world
        .get::<super::dialog_surface::DetailTabsSlot>(owner)
        .map(|slot| slot.0)
        .unwrap_or(owner);
    let bar = match world.spawn_scene(ds::tabs(i18n.t("zone-clients-details"), ())) {
        Ok(mut entity) => {
            entity.insert((
                ChildOf(slot),
                super::super::section_tabs::SectionTabs(owner),
                DetailCountBar { owner, pending_join },
                ClassList::new("ly-tabs zone-detail-tabs"),
            ));
            entity.id()
        }
        Err(error) => {
            error!(?error, "could not mount Zone tabs");
            return;
        }
    };
    let local_preview = crate::local_preview(world);
    let active = if local_preview && active == 1 { 0 } else { active };
    let mut selected = None;
    for (index, key) in ["settings-audio-outputs", "zone-clients-members", "settings-title"]
        .into_iter()
        .enumerate()
    {
        if local_preview && index == 1 {
            continue;
        }
        let label = i18n.t(key);
        let icon = world.get_resource::<ResSvgIcons>().map(|icons| match index {
            0 => icons.icons.speaker(),
            1 => icons.icons.monitor(),
            _ => icons.icons.settings_2(),
        });
        let icon = icon.map(|icon| bsn! { @ds::svg_icon(icon) ClassList::new("icon") });
        match world.spawn_scene(ds::tab(label.clone(), bsn_list! { {icon} -- Text(label) })) {
            Ok(mut tab) => {
                let entity = tab.id();
                tab.insert((ChildOf(bar), super::super::section_tabs::NativeSectionTab(index)));
                if index == active {
                    selected = Some(entity);
                }
            }
            Err(error) => error!(?error, "could not mount Zone tab"),
        }
    }
    world.entity_mut(bar).insert(bevy::ui_widgets::SelectedTab(selected));
}
fn refresh_outputs(world: &mut World, root: Entity, i18n: &I18n) {
    native::sync_outputs(world, root, i18n);
}
fn refresh_members(world: &mut World, root: Entity, i18n: &I18n) {
    native::sync_members(world, root, i18n);
}
/// A manual details refresh merges into the existing regions and inputs. Its
/// caller already validated generation/read-start and installed the baseline.
pub(super) fn apply_loaded_details(
    world: &mut World,
    owner: Entity,
    viewer: EndpointId,
    details: &ZoneMemberDetails,
    names: &HashMap<EndpointId, String>,
    i18n: &I18n,
    enabled: bool,
) -> bool {
    let roots = world
        .query::<(Entity, &DetailOutputs)>()
        .iter(world)
        .filter(|(_, state)| state.owner == owner)
        .map(|(entity, _)| entity)
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return false;
    }
    let snapshot = world
        .get::<ZoneDetailBaseline>(owner)
        .map(|baseline| baseline.snapshot.clone());
    let mut headings = world.query::<(&mut DetailName, &mut Text)>();
    for (mut state, mut text) in headings.iter_mut(world).filter(|(name, _)| name.owner == owner) {
        if state.value != details.info.name {
            state.value.clone_from(&details.info.name);
            text.0.clone_from(&details.info.name);
        }
        let subtitle = if state.host {
            i18n.t("connection-zone-local-host")
        } else {
            format!(
                "{} {}",
                i18n.t("connection-zone-host"),
                names
                    .get(&state.target.host_endpoint_id)
                    .cloned()
                    .unwrap_or_else(|| peer_display_name(None, &state.target.host_endpoint_id.to_string()))
            )
        };
        if state.subtitle != subtitle {
            state.subtitle = subtitle;
        }
    }
    for entity in roots {
        if let Some(mut state) = world.get_mut::<DetailOutputs>(entity) {
            let items = details.info.devices.clone();
            if state.items != items {
                state.items = items;
            }
            if let Some(snapshot) = &snapshot {
                let sync = ZoneSyncDetailView::new(&state.items, Some(&snapshot.sync));
                if state.cleanup != snapshot.cleanup {
                    state.cleanup.clone_from(&snapshot.cleanup);
                }
                if state.sync != sync {
                    state.sync = sync;
                }
                state.output_levels.clone_from(&snapshot.output_levels);
                state.remote_volume = output_volume_authority(snapshot, viewer);
            } else {
                state.output_levels.clone_from(&details.output_levels);
            }
            if state.provider_names != *names {
                state.provider_names = names.clone();
            }
            if state.enabled != enabled {
                state.enabled = enabled;
            }
        }
        refresh_outputs(world, entity, i18n);
    }
    let roots = world
        .query::<(Entity, &DetailMembers)>()
        .iter(world)
        .filter(|(_, state)| state.owner == owner)
        .map(|(entity, _)| entity)
        .collect::<Vec<_>>();
    for entity in roots {
        if let Some(mut state) = world.get_mut::<DetailMembers>(entity) {
            if state.members != details.members {
                state.members = details.members.clone();
            }
            if state.joins != details.joins {
                state.joins = details.joins.clone();
            }
            if state.devices != details.info.devices {
                state.devices = details.info.devices.clone();
            }
            if state.names != *names {
                state.names = names.clone();
            }
            if state.viewer != viewer {
                state.viewer = viewer;
            }
            if state.closed {
                state.closed = false;
            }
            if state.enabled != enabled {
                state.enabled = enabled;
            }
        }
        refresh_members(world, entity, i18n);
    }
    true
}

pub(super) fn refresh_client_names(world: &mut World, directory: &HashMap<EndpointId, (String, bool)>) {
    let i18n = world.resource::<I18n>().clone();
    let mut names = world.query::<&mut DetailName>();
    for mut name in names.iter_mut(world).filter(|name| !name.host) {
        let host = name.target.host_endpoint_id;
        let label = directory
            .get(&host)
            .map(|(label, _)| label.clone())
            .unwrap_or_else(|| peer_display_name(None, &host.to_string()));
        let subtitle = format!("{} {label}", i18n.t("connection-zone-host"));
        if name.subtitle != subtitle {
            name.subtitle = subtitle;
        }
    }
    let names = |viewer, current: &HashMap<EndpointId, String>| {
        let mut names = directory
            .iter()
            .map(|(endpoint, (name, _))| (*endpoint, name.clone()))
            .collect::<HashMap<_, _>>();
        if let Some(local) = current.get(&viewer) {
            names.insert(viewer, local.clone());
        }
        names
    };
    let outputs = world
        .query::<(Entity, &mut DetailOutputs)>()
        .iter_mut(world)
        .filter_map(|(entity, mut state)| {
            let updated = names(state.viewer, &state.provider_names);
            if updated == state.provider_names {
                return None;
            }
            state.provider_names = updated;
            Some(entity)
        })
        .collect::<Vec<_>>();
    for entity in outputs {
        refresh_outputs(world, entity, &i18n);
    }
    let members = world
        .query::<(Entity, &mut DetailMembers)>()
        .iter_mut(world)
        .filter_map(|(entity, mut state)| {
            let updated = names(state.viewer, &state.names);
            if updated == state.names {
                return None;
            }
            state.names = updated;
            Some(entity)
        })
        .collect::<Vec<_>>();
    for entity in members {
        refresh_members(world, entity, &i18n);
    }
}

pub(super) fn output_provider<'a>(target: &ZoneTarget, device_id: &'a str) -> (EndpointId, &'a str) {
    device_id
        .strip_prefix("remote:")
        .and_then(|remote| remote.split_once(':'))
        .and_then(|(provider, device)| Some((provider.parse::<EndpointId>().ok()?, device)))
        .unwrap_or((target.host_endpoint_id, device_id))
}

/// Resolve known output names by the full provider and device identity.
pub(super) fn output_live_name<'a>(
    target: &ZoneTarget,
    device_id: &str,
    directories: impl Iterator<Item = &'a ZoneOutputNames>,
) -> Option<String> {
    let (provider, device) = output_provider(target, device_id);
    directories
        .filter_map(|directory| {
            let key = if provider == directory.viewer {
                device.to_string()
            } else {
                format!("remote:{provider}:{device}")
            };
            directory
                .names
                .get(&key)
                .filter(|name| !name.trim().is_empty() && name.as_str() != device_id && name.as_str() != device)
                .cloned()
        })
        .next()
}

pub(super) fn default_output_name(target: &ZoneTarget, device_id: &str, i18n: &I18n) -> Option<String> {
    (output_provider(target, device_id).1 == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID)
        .then(|| i18n.t("connection-system-output"))
}

fn output_label_text<'a>(
    label: &OutputLabel,
    directories: impl Iterator<Item = &'a ZoneOutputNames>,
    cached: impl Iterator<Item = &'a ZoneOutputCachedNames>,
    fallbacks: impl Iterator<Item = &'a ZoneOutputFallbackNames>,
    i18n: &I18n,
) -> String {
    let name = output_live_name(&label.target, &label.device, directories)
        .or_else(|| label.cached_name.clone())
        .or_else(|| {
            cached
                .filter(|cached| cached.target == label.target)
                .find_map(|cached| {
                    cached
                        .names
                        .get(&label.device)
                        .filter(|name| !name.trim().is_empty() && name.as_str() != label.device)
                        .cloned()
                })
        })
        .or_else(|| default_output_name(&label.target, &label.device, i18n))
        .or_else(|| {
            fallbacks
                .filter(|fallback| fallback.target == label.target)
                .find_map(|fallback| fallback.names.get(&label.device).cloned())
                .map(|name| {
                    if label.provider_name.is_some() {
                        i18n.t("zone-clients-output")
                    } else {
                        name
                    }
                })
        })
        .unwrap_or_else(|| i18n.t("settings-audio-output-unavailable"));
    let name = label
        .provider_name
        .as_deref()
        .and_then(|provider| name.strip_prefix(provider).and_then(|tail| tail.strip_prefix(':')))
        .filter(|tail| !tail.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or(name);
    match (&label.prefix, &label.suffix) {
        (Some(prefix), _) => format!("{prefix}: {name}"),
        (_, Some(suffix)) => format!("{name}: {suffix}"),
        _ => name,
    }
}

fn refresh_output_labels(
    changed_directories: Query<(), Changed<ZoneOutputNames>>,
    changed_cached: Query<(), Changed<ZoneOutputCachedNames>>,
    changed_fallbacks: Query<(), Changed<ZoneOutputFallbackNames>>,
    changed_labels: Query<(), Changed<OutputLabel>>,
    directories: Query<&ZoneOutputNames>,
    cached: Query<&ZoneOutputCachedNames>,
    fallbacks: Query<&ZoneOutputFallbackNames>,
    mut labels: Query<(&OutputLabel, &mut Text)>,
    i18n: Res<I18n>,
) {
    if changed_directories.is_empty()
        && changed_cached.is_empty()
        && changed_fallbacks.is_empty()
        && changed_labels.is_empty()
    {
        return;
    }
    for (label, mut text) in &mut labels {
        let value = output_label_text(label, directories.iter(), cached.iter(), fallbacks.iter(), &i18n);
        if text.0 != value {
            text.0 = value;
        }
    }
}

fn initialize_output_label(
    ev: On<Add<OutputLabel>>,
    labels: Query<&OutputLabel>,
    directories: Query<&ZoneOutputNames>,
    cached: Query<&ZoneOutputCachedNames>,
    fallbacks: Query<&ZoneOutputFallbackNames>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(label) = labels.get(ev.entity) else { return };
    let text = output_label_text(label, directories.iter(), cached.iter(), fallbacks.iter(), &i18n);
    commands.entity(ev.entity).insert(Text::new(text));
}

pub(super) fn register(app: &mut App) {
    app.add_systems(
        Update,
        (
            sync_detail_title,
            sync_detail_controls,
            refresh_output_labels,
            initialize_detail_counts,
            sync_detail_counts,
        ),
    );
    app.add_observer(remember_expansion).add_observer(restore_expansion);
    app.add_observer(initialize_output_sync).add_observer(on_local_sync);
    app.add_observer(on_shared_state).add_observer(initialize_output_label);
}

fn initialize_detail_counts(
    mut commands: Commands,
    bars: Query<(&DetailCountBar, &Children), Added<DetailCountBar>>,
    buttons: Query<&super::super::section_tabs::NativeSectionTab>,
    outputs: Query<&DetailOutputs>,
    members: Query<&DetailMembers>,
) {
    for (bar, children) in &bars {
        let counts = [
            outputs
                .iter()
                .find(|state| state.owner == bar.owner)
                .map_or(0, |state| state.items.len()),
            members
                .iter()
                .find(|state| state.owner == bar.owner)
                .map_or(0, DetailMembers::displayed_count),
        ];
        for entity in children.iter() {
            let Ok(button) = buttons.get(entity) else { continue };
            let Some(count) = counts.get(button.0) else {
                continue;
            };
            let index = button.0;
            let owner = bar.owner;
            let show_dot = index == 1 && bar.pending_join;
            let count = count.to_string();
            commands.entity(entity).with_children(move |children| {
                let (node, font) = (
                    Node {
                        padding: UiRect::horizontal(Val::Px(5.0)),
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(11.0),
                        ..default()
                    },
                );
                children.spawn((
                    bevy::picking::Pickable::IGNORE,
                    DetailCountBadge { owner, index },
                    Text::new(count),
                    Node {
                        display: if counts[index] <= 1 {
                            Display::None
                        } else {
                            Display::Flex
                        },
                        border_radius: BorderRadius::all(px(5)),
                        ..node
                    },
                    font,
                    ClassList::new("zone-detail-count"),
                ));
                if index == 1 {
                    children.spawn((
                        bevy::picking::Pickable::IGNORE,
                        DetailJoinDot(owner),
                        Node {
                            display: if show_dot { Display::Flex } else { Display::None },
                            ..Node {
                                width: Val::Px(4.0),
                                height: Val::Px(4.0),
                                border_radius: BorderRadius::all(Val::Px(9999.0)),
                                ..default()
                            }
                        },
                        ClassList::new("zone-detail-join-dot"),
                    ));
                }
            });
        }
    }
}

fn sync_detail_counts(
    outputs: Query<&DetailOutputs, Changed<DetailOutputs>>,
    members: Query<&DetailMembers, Changed<DetailMembers>>,
    mut badges: Query<(&DetailCountBadge, &mut Text, &mut Node), Without<DetailJoinDot>>,
    mut dots: Query<(&DetailJoinDot, &mut Node), Without<DetailCountBadge>>,
) {
    for (badge, mut text, mut node) in &mut badges {
        let count = match badge.index {
            0 => outputs
                .iter()
                .find(|state| state.owner == badge.owner)
                .map(|state| state.items.len()),
            1 => members
                .iter()
                .find(|state| state.owner == badge.owner)
                .map(DetailMembers::displayed_count),
            _ => None,
        };
        if let Some(count) = count {
            let display = if count <= 1 { Display::None } else { Display::Flex };
            if node.display != display {
                node.display = display;
            }
            let next = count.to_string();
            if text.0 != next {
                text.0 = next;
            }
        }
    }
    for (dot, mut node) in &mut dots {
        if let Some(state) = members.iter().find(|state| state.owner == dot.0) {
            let display = if !state.closed && state.joins.iter().any(ZoneJoinRequest::is_pending) {
                Display::Flex
            } else {
                Display::None
            };
            if node.display != display {
                node.display = display;
            }
        }
    }
}

fn initialize_output_sync(
    event: On<Add<DetailOutputs>>,
    cache: Option<Res<PlayerStateCache>>,
    mut outputs: Query<&mut DetailOutputs>,
    baselines: Query<&ZoneDetailBaseline>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(mut state) = outputs.get_mut(event.entity) else {
        return;
    };
    let snapshot = cache.as_deref().and_then(|cache| {
        let baseline = baselines.get(state.owner).ok();
        cache
            .observed_snapshot_after(&state.target, baseline.map(|baseline| baseline.publication))
            .or_else(|| baseline.map(|baseline| baseline.snapshot.as_ref()))
            .map(|snapshot| &snapshot.sync)
            .or_else(|| {
                state
                    .host
                    .then(|| cache.zone_sync_snapshot(&state.target.zone_id))
                    .flatten()
            })
    });
    let configured = &state.items;
    let sync = ZoneSyncDetailView::new(configured, snapshot);
    if state.sync != sync {
        state.sync = sync;
    }
    // This observer creates the initial rows once. A Children::spawn effect in
    // the same bundle runs after this Add observer's deferred commands and
    // would append another copy of the original rows.
    let entity = event.entity;
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| refresh_outputs(world, entity, &i18n));
}

fn on_local_sync(
    event: On<crate::ui::ui_event::ZoneSyncChanged>,
    outputs: Query<(Entity, &DetailOutputs)>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let entities: Vec<_> = outputs
        .iter()
        .filter(|(_, state)| state.host && state.target.zone_id == event.snapshot.zone_id)
        .map(|(entity, _)| entity)
        .collect();
    if entities.is_empty() {
        return;
    }
    let zone_id = event.snapshot.zone_id.clone();
    let i18n = i18n.clone();
    // Consume the accepted cache after the cache observer has validated the
    // publication; a late raw ZoneSyncChanged must not regress the detail.
    commands.queue(move |world: &mut World| {
        let Some(snapshot) = world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.zone_sync_snapshot(&zone_id))
            .cloned()
        else {
            return;
        };
        for entity in entities {
            let Some(mut state) = world.get_mut::<DetailOutputs>(entity) else {
                continue;
            };
            let configured = &state.items;
            let sync = ZoneSyncDetailView::new(configured, Some(&snapshot));
            if state.sync == sync {
                continue;
            }
            state.sync = sync;
            drop(state);
            refresh_outputs(world, entity, &i18n);
        }
    });
}

fn sync_detail_title(
    names: Query<&DetailName, Changed<DetailName>>,
    parents: Query<&ChildOf>,
    containers: Query<(), With<ui_widget::DialogContainer>>,
    mut texts: Query<(Entity, &mut Text, &dialog_surface::HeadingPart)>,
) {
    for name in &names {
        let Some(container) = parents
            .iter_ancestors(name.owner)
            .find(|entity| containers.contains(*entity))
        else {
            continue;
        };
        // The title and subtitle have separate bindings; output/member refreshes
        // must never replace the provider subtitle with the zone name.
        for (entity, text, part) in &mut texts {
            if parents.iter_ancestors(entity).find(|id| containers.contains(*id)) != Some(container) {
                continue;
            }
            part.update(text, &name.value, &name.subtitle);
        }
    }
}

fn on_shared_state(
    ev: On<ZoneSharedStateChanged>,
    cache: Option<Res<PlayerStateCache>>,
    i18n: Res<I18n>,
    bodies: Query<(Entity, &ZoneClientDialogBody)>,
    texts: Query<&Text>,
    nodes: Query<&Node>,
    cached_names: Query<&ZoneOutputCachedNames>,
    baselines: Query<&ZoneDetailBaseline>,
    mut names: Query<(Entity, &mut DetailName)>,
    mut outputs: Query<(Entity, &mut DetailOutputs)>,
    mut members: Query<(Entity, &mut DetailMembers)>,
    mut commands: Commands,
) {
    let Some(cache) = cache else { return };
    let closed = cache.shared_observation_closed(&ev.target);
    let failed = closed || cache.shared_observation_error(&ev.target).is_some();
    let new_snapshot_for = |owner| {
        let previous = baselines.get(owner).ok().map(|baseline| baseline.publication);
        let snapshot = cache.observed_snapshot_after(&ev.target, previous)?;
        (previous != Some(cache.view_publication(snapshot))).then_some(snapshot)
    };
    let runtime_snapshot_for = |owner| {
        if closed {
            return None;
        }
        new_snapshot_for(owner).or_else(|| baselines.get(owner).ok().map(|baseline| baseline.snapshot.as_ref()))
    };
    let local_target = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|authority| authority.local_endpoint_id)
        == Some(ev.target.host_endpoint_id);
    let available = cache.shared_target_available(&ev.target)
        || (local_target && cache.zone_roster.contains_key(&ev.target.zone_id));
    for (owner, body) in &bodies {
        if body.details_target() != Some(&ev.target) {
            continue;
        }
        if let Some(snapshot) = new_snapshot_for(owner) {
            commands.entity(owner).insert(ZoneDetailBaseline {
                publication: cache.view_publication(snapshot),
                snapshot: std::sync::Arc::new(snapshot.clone()),
            });
            let updated = ZoneOutputCachedNames {
                target: ev.target.clone(),
                names: snapshot.output_device_names.clone(),
            };
            if !cached_names.get(owner).is_ok_and(|current| *current == updated) {
                commands.entity(owner).insert(updated);
            }
        } else if closed {
            commands
                .entity(owner)
                .remove::<(ZoneDetailBaseline, ZoneOutputCachedNames, ZoneOutputFallbackNames)>();
        }
        let mut has_content = names.iter().any(|(_, name)| name.owner == owner);
        if !has_content
            && let Some(snapshot) = runtime_snapshot_for(owner)
            && let Some(viewer) = cache
                .control_authority_snapshot
                .as_ref()
                .and_then(|authority| authority.local_endpoint_id)
        {
            // The one-shot details read can fail before the continuous stream
            // recovers. Build its existing live regions directly from that
            // validated baseline; approvals still use the ordinary details read.
            let content = DetailContent {
                target: snapshot.target.clone(),
                name: snapshot.name.clone(),
                devices: snapshot.devices.clone(),
                output_levels: snapshot.output_levels.clone(),
                remote_volume: output_volume_authority(snapshot, viewer),
                members: snapshot.members.clone(),
                joins: Vec::new(),
                cleanup: snapshot.cleanup.clone(),
                enabled: available,
            };
            let i18n = i18n.clone();
            commands
                .entity(owner)
                .despawn_children()
                .insert(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
                    build_content(rows, owner, viewer, content, &HashMap::new(), &i18n, 0);
                })));
            has_content = true;
        }
        // Waiting for the first observation supplies neither content nor a failure.
        if (available && !has_content) || (!available && !failed) {
            continue;
        }
        let label = if available {
            String::new()
        } else {
            i18n.t("zone-clients-unavailable")
        };
        let display = if label.is_empty() { Display::None } else { Display::Flex };
        if let Ok(node) = nodes.get(body.status) {
            if node.display != display {
                let mut node = node.clone();
                node.display = display;
                commands.entity(body.status).insert(node);
            }
        }
        if texts.get(body.status).is_ok_and(|text| text.0 != label) {
            commands.entity(body.status).insert(Text::new(label));
        }
    }
    for (entity, mut name) in &mut names {
        if name.target != ev.target || bodies.get(name.owner).is_err() {
            continue;
        }
        if let Some(snapshot) = new_snapshot_for(name.owner)
            && name.value != snapshot.name
        {
            name.value = snapshot.name.clone();
            commands.entity(entity).insert(Text::new(name.value.clone()));
        }
    }
    for (entity, mut state) in &mut outputs {
        if state.target != ev.target || bodies.get(state.owner).is_err() {
            continue;
        }
        let snapshot = runtime_snapshot_for(state.owner);
        let (items, cleanup) = if closed {
            (Vec::new(), Vec::new())
        } else {
            let items = new_snapshot_for(state.owner)
                .map(|snapshot| snapshot.devices.clone())
                .unwrap_or_else(|| state.items.clone());
            let cleanup = snapshot
                .map(|snapshot| snapshot.cleanup.clone())
                .unwrap_or_else(|| state.cleanup.clone());
            (items, cleanup)
        };
        let sync = if let Some(snapshot) = snapshot {
            ZoneSyncDetailView::new(&items, Some(&snapshot.sync))
        } else if closed {
            ZoneSyncDetailView::default()
        } else if state.host {
            ZoneSyncDetailView::new(&items, cache.zone_sync_snapshot(&ev.target.zone_id))
        } else {
            state.sync.clone()
        };
        let enabled = available || (state.host && state.enabled && !failed);
        let (levels, remote_volume) = if closed {
            (HashMap::new(), None)
        } else if let Some(snapshot) = new_snapshot_for(state.owner) {
            (
                snapshot.output_levels.clone(),
                output_volume_authority(snapshot, state.viewer),
            )
        } else {
            (state.output_levels.clone(), state.remote_volume)
        };
        let receiver_changed = !state.host
            && new_snapshot_for(state.owner).is_some_and(|next| {
                let allowed = |s: &ZoneSharedSnapshot| s.caller_capabilities.allows(Permissions::ZONE_OVERLAY);
                let before = baselines.get(state.owner).is_ok_and(|old| allowed(&old.snapshot));
                before != allowed(next)
            });
        if !receiver_changed
            && state.items == items
            && state.cleanup == cleanup
            && state.enabled == enabled
            && state.sync == sync
            && state.output_levels == levels
            && state.remote_volume == remote_volume
        {
            continue;
        }
        state.items = items;
        state.output_levels = levels;
        state.remote_volume = remote_volume;
        state.cleanup = cleanup;
        state.sync = sync;
        state.enabled = enabled;
        let i18n = i18n.clone();
        commands.queue(move |world: &mut World| refresh_outputs(world, entity, &i18n));
    }
    for (entity, mut state) in &mut members {
        if state.target != ev.target || bodies.get(state.owner).is_err() {
            continue;
        }
        let (next, devices) = if let Some(snapshot) = new_snapshot_for(state.owner) {
            (snapshot.members.clone(), snapshot.devices.clone())
        } else if closed {
            (Vec::new(), Vec::new())
        } else {
            (state.members.clone(), state.devices.clone())
        };
        let host = state.viewer == state.target.host_endpoint_id;
        let enabled = available || (host && state.enabled && !failed);
        if state.members == next && state.enabled == enabled && state.devices == devices && state.closed == closed {
            continue;
        }
        state.devices = devices;
        let owner = state.owner;
        let surviving = next.clone();
        commands.queue(move |world: &mut World| prune_expansion(world, owner, &surviving));
        state.members = next;
        state.enabled = enabled;
        state.closed = closed;
        let i18n = i18n.clone();
        commands.queue(move |world: &mut World| refresh_members(world, entity, &i18n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::{
        emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        player_state::{PlaybackState, PlayerState, ZoneInfo, ZoneSyncSnapshot},
    };

    #[derive(Resource, Default)]
    struct PickerTargets(Vec<ZoneTarget>);

    #[test]
    fn zone_detail_transport_only_for_full_version_custom_zones() {
        use lianyin_share::structs::player_state::DEFAULT_ZONE_ID;

        let i18n = crate::i18n::build_i18n("en");
        let label = i18n.t("settings-audio-zone-transport");
        for (zone_id, local_preview, selectable) in [
            (DEFAULT_ZONE_ID, false, false),
            ("room", false, true),
            ("room", true, false),
        ] {
            let mut app = App::new();
            app.insert_resource(crate::FrontendStartupOptions {
                local_preview,
                ..default()
            });
            app.add_plugins((
                TaskPoolPlugin::default(),
                bevy::asset::AssetPlugin::default(),
                bevy::scene::ScenePlugin,
            ));
            let world = app.world_mut();
            let owner = world.spawn_empty().id();
            let settings = world.spawn_empty().id();
            let target = crate::zone_test_support::target(zone_id);
            let outputs = world
                .spawn(DetailOutputs {
                    owner,
                    settings,
                    viewer: target.host_endpoint_id,
                    target,
                    provider_names: Default::default(),
                    host: true,
                    items: Vec::new(),
                    output_levels: HashMap::new(),
                    remote_volume: None,
                    cleanup: Vec::new(),
                    sync: ZoneSyncDetailView::new(&[], None),
                    enabled: true,
                })
                .id();
            refresh_outputs(world, outputs, &i18n);
            assert_eq!(
                world.query::<&Text>().iter(world).any(|text| text.0 == label),
                selectable
            );
        }
    }

    #[test]
    fn selecting_zone_keeps_focus_in_the_open_detail_dialog() {
        use bevy::input_focus::{FocusCause, InputFocus};
        use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

        let target = crate::zone_test_support::target("room");
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<PlayerStateCache>()
            .init_resource::<ZoneClientUiState>()
            .init_resource::<InputFocus>()
            .add_systems(Update, sync_detail_controls);
        let world = app.world_mut();
        let dialog = world.spawn(Node::default()).id();
        let footer = world.spawn((Node::default(), ChildOf(dialog))).id();
        let select = world.spawn((Node::default(), ChildOf(footer))).id();
        let menu = world.spawn((Node::default(), ChildOf(dialog))).id();
        let local_menu = world.spawn((Node::default(), ChildOf(dialog))).id();
        world.entity_mut(dialog).insert(DetailControls {
            target: target.clone(),
            initial_name: "Room".into(),
            dialog,
            footer,
            select,
            menu,
            local_menu,
        });
        assert!(
            world
                .resource_mut::<PlayerStateCache>()
                .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(target.host_endpoint_id),
                    control_authority_revision: 1,
                    authority: ZoneControlAuthorityState::Frozen { last_target: None },
                    ..default()
                },)
        );
        app.update();
        assert_eq!(app.world().get::<Node>(footer).unwrap().display, Display::Flex);
        let world = app.world_mut();
        world.resource_mut::<InputFocus>().set(select, FocusCause::Navigated);
        assert!(
            world
                .resource_mut::<PlayerStateCache>()
                .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(target.host_endpoint_id),
                    control_authority_revision: 2,
                    authority: ZoneControlAuthorityState::Active { target },
                    ..default()
                },)
        );
        app.update();
        assert_eq!(app.world().get::<Node>(footer).unwrap().display, Display::None);
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(dialog));
    }

    // T2: production controls/fonts and the actual scrolling detail dialog.
    // The isolated member subtree missed the constrained dialog's intrinsic sizing.
    #[test]
    fn zone_member_permissions_keep_remove_action_inside_narrow_panel() {
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_native_widgets();
        let i18n = crate::i18n::build_i18n("zh-CN");
        let target = crate::zone_test_support::target("room");
        let viewer = target.host_endpoint_id;
        let member = ZoneClientMembership {
            endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(7),
            capabilities: ZoneCapabilities::ALL,
        };
        let camera = app
            .world_mut()
            .query_filtered::<Entity, With<Camera2d>>()
            .single(app.world())
            .unwrap();
        let root = app
            .world_mut()
            .spawn((
                Node {
                    width: px(360),
                    height: px(640),
                    flex_direction: FlexDirection::Column,
                    overflow: Overflow::clip(),
                    ..default()
                },
                UiTargetCamera(camera),
            ))
            .id();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(i18n.clone());
        app.insert_resource(ResSvgIcons { icons });
        let shell = super::super::dialog_surface::spawn(
            app.world_mut(),
            super::super::dialog_surface::Context {
                host: root,
                opener: root,
            },
            "Room".into(),
            "Zone".into(),
            "zone-permission-layout",
        )
        .unwrap();
        app.world_mut().entity_mut(shell.body).with_children(|rows| {
            build_content(
                rows,
                shell.body,
                viewer,
                DetailContent {
                    target,
                    name: "Room".into(),
                    devices: vec![],
                    output_levels: HashMap::new(),
                    remote_volume: None,
                    members: vec![member],
                    joins: vec![],
                    cleanup: vec![],
                    enabled: true,
                },
                &HashMap::new(),
                &i18n,
                1,
            );
        });
        app.finish();
        app.cleanup();
        let stylesheet = crate::ui::view::player::stylesheet(app.world_mut());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !app
            .world()
            .resource::<AssetServer>()
            .is_loaded_with_dependencies(stylesheet.id())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the actual dialog stylesheet must load"
            );
            app.update();
            std::thread::yield_now();
        }
        for _ in 0..8 {
            app.update();
        }
        let header = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::CollapsibleHeader>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(bevy::ui_widgets::Activate { entity: header });
        for _ in 0..8 {
            app.update();
        }
        let world = app.world_mut();
        let panel = world
            .query_filtered::<Entity, With<MemberPermissionSurface>>()
            .single(world)
            .unwrap();
        let remove_label = world
            .query::<(Entity, &Text)>()
            .iter(world)
            .find(|(_, text)| text.0 == i18n.t("zone-clients-remove"))
            .unwrap()
            .0;
        let remove = world.get::<ChildOf>(remove_label).unwrap().parent();
        let bounds = |entity| {
            let size = world.get::<ComputedNode>(entity).unwrap().size();
            let transform = world.get::<UiGlobalTransform>(entity).unwrap().affine();
            (
                transform.transform_point2(-size / 2.),
                transform.transform_point2(size / 2.),
            )
        };
        let (panel_min, panel_max) = bounds(panel);
        let (button_min, button_max) = bounds(remove);
        let (label_min, label_max) = bounds(remove_label);
        assert!(
            label_max.y > label_min.y && label_max.x > label_min.x,
            "the remove label must have real text layout"
        );
        assert!(button_max.y > button_min.y, "the remove action must be laid out");
        assert!(
            button_min.x >= panel_min.x
                && button_max.x <= panel_max.x
                && button_min.y >= panel_min.y
                && button_max.y + 8. <= panel_max.y,
            "remove action {button_min:?}..{button_max:?} must remain inside panel {panel_min:?}..{panel_max:?}"
        );
        assert!(
            label_min.x >= button_min.x
                && label_max.x <= button_max.x
                && label_min.y >= button_min.y
                && label_max.y <= button_max.y,
            "remove label {label_min:?}..{label_max:?} must remain inside button {button_min:?}..{button_max:?}"
        );
    }

    fn publish(world: &mut World, generation: u64, target: &ZoneTarget, update: ZoneSharedObservationUpdate) {
        // These T1 detail tests begin at accepted cache facts. Runtime delivery
        // and atomic installation are covered by playback_ingress's T2 tests.
        let applied = world
            .resource_mut::<PlayerStateCache>()
            .apply_shared_observation(&ZoneSharedObservationMsg {
                target: target.clone(),
                generation,
                update,
            });
        if applied {
            world.trigger(ZoneSharedStateChanged { target: target.clone() });
        }
        world.flush();
    }

    // T1: real cache ingress and detail observer in a World; no renderer, network,
    // database or playback runtime. A position tick must retain editable nodes.
    #[test]
    fn zone_shared_control_details_keep_nodes_and_show_actual_output_cleanup() {
        use crate::ui::widget::zone_volume::OutputVolumeSlider;
        use bevy::ui_widgets::SliderValue;

        let target = crate::zone_test_support::target("room");
        let viewer = target.host_endpoint_id;
        let member = ZoneClientMembership {
            endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(7),
            capabilities: ZoneCapabilities::ALL,
        };
        let mut snapshot = ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: target.clone(),
            host_runtime_epoch: Uuid::from_u128(9),
            output_levels: HashMap::from([("speaker".into(), 65)]),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 0,
            playback_intent: PlaybackState::Paused,
            name: "Room".into(),
            player: PlayerState::default(),
            sync: ZoneSyncSnapshot::default(),
            devices: vec!["speaker".into()],
            members: vec![member.clone()],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            queues: Vec::new(),
            cleanup: Vec::new(),
        };
        let i18n = crate::i18n::build_i18n("en");
        let transport_label = i18n.t("settings-audio-zone-transport");
        let background_label = i18n.t("settings-audio-mixing-background");
        // App only initializes AssetServer/ScenePatch; this T1 drives the
        // same World boundary directly, without schedules or external IO.
        let mut app = App::new();
        app.add_plugins((
            TaskPoolPlugin::default(),
            bevy::asset::AssetPlugin::default(),
            bevy::scene::ScenePlugin,
        ));
        let mut world = app.world_mut();
        world.insert_resource(i18n.clone());
        world.init_resource::<PlayerStateCache>();
        world.init_resource::<PickerTargets>();
        #[derive(Resource, Default)]
        struct Presets(Vec<ZoneCapabilities>);
        world.init_resource::<Presets>();
        world.add_observer(|event: On<MemberAction>, mut presets: ResMut<Presets>| {
            if let MemberCommand::Preset { capabilities, .. } = &event.command {
                presets.0.push(*capabilities);
            }
        });
        world.add_observer(
            |event: On<crate::ui::view::settings::OpenZoneOutputPicker>, mut targets: ResMut<PickerTargets>| {
                targets.0.push(event.0.clone());
            },
        );
        world.add_observer(on_shared_state);
        world.add_observer(initialize_output_sync);
        world.add_observer(initialize_output_label);
        world.spawn(ZoneOutputNames {
            viewer,
            names: HashMap::from([("speaker".into(), "Desk speaker".into())]),
        });
        world.add_observer(remember_expansion);
        world.add_observer(restore_expansion);
        {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            assert!(cache.begin_shared_observation(&target, 1));
            assert!(cache.apply_shared_snapshot(1, &snapshot));
        }
        let status = world.spawn(Text::new("")).id();
        let owner = world
            .spawn(ZoneClientDialogBody {
                view: DialogView::Details(target.clone()),
                generation: Uuid::from_u128(10),
                status,
            })
            .id();
        let details = ZoneMemberDetails {
            target: target.clone(),
            revision: 1,
            info: ZoneInfo {
                id: target.zone_id.clone(),
                name: "Room".into(),
                playback_state: PlaybackState::Paused,
                current_track: None,
                volume: 1.0,
                devices: vec!["speaker".into()],
                output_device_names: Default::default(),
                sort_order: 0,
            },
            members: vec![member],
            output_levels: HashMap::from([("speaker".into(), 65)]),
            output_device_names: HashMap::new(),
            joins: vec![ZoneJoinRequest {
                invitation: false,
                initial_capabilities: Default::default(),
                request_id: Uuid::from_u128(11),
                target: target.clone(),
                zone_name: "Room".into(),
                client_endpoint_id: viewer,
                host_consented: false,
                client_consented: true,
                status: ZoneJoinStatus::AwaitingConsent,
                output: None,
                output_result: None,
            }],
        };
        world
            .entity_mut(owner)
            .insert(Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
                build(rows, owner, viewer, details, &HashMap::new(), &i18n);
            })));
        publish(&mut world, 1, &target, ZoneSharedObservationUpdate::Started);
        publish(
            &mut world,
            1,
            &target,
            ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot.clone())),
        );
        assert!(
            world
                .query::<&Text>()
                .iter(&world)
                .any(|text| text.0 == "Allowed actions")
        );
        // “View only” is also a membership summary. Activate the editor's actual button.
        use crate::ui::widget::zone_members::dialog_surface::NativeMemberAction;
        let button = world
            .query::<(Entity, &NativeMemberAction)>()
            .iter(&world)
            .find_map(|(id, binding)| matches!(binding.command, MemberCommand::Preset { .. }).then_some(id))
            .unwrap();
        let has_label = |world: &World, label: &str| {
            world
                .get::<Children>(button)
                .unwrap()
                .iter()
                .any(|child| world.get::<Text>(child).is_some_and(|text| text.0 == label))
        };
        assert!(has_label(&world, "View only"));
        world.trigger(TapActivate { entity: button });
        world.flush();
        assert_eq!(world.resource::<Presets>().0, vec![ZoneCapabilities::default()]);
        let member_root = world
            .query_filtered::<Entity, With<DetailMembers>>()
            .single(&world)
            .unwrap();
        let name_entity = world
            .query_filtered::<Entity, With<DetailName>>()
            .single(&world)
            .unwrap();
        let outputs_root = world
            .query_filtered::<Entity, With<DetailOutputs>>()
            .single(&world)
            .unwrap();
        let settings_root = world.get::<DetailOutputs>(outputs_root).unwrap().settings;
        let settings_panel = world
            .get::<super::super::super::section_tabs::SectionTabPanel>(settings_root)
            .unwrap();
        assert_eq!((settings_panel.owner, settings_panel.index), (owner, 2));
        for label in [&transport_label, &background_label] {
            let (entity, _) = world
                .query::<(Entity, &Text)>()
                .iter(&world)
                .find(|(_, text)| text.0.as_str() == label.as_str())
                .unwrap_or_else(|| panic!("missing setting {label}"));
            assert!(
                std::iter::successors(Some(entity), |entity| world
                    .get::<ChildOf>(*entity)
                    .map(ChildOf::parent))
                .any(|ancestor| ancestor == settings_root),
                "{label} belongs to the settings tab"
            );
        }
        world.run_system_once(initialize_detail_counts).unwrap();
        let counts = world
            .query::<(&DetailCountBadge, &Text)>()
            .iter(&world)
            .map(|(badge, text)| (badge.index, text.0.clone()))
            .collect::<HashMap<_, _>>();
        assert_eq!(counts.get(&0).map(String::as_str), Some("1"));
        assert_eq!(counts.get(&1).map(String::as_str), Some("2"));
        assert_eq!(
            world
                .query_filtered::<&Node, With<DetailJoinDot>>()
                .single(&world)
                .unwrap()
                .display,
            Display::Flex
        );
        let approval = world
            .query::<(Entity, &Text)>()
            .iter(&world)
            .find_map(|(entity, text)| (text.0 == "Approve join").then_some(entity))
            .unwrap();
        let mut parent = approval;
        while let Some(child_of) = world.get::<ChildOf>(parent) {
            parent = child_of.parent();
            if parent == member_root {
                break;
            }
        }
        assert_eq!(parent, member_root, "join approval belongs to the client tab");
        let add_label = world
            .query::<(Entity, &Text)>()
            .iter(&world)
            .find_map(|(entity, text)| (text.0 == "Add output").then_some(entity))
            .unwrap();
        let add_button = world.get::<ChildOf>(add_label).unwrap().parent();
        for child in world.get::<Children>(add_button).unwrap().iter() {
            assert_eq!(
                world.get::<bevy::picking::Pickable>(child),
                Some(&bevy::picking::Pickable::IGNORE)
            );
        }
        world.trigger(TapActivate { entity: add_button });
        world.flush();
        assert_eq!(world.resource::<PickerTargets>().0, vec![target.clone()]);
        assert!(
            world
                .query::<&Text>()
                .iter(&world)
                .any(|text| text.0 == transport_label)
        );
        let original_rows: Vec<_> = world.get::<Children>(member_root).unwrap().iter().collect();
        let mut descendants = vec![outputs_root];
        let mut output_labels = 0;
        while let Some(entity) = descendants.pop() {
            output_labels += usize::from(world.get::<OutputLabel>(entity).is_some());
            if let Some(children) = world.get::<Children>(entity) {
                descendants.extend(children.iter());
            }
        }
        assert_eq!(
            output_labels, 1,
            "a cached sync baseline must not duplicate the initial output row"
        );
        let output_slider = world
            .query_filtered::<Entity, With<OutputVolumeSlider>>()
            .single(&world)
            .unwrap();
        assert_eq!(world.get::<SliderValue>(output_slider).unwrap().0, 65.0);
        snapshot.snapshot_revision = 2;
        snapshot.player.volume = Some(0.3);
        snapshot.output_levels.insert("speaker".into(), 40);
        publish(
            &mut world,
            1,
            &target,
            ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot.clone())),
        );
        assert_eq!(world.get::<SliderValue>(output_slider).unwrap().0, 40.0);
        assert_eq!(
            world.get::<Children>(member_root).unwrap().iter().collect::<Vec<_>>(),
            original_rows
        );

        let permission_panel = world
            .query_filtered::<Entity, With<MemberPermissionPanel>>()
            .single(&world)
            .unwrap();
        world.trigger(ui_widget::CollapsibleChanged {
            entity: permission_panel,
            expanded: true,
        });
        world.flush();
        let original_preset = button;
        snapshot.members[0].capabilities = ZoneCapabilities::default();
        snapshot.snapshot_revision = 3;
        snapshot.name = "Renamed room".into();
        snapshot.devices.clear();
        snapshot.cleanup.push(ZoneOutputCleanup {
            device_id: "speaker".into(),
            state: ZoneOutputCleanupState::InProgress,
        });
        publish(
            &mut world,
            1,
            &target,
            ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot.clone())),
        );
        assert!(
            world.get_entity(permission_panel).is_ok(),
            "a capabilities delta must retain the actual permission editor"
        );
        assert!(
            world.get_entity(original_preset).is_ok(),
            "a capabilities delta must retain the actual preset input owner"
        );
        world.run_system_once(sync_detail_counts).unwrap();
        let output_count = world
            .query::<(&DetailCountBadge, &Text)>()
            .iter(&world)
            .find_map(|(badge, text)| (badge.index == 0).then_some(text.0.clone()))
            .unwrap();
        assert_eq!(output_count, "0");
        assert!(
            world
                .query_filtered::<&ui_widget::CollapsiblePanel, With<MemberPermissionPanel>>()
                .single(&world)
                .unwrap()
                .expanded,
            "permission updates preserve the open editor"
        );
        assert!(has_label(&world, "Allow all"));
        world.trigger(TapActivate { entity: button });
        world.flush();
        assert_eq!(
            world.resource::<Presets>().0,
            vec![ZoneCapabilities::default(), ZoneCapabilities::ALL]
        );
        assert_eq!(world.get::<Text>(name_entity).unwrap().0, "Renamed room");
        assert!(
            world
                .query::<&Text>()
                .iter(&world)
                .any(|text| text.0 == "Desk speaker: Stopping this output")
        );

        publish(
            &mut world,
            1,
            &target,
            ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::HostUnavailable),
        );
        assert_eq!(world.get::<Text>(name_entity).unwrap().0, "Renamed room");
        assert!(
            world
                .query::<&Text>()
                .iter(&world)
                .any(|text| text.0 == "Desk speaker: Stopping this output")
        );
        publish(&mut world, 2, &target, ZoneSharedObservationUpdate::Started);
        snapshot.snapshot_revision = 4;
        snapshot.cleanup[0].state = ZoneOutputCleanupState::Unconfirmed;
        publish(
            &mut world,
            2,
            &target,
            ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot.clone())),
        );
        assert!(
            world
                .query::<&Text>()
                .iter(&world)
                .any(|text| text.0 == "Desk speaker: Output stop is not yet confirmed")
        );
        assert_eq!(world.get::<Text>(status).unwrap().0, "");
        // A completed member read can be ahead of the currently adopted playback observation.
        let fresh = ZoneMemberDetails {
            target: target.clone(),
            revision: 2,
            info: ZoneInfo {
                id: target.zone_id.clone(),
                name: "Fresh details".into(),
                playback_state: PlaybackState::Paused,
                current_track: None,
                volume: 1.0,
                devices: vec!["new-speaker".into()],
                output_device_names: Default::default(),
                sort_order: 0,
            },
            members: snapshot.members.clone(),
            output_levels: Default::default(),
            output_device_names: HashMap::new(),
            joins: world.get::<DetailMembers>(member_root).unwrap().joins.clone(),
        };
        let i18n = world.resource::<I18n>().clone();
        assert!(apply_loaded_details(
            &mut world,
            owner,
            viewer,
            &fresh,
            &HashMap::new(),
            &i18n,
            true
        ));
        world.trigger(ZoneSharedStateChanged { target: target.clone() });
        world.flush();
        assert_eq!(world.get::<Text>(name_entity).unwrap().0, "Fresh details");
        assert_eq!(
            world
                .get::<DetailOutputs>(outputs_root)
                .unwrap()
                .items
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["new-speaker"]
        );
        publish(
            &mut world,
            2,
            &target,
            ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::NotMember),
        );
        world.run_system_once(sync_detail_counts).unwrap();
        assert_eq!(
            world
                .query_filtered::<&Node, With<DetailJoinDot>>()
                .single(&world)
                .unwrap()
                .display,
            Display::None
        );
        assert!(
            world
                .get::<Children>(member_root)
                .is_none_or(|children| children.is_empty())
        );
        assert!(
            world
                .get::<Children>(outputs_root)
                .is_none_or(|children| children.is_empty())
        );
        assert_eq!(
            world.get::<Text>(name_entity).unwrap().0,
            "Fresh details",
            "the public Zone name remains as context"
        );
    }
}
